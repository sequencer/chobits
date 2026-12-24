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

    api(siteA, "POST", "/fed/v1/users/map", {"local_name": "alice", "display_name": "Alice (Site A)"})
    api(siteB, "POST", "/fed/v1/users/map", {"local_name": "admin", "display_name": "Bob Admin (Site B)"})
    api(siteC, "POST", "/fed/v1/users/map", {"local_name": "carol", "display_name": "Carol (Site C)"})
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

    planner = api(siteA, "POST", "/fed/v1/studio/agents", {
        "name": "planner",
        "displayName": "Planner (Codex Work)",
        "workerAddress": "codex-work@site-a",
        "sandboxMode": "workspace-write",
    })
    api(siteA, "POST", "/fed/v1/studio/agents", {
        "name": "omp-helper",
        "displayName": "Oh My Pi Helper",
        "workerAddress": "omp@site-a",
        "sandboxMode": "workspace-write",
    })
    api(siteB, "POST", "/fed/v1/studio/agents", {
        "name": "reviewer",
        "displayName": "Reviewer (Site B)",
        "workerAddress": "review@site-b",
        "sandboxMode": "workspace-write",
    })
    api(siteC, "POST", "/fed/v1/studio/agents", {
        "name": "analyzer",
        "displayName": "Analyzer (Site C)",
        "workerAddress": "analyze@site-c",
        "sandboxMode": "workspace-write",
    })

    for node in (siteA, siteB, siteC):
        api(node, "GET", "/fed/v1/discover")

    proj = api(siteA, "POST", "/fed/v1/projects", {
        "name": "Federation Sandbox",
        "description": "Live QEMU multi-site federation project backed by real SQLite & worker processes",
    })
    proj_id = (proj.get("project") or {}).get("id")
    planner_addr = planner["address"]
    api(siteA, "POST", "/fed/v1/threads", {
        "title": "Welcome to live QEMU Chobits Studio",
        "prompt": f"@{planner_addr} Hello from the live 4-VM QEMU federation cluster!",
        "projectId": proj_id,
        "summaryAgent": planner_addr,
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
        _, user = api(node, "POST", "/fed/v1/users/map", {"local_name": name, "display_name": name})
        node.succeed(f"runuser -u chobits -- chobits configure --admin {name} --non-interactive")
        # Disable global cross-site Mail Gate holds so Scenes 2, 3, and 5 verify unheld cross-site
        # delivery alongside per-target `hold_inbound` gating.
        _, policy = api(node, "PATCH", "/fed/v1/gate/policy", {"gateCrossSite": False})
        assert policy["gateCrossSite"] is False, policy
        return user["address"]

    def pair(node, host):
        node.wait_for_open_port(8788)
        request = json.loads(siteA.succeed(f"chobits peer pair https://{host}:8788 --admin-socket /run/chobits/admin.sock"))
        assert request["status"] == "approved", request

    def agent(node, name, worker, harness, description):
        _, resource = api(node, "POST", "/fed/v1/directory/publish", {
            "address": worker, "kind": "service", "description": description,
            "capabilities": {"harness": harness, "permission": "workspace-write"},
        })
        _, result = api(node, "POST", "/fed/v1/studio/agents", {
            "name": name, "workerAddress": resource["address"], "sandboxMode": "workspace-write",
            "initialPolicy": {"agent_address": name, "access_mode": "mesh", "allow": [alice], "unmatched_action": "reject"},
        })
        return result["address"]

    def submit(key, target, text, **extra):
        return api(siteA, "POST", "/fed/v1/messages", {
            "idempotency_key": key, "to": [target], "kind": "job_request",
            "payload": {"text": text}, **extra,
        })[1]

    def mailbox(address):
        return api(siteA, "GET", f"/fed/v1/conversations/{address}/mailbox")[1]["entries"]

    def result(message, target):
        mid = message["message_id"]
        def verified():
            deliveries = api(siteA, "GET", f"/fed/v1/messages/{mid}")[1]["deliveries"]
            d = next(d for d in deliveries if d["recipient"] == target)
            assert d["state"] not in ("failed", "rejected"), d
            return d["result_verified"] and d["state"] == "finished"
        wait_for(f"verified result from {target}", verified)
        return next(m["payload"]["text"] for m in mailbox(alice)
                    if m["kind"] == "result" and m["from"] == target and m["in_reply_to"] == mid)

    alice = account(siteA, "alice")
    observer = api(
        siteA, "POST", "/fed/v1/users/map", {"local_name": "observer", "display_name": "Observer"},
        headers={"x-auth-subject": "observer-sub"}
    )[1]["address"]
    account(siteB, "admin")
    pair(siteB, "siteB")
    planner = agent(siteA, "planner", "work@site-a", "codex-work", "Work account")
    review = agent(siteB, "reviewer", "review@site-b", "codex", "Code review service")
    fast = agent(siteB, "fast-agent", "fast@site-b", "codex", "Unheld service")
    _, discovered = api(siteA, "GET", "/fed/v1/discover?q=review")
    assert "review@site-b" in [r["address"] for r in discovered["resources"]], discovered

    print("=== Scene 2: Signed cross-site job, attachment and reply-all ===")
    patch_bytes = b"--- a/main.rs\n+++ b/main.rs\n+fn federation_works() {}\n"
    m1 = submit("demo-m1", review, "Please review PR #42", cc=[observer], attachments=[{
        "name": "pr42.diff", "media_type": "text/plain",
        "sha256": hashlib.sha256(patch_bytes).hexdigest(),
        "content_b64": base64.b64encode(patch_bytes).decode(),
    }])
    reply = result(m1, review)
    assert "[codex-harness]" in reply and "Please review PR #42" in reply, reply
    wait_for("reply-all", lambda: len(mailbox(observer)) >= 2)
    copies = mailbox(observer)
    assert len(copies) == 2, copies
    assert copies[0]["kind"] == "job_request" and copies[0]["delivery_role"] == "cc"
    assert copies[1]["kind"] == "result" and copies[1]["from"] == review
    assert copies[1]["payload"]["text"] == reply

    print("=== Scene 3: Human stop-control gate while ordinary mail keeps flowing ===")
    admin_b_hdrs = {"x-auth-subject": "admin-b-sub"}
    api(siteB, "POST", "/fed/v1/gate/inbound-policy", {"target": review, "hold_inbound": True})
    m_held = submit("demo-held", review, "Sensitive deployment review")
    m_fast = submit("demo-fast", fast, "Ordinary unheld request")
    assert "Ordinary unheld request" in result(m_fast, fast)
    holds = wait_for("pending hold on siteB", lambda: (
        api(siteB, "GET", "/fed/v1/gate/holds?status=pending")[1] or None
    ))
    assert len(holds) == 1, holds
    hold = holds[0]

    # Confirm held job did NOT run before release.
    _, held_st = api(siteA, "GET", f"/fed/v1/messages/{m_held['message_id']}")
    assert held_st["deliveries"][0]["state"] == "held_for_decision", held_st

    # Stale / mismatched hash decision MUST be rejected (409)!
    bad_status, _ = api(
        siteB,
        "POST",
        f"/fed/v1/gate/holds/{hold['id']}/decision",
        {
            "action": "release",
            "revision": hold["revision"],
            "content_hash": "tampered-hash",
            "recipients_hash": hold["recipients_hash"],
            "attachments_hash": hold["attachments_hash"],
        },
        headers=admin_b_hdrs,
        expect_ok=False,
    )
    assert bad_status == 409, f"Expected 409 for mismatched release hash, got {bad_status}"

    # Authenticated human release bound to exact revision & hashes admits and runs the turn!
    _, rel = api(
        siteB,
        "POST",
        f"/fed/v1/gate/holds/{hold['id']}/decision",
        {
            "action": "release",
            "revision": hold["revision"],
            "content_hash": hold["content_hash"],
            "recipients_hash": hold["recipients_hash"],
            "attachments_hash": hold["attachments_hash"],
        },
        headers=admin_b_hdrs,
    )
    assert rel["admitted_turn_id"] is not None
    assert "Sensitive deployment review" in result(m_held, review)

    print("=== Scene 4: Steering and separate immutable worker bindings ===")
    personal = agent(siteA, "personal", "personal-worker@site-a", "codex-personal", "Personal account")
    omp = agent(siteA, "helper", "omp@site-a", "omp", "OMP account")
    def turns():
        return api(siteA, "GET", f"/fed/v1/conversations/{planner}/turns")[1]["turns"]
    first = submit("demo-steer", planner, "[SLOW] Draft architecture notes")
    tid = first["deliveries"][0]["admitted_turn_id"]
    wait_for("running work turn", lambda: any(t["turn_id"] == tid and t["status"] == "running" for t in turns()))
    steer = f"/fed/v1/turns/{tid}/steer"
    api(siteA, "POST", steer, {"instruction": "Highlight PostgreSQL fencing"})
    reply = result(first, planner)
    assert "[codex-work]" in reply and "steered: Highlight PostgreSQL fencing" in reply, reply
    status, _ = api(siteA, "POST", steer, {"instruction": "too late"}, expect_ok=False)
    assert status == 409, status
    follow = result(submit("demo-follow", planner, "Follow up"), planner)
    assert "[codex-work]" in follow and "Follow up" in follow, follow
    private = result(submit("demo-personal", personal, "Personal task"), personal)
    assert "[codex-personal]" in private and "Draft architecture notes" not in private, private
    other = result(submit("demo-omp", omp, "Rollout checklist"), omp)
    assert "[omp-harness]" in other and "Rollout checklist" in other and "Personal task" not in other, other

    print("=== Scene 5: Dynamically join a third site ===")
    siteC.start()
    siteC.wait_for_unit("chobits.service")
    siteC.wait_for_open_port(8787)
    siteC.wait_for_file("/run/chobits/proxy/http.sock")
    siteC.wait_for_file("/run/chobits/admin.sock")
    account(siteC, "carol")
    pair(siteC, "siteC")
    analyze = agent(siteC, "analyzer", "analyze@site-c", "omp", "Benchmark analyzer")
    wait_for("site C discovery", lambda: any(r["address"] == "analyze@site-c" for r in
             api(siteA, "GET", "/fed/v1/discover?q=analyze")[1]["resources"]), timeout=60)
    reply = result(submit("demo-site-c", analyze, "Benchmark fleet throughput"), analyze)
    assert "Benchmark fleet throughput" in reply, reply

    print("=== Scene 6: Restart siteA and verify durable recovery ===")
    before = turns()
    messages = mailbox(alice)
    assert len(before) == 2
    siteA.succeed("systemctl restart chobits.service")
    siteA.wait_for_unit("chobits.service")
    siteA.wait_for_open_port(8787)
    siteA.wait_for_file("/run/chobits/proxy/http.sock")
    siteA.wait_for_file("/run/chobits/admin.sock")
    assert turns() == before
    assert mailbox(alice) == messages
  '';
}
