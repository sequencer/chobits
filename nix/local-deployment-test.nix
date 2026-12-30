# Single-host local NixOS deployment integration test for the reusable Chobits NixOS module.
#
# Verifies:
#   - Three independently supervised site units (`chobits`, `babylon`, `aigis`)
#   - Loopback-only binding with default `allowNonLoopback = false`
#   - Custom core Unix user (`alice`) + distinct `babylon` / `aigis` accounts
#   - Runtime `environmentFile` (`CHOBITS_WORKER_TOKEN`) enforcement on worker HTTP endpoints
#   - Local site resource publication, discovery, and SQLite durability across restart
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

    services.chobits = {
      enable = true;
      package = chobitsPkg;
      user = "alice";
      group = "users";
      siteId = "workstation";
      environmentFile = "/etc/chobits/local.env";
      settings.site.max_request_bytes = 4096;
    };
  };

  testScript = ''
    import hashlib
    import json
    import shlex
    import uuid

    PROXY_SOCK = "/run/chobits/proxy/http.sock"
    STUDIO_SOCK = "/run/chobits/studio/http.sock"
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
        "chobits.service",
        "babylon.service",
        "aigis.service",
    ]:
        workstation.wait_for_unit(unit)
    for port in (8787, 8790, 8791):
        workstation.wait_for_open_port(port)

    # Confirm distinct Unix accounts and loopback-only listeners.
    for unit, expected_user in [
        ("chobits.service", "alice"),
        ("babylon.service", "babylon"),
        ("aigis.service", "aigis"),
    ]:
        proc_user = workstation.succeed(
            f"systemctl show -p MainPID --value {unit} | xargs -I{{}} ps -o user:32= -p {{}}"
        ).strip()
        assert proc_user == expected_user, f"expected {unit} to run as {expected_user}, got {proc_user!r}"

    for port in (8787, 8790, 8791, 18790, 18791, 18792):
        listeners = workstation.succeed(f"ss -H -ltn 'sport = :{port}'")
        assert [line.split()[3] for line in listeners.splitlines()] == [f"127.0.0.1:{port}"], (port, listeners)

    workstation.wait_until_succeeds(
        "curl -fsS http://127.0.0.1:8787/readyz | jq -e '.ready == true and .status == \"ready\" and .database == \"ok\" and .babylon == \"ok\" and .aigis == \"ok\"'",
        timeout=30,
    )

    # Stopping Aigis degrades readiness without taking core or Babylon offline.
    workstation.succeed("systemctl stop aigis.service")
    workstation.wait_until_succeeds(
        "curl -fsS http://127.0.0.1:8787/readyz | jq -e '.ready == true and .status == \"degraded\" and .database == \"ok\" and .babylon == \"ok\" and .aigis == \"unavailable\"'",
        timeout=20,
    )
    workstation.succeed("systemctl start aigis.service")
    workstation.wait_for_unit("aigis.service")
    workstation.wait_until_succeeds(
        "curl -fsS http://127.0.0.1:8787/readyz | jq -e '.ready == true and .status == \"ready\" and .aigis == \"ok\"'",
        timeout=20,
    )

    status, site = http_call("GET", "http://127.0.0.1:8787/worker/v1/site")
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
    status_no_auth, _ = http_call("POST", "http://127.0.0.1:8787/worker/v1/claim", claim_body)
    assert status_no_auth == 401, status_no_auth

    status_bad_auth, _ = http_call(
        "POST",
        "http://127.0.0.1:8787/worker/v1/claim",
        claim_body,
        headers={"Authorization": "Bearer wrong-secret"},
    )
    assert status_bad_auth == 401, status_bad_auth

    status_good_auth, _ = http_call(
        "POST",
        "http://127.0.0.1:8787/worker/v1/claim",
        claim_body,
        headers={"Authorization": "Bearer local-env-secret"},
    )
    assert status_good_auth == 204, status_good_auth

    # JSON whitespace pads the same valid claim to the exact HTTP limit and one byte over.
    for size, expected in [(4096, "204"), (4097, "413")]:
        padded = json.dumps(claim_body).ljust(size)
        cmd = ["curl", "-sS", "-o", "/dev/null", "-w", "%{http_code}",
               "-H", "Content-Type: application/json", "-H", "Authorization: Bearer local-env-secret",
               "--data-binary", padded, "http://127.0.0.1:8787/worker/v1/claim"]
        py = f"import subprocess; print(subprocess.check_output({cmd!r}).decode())"
        assert workstation.succeed(f"python3 -c {shlex.quote(py)}").strip() == expected

    # Map owner human identity over the reverse-proxy Unix socket.
    st_map, _ = http_call(
        "POST",
        "http://localhost/api/v1/users/map",
        {"name": "owner", "displayName": "Workstation Owner"},
        headers=OWNER_HDRS,
        unix_socket=PROXY_SOCK,
    )
    assert st_map == 200, st_map
    workstation.succeed(
        "runuser -u alice -- ${chobitsPkg}/bin/chobits person admin owner --non-interactive"
    )

    # Register and publish a local resource.
    status, pub = http_call(
        "POST",
        "http://localhost/api/v1/site/resources/publish",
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

    status, dir_res = http_call(
        "GET",
        "http://localhost/api/v1/site/resources",
        headers=OWNER_HDRS,
        unix_socket=PROXY_SOCK,
    )
    assert status == 200
    assert [r["address"] for r in dir_res] == ["assistant@workstation"], dir_res

    # Persist user-owned data and signing key across restart.
    def owner_call(method, path, body=None, socket=PROXY_SOCK):
        return http_call(method, "http://localhost/api/v1/" + path, body, headers=OWNER_HDRS, unix_socket=socket)

    st, before = owner_call("POST", "threads", {"title": "Persistence", "body": "Survives restart"})
    assert st == 200, before
    # Restart chobits.service and verify SQLite persistence and site key stability.
    pubkey_before = site["public_key_b64"]
    workstation.succeed("systemctl restart chobits.service")
    workstation.wait_for_unit("chobits.service")
    workstation.wait_for_open_port(8787)

    status, site_after = http_call("GET", "http://127.0.0.1:8787/worker/v1/site")
    assert status == 200 and site_after["public_key_b64"] == pubkey_before, site_after
    st, persisted = owner_call("GET", f"threads/{before['id']}/posts")
    assert st == 200 and [(p["seq"], p["body"]) for p in persisted] == [(1, "Survives restart")], persisted
    status, discovered = http_call(
        "GET",
        "http://localhost/api/v1/discover?q=assistant",
        headers=OWNER_HDRS,
        unix_socket=PROXY_SOCK,
    )
    assert status == 200
    assert [r["address"] for r in discovered] == ["assistant@workstation"], discovered

    # Phase 3 check 1 & 2: Bundled Studio SPA HTML on studio_static socket only, API isolated off studio_static, TCP human-route 404 isolation.
    html = workstation.succeed(f"curl -fsS --unix-socket {STUDIO_SOCK} http://localhost/")
    assert "Chobits Studio" in html and "bundle not mounted" not in html, html[:200]
    proxy_root_code = workstation.succeed(
        f"curl -s -o /dev/null -w '%{{http_code}}' --unix-socket {PROXY_SOCK} http://localhost/"
    ).strip()
    assert proxy_root_code == "404", proxy_root_code
    studio_api_code = workstation.succeed(
        f"curl -s -o /dev/null -w '%{{http_code}}' --unix-socket {STUDIO_SOCK} http://localhost/api/v1/studio/workers"
    ).strip()
    assert studio_api_code == "404", studio_api_code
    status, wk_list = http_call(
        "GET",
        "http://localhost/api/v1/studio/workers",
        headers=OWNER_HDRS,
        unix_socket=PROXY_SOCK,
    )
    assert status == 200 and isinstance(wk_list, list), (status, wk_list)
    tcp_human_code = workstation.succeed(
        "curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:8787/api/v1/studio/bootstrap"
    ).strip()
    assert tcp_human_code == "404", tcp_human_code
    not_found_code = workstation.succeed(
        f"curl -s -o /dev/null -w '%{{http_code}}' --unix-socket {PROXY_SOCK} http://localhost/api/v1/does-not-exist"
    ).strip()
    assert not_found_code == "404", not_found_code

    # Configure a second site and a real adapter with a mock Codex CLI.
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
        "${chobitsPkg}/bin/chobits config set --config /tmp/solo.json "
        "site.id=solo site.worker_api.listen_addr=127.0.0.1:18787 "
        "site.internal.core_listen_addr=127.0.0.1:28790 "
        "site.babylon.listen_addr=127.0.0.1:28791 site.babylon.internal_listen_addr=127.0.0.1:28792 "
        "site.aigis.listen_addr=127.0.0.1:28793 site.aigis.internal_listen_addr=127.0.0.1:28794 "
        "paths.state_dir=/tmp/solo-state paths.runtime_dir=/tmp/solo-run "
        "worker.sandbox.bubblewrap_binary=${pkgs.bubblewrap}/bin/bwrap "
        "worker.harnesses.codex.cli_binary=/opt/mock-codex"
    )

    import time

    SOLO_SOCK = "/tmp/solo-run/proxy/http.sock"
    SOLO_STUDIO_SOCK = "/tmp/solo-run/studio/http.sock"
    auth = "CHOBITS_WORKER_TOKEN=solo-worker-secret"
    serve = "${chobitsPkg}/bin/chobits serve --config /tmp/solo.json"
    connect = "${workersPkg}/bin/codex-chan connect --fs-isolate --config /tmp/solo.json"
    workstation.succeed(f"{auth} {serve} --check")
    workstation.succeed(f"{auth} nohup {serve} >/tmp/solo.log 2>&1 </dev/null & echo $! > /tmp/solo.pid")
    solo_pid = int(workstation.succeed("cat /tmp/solo.pid").strip())
    workstation.wait_for_open_port(18787)
    workstation.wait_until_succeeds(f"test -S {SOLO_SOCK} && test -S {SOLO_STUDIO_SOCK}", timeout=15)

    # Start the other two processes only after core has created local development credentials.
    for name in ("aigis", "babylon"):
        workstation.succeed(
            f"nohup ${chobitsPkg}/bin/{name} --config /tmp/solo.json "
            f">/tmp/{name}.log 2>&1 </dev/null & echo $! >/tmp/{name}.pid"
        )
    workstation.wait_until_succeeds(
        "curl -fsS http://127.0.0.1:18787/readyz | jq -e '.status == \"ready\"'", timeout=30
    )
    solo_html = workstation.succeed(f"curl -fsS --unix-socket {SOLO_STUDIO_SOCK} http://localhost/")
    assert "Chobits Studio" in solo_html and "bundle not mounted" not in solo_html, solo_html[:200]
    solo_proxy_root_code = workstation.succeed(
        f"curl -s -o /dev/null -w '%{{http_code}}' --unix-socket {SOLO_SOCK} http://localhost/"
    ).strip()
    assert solo_proxy_root_code == "404", solo_proxy_root_code

    _, mapped_owner = http_call(
        "POST",
        "http://localhost/api/v1/users/map",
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

    # Neither serving the configuration nor checking a worker should register it.
    workstation.fail(f"pgrep -P {solo_pid} -x codex-chan")
    workstation.succeed(f"{auth} {connect} --check")
    assert owner_call("GET", "studio/workers", socket=SOLO_SOCK) == (200, [])

    workstation.succeed(f"{auth} nohup {connect} >/tmp/worker.log 2>&1 </dev/null & echo $! >/tmp/worker.pid")
    worker_pid = int(workstation.succeed("cat /tmp/worker.pid").strip())
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        st, workers = owner_call("GET", "studio/workers", socket=SOLO_SOCK)
        if st == 200 and [(w["address"], w["status"]) for w in workers] == [("codex@solo", "online")]:
            break
        time.sleep(0.1)
    else:
        raise AssertionError(workstation.succeed("tail -n 30 /tmp/solo.log /tmp/worker.log"))

    st_worker, worker = http_call(
        "POST",
        "http://localhost/api/v1/site/resources/publish",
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
        "http://localhost/api/v1/threads",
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
        "http://localhost/api/v1/studio/agents",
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
        f"http://localhost/api/v1/threads/{thread_id}/posts",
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
            f"http://localhost/api/v1/threads/{thread_id}/posts",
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
        raise AssertionError((detail["runs"], workstation.succeed("tail -n 30 /tmp/solo.log /tmp/worker.log")))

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

    def workspace_grant(method, path, intent=None):
        request = {"service": "aigis", "threadId": thread_id, "method": method, "path": path, "query": {}}
        if intent is not None:
            request["intent"] = intent
        status, grant = owner_call("POST", "studio/grants", request, SOLO_SOCK)
        assert status == 200, grant
        assert grant["aigisOrigin"] == "http://127.0.0.1:28793", grant
        return grant["aigisOrigin"] + path, {"Authorization": "Bearer " + grant["grant"]}

    path = f"/api/v1/threads/{thread_id}/files/received.txt"
    response_headers = {}
    url, headers = workspace_grant("GET", path)
    st, actual = http_call("GET", url, headers=headers, response_headers=response_headers)
    assert st == 200 and challenge in actual["content"], actual
    version = response_headers["etag"]
    assert len(version) > 2 and version.startswith('"') and version.endswith('"'), version
    st_json_put, _ = http_call("PUT", url, {"content": "retired"}, headers=headers)
    assert st_json_put == 415, st_json_put
    new_path = f"/api/v1/threads/{thread_id}/files/reviewed.txt"
    intent = {"size_bytes": 8, "sha256": hashlib.sha256(b"reviewed").hexdigest(), "ifNoneMatch": "*"}
    for expected_code in ("201", "409"):
        url, headers = workspace_grant("PUT", new_path, intent)
        cmd = [
            "curl", "-sS", "-o", "/dev/null", "-w", "%{http_code}", "-X", "PUT",
            "-H", "Authorization: " + headers["Authorization"],
            "-H", "Content-Type: application/octet-stream",
            "-H", "If-None-Match: *", "--data-binary", "reviewed", url,
        ]
        py = f"import subprocess; print(subprocess.check_output({cmd!r}).decode())"
        assert workstation.succeed(f"python3 -c {shlex.quote(py)}").strip() == expected_code
    url, headers = workspace_grant("GET", new_path)
    assert http_call("GET", url, headers=headers)[1]["content"] == "reviewed"

    # The site and worker have independent lifetimes.
    workstation.succeed(f"kill -TERM {solo_pid}")
    workstation.wait_until_fails(f"kill -0 {solo_pid}", timeout=15)
    workstation.succeed(f"kill -0 {worker_pid} && kill -TERM {worker_pid}")
    workstation.wait_until_fails(f"kill -0 {worker_pid}", timeout=15)
    for name in ("aigis", "babylon"):
        workstation.succeed(f"kill -TERM $(cat /tmp/{name}.pid)")
  '';
}
