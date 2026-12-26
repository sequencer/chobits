# Multi-VM NixOS demonstration and integration test for the Chobits Federation Agent Framework
# (`docs/server-spec.md`).
#
# Spins up four isolated NixOS VMs:
#   - `directory`: Shared federation directory (`chobits-directory` on :8700)
#   - `siteA`:     SQLite + `chobits` (`site-a`) + `chobits-codex` + `chobits-omp`
#   - `siteB`:     SQLite + `chobits` (`site-b`) + `chobits-codex`
#   - `siteC`:     SQLite + `chobits` (`site-c`) + `chobits-omp` (joins dynamically!)
#
# Both `chobits-codex` and `chobits-omp` are the REAL worker binaries speaking their
# real native protocols (Codex app-server stdio JSON-RPC and Oh My Pi `--mode rpc` JSONL)
# against offline deterministic harness emulators inside the NixOS VM sandbox.
{
  pkgs,
  chobitsPkg,
  workersPkg,
  chobitsModule,
}:

let
  # Disposable identities for the isolated VM mesh.
  testCerts = pkgs.runCommand "demo-svids" { nativeBuildInputs = [ pkgs.openssl ]; } ''
    mkdir "$out"
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 3650 \
      -subj "/CN=demo" -keyout ca.key -out "$out/ca.pem" \
      -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign"
    for site in site-a site-b site-c; do
      openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
        -subj "/CN=$site" -keyout "$out/$site.key" -out request
      cat > ext <<EOF
