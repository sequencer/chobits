# Multi-VM NixOS demonstration and integration test for the Chobits Federation Agent Framework
# (`docs/server-spec.md`).
#
# Spins up four isolated NixOS VMs:
#   - `directory`: Shared federation directory (`chobits-directory` on :8700)
#   - `siteA`:     SQLite + `chobits` (`site-a`) + `codex-chan` + `omp-chan`
#   - `siteB`:     SQLite + `chobits` (`site-b`) + `codex-chan`
#   - `siteC`:     SQLite + `chobits` (`site-c`) + `omp-chan` (joins dynamically!)
#
# Both `codex-chan` and `omp-chan` are the REAL worker binaries speaking their
# real native protocols (Codex app-server stdio JSON-RPC and Oh My Pi `--mode rpc` JSONL)
# against offline deterministic harness emulators inside the NixOS VM sandbox.
{
  pkgs,
  chobitsPkg,
  workersPkg,
  chobitsModule,
  workerModule,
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

      openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
        -subj "/CN=$site-share" -keyout "$out/$site-share.key" -out request
      cat > ext <<EOF
basicConstraints=critical,CA:FALSE
subjectAltName=URI:spiffe://demo.test/site/$site/share
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth,clientAuth
EOF
      openssl x509 -req -in request -days 3650 -CA "$out/ca.pem" -CAkey ca.key \
        -CAcreateserial -out "$out/$site-share.pem" -extfile ext
    done
  '';

  # Offline Codex app-server stdio JSON-RPC emulator for the NixOS VM sandbox.
  # Implements initialize, thread/start, thread/resume, thread/compact/start, turn/start,
  # turn/steer, and turn/interrupt, persisting per-account thread state in `$CODEX_HOME`.
  mockCodex = pkgs.writers.writePython3Bin "mock-codex" { flakeIgnore = [ "E501" "E302" "E305" ]; } ''
    import json
    import os
    import pathlib
    import re
    import subprocess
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

    def agent_command(*args):
        # stdin belongs to the app-server protocol. An omitted spawn prompt
        # must see EOF instead of reading the harness's next RPC.
        result = subprocess.run(["chobits-agent", *args], stdin=subprocess.DEVNULL,
                                text=True, capture_output=True, timeout=15)
        if result.returncode:
            raise RuntimeError(result.stderr or result.stdout)
        return json.loads(result.stdout)

    def request_review(name, nonce, idle):
        catalog = agent_command("harnesses", "--site", "site-b", "--json")
        if len(catalog) != 1 or catalog[0]["site"] != "site-b":
            raise ValueError(f"Unexpected remote catalog {catalog}")
        worker = catalog[0]
        default = next(m for m in worker["models"] if m["id"] == worker["defaultModel"])
        if default["reasoningEfforts"] != [] or default["defaultReasoningEffort"] is not None:
            raise ValueError(f"Unexpected default model capabilities {default}")
        model = next((m for m in worker["models"] if "high" in m["reasoningEfforts"]), None)
        if worker["status"] != "online" or worker["modelsLoading"] or not model:
            raise ValueError(f"No online reviewer in {catalog}")
        args = ("spawn", "--harness", worker["address"], "--model", model["id"], "--effort", "high",
                "--permission", "workspace-write", "--name", name, "--reason", "Independent review",
                "--idempotency-key", f"review-{nonce}", "--json")
        if not idle:
            args += (f"[REMOTE_TASK:{nonce}]",)
        first = agent_command(*args)
        retry = agent_command(*args)
        return f"Review requests {first['id']} {retry['id']} {retry['status']}"

    def run_turn(thread_id, turn_id, prompt_text, params):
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

        task = re.search(r"\[REMOTE_TASK:([0-9a-f]{32})\]", prompt_text)
        request = re.search(r"\[REQUEST_REVIEW:([a-z-]+):([0-9a-f]{32}):([a-z]+)\]", prompt_text)
        if task:
            # Generate the proof inside this harness. A cached prompt or a
            # fabricated run record cannot give the home the matching value.
            proof = uuid.uuid4().hex
            record = {"proof": proof, "model": params.get("model"), "effort": params.get("effort"), "harness": harness_name}
            with pathlib.Path(f"review-{task[1]}.jsonl").open("a") as out:
                out.write(json.dumps(record) + "\n")
            reply = f"Remote review {task[1]} {proof}"
        elif request:
            try:
                reply = request_review(request[1], request[2], request[3] == "idle")
            except Exception as exc:
                reply = f"Review request failed: {exc}".replace("@", "[at]")
        elif prompt_text.startswith("Summarize this conversation"):
            reply = f"[{harness_name}-plaintext-summary] Summary of conversation ({len(prompt_text)} chars)"
        else:
            tag = f"[{harness_name}]" + ("[native-compacted]" if native_compacted else "")
            if harness_name == "codex":
                tag = "[codex-harness]" + ("[native-compacted]" if native_compacted else "")
            # A raw prompt echo turns mentions in the shared context into new
            # instructions from the agent and can independently wake other agents.
            reply = f"{tag} processed: {prompt_text}".replace("@", "[at]")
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
        elif method == "model/list":
            # A lost selection must be distinguishable from both defaults.
            models = [{"id": "codex-demo", "model": "codex-demo", "displayName": "Demo", "isDefault": True}]
            if harness_name == "codex":
                models.append({
                    "id": "reviewer-v1", "model": "reviewer-v1", "displayName": "Reviewer", "isDefault": False,
                    "supportedReasoningEfforts": [{"reasoningEffort": e, "description": e} for e in ("medium", "high")],
                    "defaultReasoningEffort": "medium",
                })
            send({"id": req_id, "result": {"data": models, "nextCursor": None}})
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
            t = threading.Thread(target=run_turn, args=(tid, turn_id, prompt_text, params), daemon=True)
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
            reply = f"[omp-harness] handled: {text}".replace("@", "[at]")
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

  # Two Codex accounts on site A need independent systemd instances.
  codexInstance = name: pkgs.writeShellScriptBin "${name}-chan" ''
    export CHOBITS_HARNESS_NAME=${name}
    export CODEX_HOME="/tmp/${name}"
    exec ${workersPkg}/bin/codex-chan "$@"
  '';
  demoWorkers = pkgs.symlinkJoin {
    name = "chobits-demo-workers";
    paths = [ workersPkg (codexInstance "codex-work") (codexInstance "codex-personal") ];
  };

  mkSiteNode = { siteId, hostName, instances }: { ... }: {
    imports = [ chobitsModule workerModule ];

    environment.systemPackages = [ pkgs.curl pkgs.jq pkgs.python3 ];

    environment.etc."chobits/worker-token" = {
      text = "demo-worker-secret-${siteId}\n";
      mode = "0400";
    };

    services.chobits = {
      enable = true;
      package = chobitsPkg;
      worker = {
        enable = true;
        fsIsolate = true;
        workersPackage = demoWorkers;
        inherit instances;
      };
      listenAddress = "0.0.0.0";
      port = 8787;
      allowNonLoopback = true;
      openFirewall = true;
      inherit siteId;
      siteEndpoint = "https://${hostName}:8788";
      peerListenAddress = "0.0.0.0";
      openPeerFirewall = true;
      share = {
        peerListenAddress = "0.0.0.0";
        peerPort = 8793;
        openPeerFirewall = true;
        peerOrigin = "https://${hostName}:8793";
        extraEnvironment = {
          CHOBITS_TLS_CERT = "${testCerts}/${siteId}-share.pem";
          CHOBITS_TLS_KEY = "${testCerts}/${siteId}-share.key";
          CHOBITS_TLS_BUNDLE = "${testCerts}/ca.pem";
          CHOBITS_SPIFFE_TRUST_DOMAINS = "demo.test";
        };
      };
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

      settings.worker = {
        poll_interval_ms = 150;
        sandbox.bubblewrap_binary = "${pkgs.bubblewrap}/bin/bwrap";
        harnesses.codex.cli_binary = "${mockCodex}/bin/mock-codex";
        harnesses.omp.cli_binary = "${mockOmp}/bin/mock-omp";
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
          CHOBITS_AUTH_GATEWAY_SOCKET = "/run/chobits/proxy/http.sock";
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
        (siteA, ["chobits.service", "babylon.service", "aigis.service", "chobits-dev-auth-proxy.service"]),
        (siteB, ["chobits.service", "babylon.service", "aigis.service", "chobits-dev-auth-proxy.service"]),
        (siteC, ["chobits.service", "babylon.service", "aigis.service", "chobits-dev-auth-proxy.service"]),
    ]:
        for unit in units:
            node.wait_for_unit(unit)
        for port in (8787, 8790, 8791, 8793, 8080):
            node.wait_for_open_port(port)
        node.wait_for_file("/run/chobits/proxy/http.sock")
        node.wait_for_file("/run/chobits/admin.sock")

    api(siteA, "POST", "/fed/v1/users/map", {"name": "alice", "displayName": "Alice (Site A)"})
    api(siteB, "POST", "/fed/v1/users/map", {"name": "admin", "displayName": "Bob Admin (Site B)"})
    api(siteC, "POST", "/fed/v1/users/map", {"name": "carol", "displayName": "Carol (Site C)"})
    siteA.succeed("runuser -u chobits -- chobits person admin alice --non-interactive")
    siteB.succeed("runuser -u chobits -- chobits person admin admin --non-interactive")
    siteC.succeed("runuser -u chobits -- chobits person admin carol --non-interactive")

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
            ("codex@site-b", "Codex review harness on Site B", {"harness": "codex", "permission": "workspace-write"}),
        ]),
        (siteC, [
            ("omp@site-c", "Oh My Pi benchmark harness on Site C", {"harness": "omp", "permission": "workspace-write"}),
        ]),
    ]:
        expected = {address for address, _, _ in resources}
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            workers = api(node, "GET", "/fed/v1/studio/workers")
            if expected <= {w["address"] for w in workers if w["status"] == "online"}:
                break
            time.sleep(0.25)
        else:
            raise AssertionError(f"Workers did not connect: {expected}")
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
        "workerAddress": "codex@site-b",
        "harness": "codex",
        "sandboxMode": "workspace-write",
    })
    site_c_thread = api(siteC, "POST", "/fed/v1/threads", {
        "title": "Site C Analysis Sandbox",
    })
    api(siteC, "POST", "/fed/v1/studio/agents", {
        "threadId": site_c_thread["id"],
        "name": "analyzer",
        "workerAddress": "omp@site-c",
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
      instances = [ "codex-work" "codex-personal" "omp" ];
    };

    siteB = mkSiteNode {
      siteId = "site-b";
      hostName = "siteB";
      instances = [ "codex" ];
    };

    # Site C represents the "101st site": booted dynamically later with zero edits to siteA/siteB!
    siteC = mkSiteNode {
      siteId = "site-c";
      hostName = "siteC";
      instances = [ "omp" ];
    };
  };

  testScript = ''
    import base64
    import hashlib
    import json
    import time
    from datetime import timedelta
    import shlex
    import uuid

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
        out = node.succeed(f"python3 -c {shlex.quote(py)}")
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
        (siteA, ["chobits.service", "babylon.service", "aigis.service",
                 "chobits-worker@codex-work.service",
                 "chobits-worker@codex-personal.service", "chobits-worker@omp.service"]),
        (siteB, ["chobits.service", "babylon.service", "aigis.service",
                 "chobits-worker@codex.service"]),
    ]:
        for u in units:
            node.wait_for_unit(u)
        for port in (8787, 8790, 8791, 8793):
            node.wait_for_open_port(port)
        node.wait_for_file("/run/chobits/proxy/http.sock")
        node.wait_for_file("/run/chobits/admin.sock")
        node.wait_until_succeeds(
            "curl -fsS http://127.0.0.1:8787/readyz | jq -e '.ready == true and .status == \"ready\" and .database == \"ok\" and .share == \"ok\" and .workspace == \"ok\"'",
            timeout=30,
        )
        # Verify co-located workers run under dedicated chobits-worker without site DB or blob access.
        node.fail("runuser -u chobits-worker -- test -r /var/lib/chobits/site.db")
        node.fail("runuser -u chobits-worker -- ls /var/lib/chobits/blobs")

    def account(node, name):
        _, user = api(node, "POST", "/fed/v1/users/map", {"name": name, "displayName": name})
        node.succeed(f"runuser -u chobits -- chobits person admin {name} --non-interactive")
        return user["address"]

    def pair(node, host):
        node.wait_for_open_port(8788)
        request = json.loads(siteA.succeed(f"chobits peer pair https://{host}:8788 --admin-socket /run/chobits/admin.sock"))
        assert request["status"] == "approved", request

    def publish(node, worker, harness, description):
        _, resource = api(node, "POST", "/fed/v1/directory/publish", {
            "address": worker, "kind": "service", "description": description,
            "capabilities": {"harness": harness, "permission": "workspace-write"},
        })
        assert resource["address"] == worker, resource
        return worker

    def agent(node, thread_id, name, worker):
        wait_for(f"{worker} online", lambda: any(
            w["address"] == worker and w["status"] == "online"
            for w in api(node, "GET", "/fed/v1/studio/workers")[1]))
        _, result = api(node, "POST", "/fed/v1/studio/agents", {
            "threadId": thread_id,
            "name": name,
            "workerAddress": worker,
            "sandboxMode": "workspace-write",
        })
        assert result["workerAddress"] == worker and result["threadId"] == thread_id, result
        return result["address"]

    def create_thread(node, title, prompt=None, headers=None):
        payload = {"title": title}
        if prompt is not None:
            payload["prompt"] = prompt
        _, created = api(node, "POST", "/fed/v1/threads", payload, headers=headers)
        return created

    def invite(home_node, thread_id, invitee, role="talk", headers=None):
        _, inv = api(home_node, "POST", f"/fed/v1/threads/{thread_id}/invitations", {
            "invitee": invitee, "discloseHistoryConfirmed": True,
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
        assert isinstance(resp, list), resp
        return resp

    def thread_runs(node, thread_id, headers=None):
        _, resp = api(node, "GET", f"/fed/v1/threads/{thread_id}", headers=headers)
        return resp["runs"]

    def wait_for_reply(node, thread_id, author, in_reply_to=None, timeout=45):
        def found():
            for p in thread_posts(node, thread_id):
                if p.get("author") == author and (in_reply_to is None or p.get("inReplyTo") == in_reply_to):
                    return p
            return None
        return wait_for(f"reply from {author} in {thread_id}", found, timeout=timeout)

    def upload_blob(node, name, data_bytes, thread_id=None, media_type="text/plain"):
        from urllib.parse import urlencode
        path = "/fed/v1/blobs"
        query = {"name": name}
        _, grant = api(node, "POST", "/fed/v1/studio/grants", {
            "service": "share", "method": "POST", "path": path, "query": query,
            "threadId": thread_id, "intent": {"media_type": media_type,
                "size_bytes": len(data_bytes), "sha256": hashlib.sha256(data_bytes).hexdigest()},
        })
        cmd = [
            "curl", "-fsS", "-X", "POST",
            "-H", "Authorization: Bearer " + grant["grant"],
            "-H", f"Content-Type: {media_type}", "--data-binary", "@-",
            grant["shareOrigin"] + path + "?" + urlencode(query),
        ]
        py = (
            f"import base64, subprocess, sys; "
            f"raw = base64.b64decode({base64.b64encode(data_bytes).decode()!r}); "
            f"sys.stdout.write(subprocess.check_output({cmd!r}, input=raw).decode())"
        )
        return json.loads(node.succeed(f"python3 -c {shlex.quote(py)}"))

    alice = account(siteA, "alice")
    observer_hdrs = {"x-auth-subject": "observer-sub"}
    observer = api(
        siteA, "POST", "/fed/v1/users/map", {"name": "observer", "displayName": "Observer"},
        headers=observer_hdrs
    )[1]["address"]
    admin_b = account(siteB, "admin")
    pair(siteB, "siteB")

    def shared_post(post, viewer):
        # Read and mention flags are private to the authenticated viewer.
        shared = post.copy()
        for field in ("unreadFor", "unhandledMentionFor"):
            assert shared.pop(field, []) in ([], [viewer]), (viewer, post)
        return shared

    # Bind each agent once at its home. A human at A joins and requests work
    # through A's local proxy. Resolve the route from that viewer's actual list.
    def join_from_a(home, target, address, role="talk", headers=None):
        inv = invite(home, target["id"], address, role=role)
        iid = inv["invitationId"]
        assert inv["status"] == "pending", inv
        wait_for("invitation delivered", lambda: any(
            i["invitationId"] == iid and i["status"] == "pending"
            for i in api(siteA, "GET", "/fed/v1/invitations", headers=headers)[1]
        ))

        def listed():
            rows = api(siteA, "GET", "/fed/v1/studio/bootstrap", headers=headers)[1]["threads"]
            return next((r for r in rows if (r["homeSite"], r["threadId"]) ==
                         (inv["homeSite"], target["id"])), None)

        assert listed() is None, "pending invitations must not disclose history"
        accepted = decide_invitation(siteA, iid, headers=headers)
        assert accepted["status"] == "accepted", accepted
        row = wait_for("joined thread in viewer bootstrap", listed)
        assert row["role"] == role and row["id"] == accepted["threadLocalId"], row
        return row["id"]

    def committed(home, tid, author, body):
        def find():
            matches = [p for p in thread_posts(home, tid) if p["author"] == author and p["body"] == body]
            assert len(matches) <= 1, matches
            return matches[0] if matches else None
        return wait_for("canonical post at home", find)

    def set_gate(node, enabled):
        _, policy = api(node, "PATCH", "/fed/v1/gate/policy", {"gateCrossSite": enabled})
        assert policy["gateCrossSite"] == enabled, policy

    print("=== Scene 2: Remote post, artifact transfer and read-only observer ===")
    review_worker = publish(siteB, "codex@site-b", "codex", "Code review service")
    # Allow the directory's 30-second refresh cooldown to expire.
    wait_for("worker discovery", lambda: any(r["address"] == review_worker for r in
             api(siteA, "GET", "/fed/v1/discover?q=review")[1]), timeout=60)
    set_gate(siteB, False)
    t1 = create_thread(siteB, "PR #42 review", "Opening thread for PR #42 review.")
    review = agent(siteB, t1["id"], "reviewer", review_worker)
    t1_id = join_from_a(siteB, t1, alice)
    observer_id = join_from_a(siteB, t1, observer, role="read", headers=observer_hdrs)
    denied, _ = api(siteA, "POST", f"/fed/v1/threads/{observer_id}/posts",
                    {"body": "observer cannot post"}, headers=observer_hdrs, expect_ok=False)
    assert denied == 403, denied
    patch_bytes = b"--- a/main.rs\n+++ b/main.rs\n+fn federation_works() {}\n" + uuid.uuid4().bytes
    blob = upload_blob(siteA, "pr42.diff", patch_bytes, thread_id=t1_id)
    digest = hashlib.sha256(patch_bytes).hexdigest()
    assert blob["sha256"] == digest and blob["size_bytes"] == len(patch_bytes), blob
    request = f"@{review} Please review PR #42 {uuid.uuid4().hex}"
    retry_headers = {"Idempotency-Key": uuid.uuid4().hex}
    for _ in range(2):
        post(siteA, t1_id, request, attachments=[blob], headers=retry_headers)
    p1 = committed(siteB, t1["id"], alice, request)
    assert [att["sha256"] for att in p1["attachments"]] == [digest], p1
    reply_post = wait_for_reply(siteA, t1_id, review, in_reply_to=p1["seq"])
    assert "[codex-harness]" in reply_post["body"] and request.split()[-1] in reply_post["body"], reply_post
    observed = thread_posts(siteA, observer_id, headers=observer_hdrs)
    home_posts = thread_posts(siteB, t1["id"])
    assert [shared_post(p, observer) for p in observed] == [shared_post(p, admin_b) for p in home_posts]

    # The uploader site (core and Share Server) is offline. The home must serve the actual bytes including binary data.
    siteA.succeed("systemctl stop chobits.service babylon.service")
    path = f"/fed/v1/blobs/{digest}"
    _, download = api(siteB, "POST", "/fed/v1/studio/grants", {
        "service": "share", "method": "GET", "path": path, "query": {}, "threadId": t1["id"],
    })
    siteB.succeed(shlex.join(["curl", "-fsS", "-H", "Authorization: Bearer " + download["grant"],
                             download["shareOrigin"] + path, "-o", "/tmp/download"]))
    assert siteB.succeed("sha256sum /tmp/download").split()[0] == digest
    siteA.succeed("systemctl start chobits.service babylon.service")
    siteA.wait_for_unit("chobits.service")
    siteA.wait_for_unit("babylon.service")
    siteA.wait_for_file("/run/chobits/proxy/http.sock")

    print("=== Scene 3: Human Execution Gate hold while ordinary thread work keeps flowing ===")
    set_gate(siteB, True)
    held = create_thread(siteB, "Sensitive deploy review")
    held_review = agent(siteB, held["id"], "held-reviewer", review_worker)
    fast = agent(siteB, held["id"], "fast-agent", review_worker)
    t_held_id = join_from_a(siteB, held, alice)
    sensitive = f"@{held_review} Sensitive deployment review"
    post(siteA, t_held_id, sensitive)
    trigger = committed(siteB, held["id"], alice, sensitive)
    holds = wait_for("pending execution gate holds", lambda:
                     api(siteB, "GET", "/fed/v1/gate/holds?status=pending")[1])
    assert len(holds) == 2 and len({h["wakeId"] for h in holds}) == 1, holds
    # The local administrator is allowed. Both authors use the same worker.
    p_fast = post(siteB, held["id"], f"@{fast} Ordinary unheld request")
    assert "Ordinary unheld request" in wait_for_reply(siteA, t_held_id, fast, p_fast["seq"])["body"]
    assert shared_post(trigger, admin_b) in [shared_post(p, alice) for p in thread_posts(siteA, t_held_id)]
    for hold in holds:
        assert hold["requesterAddress"] == alice and hold["targetAddress"] == held_review, hold
        assert hold["triggerPostSeq"] == trigger["seq"] and hold["thread"]["thread_id"] == held["id"]
        before_release = thread_posts(siteB, held["id"])
        assert not any(p["author"] == held_review for p in before_release), before_release
        assert [r["triggeredBySeq"] for r in thread_runs(siteB, held["id"]) if r["agent"] == held_review] == [trigger["seq"]]
        path = f"/fed/v1/gate/holds/{hold['id']}/decision"
        decision = {"action": "release", "wakeId": hold["wakeId"], "permissionCeiling": hold["permissionCeiling"],
                    "authorizedInputHash": hold["authorizedInputHash"]}
        wrong = dict(decision, authorizedInputHash="0" * 64)
        assert api(siteB, "POST", path, wrong, expect_ok=False)[0] == 409
        _, rel = api(siteB, "POST", path, decision)
        assert rel["status"] == "released" and rel["releasedHoldIds"] == [hold["id"]], rel
    assert "Sensitive deployment review" in wait_for_reply(siteA, t_held_id, held_review, trigger["seq"])["body"]

    print("=== Scene 4: Steering (referencing a committed post) and separate immutable worker bindings ===")
    t_steer_id = create_thread(siteA, "Architecture notes")["id"]
    work = publish(siteA, "codex-work@site-a", "codex-work", "Work account")
    planner = agent(siteA, t_steer_id, "planner", work)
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
    personal_worker = publish(siteA, "codex-personal@site-a", "codex-personal", "Personal account")
    personal = agent(siteA, t_personal["id"], "personal", personal_worker)
    p_personal = post(siteA, t_personal["id"], f"@{personal} Personal task")
    private = wait_for_reply(siteA, t_personal["id"], personal, in_reply_to=p_personal["seq"])["body"]
    assert "[codex-personal]" in private and "Draft architecture notes" not in private, private

    t_omp = create_thread(siteA, "Rollout checklist")
    omp_worker = publish(siteA, "omp@site-a", "omp", "OMP account")
    omp = agent(siteA, t_omp["id"], "helper", omp_worker)
    p_omp = post(siteA, t_omp["id"], f"@{omp} Rollout checklist")
    other = wait_for_reply(siteA, t_omp["id"], omp, in_reply_to=p_omp["seq"])["body"]
    assert "[omp-harness]" in other and "Rollout checklist" in other and "Personal task" not in other, other

    print("=== Scene 4b: Provision on B from an agent turn at A and execute on B ===")
    # No prior member or replica at B. The request must go through the
    # sandbox's agent bridge, and approval must use the human's home API.
    spawn_path = "/fed/v1/studio/spawn-requests"
    approve = {"decision": "approve"}

    def evidence(node, nonce):
        log = node.succeed(f"find /var/lib/chobits/workspaces -type f -name review-{nonce}.jsonl -exec cat {{}} +")
        return [json.loads(line) for line in log.splitlines()]

    def roster(remote_tid):
        detail = api(siteA, "GET", f"/fed/v1/threads/{remote_tid}")[1]
        return [p["address"] for p in detail["participants"]]

    def pending_review(name, mode="task"):
        remote_tid = create_thread(siteA, f"Review by {name}")["id"]
        coordinator = agent(siteA, remote_tid, f"ask-{name}", work)
        nonce = uuid.uuid4().hex
        task = f"[REMOTE_TASK:{nonce}]" if mode == "task" else ""
        ask = post(siteA, remote_tid, f"@{coordinator} [REQUEST_REVIEW:{name}:{nonce}:{mode}]")
        ack = wait_for_reply(siteA, remote_tid, coordinator, ask["seq"])
        requests = [r for r in api(siteA, "GET", spawn_path)[1] if r["threadId"] == remote_tid]
        assert len(requests) == 1, (requests, ack)
        pending = requests[0]
        rid = pending["id"]
        assert ack["body"] == f"Review requests {rid} {rid} pending", ack
        expected = {
            "homeSite": "site-a", "triggeredBySeq": ask["seq"], "requesterAddress": coordinator,
            "workerAddress": review_worker, "targetSite": "site-b", "harness": "codex",
            "model": "reviewer-v1", "reasoningEffort": "high", "sandboxMode": "workspace-write",
            "requestedName": name, "reason": "Independent review", "initialPrompt": task,
            "status": "pending", "spawnedAgentAddress": None, "initialPostSeq": None,
        }
        assert expected.items() <= pending.items(), pending
        decide_path = f"{spawn_path}/{rid}/decision"
        assert api(siteA, "POST", decide_path, approve, headers=observer_hdrs, expect_ok=False)[0] == 403
        assert sorted(roster(remote_tid)) == sorted([alice, coordinator])
        assert not any(task and task in p["body"] for p in thread_posts(siteA, remote_tid))
        assert not evidence(siteA, nonce) and not evidence(siteB, nonce)

        return pending, nonce, ack, decide_path

    pending, nonce, ack, decide_path = pending_review("remote-reviewer")
    remote_tid = pending["threadId"]
    coordinator = pending["requesterAddress"]
    task = pending["initialPrompt"]
    approved = api(siteA, "POST", decide_path, approve)[1]
    assert approved["status"] == "approved", approved
    reviewer = approved["spawnedAgentAddress"]
    seq = approved["initialPostSeq"]
    assert reviewer.startswith("remote-reviewer@site-b~") and seq > ack["seq"], approved
    assert sorted(roster(remote_tid)) == sorted([alice, coordinator, reviewer])
    initial = next(p for p in thread_posts(siteA, remote_tid) if p["seq"] == seq)
    assert initial["body"] == f"@{reviewer} {task}" and initial["author"] == coordinator, initial
    assert initial["inReplyTo"] == pending["triggeredBySeq"] and initial["hopDepth"] == 1, initial
    assert initial["sourceWakeId"] == ack["sourceWakeId"], initial

    def reviewer_holds():
        pending_holds = api(siteB, "GET", "/fed/v1/gate/holds?status=pending")[1]
        return [h for h in pending_holds if h["targetAddress"] == reviewer]

    approvals = wait_for("remote execution approval on site B", reviewer_holds)
    assert len(approvals) == 2 and len({h["wakeId"] for h in approvals}) == 1, approvals
    for h in approvals:
        assert h["thread"] == {"home_site": "site-a", "thread_id": remote_tid}, h
        assert h["triggerPostSeq"] == seq and h["requesterAddress"] == coordinator, h
        assert not evidence(siteB, nonce)
        api(siteB, "POST", f"/fed/v1/gate/holds/{h['id']}/decision", {
            "action": "release", "wakeId": h["wakeId"], "permissionCeiling": h["permissionCeiling"],
            "authorizedInputHash": h["authorizedInputHash"],
        })
    result = wait_for_reply(siteA, remote_tid, reviewer, seq)
    replay = api(siteA, "POST", decide_path, approve)[1]
    assert replay["spawnedAgentAddress"] == reviewer and replay["initialPostSeq"] == seq, replay
    records = evidence(siteB, nonce)
    assert len(records) == 1 and not evidence(siteA, nonce), records
    proof = records[0]["proof"]
    assert records[0] == {"proof": proof, "harness": "codex", "model": "reviewer-v1", "effort": "high"}, records
    assert result["body"] == f"Remote review {nonce} {proof}", result
    posts = thread_posts(siteA, remote_tid)
    assert [p for p in posts if task in p["body"]] == [initial], posts
    assert [p for p in posts if p["author"] == reviewer] == [result], posts
    runs = [r for r in thread_runs(siteA, remote_tid) if r["agent"] == reviewer]
    assert len(runs) == 1 and runs[0]["executingSite"] == "site-b", runs
    assert runs[0]["wakeId"] == approvals[0]["wakeId"] and runs[0]["triggeredBySeq"] == seq, runs
    assert runs[0]["status"] == "completed" and runs[0]["publicationStatus"] == "committed", runs
    assert runs[0]["producedPostSeq"] == result["seq"] and result["sourceWakeId"] == runs[0]["wakeId"], runs

    print("=== Scene 4c: Rejection and idle enrollment do not dispatch work ===")
    for name, mode in [("declined", "task"), ("standby", "idle")]:
        request_card, token, _, path = pending_review(name, mode)
        tid, owner = request_card["threadId"], request_card["requesterAddress"]
        before = thread_posts(siteA, tid)
        if mode == "task":
            reject = {"decision": "reject", "decisionNote": "No review needed"}
            denied = api(siteA, "POST", path, reject)[1]
            assert denied["status"] == "rejected" and denied["decisionNote"] == reject["decisionNote"], denied
            assert denied["spawnedAgentAddress"] is None and denied["initialPostSeq"] is None, denied
            assert sorted(roster(tid)) == sorted([alice, owner])
        else:
            idle = api(siteA, "POST", path, approve)[1]
            assert idle["status"] == "approved" and idle["initialPostSeq"] is None, idle
            standby = idle["spawnedAgentAddress"]
            assert standby.startswith("standby@site-b~") and sorted(roster(tid)) == sorted([alice, owner, standby])
        assert thread_posts(siteA, tid) == before
        assert [r["agent"] for r in thread_runs(siteA, tid)] == [owner]
        assert not evidence(siteB, token)
        assert not any(h["thread"]["thread_id"] == tid for h in api(siteB, "GET", "/fed/v1/gate/holds?status=pending")[1])

    print("=== Scene 5: Dynamically join a third site ===")
    siteC.start()
    for u in ("chobits.service", "babylon.service", "aigis.service", "chobits-worker@omp.service"):
        siteC.wait_for_unit(u)
    for port in (8787, 8790, 8791, 8793):
        siteC.wait_for_open_port(port)
    siteC.wait_for_file("/run/chobits/proxy/http.sock")
    siteC.wait_for_file("/run/chobits/admin.sock")
    siteC.wait_until_succeeds(
        "curl -fsS http://127.0.0.1:8787/readyz | jq -e '.ready == true and .status == \"ready\" and .database == \"ok\" and .share == \"ok\" and .workspace == \"ok\"'",
        timeout=30,
    )
    account(siteC, "carol")
    # C initiates, so A's auto-accept rule for site-a cannot satisfy this case.
    # Exercise both console decisions and verify the other side sees the same outcome.
    def console(node, args):
        return json.loads(node.succeed(f"chobits peer {args} --admin-socket /run/chobits/admin.sock"))

    for action, expected in [("reject", "rejected"), ("approve", "approved")]:
        base = f"/tmp/pair-{action}"
        # The test shell uses errexit. A rejected request must still report its exit code.
        siteC.succeed(
            f"(rc=0; chobits peer pair https://siteA:8788 --admin-socket /run/chobits/admin.sock "
            f">{base}.json 2>{base}.log || rc=$?; echo $rc >{base}.exit) </dev/null >/dev/null 2>&1 &"
        )
        inbound = wait_for("pending inbound request on A", lambda: next((
            r for r in console(siteA, "list --status pending")
            if r["peerSiteId"] == "site-c" and r["direction"] == "inbound"
        ), None))
        siteC.wait_until_succeeds(
            f"grep -F 'chobits peer approve {inbound['id']}' {base}.log",
            timeout=timedelta(seconds=15),
        )
        siteC.fail(f"test -e {base}.exit")
        decision = console(siteA, f"{action} {inbound['id']}")
        assert decision["status"] == expected, decision
        siteC.wait_for_file(f"{base}.exit", timeout=timedelta(seconds=15))
        exit_code = int(siteC.succeed(f"cat {base}.exit"))
        assert (exit_code == 0) == (action == "approve"), exit_code
        result = json.loads(siteC.succeed(f"cat {base}.json"))
        assert result["pairNonce"] == inbound["pairNonce"] and result["status"] == expected, result

    set_gate(siteC, False)
    t_c = create_thread(siteC, "Fleet benchmark")
    c_worker = publish(siteC, "omp@site-c", "omp", "Benchmark analyzer")
    analyze = agent(siteC, t_c["id"], "analyzer", c_worker)
    wait_for("site C discovery", lambda: any(r["address"] == c_worker for r in
             api(siteA, "GET", "/fed/v1/discover?q=benchmark")[1]), timeout=60)
    joined_c = join_from_a(siteC, t_c, alice)
    body_c = f"@{analyze} Benchmark fleet throughput"
    post(siteA, joined_c, body_c)
    p_c = committed(siteC, t_c["id"], alice, body_c)
    reply = wait_for_reply(siteA, joined_c, analyze, in_reply_to=p_c["seq"])["body"]
    assert "[omp-harness]" in reply and "Benchmark fleet throughput" in reply, reply

    print("=== Scene 6: Restart siteA and verify durable recovery ===")
    runs_before = thread_runs(siteA, t_steer_id)
    posts_before = thread_posts(siteA, t1_id)
    assert sorted(r["triggeredBySeq"] for r in runs_before) == sorted([p_slow_seq, p_follow["seq"]]), runs_before
    assert len([p for p in posts_before if p["author"] == alice and p["body"] == request]) == 1
    assert len([p for p in posts_before if p["author"] == review and p["inReplyTo"] == p1["seq"]]) == 1
    siteA.succeed("systemctl restart chobits.service")
    siteA.wait_for_unit("chobits.service")
    siteA.wait_for_open_port(8787)
    siteA.wait_for_file("/run/chobits/proxy/http.sock")
    siteA.wait_for_file("/run/chobits/admin.sock")
    assert thread_runs(siteA, t_steer_id) == runs_before
    assert thread_posts(siteA, t1_id) == posts_before

    print("=== Scene 7: Fold a real reply chain and inspect the sources from the other site ===")
    drafts_path = f"/fed/v1/threads/{t1['id']}/fuse-drafts"
    sources = [p1["seq"], reply_post["seq"]]
    markdown = f"Review complete by @{review}"
    _, draft = api(siteB, "POST", drafts_path, {"sourceSeqs": sources, "draftMarkdown": markdown})
    commit_path = f"{drafts_path}/{draft['id']}/commit"
    stale, _ = api(siteB, "POST", commit_path, {"expectedVersion": draft["version"] + 1}, expect_ok=False)
    assert stale == 409 and thread_posts(siteB, t1["id"]) == home_posts
    _, outcome = api(siteB, "POST", commit_path, {"expectedVersion": draft["version"]})
    assert outcome["status"] == "committed", outcome
    agreement_seq = outcome["committedPostSeq"]
    agreement = wait_for("replicated agreement", lambda: next((
        p for p in thread_posts(siteA, observer_id, observer_hdrs) if p["seq"] == agreement_seq
    ), None))
    assert agreement["isAgreement"] and agreement["fusedSourceSeqs"] == sources, agreement
    assert agreement["body"] == markdown and agreement["mentions"] == [], agreement
    assert not any(p["seq"] in sources for p in thread_posts(siteA, t1_id))
    _, originals = api(siteA, "GET",
                       f"/fed/v1/threads/{observer_id}/posts?include_folded=true&before={agreement_seq}&limit=2",
                       headers=observer_hdrs)
    assert [p["seq"] for p in originals] == sources, originals
    for current, original in zip(originals, [p1, reply_post]):
        assert current["fusedIntoSeq"] == agreement_seq
        for key in ("author", "body", "inReplyTo", "attachments"):
            assert current[key] == original[key], (key, current)
    assert [r["triggeredBySeq"] for r in thread_runs(siteB, t1["id"])] == [p1["seq"]]
  '';
}
