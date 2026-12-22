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
{ pkgs, chobitsPkg, chobitsModule ? ./modules/chobits.nix }:

let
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
      listenAddress = "0.0.0.0";
      port = 8787;
      allowNonLoopback = true;
      openFirewall = true;
      inherit siteId;
      siteEndpoint = "http://${hostName}:8787";
      directoryUrl = "http://directory:8700";
      workerTokenFile = "/etc/chobits/worker-token";
      extraEnvironment.CHOBITS_SITE_ADMINS = "oidc:https://keycloak.demo/realms/team|alice-sub,oidc:https://keycloak.demo/realms/team|admin-b-sub,oidc:https://keycloak.demo/realms/team|admin-c-sub";

      codexWorkers = pkgs.lib.mapAttrs (
        _: w:
        {
          codexPackage = null;
          codexBin = "${mockCodex}/bin/mock-codex";
          extraPackages = [ ];
          renewIntervalMs = 200;
          pollIntervalMs = 150;
        }
        // w
      ) codexWorkers;

      ompWorkers = pkgs.lib.optionalAttrs enableOmp {
        default = {
          harnessName = "omp";
          ompPackage = null;
          ompBin = "${mockOmp}/bin/mock-omp";
          extraPackages = [ ];
          pollIntervalMs = 150;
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
      services.chobits.studioDist = "${pkgs.chobits-studio}/share/chobits/studio";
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
        (siteA, ["chobits.service", "chobits-dev-auth-proxy.service", "chobits-codex-work.service", "chobits-codex-personal.service", "chobits-omp-default.service"]),
        (siteB, ["chobits.service", "chobits-dev-auth-proxy.service", "chobits-codex-review.service"]),
        (siteC, ["chobits.service", "chobits-dev-auth-proxy.service", "chobits-omp-default.service"]),
    ]:
        for unit in units:
            node.wait_for_unit(unit)
        node.wait_for_open_port(8787)
        node.wait_for_open_port(8080)

    api(siteA, "POST", "/fed/v1/users/map", {"local_name": "alice", "display_name": "Alice (Site A)"})
    api(siteB, "POST", "/fed/v1/users/map", {"local_name": "admin", "display_name": "Bob Admin (Site B)"})
    api(siteC, "POST", "/fed/v1/users/map", {"local_name": "carol", "display_name": "Carol (Site C)"})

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
        (siteA, ["chobits.service", "chobits-codex-work.service", "chobits-codex-personal.service", "chobits-omp-default.service"]),
        (siteB, ["chobits.service", "chobits-codex-review.service"]),
    ]:
        for u in units:
            node.wait_for_unit(u)
        node.wait_for_open_port(8787)

    # Map external (issuer, subject) human identities and register correspondents & services.
    api(siteA, "POST", "/fed/v1/users/map", {
        "issuer": "https://keycloak.demo/realms/team",
        "subject": "alice-sub",
        "local_name": "alice",
        "display_name": "Alice",
    })
    api(siteA, "POST", "/fed/v1/directory/publish", {
        "address": "planner@site-a",
        "kind": "conversation",
        "description": "Planner agent at Site A",
        "capabilities": {"role": "planner"},
    })

    api(siteB, "POST", "/fed/v1/users/map", {
        "issuer": "https://keycloak.demo/realms/team",
        "subject": "admin-b-sub",
        "local_name": "admin",
        "display_name": "Site B Admin",
    })
    api(siteB, "POST", "/fed/v1/directory/publish", {
        "address": "review@site-b",
        "kind": "service",
        "description": "Code review service on Site B",
        "capabilities": {"harness": "codex"},
    })
    api(siteB, "POST", "/fed/v1/directory/publish", {
        "address": "fast@site-b",
        "kind": "service",
        "description": "Unheld fast service on Site B",
        "capabilities": {"harness": "codex"},
    })

    _, discovered = api(siteA, "GET", "/fed/v1/discover?q=review")
    addrs = [r["address"] for r in discovered["resources"]]
    assert "review@site-b" in addrs, f"Expected review@site-b in discovery: {discovered}"
    print(f"  [ok] siteA discovered: {addrs}")

    print("=== Scene 2: Cross-VM signed job_request (planner@site-a -> review@site-b, Cc alice@site-a) ===")
    patch_bytes = b"--- a/main.rs\n+++ b/main.rs\n+fn federation_works() {}\n"
    patch_sha = hashlib.sha256(patch_bytes).hexdigest()
    _, m1 = api(
        siteA,
        "POST",
        "/fed/v1/messages",
        {
            "idempotency_key": "demo-m1",
            "to": ["review@site-b"],
            "cc": ["alice@site-a"],
            "kind": "job_request",
            "payload": {"text": "Please review PR #42"},
            "attachments": [{
                "name": "pr42.diff",
                "media_type": "text/plain",
                "sha256": patch_sha,
                "content_b64": base64.b64encode(patch_bytes).decode(),
            }],
        },
    )
    m1_id = m1["message_id"]

    # Wait for Site A outbox -> Site B inbox -> chobits-codex -> Site B Reply-All Result -> Site A!
    def m1_finished():
        _, st = api(siteA, "GET", f"/fed/v1/messages/{m1_id}")
        for d in st["deliveries"]:
            if d["recipient"] == "review@site-b" and d.get("result_verified"):
                return d
        return None

    m1_del = wait_for("M1 verified result from review-1@site-b", m1_finished)
    assert m1_del["bound_child_address"] == "review-1@site-b", m1_del
    assert m1_del["state"] == "finished", m1_del

    # Verify Alice received exactly 2 Cc copies (M1 + M2 from review-1@site-b), never admitted as jobs.
    def alice_has_two():
        _, mb = api(siteA, "GET", "/fed/v1/conversations/alice@site-a/mailbox")
        return mb["entries"] if len(mb["entries"]) == 2 else None

    alice_entries = wait_for("Alice to receive M1 and M2 copies", alice_has_two)
    assert alice_entries[0]["kind"] == "job_request" and alice_entries[0]["delivery_role"] == "cc"
    assert alice_entries[1]["kind"] == "result" and alice_entries[1]["from"] == "review-1@site-b"
    assert "[codex-harness] processed: Please review PR #42" in alice_entries[1]["payload"]["text"]
    print(f"  [ok] Child {m1_del['bound_child_address']} completed M1 and replied-all to planner + Alice")

    print("=== Scene 3: Human stop-control gate (hold on Site B, no bridge, ordinary mail keeps flowing) ===")
    admin_b_hdrs = {"x-auth-issuer": "https://keycloak.demo/realms/team", "x-auth-subject": "admin-b-sub"}
    api(siteB, "POST", "/fed/v1/gate/inbound-policy", {
        "target": "review@site-b",
        "hold_inbound": True,
    }, headers=admin_b_hdrs)

    _, m_held = api(
        siteA,
        "POST",
        "/fed/v1/messages",
        {
            "idempotency_key": "demo-held",
            "to": ["review@site-b"],
            "kind": "job_request",
            "payload": {"text": "Sensitive deployment review"},
        },
    )
    _, m_fast = api(
        siteA,
        "POST",
        "/fed/v1/messages",
        {
            "idempotency_key": "demo-fast",
            "to": ["fast@site-b"],
            "kind": "job_request",
            "payload": {"text": "Ordinary unheld request"},
        },
    )

    # Ordinary job completes immediately while held job waits!
    wait_for("fast@site-b ordinary job to finish", lambda: (
        api(siteA, "GET", f"/fed/v1/messages/{m_fast['message_id']}")[1]["deliveries"][0]["result_verified"]
    ))
    holds = wait_for("pending hold on siteB", lambda: (
        api(siteB, "GET", "/fed/v1/gate/holds?status=pending")[1] or None
    ))
    assert len(holds) == 1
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
    wait_for("released review@site-b job to finish", lambda: (
        api(siteA, "GET", f"/fed/v1/messages/{m_held['message_id']}")[1]["deliveries"][0]["result_verified"]
    ))
    snap_pre4 = wait_for("planner@site-a result wake-ups finished", lambda: (
        lambda s: s if (
            s.get("active_turn_id") is None
            and any("Please review PR #42" in m["content"] for m in s["canonical_history"] if m["role"] == "correspondence")
            and any("Ordinary unheld request" in m["content"] for m in s["canonical_history"] if m["role"] == "correspondence")
            and any("Sensitive deployment review" in m["content"] for m in s["canonical_history"] if m["role"] == "correspondence")
        ) else None
    )(api(siteA, "GET", "/fed/v1/conversations/planner@site-a/snapshot")[1]))
    pre_scene4_assistant_count = len([m for m in snap_pre4["canonical_history"] if m["role"] == "assistant"])
    print("  [ok] Hold blocked execution until exact-hash human release; ordinary mail kept flowing; planner woke on results")

    print("=== Scene 4: Dedicated Codex accounts, Option B /compact, and chobits-omp handoff on siteA ===")
    alice_a_hdrs = {"x-auth-issuer": "https://keycloak.demo/realms/team", "x-auth-subject": "alice-sub"}
    _, t1 = api(
        siteA,
        "POST",
        "/fed/v1/messages",
        {
            "idempotency_key": "handoff-codex-1",
            "to": ["planner@site-a"],
            "kind": "job_request",
            "payload": {"text": "[SLOW] Draft architecture notes", "harness": "codex-work"},
        },
        headers=alice_a_hdrs,
    )
    turn1_id = t1["deliveries"][0]["admitted_turn_id"]

    # Wait until `codex-work` has marked Turn 1 `running`, then send a turn-bound steer!
    wait_for("Turn 1 running on chobits-codex-work", lambda: (
        api(siteA, "GET", "/fed/v1/conversations/planner@site-a/snapshot")[1].get("active_turn_status") == "running"
    ))
    api(siteA, "POST", f"/fed/v1/turns/{turn1_id}/steer", {
        "instruction": "Highlight PostgreSQL fencing",
    }, headers=alice_a_hdrs)

    wait_for("Turn 1 finished", lambda: (
        api(siteA, "GET", f"/fed/v1/messages/{t1['message_id']}")[1]["deliveries"][0]["state"] == "finished"
    ))

    # Steering already-ended Turn 1 MUST return 409 (never steers next turn!).
    stale_steer_status, _ = api(
        siteA,
        "POST",
        f"/fed/v1/turns/{turn1_id}/steer",
        {"instruction": "too late"},
        headers=alice_a_hdrs,
        expect_ok=False,
    )
    assert stale_steer_status == 409, f"Expected 409 steering ended turn, got {stale_steer_status}"

    # Run `/compact` on `codex-work` (omitting `harness` keeps it pinned to `codex-work`!).
    _, c1 = api(
        siteA,
        "POST",
        "/fed/v1/messages",
        {
            "idempotency_key": "compact-codex-1",
            "to": ["planner@site-a"],
            "kind": "job_request",
            "payload": {"text": "/compact keep schema decisions"},
        },
        headers=alice_a_hdrs,
    )
    wait_for("Compaction turn completed", lambda: (
        api(siteA, "GET", f"/fed/v1/messages/{c1['message_id']}")[1]["deliveries"][0]["state"] == "finished"
    ))

    # Turn 2 omits `harness` -> stays pinned to `codex-work` and resumes native compacted thread!
    _, t2 = api(
        siteA,
        "POST",
        "/fed/v1/messages",
        {
            "idempotency_key": "pinned-codex-work-2",
            "to": ["planner@site-a"],
            "kind": "job_request",
            "payload": {"text": "Follow up after native compact"},
        },
        headers=alice_a_hdrs,
    )
    wait_for("Turn 2 finished on codex-work", lambda: (
        api(siteA, "GET", f"/fed/v1/messages/{t2['message_id']}")[1]["deliveries"][0]["state"] == "finished"
    ))

    # Turn 3 switches dedicated account to `codex-personal` (separate $CODEX_HOME)!
    _, t3 = api(
        siteA,
        "POST",
        "/fed/v1/messages",
        {
            "idempotency_key": "switch-codex-personal-3",
            "to": ["planner@site-a"],
            "kind": "job_request",
            "payload": {"text": "Continue on personal account", "harness": "codex-personal"},
        },
        headers=alice_a_hdrs,
    )
    wait_for("Turn 3 finished on codex-personal", lambda: (
        api(siteA, "GET", f"/fed/v1/messages/{t3['message_id']}")[1]["deliveries"][0]["state"] == "finished"
    ))

    # Turn 4 switches harness to `omp` on the SAME conversation!
    _, t4 = api(
        siteA,
        "POST",
        "/fed/v1/messages",
        {
            "idempotency_key": "handoff-omp-4",
            "to": ["planner@site-a"],
            "kind": "job_request",
            "payload": {"text": "Continue with rollout checklist", "harness": "omp"},
        },
        headers=alice_a_hdrs,
    )
    wait_for("Turn 4 finished on chobits-omp", lambda: (
        api(siteA, "GET", f"/fed/v1/messages/{t4['message_id']}")[1]["deliveries"][0]["state"] == "finished"
    ))

    _, snap = api(siteA, "GET", "/fed/v1/conversations/planner@site-a/snapshot")
    assert snap["last_harness"] == "omp", snap
    assistant_msgs = [m for m in snap["canonical_history"] if m["role"] == "assistant"][pre_scene4_assistant_count:]
    assert len(assistant_msgs) == 4, assistant_msgs
    assert "steered: Highlight PostgreSQL fencing" in assistant_msgs[0]["content"], assistant_msgs[0]
    # Stayed on codex-work after Option B compact: resumed natively with encrypted_content (no plaintext summary)!
    assert assistant_msgs[1]["content"].startswith("[codex-work][native-compacted] processed: Follow up after native compact"), assistant_msgs[1]
    assert "Compacted conversation summary" not in assistant_msgs[1]["content"], assistant_msgs[1]
    # Switched to codex-personal: received plaintext compaction summary + Turn 2, NOT Turn 1 raw text!
    assert "Compacted conversation summary" in assistant_msgs[2]["content"], assistant_msgs[2]
    assert "[codex-work-plaintext-summary]" in assistant_msgs[2]["content"], assistant_msgs[2]
    assert "Follow up after native compact" in assistant_msgs[2]["content"], assistant_msgs[2]
    assert "Draft architecture notes" not in assistant_msgs[2]["content"], assistant_msgs[2]
    # Switched to omp: portable handoff from compacted checkpoint!
    assert "[omp-harness] handled:" in assistant_msgs[3]["content"], assistant_msgs[3]
    assert "Compacted conversation summary" in assistant_msgs[3]["content"], assistant_msgs[3]
    assert "Continue on personal account" in assistant_msgs[3]["content"], assistant_msgs[3]
    assert "Draft architecture notes" not in assistant_msgs[3]["content"], assistant_msgs[3]
    print("  [ok] Dedicated Codex accounts, Option B /compact (native + plaintext), and OMP handoff all succeeded")

    print("=== Scene 5: Dynamic 101st site (siteC) joins fleet with zero edits to siteA/siteB ===")
    siteC.start()
    for u in ["chobits.service", "chobits-omp-default.service"]:
        siteC.wait_for_unit(u)
    siteC.wait_for_open_port(8787)

    api(siteC, "POST", "/fed/v1/directory/publish", {
        "address": "analyze@site-c",
        "kind": "service",
        "description": "Newly published benchmark analyzer on Site C",
        "capabilities": {"harness": "omp", "gpu": "h100"},
    })

    # Site A discovers Site C dynamically without restarting or changing config!
    _, found_c = api(siteA, "GET", "/fed/v1/discover?q=benchmark")
    assert [r["address"] for r in found_c["resources"]] == ["analyze@site-c"], found_c

    _, m_c = api(
        siteA,
        "POST",
        "/fed/v1/messages",
        {
            "idempotency_key": "demo-site-c",
            "to": ["analyze@site-c"],
            "kind": "job_request",
            "payload": {"text": "Benchmark fleet throughput"},
        },
    )
    del_c = wait_for("Site C verified result", lambda: next(
        (d for d in api(siteA, "GET", f"/fed/v1/messages/{m_c['message_id']}")[1]["deliveries"]
         if d["recipient"] == "analyze@site-c" and d["result_verified"]),
        None,
    ))
    assert del_c["bound_child_address"] == "analyze-1@site-c", del_c
    snap_before_restart = wait_for("planner@site-a wake-up on Site C result", lambda: (
        lambda s: s if (
            s.get("active_turn_id") is None
            and any("Benchmark fleet throughput" in m["content"] for m in s["canonical_history"] if m["role"] == "correspondence")
        ) else None
    )(api(siteA, "GET", "/fed/v1/conversations/planner@site-a/snapshot")[1]))
    print(f"  [ok] siteA discovered and completed job on {del_c['bound_child_address']} without config edits")

    print("=== Scene 6: Restart chobits.service on siteA and verify durable recovery ===")
    siteA.succeed("systemctl restart chobits.service")
    siteA.wait_for_unit("chobits.service")
    siteA.wait_for_open_port(8787)
    _, snap_after = api(siteA, "GET", "/fed/v1/conversations/planner@site-a/snapshot")
    assert snap_after["watermark"] == snap_before_restart["watermark"]
    assert len(snap_after["canonical_history"]) == len(snap_before_restart["canonical_history"])
    print("  [ok] Snapshot, canonical history, and watermark survived full systemd restart")
    print("=== Chobits NixOS multi-VM federation demo passed! ===")
  '';
}
