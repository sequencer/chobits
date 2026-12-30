{
  pkgs,
  chobitsPkg,
  workerBundlePkg,
  chobitsModule,
  workerModule,
}:
let
  defaultDummyCodex = pkgs.writeShellScriptBin "codex" ''
    echo "bundled-default-codex"
  '';
  overrideDummyCodex = pkgs.writeShellScriptBin "codex" ''
    echo "host-override-codex"
  '';
  defaultDummyOmp = pkgs.writeShellScriptBin "omp" ''
    echo "bundled-default-omp"
  '';
  testWorkerBundle = workerBundlePkg.override {
    harnessPackages = [
      defaultDummyCodex
      defaultDummyOmp
    ];
  };
in
pkgs.testers.runNixOSTest {
  name = "chobits-site-runtime";

  nodes.site =
    { lib, ... }:
    {
      imports = [
        chobitsModule
        workerModule
      ];
      documentation.enable = false;
      networking.hostName = lib.mkForce "site";

      environment.systemPackages = [
        pkgs.curl
        pkgs.jq
      ];

      systemd.tmpfiles.rules = [
        "d /run/secrets 0700 root root -"
        "f /run/secrets/chobits-worker-token 0600 root root - dummy-worker"
      ];

      services.chobits = {
        enable = true;
        package = chobitsPkg;
        siteId = "runtime.example.com";
        authGatewayListenAddress = "127.0.0.1";
        authGatewayPort = 8789;
        trustedAuthGateways = [ "127.0.0.1" ];
        workerTokenFile = "/run/secrets/chobits-worker-token";
        environmentFile = "-/etc/chobits/chobits.env";

        worker = {
          enable = true;
          workersPackage = testWorkerBundle;
          harnessPackages = [ overrideDummyCodex ];
          instances = [ ];
        };
      };

      systemd.services.chobits.serviceConfig.Restart = lib.mkForce "no";
    };

  testScript = ''
    import json
    import re
    from shlex import quote

    for unit in ("chobits.service", "babylon.service", "aigis.service"):
        site.wait_for_unit(unit)
        name = unit.removesuffix(".service")
        executable = site.succeed(f"systemctl show -p ExecStart --value {unit}")
        assert f"/bin/{name} " in executable, executable
    site.wait_until_succeeds("curl -fsS http://127.0.0.1:8787/readyz", timeout=30)

    base = "/etc/chobits"
    native = base + "/config.json"
    cred = "/run/secrets/chobits-worker-token"
    proxy_ready = "http://127.0.0.1:8789/api/v1/ready"
    worker_ready = "http://127.0.0.1:8787/readyz"

    def write(path, text):
        site.succeed(f"rm -f {path}; umask 022; printf %s {quote(text)} > {path}")

    def proxy_status():
        return site.succeed(f"curl -s -o /dev/null -w '%{{http_code}}' {proxy_ready}").strip()

    def ready_json():
        return json.loads(site.succeed(f"curl -fsS {worker_ready}"))

    # 1. Three independently supervised units, distinct accounts, declarative config, and credentials.
    site.succeed("chobits status --json | jq -e '.healthy'")
    assert site.succeed("id -u chobits").strip() == "974"
    assert site.succeed("id -g chobits").strip() == "974"
    assert site.succeed("id -u babylon").strip() == "975"
    assert site.succeed("id -g babylon").strip() == "975"
    assert site.succeed("id -u aigis").strip() == "976"
    assert site.succeed("id -g aigis").strip() == "976"
    site.fail("getent group chobits-worktree")
    assert site.succeed("stat -c '%a %U:%G' /var/lib/chobits/workspaces").strip() == "700 aigis:aigis"

    # Verify zero Requires/BindsTo coupling between core and companion services.
    core_deps = site.succeed("systemctl show -p Requires -p BindsTo chobits.service")
    assert "babylon.service" not in core_deps, core_deps
    assert "aigis.service" not in core_deps, core_deps

    # Verify LoadCredential isolation: core gets worker-token + core internal mTLS; share/workspace do not get worker-token.
    site.succeed(
        "pid=$(systemctl show -p MainPID --value chobits); "
        "cd /proc/$pid/root/run/credentials/chobits.service && "
        "test -f worker-token && cmp worker-token " + cred + " && "
        "test -f internal-mtls-ca && test -f internal-mtls-cert && test -f internal-mtls-key"
    )
    for unit in ("babylon.service", "aigis.service"):
        site.succeed(
            f"pid=$(systemctl show -p MainPID --value {unit}); "
            f"cd /proc/$pid/root/run/credentials/{unit} && "
            "! test -e worker-token && test -f internal-mtls-ca && test -f internal-mtls-cert && test -f internal-mtls-key"
        )

    # Verify Git/OpenSSH/bwrap/python3 are NOT wired into chobits.service or babylon.service PATH.
    for unit in ("chobits.service", "babylon.service"):
        env_str = site.succeed(f"systemctl show -p Environment --value {unit}")
        for forbidden in ("git-minimal", "bubblewrap", "python3"):
            assert forbidden not in env_str, f"{unit} PATH must not include {forbidden}: {env_str}"
    ws_env = site.succeed("systemctl show -p Environment --value aigis.service")
    assert "git-minimal" in ws_env and "openssh" in ws_env, ws_env

    # Verify /etc/chobits/config.json includes site.studio_static, site.babylon, site.aigis, and site.internal.
    site.succeed(
        "jq -e '"
        ".site.auth_gateway.listen_addr == \"127.0.0.1:8789\" and "
        ".site.studio_static.socket_path == \"/run/chobits/studio/http.sock\" and "
        ".site.worker_api.listen_addr == \"127.0.0.1:8787\" and "
        ".site.babylon.listen_addr == \"127.0.0.1:8791\" and "
        ".site.babylon.internal_listen_addr == \"127.0.0.1:18791\" and "
        ".site.aigis.listen_addr == \"127.0.0.1:8790\" and "
        ".site.aigis.internal_listen_addr == \"127.0.0.1:18792\" and "
        ".site.internal.core_listen_addr == \"127.0.0.1:18790\""
        "' " + native
    )
    assert proxy_status() == "200"

    # 2. Readiness reports database, babylon, and aigis independently without taking core down.
    site.wait_until_succeeds(
        f"curl -fsS {worker_ready} | jq -e '.ready == true and .status == \"ready\" and .database == \"ok\" and .babylon == \"ok\" and .aigis == \"ok\"'",
        timeout=30,
    )
    site.succeed("systemctl stop babylon.service")
    site.wait_until_succeeds(
        f"curl -fsS {worker_ready} | jq -e '.ready == true and .status == \"degraded\" and .database == \"ok\" and .babylon == \"unavailable\" and .aigis == \"ok\"'",
        timeout=20,
    )
    site.succeed("systemctl is-active chobits.service")
    site.succeed("systemctl start babylon.service")
    site.wait_for_unit("babylon.service")
    site.wait_until_succeeds(
        f"curl -fsS {worker_ready} | jq -e '.ready == true and .status == \"ready\" and .babylon == \"ok\"'",
        timeout=20,
    )

    # 3. Unified aigis account isolation (even with --fs-isolate off) and persistent workspace access.
    test_ws = "/var/lib/chobits/workspaces/11111111-2222-4333-8444-555555555555"
    site.succeed(f"install -d -m 0700 -o aigis -g aigis {test_ws}")
    site.succeed("systemctl stop aigis.service")
    site.wait_until_succeeds(
        f"curl -fsS {worker_ready} | jq -e '.ready == true and .status == \"degraded\" and .database == \"ok\" and .babylon == \"ok\" and .aigis == \"unavailable\"'",
        timeout=20,
    )
    # Worker (running as aigis) retains read/write access inside a known workspace UUID while aigis.service is stopped.
    site.succeed(
        f"runuser -u aigis -- sh -c 'echo ok > {test_ws}/worker-edit.txt && test \"$(cat {test_ws}/worker-edit.txt)\" = ok'"
    )
    # aigis cannot list /var/lib/chobits or access site.db, blobs, babylon state, or any internal mTLS private key on disk.
    for denied_cmd in [
        "ls /var/lib/chobits",
        "test -r /var/lib/chobits/site.db",
        "test -w /var/lib/chobits/site.db",
        "ls /var/lib/chobits/blobs",
        "test -r /var/lib/chobits/credentials/site-ml-dsa-44.key",
        "test -r /var/lib/chobits/credentials/internal-mtls/core/key.pem",
        "test -r /var/lib/chobits/credentials/internal-mtls/babylon/key.pem",
        "test -r /var/lib/chobits/credentials/internal-mtls/aigis/key.pem",
        "ls /var/lib/babylon",
    ]:
        site.fail(f"runuser -u aigis -- sh -c {quote(denied_cmd)}")

    # Cross-service boundary checks between chobits (core), babylon, and aigis.
    site.fail("runuser -u chobits -- ls /var/lib/chobits/blobs")
    site.fail("runuser -u chobits -- ls /var/lib/chobits/workspaces")
    site.fail("runuser -u chobits -- test -r /var/lib/chobits/credentials/internal-mtls/babylon/key.pem")
    site.fail("runuser -u chobits -- test -r /var/lib/chobits/credentials/internal-mtls/aigis/key.pem")
    site.fail("runuser -u babylon -- test -r /var/lib/chobits/site.db")
    site.fail("runuser -u babylon -- ls /var/lib/chobits/workspaces")
    site.fail("runuser -u babylon -- test -r /var/lib/chobits/credentials/internal-mtls/core/key.pem")
    site.fail("runuser -u babylon -- test -r /var/lib/chobits/credentials/internal-mtls/aigis/key.pem")

    site.succeed(f"rm -rf {test_ws}")
    site.succeed("systemctl start aigis.service")
    site.wait_for_unit("aigis.service")
    site.wait_until_succeeds(
        f"curl -fsS {worker_ready} | jq -e '.ready == true and .status == \"ready\" and .aigis == \"ok\"'",
        timeout=20,
    )

    site.succeed("mkdir -p /var/lib/chobits/.config/chobits")
    write("/var/lib/chobits/.config/chobits/config.json", "invalid stale config")
    site.succeed("systemctl restart chobits")
    site.wait_until_succeeds(f"curl -fsS {proxy_ready}", timeout=30)

    # 4. Wrapped Studio SPA (CHOBITS_STUDIO_DIST -> $out/share/chobits/studio) is served on
    #    site.studio_static only, never on site.auth_gateway.
    assert site.succeed(
        "curl -sS -o /dev/null -w '%{http_code}' -H 'X-Auth-Issuer: https://idp.example.com' -H 'X-Auth-Subject: alice' http://127.0.0.1:8789/"
    ).strip() == "404"
    studio_html = site.succeed(
        "curl -fsS --unix-socket /run/chobits/studio/http.sock http://localhost/"
    )
    assert '<div id="root"></div>' in studio_html, studio_html[:300]
    entry = re.search(r'<script[^>]+type="module"[^>]+src="(/assets/[^"]+\.js)"', studio_html)
    assert entry, studio_html[:300]
    site.succeed(
        f"curl -fsS --unix-socket /run/chobits/studio/http.sock -D /tmp/js-headers -o /tmp/entry.js http://localhost{quote(entry[1])}"
    )
    site.succeed("grep -iq '^content-type: .*javascript' /tmp/js-headers && test -s /tmp/entry.js")
    assert site.succeed(
        "curl -sS --unix-socket /run/chobits/studio/http.sock -o /dev/null -w '%{http_code}' http://localhost/api/v1/ready"
    ).strip() == "404"

    # Loading the correct file alone does not prove the worker listener enforces its contents.
    def claim_status(token):
        payload = json.dumps(dict(worker_id="probe", worker_instance_id="11111111-1111-4111-8111-111111111111",
                                  harness="codex", supports_steer=False, lease_seconds=30, wait_ms=0))
        return site.succeed(
            "curl -sS -o /dev/null -w '%{http_code}' -H 'Content-Type: application/json' "
            f"-H 'Authorization: Bearer {token}' -d {quote(payload)} http://127.0.0.1:8787/worker/v1/claim"
        ).strip()

    assert claim_status("wrong-token") == "401"
    assert claim_status("dummy-worker") == "204"

    # 5. Worker module bundles default harnesses, uses unified aigis account, and allows harnessPackages override.
    assert site.succeed("codex").strip() == "host-override-codex"
    assert site.succeed("omp").strip() == "bundled-default-omp"
    assert site.succeed("systemctl show -p User --value chobits-worker@codex.service").strip() == "aigis"
    worker_env = site.succeed("systemctl show -p Environment --value chobits-worker@codex.service")
    assert "${overrideDummyCodex}/bin:${testWorkerBundle}/bin:" in worker_env, worker_env
    assert "CHOBITS_STATE_DIR=/var/lib/chobits-worker" in worker_env, worker_env
    assert "CHOBITS_WORKSPACES_DIR=/var/lib/chobits/workspaces" in worker_env, worker_env

    # 6. Only the configured gateway can send identity assertions. Loopback is untrusted.
    write(native, json.dumps({
        "site": {
            "id": "runtime.example.com",
            "auth_gateway": {
                "listen_addr": "127.0.0.1:8789",
                "trusted_ips": ["10.233.1.1"],
            },
            "babylon": {
                "listen_addr": "127.0.0.1:8791",
                "internal_listen_addr": "127.0.0.1:18791",
            },
            "aigis": {
                "listen_addr": "127.0.0.1:8790",
                "internal_listen_addr": "127.0.0.1:18792",
            },
            "internal": {
                "core_listen_addr": "127.0.0.1:18790",
            },
        },
    }))
    site.succeed("systemctl restart chobits")
    site.wait_until_succeeds(f"curl -fsS {worker_ready}", timeout=30)
    assert proxy_status() == "403"
    assert site.succeed(
        "curl -sS -o /dev/null -w '%{http_code}' -H 'X-Forwarded-For: 127.0.0.1' "
        "-H 'X-Auth-Issuer: demo' -H 'X-Auth-Subject: alice' http://127.0.0.1:8789/api/v1/studio/bootstrap"
    ).strip() == "403"
    site.succeed("chobits status --json | jq -e '.healthy'")

    # 7. Malformed configuration stops startup cleanly.
    write(native, "invalid {\n")
    site.fail("chobits status --json")
    site.succeed("systemctl restart chobits || true")
    site.wait_until_fails("systemctl is-active chobits")
    assert site.succeed("systemctl is-failed chobits || true").strip() == "failed"

    # 8. Explicit CHOBITS_CONFIG_FILE in /etc/chobits/chobits.env works cleanly.
    site.succeed(f"rm -f {native}")
    write(base + "/other.json", json.dumps({
        "paths": {
            "state_dir": "/var/lib/chobits",
            "runtime_dir": "/run/chobits",
        },
        "site": {
            "id": "runtime.example.com",
            "worker_api": {"listen_addr": "127.0.0.1:18877"},
            "babylon": {
                "listen_addr": "127.0.0.1:8791",
                "internal_listen_addr": "127.0.0.1:18791",
            },
            "aigis": {
                "listen_addr": "127.0.0.1:8790",
                "internal_listen_addr": "127.0.0.1:18792",
            },
            "internal": {
                "core_listen_addr": "127.0.0.1:18790",
            },
        },
    }))
    write(base + "/chobits.env", "CHOBITS_CONFIG_FILE=/etc/chobits/other.json\nCHOBITS_WORKER_TOKEN=dummy-env\n")
    site.succeed("chmod 0600 " + base + "/chobits.env")
    site.succeed("systemctl reset-failed chobits; systemctl start chobits")
    site.wait_until_succeeds("curl -fsS http://127.0.0.1:18877/readyz", timeout=30)
    site.succeed("chobits status --json | jq -e '.healthy'")
  '';
}
