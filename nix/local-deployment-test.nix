# Single-host local NixOS deployment integration test for the reusable Chobits NixOS module.
#
# Verifies:
#   - Loopback-only binding with default `allowNonLoopback = false`
#   - Custom Unix user (`alice`) + zero-setup embedded SQLite storage (`<stateDir>/site.db`)
#   - Runtime `environmentFile` (`CHOBITS_WORKER_TOKEN`) enforcement on worker HTTP endpoints
#   - Local shared `chobits-directory` registration, discovery, and SQLite durability across restart
{
  pkgs,
  chobitsPkg,
  workersPkg,
  chobitsModule,
}:

pkgs.testers.runNixOSTest {
  name = "chobits-local-deployment";

  nodes.workstation = { ... }: {
    imports = [ chobitsModule ];

    environment.systemPackages = [ pkgs.curl pkgs.jq pkgs.python3 ];

    users.users.alice = {
      isNormalUser = true;
      group = "users";
    };

    environment.etc."chobits/local.env" = {
      text = "CHOBITS_WORKER_TOKEN=local-env-secret\n";
      mode = "0440";
      user = "alice";
      group = "users";
    };

    services.chobits-directory = {
      enable = true;
      package = chobitsPkg;
    };

    services.chobits = {
      enable = true;
      package = chobitsPkg;
      user = "alice";
      group = "users";
      siteId = "workstation";
      directoryUrl = "http://127.0.0.1:8700";
      environmentFile = "/etc/chobits/local.env";
      settings.site.max_request_bytes = 4096;
    };
  };

  testScript = ''
    import json
    import shlex
    import uuid

    PROXY_SOCK = "/run/chobits/proxy/http.sock"
    OWNER_HDRS = {"x-auth-issuer": "chobits://local", "x-auth-subject": "owner"}

    def http_call(method, url, body=None, headers=None, unix_socket=None, response_headers=None):
        hdrs = ["-H", "Content-Type: application/json"]
        for k, v in (headers or {}).items():
            hdrs += ["-H", f"{k}: {v}"]
        data_args = ["-d", json.dumps(body)] if body is not None else []
        sock_args = ["--unix-socket", unix_socket] if unix_socket else []
        cmd = ["curl", "-sS", "-w", "\n%{http_code}", "-X", method, *sock_args, *hdrs, *data_args, url]
        if response_headers is not None:
            cmd += ["-D", "-"]
        py = f"import subprocess, sys; sys.stdout.write(subprocess.check_output({cmd!r}).decode())"
        out = workstation.succeed(f"python3 -c {shlex.quote(py)}")
        body_text, status_str = out.rsplit("\n", 1)
        if response_headers is not None:
            head, body_text = body_text.replace("\r\n", "\n").split("\n\n", 1)
            for line in head.splitlines()[1:]:
                key, value = line.split(":", 1)
                response_headers[key.lower()] = value.strip()
        parsed = json.loads(body_text) if body_text.strip() else None
        return int(status_str.strip()), parsed

    workstation.start()
    for unit in [
        "chobits-directory.service",
        "chobits.service",
    ]:
        workstation.wait_for_unit(unit)
    workstation.wait_for_open_port(8700)
    workstation.wait_for_open_port(8787)

    # Confirm service runs as configured Unix user and binds only loopback.
    proc_user = workstation.succeed("systemctl show -p MainPID --value chobits.service | xargs -I{} ps -o user= -p {}").strip()
    assert proc_user == "alice", f"expected chobits to run as alice, got {proc_user!r}"

    listeners = workstation.succeed("ss -H -ltn 'sport = :8787'")
    assert [line.split()[3] for line in listeners.splitlines()] == ["127.0.0.1:8787"], listeners

    status, site = http_call("GET", "http://127.0.0.1:8787/fed/v1/site")
    assert status == 200 and site["site_id"] == "workstation" and site["protocol_version"] == 3, (status, site)

    # Confirm runtime EnvironmentFile enforced CHOBITS_WORKER_TOKEN.
    claim_body = {
        "worker_id": "probe",
        "worker_instance_id": "11111111-1111-4111-8111-111111111111",
        "harness": "codex",
        "supports_steer": False,
        "lease_seconds": 30,
        "wait_ms": 0,
    }
    status_no_auth, _ = http_call("POST", "http://127.0.0.1:8787/fed/v1/worker/claim", claim_body)
    assert status_no_auth == 401, status_no_auth

    status_bad_auth, _ = http_call(
        "POST",
        "http://127.0.0.1:8787/fed/v1/worker/claim",
        claim_body,
        headers={"Authorization": "Bearer wrong-secret"},
    )
    assert status_bad_auth == 401, status_bad_auth

    status_good_auth, _ = http_call(
        "POST",
        "http://127.0.0.1:8787/fed/v1/worker/claim",
        claim_body,
        headers={"Authorization": "Bearer local-env-secret"},
    )
    assert status_good_auth == 204, status_good_auth

    # JSON whitespace pads the same valid claim to the exact HTTP limit and one byte over.
    for size, expected in [(4096, "204"), (4097, "413")]:
        padded = json.dumps(claim_body).ljust(size)
        cmd = ["curl", "-sS", "-o", "/dev/null", "-w", "%{http_code}",
               "-H", "Content-Type: application/json", "-H", "Authorization: Bearer local-env-secret",
               "--data-binary", padded, "http://127.0.0.1:8787/fed/v1/worker/claim"]
        py = f"import subprocess; print(subprocess.check_output({cmd!r}).decode())"
        assert workstation.succeed(f"python3 -c {shlex.quote(py)}").strip() == expected

    # Map owner human identity over the reverse-proxy Unix socket.
    st_map, _ = http_call(
        "POST",
        "http://localhost/fed/v1/users/map",
        {"name": "owner", "displayName": "Workstation Owner"},
        headers=OWNER_HDRS,
        unix_socket=PROXY_SOCK,
    )
    assert st_map == 200, st_map
    workstation.succeed(
        "runuser -u alice -- ${chobitsPkg}/bin/chobits person admin owner --non-interactive"
    )

    # Register and publish a local resource to the shared directory.
    status, pub = http_call(
        "POST",
        "http://localhost/fed/v1/directory/publish",
        {
            "address": "assistant@workstation",
            "kind": "agent",
            "description": "Local workstation assistant",
            "capabilities": {"harness": "codex"},
        },
        headers=OWNER_HDRS,
        unix_socket=PROXY_SOCK,
    )
    assert status == 200 and pub["address"] == "assistant@workstation", (status, pub)

    status, dir_res = http_call("GET", "http://127.0.0.1:8700/fed/v1/directory/resources")
    assert status == 200
    assert [r["address"] for r in dir_res] == ["assistant@workstation"], dir_res

    # Restart chobits-directory.service and verify SQLite-backed directory persistence.
    workstation.succeed("systemctl restart chobits-directory.service")
    workstation.wait_for_unit("chobits-directory.service")
    workstation.wait_for_open_port(8700)
    status, dir_res_after = http_call("GET", "http://127.0.0.1:8700/fed/v1/directory/resources")
    assert status == 200 and [r["address"] for r in dir_res_after] == ["assistant@workstation"], (status, dir_res_after)

    # Persist user-owned data separately from the directory and signing key.
    def owner_call(method, path, body=None, socket=PROXY_SOCK):
        return http_call(method, "http://localhost/fed/v1/" + path, body, headers=OWNER_HDRS, unix_socket=socket)

    st, before = owner_call("POST", "threads", {"title": "Persistence", "body": "Survives restart"})
    assert st == 200, before
    # Restart chobits.service and verify SQLite persistence and site key stability.
    pubkey_before = site["public_key_b64"]
    workstation.succeed("systemctl restart chobits.service")
    workstation.wait_for_unit("chobits.service")
    workstation.wait_for_open_port(8787)

    status, site_after = http_call("GET", "http://127.0.0.1:8787/fed/v1/site")
    assert status == 200 and site_after["public_key_b64"] == pubkey_before, site_after
    st, persisted = owner_call("GET", f"threads/{before['id']}/posts")
    assert st == 200 and [(p["seq"], p["body"]) for p in persisted] == [(1, "Survives restart")], persisted
    status, discovered = http_call(
        "GET",
        "http://localhost/fed/v1/discover?q=assistant",
        headers=OWNER_HDRS,
        unix_socket=PROXY_SOCK,
    )
    assert status == 200
    assert [r["address"] for r in discovered] == ["assistant@workstation"], discovered

    # Phase 3 check 1 & 2: Bundled Studio SPA HTML on proxy socket, TCP human-route 404 isolation.
    html = workstation.succeed(f"curl -fsS --unix-socket {PROXY_SOCK} http://localhost/")
    assert "Chobits Studio" in html and "bundle not mounted" not in html, html[:200]
    status, wk_list = http_call(
        "GET",
        "http://localhost/fed/v1/studio/workers",
        headers=OWNER_HDRS,
        unix_socket=PROXY_SOCK,
    )
    assert status == 200 and isinstance(wk_list, list), (status, wk_list)
    tcp_human_code = workstation.succeed(
        "curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:8787/fed/v1/studio/bootstrap"
    ).strip()
    assert tcp_human_code == "404", tcp_human_code
    not_found_code = workstation.succeed(
        f"curl -s -o /dev/null -w '%{{http_code}}' --unix-socket {PROXY_SOCK} http://localhost/fed/v1/does-not-exist"
    ).strip()
    assert not_found_code == "404", not_found_code

    # Phase 3 check 3 & 4: `chobits configure --non-interactive` with a mock codex binary.
    import textwrap

    mock_codex_src = textwrap.dedent("""\
        #!${pkgs.python3}/bin/python3
        import json, os, sys

        for line in sys.stdin:
            line = line.strip()
            if not line:
                continue
            msg = json.loads(line)
            method = msg.get("method")
            rpc_id = msg.get("id")
            params = msg.get("params") or {}
            if method == "initialize":
                print(json.dumps({"id": rpc_id, "result": {"serverInfo": {"name": "mock-codex"}}}), flush=True)
            elif method == "thread/start":
                print(json.dumps({"id": rpc_id, "result": {"thread": {"id": "th-solo-1"}}}), flush=True)
            elif method == "turn/start":
                print(json.dumps({"id": rpc_id, "result": {}}), flush=True)
                tid = params.get("threadId", "th-solo-1")
                text = ((params.get("input") or [{}])[0]).get("text", "")
                print(json.dumps({"method": "turn/started", "params": {"threadId": tid, "turn": {"id": "turn-1"}}}), flush=True)
                # Write what the harness received. The driver independently reads this via Studio.
                with open("received.txt", "w") as out:
                    out.write(text)
                reply = f"cwd={os.getcwd()}|len={len(text)}"
                print(json.dumps({
                    "method": "item/completed",
                    "params": {"threadId": tid, "item": {"type": "agentMessage", "text": reply}},
                }), flush=True)
                print(json.dumps({
                    "method": "turn/completed",
                    "params": {"threadId": tid, "turn": {"id": "turn-1", "status": "completed"}},
                }), flush=True)
        """)
    write_py = f"import pathlib; p = pathlib.Path('/opt/mock-codex'); p.write_text({mock_codex_src!r}); p.chmod(0o755)"
    workstation.succeed(f"mkdir -p /opt && python3 -c {shlex.quote(write_py)}")
    workstation.succeed(
        "${chobitsPkg}/bin/chobits configure --non-interactive "
        "--config /tmp/solo.json --site-id solo "
        "--set site.worker_api.listen_addr=127.0.0.1:18787 "
        "--set paths.state_dir=/tmp/solo-state"
    )
    workstation.succeed(
        "${chobitsPkg}/bin/chobits harness add codex "
        "--config /tmp/solo.json --bin /opt/mock-codex "
        "--wrapper ${workersPkg}/bin/codex-chan"
    )
    workstation.succeed("test -f /tmp/solo.json")

    # Phase 3 check 5: Standalone `chobits serve` auto-starts worker, handles a turn, and cleans up on SIGTERM.
    import time

    SOLO_SOCK = "/tmp/solo-proxy.sock"
    workstation.succeed(
        "CHOBITS_WORKER_TOKEN=solo-worker-secret CHOBITS_BWRAP_BIN=${pkgs.bubblewrap}/bin/bwrap "
        "nohup ${chobitsPkg}/bin/chobits serve --config /tmp/solo.json --proxy-socket /tmp/solo-proxy.sock "
        ">/tmp/solo.log 2>&1 </dev/null & echo $! > /tmp/solo.pid"
    )
    solo_pid = int(workstation.succeed("cat /tmp/solo.pid").strip())
    workstation.wait_for_open_port(18787)
    workstation.wait_until_succeeds(f"test -S {SOLO_SOCK}", timeout=15)

    solo_html = workstation.succeed(f"curl -fsS --unix-socket {SOLO_SOCK} http://localhost/")
    assert "Chobits Studio" in solo_html and "bundle not mounted" not in solo_html, solo_html[:200]

    _, mapped_owner = http_call(
        "POST",
        "http://localhost/fed/v1/users/map",
        {
            "name": "owner",
            "displayName": "Local Owner",
        },
        headers=OWNER_HDRS,
        unix_socket=SOLO_SOCK,
    )
    owner_addr = mapped_owner["address"]
    workstation.succeed(
        "${chobitsPkg}/bin/chobits person admin owner --config /tmp/solo.json --non-interactive"
    )

    worker_pid = None
    wk_list = None
    for _ in range(50):
        st_w, wk_list = http_call(
            "GET",
            "http://localhost/fed/v1/studio/workers",
            headers=OWNER_HDRS,
            unix_socket=SOLO_SOCK,
        )
        rc, pid_out = workstation.execute(f"pgrep -P {solo_pid} -x codex-chan")
        if st_w == 200 and isinstance(wk_list, list) and wk_list and rc == 0 and pid_out.strip():
            worker_pid = int(pid_out.strip())
            break
        time.sleep(0.1)
    assert worker_pid is not None, f"Managed codex worker did not become running: {wk_list}"

    st_worker, worker = http_call(
        "POST",
        "http://localhost/fed/v1/directory/publish",
        {
            "address": "codex@solo",
            "kind": "service",
            "description": "Solo Assistant",
            "capabilities": {"harness": "codex"},
        },
        headers=OWNER_HDRS,
        unix_socket=SOLO_SOCK,
    )
    assert st_worker == 200, worker
    st_thread, thread_res = http_call(
        "POST",
        "http://localhost/fed/v1/threads",
        {
            "title": "Solo workspace check",
            "prompt": "Initialize solo workspace thread.",
        },
        headers=OWNER_HDRS,
        unix_socket=SOLO_SOCK,
    )
    assert st_thread in (200, 201), (st_thread, thread_res)
    thread_id = thread_res["id"]

    st_agent, agent = http_call(
        "POST",
        "http://localhost/fed/v1/studio/agents",
        {
            "threadId": thread_id,
            "name": "assistant",
            "workerAddress": worker["address"],
            "sandboxMode": "workspace-write",
        },
        headers=OWNER_HDRS,
        unix_socket=SOLO_SOCK,
    )
    assert st_agent in (200, 201) and agent["workerAddress"] == "codex@solo", agent

    challenge = uuid.uuid4().hex
    st_post, post_res = http_call(
        "POST",
        f"http://localhost/fed/v1/threads/{thread_id}/posts",
        {"body": f"@{agent['address']} hello solo workspace {challenge}"},
        headers=OWNER_HDRS,
        unix_socket=SOLO_SOCK,
    )
    assert st_post in (200, 201, 202), (st_post, post_res)
    trigger_seq = post_res["seq"]

    reply_post = None
    deadline = time.monotonic() + 45
    while time.monotonic() < deadline:
        status, posts_body = http_call(
            "GET",
            f"http://localhost/fed/v1/threads/{thread_id}/posts",
            headers=OWNER_HDRS,
            unix_socket=SOLO_SOCK,
        )
        assert status == 200 and isinstance(posts_body, list), posts_body
        posts = posts_body
        for entry in posts:
            if entry.get("author") == agent["address"] and entry.get("inReplyTo") == trigger_seq:
                reply_post = entry
                break
        if reply_post is not None:
            break
        time.sleep(0.5)
    if reply_post is None:
        detail = owner_call("GET", f"threads/{thread_id}", socket=SOLO_SOCK)[1]
        raise AssertionError((detail["runs"], workstation.succeed("tail -30 /tmp/solo.log")))

    import re
    reply_text = reply_post["body"]
    # v3 workspaces live at `<workspaces_dir>/<workspace_id>` where workspace_id is a random UUIDv4.
    m = re.search(r"cwd=/tmp/solo-state/workspaces/([0-9a-f-]{36})\|", reply_text)
    assert m is not None, f"Expected UUIDv4 workspace path in reply: {reply_text}"
    ws_id = m.group(1)
    assert re.fullmatch(
        r"[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}",
        ws_id,
    ), f"Expected UUIDv4 workspace_id, got {ws_id!r}"
    assert "conv-solo-" not in reply_text, reply_text

    workstation.succeed(f"test $(stat -c %a /tmp/solo-state/workspaces/{ws_id}) = 700")
    path = f"threads/{thread_id}/files/received.txt"
    response_headers = {}
    st, actual = http_call("GET", "http://localhost/fed/v1/" + path, headers=OWNER_HDRS,
                           unix_socket=SOLO_SOCK, response_headers=response_headers)
    assert st == 200 and challenge in actual["content"], actual
    version = response_headers["etag"]
    assert len(version) > 2 and version.startswith('"') and version.endswith('"'), version
    st, changed = owner_call("PUT", path, {"content": "reviewed", "expectedVersion": version[1:-1]}, SOLO_SOCK)
    assert st == 200, changed
    st, stale = http_call("PUT", "http://localhost/fed/v1/" + path, {"content": "lost edit"},
                          headers={**OWNER_HDRS, "If-Match": version}, unix_socket=SOLO_SOCK)
    assert st == 409, stale
    assert owner_call("GET", path, socket=SOLO_SOCK)[1]["content"] == "reviewed"

    workstation.succeed(f"kill -TERM {solo_pid}")
    exited = False
    for _ in range(50):
        rc_main = workstation.execute(f"kill -0 {solo_pid}")[0]
        rc_worker = workstation.execute(f"kill -0 {worker_pid}")[0]
        if rc_main != 0 and rc_worker != 0:
            exited = True
            break
        time.sleep(0.1)
    assert exited, f"Expected solo ({solo_pid}) and worker ({worker_pid}) to exit after SIGTERM"
  '';
}