basicConstraints=critical,CA:FALSE
subjectAltName=URI:spiffe://demo.test/site/$site
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth,clientAuth
EOF
      openssl x509 -req -in request -days 3650 -CA "$out/ca.pem" -CAkey ca.key \
        -CAcreateserial -out "$out/$site.pem" -extfile ext
    done
  '';

  # Offline Codex app-server stdio JSON-RPC emulator for the NixOS VM sandbox.
  # Implements initialize, thread/start, thread/resume, thread/compact/start, turn/start,
  # turn/steer, and turn/interrupt, persisting per-account thread state in `$CODEX_HOME`.
  mockCodex = pkgs.writers.writePython3Bin "mock-codex" { flakeIgnore = [ "E501" "E302" "E305" ]; } ''
    import json
    import os
    import pathlib
    import sys
    import threading
    import time
    import uuid

    codex_home = os.environ.get("CODEX_HOME") or "/tmp"
    state_path = pathlib.Path(codex_home) / "mock-codex-state.json"
    harness_name = os.environ.get("CHOBITS_HARNESS_NAME", "codex")

    def load_state():
        if state_path.exists():
            try:
                return json.loads(state_path.read_text())
            except Exception:
                pass
        return {"threads": {}}

    def save_state(st):
        state_path.parent.mkdir(parents=True, exist_ok=True)
        tmp = state_path.with_suffix(".tmp")
        tmp.write_text(json.dumps(st))
        os.replace(tmp, state_path)

    state = load_state()
    threads = state.setdefault("threads", {})
    steers = {}
    interrupted = set()
    lock = threading.Lock()

    def send(obj):
        sys.stdout.write(json.dumps(obj) + "\n")
        sys.stdout.flush()

    def run_turn(thread_id, turn_id, prompt_text):
        send({
            "method": "turn/started",
            "params": {"threadId": thread_id, "turn": {"id": turn_id}},
        })
        if "[SLOW]" in prompt_text:
            for _ in range(80):
                time.sleep(0.1)
                with lock:
                    if turn_id in interrupted:
                        send({
                            "method": "turn/completed",
                            "params": {
                                "threadId": thread_id,
                                "turn": {"id": turn_id, "status": "interrupted"},
                            },
                        })
                        return
                    if steers.get(turn_id):
                        break
        with lock:
            turn_steers = list(steers.get(turn_id, []))
            native_compacted = bool(threads.get(thread_id, {}).get("compacted"))

        if prompt_text.startswith("Summarize this conversation"):
            reply = f"[{harness_name}-plaintext-summary] Summary of conversation ({len(prompt_text)} chars)"
        else:
            tag = f"[{harness_name}]" + ("[native-compacted]" if native_compacted else "")
            if harness_name == "codex":
                tag = "[codex-harness]" + ("[native-compacted]" if native_compacted else "")
            reply = f"{tag} processed: {prompt_text}"
        if turn_steers:
            reply += " | steered: " + "; ".join(turn_steers)

        item_id = f"item-{uuid.uuid4().hex[:8]}"
        send({
            "method": "item/agentMessage/delta",
            "params": {"threadId": thread_id, "turnId": turn_id, "itemId": item_id, "delta": reply},
        })
        send({
            "method": "item/completed",
            "params": {
                "threadId": thread_id,
                "turnId": turn_id,
                "item": {"id": item_id, "type": "agentMessage", "text": reply},
            },
        })
        send({
            "method": "turn/completed",
            "params": {
                "threadId": thread_id,
                "turn": {"id": turn_id, "status": "completed"},
            },
        })

    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        msg = json.loads(line)
        method = msg.get("method")
        req_id = msg.get("id")
        params = msg.get("params", {})

        if method == "initialize":
            send({"id": req_id, "result": {"serverInfo": {"name": "mock-codex", "version": "0.1"}}})
        elif method == "initialized":
            pass
        elif method == "thread/start":
            tid = f"codex-thread-{uuid.uuid4().hex[:8]}"
            threads[tid] = {"compacted": False, "codex_home": codex_home}
            save_state(state)
            send({"id": req_id, "result": {"thread": {"id": tid}, "model": "codex-demo"}})
        elif method == "thread/resume":
            tid = params.get("threadId")
            if not tid or tid not in threads:
                send({"id": req_id, "error": {"code": -32002, "message": f"Unknown thread {tid} in {codex_home}"}})
            else:
                send({"id": req_id, "result": {"thread": {"id": tid}, "model": "codex-demo"}})
        elif method == "thread/compact/start":
            tid = params.get("threadId")
            if not tid or tid not in threads:
                send({"id": req_id, "error": {"code": -32002, "message": f"Unknown thread {tid}"}})
            else:
                threads[tid]["compacted"] = True
                save_state(state)
                cturn = f"compact-{uuid.uuid4().hex[:8]}"
                citem = f"citem-{uuid.uuid4().hex[:8]}"
                send({"id": req_id, "result": {}})
                send({"method": "turn/started", "params": {"threadId": tid, "turn": {"id": cturn}}})
                send({"method": "item/started", "params": {"threadId": tid, "turnId": cturn, "item": {"id": citem, "type": "contextCompaction"}}})
                send({"method": "item/completed", "params": {"threadId": tid, "turnId": cturn, "item": {"id": citem, "type": "contextCompaction"}}})
                send({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": cturn, "status": "completed"}}})
        elif method == "turn/start":
            tid = params["threadId"]
            turn_id = f"turn-{uuid.uuid4().hex[:8]}"
            parts = [p.get("text", "") for p in params.get("input", []) if p.get("type") == "text"]
            prompt_text = "\n".join(parts)
            send({"id": req_id, "result": {"turn": {"id": turn_id}}})
            t = threading.Thread(target=run_turn, args=(tid, turn_id, prompt_text), daemon=True)
            t.start()
        elif method == "turn/steer":
            turn_id = params.get("turnId")
            parts = [p.get("text", "") for p in params.get("input", []) if p.get("type") == "text"]
            with lock:
                steers.setdefault(turn_id, []).append("\n".join(parts))
            send({"id": req_id, "result": {"ok": True}})
        elif method == "turn/interrupt":
            with lock:
                for k in list(steers.keys()):
                    interrupted.add(k)
            send({"id": req_id, "result": {"ok": True}})
        elif req_id is not None:
            send({"id": req_id, "result": {}})
  '';

  # Offline Oh My Pi (`omp --mode rpc`) JSONL emulator for the NixOS VM sandbox.
  mockOmp = pkgs.writers.writePython3Bin "mock-omp" { flakeIgnore = [ "E501" "E302" "E305" ]; } ''
    import json
    import sys
    import uuid

    args = sys.argv[1:]
    if args == ["--version"]:
        print("mock-omp 0.1.0", flush=True)
        sys.exit(0)

    sessions = {}
    active_sid = f"omp-sess-{uuid.uuid4().hex[:8]}"
    sessions[active_sid] = []

    def send(obj):
        sys.stdout.write(json.dumps(obj) + "\n")
        sys.stdout.flush()

    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        msg = json.loads(line)
        cmd = msg.get("type")
        req_id = msg.get("id")
        if cmd == "get_state":
            send({"id": req_id, "type": "response", "command": "get_state", "success": True, "data": {"sessionId": active_sid}})
        elif cmd == "new_session":
            active_sid = f"omp-sess-{uuid.uuid4().hex[:8]}"
            sessions[active_sid] = []
            send({"id": req_id, "type": "response", "command": "new_session", "success": True, "data": {"sessionId": active_sid}})
        elif cmd == "switch_session":
            sid = msg.get("sessionId") or msg.get("sessionPath") or ""
            if sid not in sessions:
                send({"id": req_id, "type": "response", "command": "switch_session", "success": False, "error": f"session {sid} not found"})
            else:
                active_sid = sid
                send({"id": req_id, "type": "response", "command": "switch_session", "success": True, "data": {"sessionId": active_sid}})
        elif cmd == "prompt":
            text = msg.get("message", "")
            reply = f"[omp-harness] handled: {text}"
            sessions.setdefault(active_sid, []).append(text)
            send({"id": req_id, "type": "response", "command": "prompt", "success": True, "data": {"disposition": "started"}})
            send({"type": "message_end", "message": {"role": "assistant", "content": [{"type": "text", "text": reply}]}})
            send({"type": "agent_end", "messages": [{"role": "assistant", "content": [{"type": "text", "text": reply}]}]})
        elif cmd == "btw":
            q = msg.get("question", "")
            reply = f"[omp-btw] {q}"
            send({"id": req_id, "type": "response", "command": "btw", "success": True, "data": {"answer": reply, "done": True}})
        elif cmd == "abort":
            send({"id": req_id, "type": "response", "command": "abort", "success": True, "data": {}})
        elif req_id is not None:
            send({"id": req_id, "type": "response", "command": cmd or "", "success": True, "data": {}})
  '';

  # Helper constructing a Chobits site NixOS VM using the reusable Chobits NixOS module
  # with isolated SQLite, systemd `chobits` server, and dedicated worker services.
  mkSiteNode = { siteId, hostName, codexWorkers ? { }, enableOmp ? false }: { ... }: {
    imports = [ chobitsModule ];

    environment.systemPackages = [ pkgs.curl pkgs.jq pkgs.python3 ];

    environment.etc."chobits/worker-token" = {
      text = "demo-worker-secret-${siteId}\n";
      mode = "0400";
    };

    services.chobits = {
      enable = true;
      package = chobitsPkg;
      workersPackage = workersPkg;
      listenAddress = "0.0.0.0";
      port = 8787;
      allowNonLoopback = true;
      openFirewall = true;
      inherit siteId;
      siteEndpoint = "https://${hostName}:8788";
      peerListenAddress = "0.0.0.0";
      openPeerFirewall = true;
      extraEnvironment = {
        CHOBITS_TLS_CERT = "${testCerts}/${siteId}.pem";
        CHOBITS_TLS_KEY = "${testCerts}/${siteId}.key";
        CHOBITS_TLS_BUNDLE = "${testCerts}/ca.pem";
        CHOBITS_SPIFFE_TRUST_DOMAINS = "demo.test";
        CHOBITS_REQUIRE_SPIFFE_PEERS = "1";
        CHOBITS_SPIFFE_AUTO_ACCEPT_PEERS = "spiffe://demo.test/site/site-a";
      };
      directoryUrl = "http://directory:8700";
      workerTokenFile = "/etc/chobits/worker-token";

      settings.site.workers.entries =
        (pkgs.lib.mapAttrsToList (
          name: w: {
            inherit name;
            wrapper = "codex-chan";
            harness = w.harnessName or "codex-${name}";
            harness_bin = "${mockCodex}/bin/mock-codex";
            env = {
              CODEX_HOME = "/tmp/codex-${name}";
              CHOBITS_POLL_INTERVAL_MS = "150";
            };
          }
        ) codexWorkers)
        ++ pkgs.lib.optional enableOmp {
          name = "omp";
          wrapper = "omp-chan";
          harness = "omp";
          harness_bin = "${mockOmp}/bin/mock-omp";
          env = {
            HOME = "/tmp/omp-default";
            CHOBITS_POLL_INTERVAL_MS = "150";
          };
        };
    };
  };
  mkInteractiveStudioNode =
    {
      hostPort,
      defaultSubject,
    }:
    {
      networking.firewall.allowedTCPPorts = [ 8080 ];
      virtualisation.forwardPorts = [
        {
          from = "host";
          host.port = hostPort;
          guest.port = 8080;
        }
      ];

      systemd.services.chobits-dev-auth-proxy = {
        description = "Chobits Studio interactive browser auth proxy";
        after = [ "chobits.service" ];
        requires = [ "chobits.service" ];
        wantedBy = [ "multi-user.target" ];
        environment = {
          CHOBITS_DEV_PROXY_LISTEN = "0.0.0.0:8080";
          CHOBITS_PROXY_SOCKET = "/run/chobits/proxy/http.sock";
          CHOBITS_DEV_ISSUER = "https://keycloak.demo/realms/team";
          CHOBITS_DEV_SUBJECT = defaultSubject;
        };
        serviceConfig = {
          DynamicUser = true;
          SupplementaryGroups = [ "chobits-proxy" ];
          ExecStart = "${pkgs.python3}/bin/python3 ${../scripts/dev-auth-proxy.py}";
          Restart = "on-failure";
          RestartSec = 1;
        };
      };
    };

  interactiveBootScript = pkgs.writeText "chobits-federation-demo-interactive.py" ''
    import json
    import time

    def api(node, method, path, body=None):
        cmd = [
            "curl", "-fsS",
            "-H", "Content-Type: application/json",
            "-X", method,
        ]
        if body is not None:
            cmd += ["-d", json.dumps(body)]
        cmd.append(f"http://127.0.0.1:8080{path}")
        py = f"import subprocess, sys; sys.stdout.write(subprocess.check_output({cmd!r}).decode())"
        out = node.succeed(f"python3 -c {json.dumps(py)}")
        return json.loads(out) if out.strip() else None

    print("Booting Chobits 4-VM QEMU federation cluster (directory, siteA, siteB, siteC)...")
    directory.start()
    siteA.start()
    siteB.start()
    siteC.start()

    directory.wait_for_unit("chobits-directory.service")
    directory.wait_for_open_port(8700)

    for node, units in [
        (siteA, ["chobits.service", "chobits-dev-auth-proxy.service"]),
        (siteB, ["chobits.service", "chobits-dev-auth-proxy.service"]),
        (siteC, ["chobits.service", "chobits-dev-auth-proxy.service"]),
    ]:
        for unit in units:
            node.wait_for_unit(unit)
        node.wait_for_open_port(8787)
        node.wait_for_file("/run/chobits/proxy/http.sock")
        node.wait_for_file("/run/chobits/admin.sock")
        node.wait_for_open_port(8080)

    api(siteA, "POST", "/fed/v1/users/map", {"name": "alice", "displayName": "Alice (Site A)"})
    api(siteB, "POST", "/fed/v1/users/map", {"name": "admin", "displayName": "Bob Admin (Site B)"})
    api(siteC, "POST", "/fed/v1/users/map", {"name": "carol", "displayName": "Carol (Site C)"})
    siteA.succeed("runuser -u chobits -- chobits configure --admin alice --non-interactive")
    siteB.succeed("runuser -u chobits -- chobits configure --admin admin --non-interactive")
    siteC.succeed("runuser -u chobits -- chobits configure --admin carol --non-interactive")

    for node, host in [(siteB, "siteB"), (siteC, "siteC")]:
        node.wait_for_open_port(8788)
        pair = json.loads(siteA.succeed(f"chobits peer pair https://{host}:8788 --admin-socket /run/chobits/admin.sock"))
        assert pair["status"] == "approved", pair

    for node, resources in [
        (siteA, [
            ("codex-work@site-a", "Codex Work CLI harness on Site A", {"harness": "codex-work", "permission": "workspace-write"}),
            ("codex-personal@site-a", "Codex Personal CLI harness on Site A", {"harness": "codex-personal", "permission": "workspace-write"}),
            ("omp@site-a", "Oh My Pi RPC harness on Site A", {"harness": "omp", "permission": "workspace-write"}),
        ]),
        (siteB, [
            ("review@site-b", "Codex review harness on Site B", {"harness": "codex", "permission": "workspace-write"}),
        ]),
        (siteC, [
            ("analyze@site-c", "Oh My Pi benchmark harness on Site C", {"harness": "omp", "permission": "workspace-write"}),
        ]),
    ]:
        for address, description, capabilities in resources:
            api(node, "POST", "/fed/v1/directory/publish", {
                "address": address,
                "kind": "service",
                "description": description,
                "capabilities": capabilities,
            })

    proj = api(siteA, "POST", "/fed/v1/projects", {
        "name": "Federation Sandbox",
        "description": "Live QEMU multi-site federation project backed by real SQLite & worker processes",
    })
    proj_id = proj.get("id")
    welcome_thread = api(siteA, "POST", "/fed/v1/threads", {
        "title": "Welcome to live QEMU Chobits Studio",
        "projectId": proj_id,
    })
    welcome_thread_id = welcome_thread["id"]
    planner = api(siteA, "POST", "/fed/v1/studio/agents", {
        "threadId": welcome_thread_id,
        "name": "planner",
        "workerAddress": "codex-work@site-a",
        "harness": "codex-work",
        "sandboxMode": "workspace-write",
    })
    api(siteA, "POST", "/fed/v1/studio/agents", {
        "threadId": welcome_thread_id,
        "name": "omp-helper",
        "workerAddress": "omp@site-a",
        "harness": "omp",
        "sandboxMode": "workspace-write",
    })
    site_b_thread = api(siteB, "POST", "/fed/v1/threads", {
        "title": "Site B Review Sandbox",
    })
    api(siteB, "POST", "/fed/v1/studio/agents", {
        "threadId": site_b_thread["id"],
        "name": "reviewer",
        "workerAddress": "review@site-b",
        "harness": "codex",
        "sandboxMode": "workspace-write",
    })
    site_c_thread = api(siteC, "POST", "/fed/v1/threads", {
        "title": "Site C Analysis Sandbox",
    })
    api(siteC, "POST", "/fed/v1/studio/agents", {
        "threadId": site_c_thread["id"],
        "name": "analyzer",
        "workerAddress": "analyze@site-c",
        "harness": "omp",
        "sandboxMode": "workspace-write",
    })

    for node in (siteA, siteB, siteC):
        api(node, "GET", "/fed/v1/discover")

    planner_addr = planner["address"]
    api(siteA, "PUT", f"/fed/v1/threads/{welcome_thread_id}/summary-agent", {
        "summaryAgent": planner_addr,
    })
    api(siteA, "POST", f"/fed/v1/threads/{welcome_thread_id}/posts", {
        "body": f"@{planner_addr} Hello from the live 4-VM QEMU federation cluster!",
    })

    print("\n" + "=" * 68)
    print("Chobits Interactive QEMU Federation Demo is LIVE!")
    print("  Site A (Alice):      http://127.0.0.1:18080")
    print("  Site B (Bob Admin):  http://127.0.0.1:18081")
    print("  Site C (Carol):      http://127.0.0.1:18082")
    print("")
    print("  Tip: for Vite HMR against Site A, run in another terminal:")
    print("    cd studio && CHOBITS_GATEWAY=http://127.0.0.1:18080 npm run dev")
    print("")
    print("Press Ctrl+C to shut down the QEMU VMs.")
    print("=" * 68 + "\n", flush=True)

    try:
        while True:
            time.sleep(3600)
    except KeyboardInterrupt:
        print("\nShutting down Chobits QEMU federation cluster...")
  '';
in
pkgs.testers.runNixOSTest {
  name = "chobits-federation-demo";

  passthru.interactiveBootScript = interactiveBootScript;

  interactive.nodes = {
    siteA = mkInteractiveStudioNode {
      hostPort = 18080;
      defaultSubject = "alice-sub";
    };
    siteB = mkInteractiveStudioNode {
      hostPort = 18081;
      defaultSubject = "admin-b-sub";
    };
    siteC = mkInteractiveStudioNode {
      hostPort = 18082;
      defaultSubject = "admin-c-sub";
    };
  };

  nodes = {
    directory = { ... }: {
      imports = [ chobitsModule ];

      services.chobits-directory = {
        enable = true;
        package = chobitsPkg;
        listenAddress = "0.0.0.0";
        port = 8700;
        openFirewall = true;
      };
    };

    siteA = mkSiteNode {
      siteId = "site-a";
      hostName = "siteA";
      codexWorkers = {
        work = {
          harnessName = "codex-work";
        };
        personal = {
          harnessName = "codex-personal";
        };
      };
      enableOmp = true;
    };

    siteB = mkSiteNode {
      siteId = "site-b";
      hostName = "siteB";
      codexWorkers = {
        review = {
          harnessName = "codex";
        };
      };
      enableOmp = false;
    };

    # Site C represents the "101st site": booted dynamically later with zero edits to siteA/siteB!
    siteC = mkSiteNode {
      siteId = "site-c";
      hostName = "siteC";
      codexWorkers = { };
      enableOmp = true;
    };
  };

  testScript = ''
    import base64
    import hashlib
    import json
    import time

    def api(node, method, path, body=None, headers=None, expect_ok=True):
        default_sub = "admin-b-sub" if node is siteB else ("admin-c-sub" if node is siteC else "alice-sub")
        merged = {
            "x-auth-issuer": "https://keycloak.demo/realms/team",
            "x-auth-subject": default_sub,
        }
        if headers:
            merged.update(headers)
        hdrs = ["-H", "Content-Type: application/json"]
        for k, v in merged.items():
            hdrs += ["-H", f"{k}: {v}"]
        data_args = []
        if body is not None:
            raw = json.dumps(body)
            data_args = ["-d", raw]
        cmd = [
            "curl", "-sS", "--unix-socket", "/run/chobits/proxy/http.sock",
            "-w", "\n%{http_code}", "-X", method,
            *hdrs, *data_args, f"http://localhost{path}"
        ]
        # Quote safely via python on the guest to avoid shell escaping headaches.
        py = f"import subprocess, sys; sys.stdout.write(subprocess.check_output({cmd!r}).decode())"
        out = node.succeed(f"python3 -c {json.dumps(py)}")
        body_text, status_str = out.rsplit("\n", 1)
        status = int(status_str.strip())
        if expect_ok:
            assert 200 <= status < 300, f"{method} {path} failed ({status}): {body_text}"
        parsed = json.loads(body_text) if body_text.strip() else None
        return status, parsed

    def wait_for(desc, fn, timeout=30):
        deadline = time.time() + timeout
        while time.time() < deadline:
            res = fn()
            if res:
                return res
            time.sleep(0.25)
        raise AssertionError(f"Timed out waiting for: {desc}")

    print("=== Scene 1: Boot directory, siteA, and siteB (isolated SQLite per VM) ===")
    directory.start()
    siteA.start()
    siteB.start()

    directory.wait_for_unit("chobits-directory.service")
    directory.wait_for_open_port(8700)

    for node, units in [
        (siteA, ["chobits.service"]),
        (siteB, ["chobits.service"]),
    ]:
        for u in units:
            node.wait_for_unit(u)
        node.wait_for_open_port(8787)
        node.wait_for_file("/run/chobits/proxy/http.sock")
        node.wait_for_file("/run/chobits/admin.sock")

    def account(node, name):
        _, user = api(node, "POST", "/fed/v1/users/map", {"name": name, "displayName": name})
        node.succeed(f"runuser -u chobits -- chobits configure --admin {name} --non-interactive")
        return user["address"]

    def pair(node, host):
        node.wait_for_open_port(8788)
        request = json.loads(siteA.succeed(f"chobits peer pair https://{host}:8788 --admin-socket /run/chobits/admin.sock"))
        assert request["status"] == "approved", request

    def agent(node, thread_id, name, worker, harness, description):
        _, resource = api(node, "POST", "/fed/v1/directory/publish", {
            "address": worker, "kind": "service", "description": description,
            "capabilities": {"harness": harness, "permission": "workspace-write"},
        })
        _, result = api(node, "POST", "/fed/v1/studio/agents", {
            "threadId": thread_id,
            "name": name,
            "workerAddress": resource["address"],
            "harness": harness,
            "sandboxMode": "workspace-write",
        })
        return result["address"]

    def create_thread(node, title, prompt=None, headers=None):
        payload = {"title": title}
        if prompt is not None:
            payload["prompt"] = prompt
        _, created = api(node, "POST", "/fed/v1/threads", payload, headers=headers)
        return created

    def invite(home_node, thread_id, invitee, role="talk", headers=None):
        _, inv = api(home_node, "POST", f"/fed/v1/threads/{thread_id}/invitations", {
            "invitee": invitee,
            "role": role,
        }, headers=headers)
        return inv

    def decide_invitation(node, invitation_id, decision="accept", headers=None):
        _, res = api(node, "POST", f"/fed/v1/invitations/{invitation_id}/decide", {
            "decision": decision,
        }, headers=headers)
        return res

    def post(home_node, thread_id, body, in_reply_to=None, attachments=None, headers=None):
        payload = {"body": body}
        if in_reply_to is not None:
            payload["inReplyTo"] = in_reply_to
        if attachments:
            payload["attachments"] = attachments
        _, resp = api(home_node, "POST", f"/fed/v1/threads/{thread_id}/posts", payload, headers=headers)
        return resp

    def thread_posts(node, thread_id, headers=None):
        _, resp = api(node, "GET", f"/fed/v1/threads/{thread_id}/posts", headers=headers)
        return resp if isinstance(resp, list) else []

    def thread_runs(node, thread_id, headers=None):
        _, resp = api(node, "GET", f"/fed/v1/threads/{thread_id}", headers=headers)
        return resp.get("runs", [])

    def wait_for_reply(node, thread_id, author, in_reply_to=None, timeout=45):
        def found():
            for p in thread_posts(node, thread_id):
                if p.get("author") == author and (in_reply_to is None or p.get("inReplyTo") == in_reply_to):
                    return p
            return None
        return wait_for(f"reply from {author} in {thread_id}", found, timeout=timeout)

    def upload_blob(node, name, data_bytes, thread_id=None, media_type="text/plain"):
        qs = f"?thread_id={thread_id}" if thread_id else ""
        cmd = [
            "curl", "-fsS", "--unix-socket", "/run/chobits/proxy/http.sock",
            "-X", "POST",
            "-H", "x-auth-issuer: https://keycloak.demo/realms/team",
            "-H", "x-auth-subject: alice-sub",
            "-H", f"Content-Type: {media_type}",
            "-H", f"x-chobits-filename: {name}",
            "--data-binary", "@-",
            f"http://localhost/fed/v1/blobs{qs}",
        ]
        py = (
            f"import base64, subprocess, sys; "
            f"raw = base64.b64decode({base64.b64encode(data_bytes).decode()!r}); "
            f"sys.stdout.write(subprocess.check_output({cmd!r}, input=raw).decode())"
        )
        return json.loads(node.succeed(f"python3 -c {json.dumps(py)}"))

    alice = account(siteA, "alice")
    observer_hdrs = {"x-auth-subject": "observer-sub"}
    observer = api(
        siteA, "POST", "/fed/v1/users/map", {"name": "observer", "displayName": "Observer"},
        headers=observer_hdrs
    )[1]["address"]
    account(siteB, "admin")
    pair(siteB, "siteB")

    t1 = create_thread(siteA, "PR #42 review", "Opening thread for PR #42 review.")
    t1_id = t1["id"]
    t_held = create_thread(siteA, "Sensitive deploy review", "Security-gated thread.")
    t_held_id = t_held["id"]
    t_steer = create_thread(siteA, "Architecture notes", "Steering and binding isolation thread.")
    t_steer_id = t_steer["id"]
    t_b_review = create_thread(siteB, "Site B review anchor")
    t_b_held = create_thread(siteB, "Site B held review anchor")
    t_b_fast = create_thread(siteB, "Site B fast anchor")

    planner = agent(siteA, t_steer_id, "planner", "work@site-a", "codex-work", "Work account")
    review = agent(siteB, t_b_review["id"], "reviewer", "review@site-b", "codex", "Code review service")
    held_review = agent(siteB, t_b_held["id"], "held-reviewer", "held-review@site-b", "codex", "Gated review service")
    fast = agent(siteB, t_b_fast["id"], "fast-agent", "fast@site-b", "codex", "Unheld service")
    _, discovered = api(siteA, "GET", "/fed/v1/discover?q=review")
    assert "review@site-b" in [r["address"] for r in discovered], discovered

    print("=== Scene 2: Cross-site thread collaboration, attachment handoff, and observer read ===")
    obs_inv = invite(siteA, t1_id, observer, role="read")
    decide_invitation(siteA, obs_inv["invitationId"], "accept", headers=observer_hdrs)
    rev_inv = invite(siteA, t1_id, review, role="talk")
    assert rev_inv["status"] == "pending", rev_inv
    patch_bytes = b"--- a/main.rs\n+++ b/main.rs\n+fn federation_works() {}\n"
    blob = upload_blob(siteA, "pr42.diff", patch_bytes, thread_id=t1_id)
    assert blob["sha256"] == hashlib.sha256(patch_bytes).hexdigest(), blob
    p1 = post(
        siteA,
        t1_id,
        f"@{review} Please review PR #42",
        attachments=[{
            "name": "pr42.diff",
            "media_type": "text/plain",
            "size_bytes": len(patch_bytes),
            "sha256": blob["sha256"],
        }],
    )
    p1_seq = p1["seq"]
    reply_post = wait_for_reply(siteA, t1_id, review, in_reply_to=p1_seq)
    reply = reply_post["body"]
    assert "[codex-harness]" in reply and "Please review PR #42" in reply, reply

    observer_posts = thread_posts(siteA, t1_id, headers=observer_hdrs)
    assert any(p.get("author") == alice and "Please review PR #42" in p.get("body", "") for p in observer_posts), observer_posts
    assert any(p.get("author") == review and p.get("body") == reply for p in observer_posts), observer_posts

    print("=== Scene 3: Human Execution Gate hold while ordinary thread work keeps flowing ===")
    admin_b_hdrs = {"x-auth-subject": "admin-b-sub"}
    invite(siteA, t_held_id, held_review, role="talk")
    invite(siteA, t_held_id, fast, role="talk")
    p_held = post(siteA, t_held_id, f"@{held_review} Sensitive deployment review")
    p_fast = post(siteA, t_held_id, f"@{fast} Ordinary unheld request")
    assert "Ordinary unheld request" in wait_for_reply(siteA, t_held_id, fast, in_reply_to=p_fast["seq"])["body"]

    holds = wait_for("pending execution gate hold on siteB", lambda: (
        api(siteB, "GET", "/fed/v1/gate/holds?status=pending", headers=admin_b_hdrs)[1] or None
    ))
    assert len(holds) == 1, holds
    hold = holds[0]

    # Confirm held wake did NOT reply before release.
    assert not any(p.get("author") == held_review for p in thread_posts(siteA, t_held_id)), thread_posts(siteA, t_held_id)

    # Stale / mismatched authorized_input_hash decision MUST be rejected (409)!
    bad_status, _ = api(
        siteB,
        "POST",
        f"/fed/v1/gate/holds/{hold['id']}/decision",
        {
            "action": "release",
            "wake_id": hold["wakeId"],
            "authorized_input_hash": "tampered-hash",
            "permission_ceiling": hold["permissionCeiling"],
        },
        headers=admin_b_hdrs,
        expect_ok=False,
    )
    assert bad_status == 409, f"Expected 409 for mismatched release hash, got {bad_status}"

    # Authenticated human release bound to exact wake_id & input hash releases the hold!
    _, rel = api(
        siteB,
        "POST",
        f"/fed/v1/gate/holds/{hold['id']}/decision",
        {
            "action": "release",
            "wake_id": hold["wakeId"],
            "authorized_input_hash": hold["authorizedInputHash"],
            "permission_ceiling": hold["permissionCeiling"],
        },
        headers=admin_b_hdrs,
    )
    assert rel["status"] == "released" and hold["id"] in rel["releasedHoldIds"], rel
    assert "Sensitive deployment review" in wait_for_reply(
        siteA, t_held_id, held_review, in_reply_to=p_held["seq"]
    )["body"]

    print("=== Scene 4: Steering (referencing a committed post) and separate immutable worker bindings ===")
    p_slow = post(siteA, t_steer_id, f"@{planner} [SLOW] Draft architecture notes")
    p_slow_seq = p_slow["seq"]
    running = wait_for(
        "running planner turn",
        lambda: next((r for r in thread_runs(siteA, t_steer_id) if r.get("status") == "running"), None),
    )
    run_id = running["runId"]
    p_correction = post(siteA, t_steer_id, "Highlight PostgreSQL fencing")
    steer_url = f"/fed/v1/threads/{t_steer_id}/runs/{run_id}/steer"
    api(siteA, "POST", steer_url, {"post_seq": p_correction["seq"]})
    reply = wait_for_reply(siteA, t_steer_id, planner, in_reply_to=p_slow_seq)["body"]
    assert "[codex-work]" in reply and "steered: Highlight PostgreSQL fencing" in reply, reply
    p_follow = post(siteA, t_steer_id, f"@{planner} Follow up")
    follow = wait_for_reply(siteA, t_steer_id, planner, in_reply_to=p_follow["seq"])["body"]
    assert "[codex-work]" in follow and "Follow up" in follow, follow

    t_personal = create_thread(siteA, "Personal task")
    personal = agent(siteA, t_personal["id"], "personal", "personal-worker@site-a", "codex-personal", "Personal account")
    p_personal = post(siteA, t_personal["id"], f"@{personal} Personal task")
    private = wait_for_reply(siteA, t_personal["id"], personal, in_reply_to=p_personal["seq"])["body"]
    assert "[codex-personal]" in private and "Draft architecture notes" not in private, private

    t_omp = create_thread(siteA, "Rollout checklist")
    omp = agent(siteA, t_omp["id"], "helper", "omp@site-a", "omp", "OMP account")
    p_omp = post(siteA, t_omp["id"], f"@{omp} Rollout checklist")
    other = wait_for_reply(siteA, t_omp["id"], omp, in_reply_to=p_omp["seq"])["body"]
    assert "[omp-harness]" in other and "Rollout checklist" in other and "Personal task" not in other, other

    print("=== Scene 5: Dynamically join a third site ===")
    siteC.start()
    siteC.wait_for_unit("chobits.service")
    siteC.wait_for_open_port(8787)
    siteC.wait_for_file("/run/chobits/proxy/http.sock")
    siteC.wait_for_file("/run/chobits/admin.sock")
    account(siteC, "carol")
    pair(siteC, "siteC")
    t_c_local = create_thread(siteC, "Site C analyzer anchor")
    analyze = agent(siteC, t_c_local["id"], "analyzer", "analyze@site-c", "omp", "Benchmark analyzer")
    wait_for("site C discovery", lambda: any(r["address"] == "analyze@site-c" for r in
             api(siteA, "GET", "/fed/v1/discover?q=analyze")[1]), timeout=60)
    t_c = create_thread(siteA, "Fleet benchmark", "Cross-site benchmark thread with siteC.")
    invite(siteA, t_c["id"], analyze, role="talk")
    p_c = post(siteA, t_c["id"], f"@{analyze} Benchmark fleet throughput")
    reply = wait_for_reply(siteA, t_c["id"], analyze, in_reply_to=p_c["seq"])["body"]
    assert "Benchmark fleet throughput" in reply, reply

    print("=== Scene 6: Restart siteA and verify durable recovery ===")
    runs_before = thread_runs(siteA, t_steer_id)
    posts_before = thread_posts(siteA, t1_id)
    assert len(runs_before) >= 2, runs_before
    siteA.succeed("systemctl restart chobits.service")
    siteA.wait_for_unit("chobits.service")
    siteA.wait_for_open_port(8787)
    siteA.wait_for_file("/run/chobits/proxy/http.sock")
    siteA.wait_for_file("/run/chobits/admin.sock")
    assert thread_runs(siteA, t_steer_id) == runs_before
    assert thread_posts(siteA, t1_id) == posts_before
  '';
}
