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
        proxyListenAddress = "127.0.0.1";
        proxyPort = 8789;
        trustedProxies = [ "127.0.0.1" ];
        enableProxySocket = false;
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

    site.wait_for_unit("chobits.service")
    site.wait_until_succeeds("curl -fsS http://127.0.0.1:8787/readyz", timeout=30)

    base = "/etc/chobits"
    native = base + "/config.json"
    cred = "/run/secrets/chobits-worker-token"
    proxy_ready = "http://127.0.0.1:8789/readyz"

    def write(path, text):
        site.succeed(f"rm -f {path}; umask 022; printf %s {quote(text)} > {path}")

    def proxy_status():
        return site.succeed(f"curl -s -o /dev/null -w '%{{http_code}}' {proxy_ready}").strip()

    # 1. Declarative /etc/chobits/config.json, UID/GID 974, and systemd LoadCredential work out of the box.
    site.succeed("chobits status --json | jq -e '.healthy'")
    assert site.succeed("id -u chobits").strip() == "974"
    assert site.succeed("id -g chobits").strip() == "974"
    site.succeed(
        "pid=$(systemctl show -p MainPID --value chobits); "
        "cd /proc/$pid/root/run/credentials/chobits.service && "
        "test \"$(ls -A)\" = worker-token && cmp worker-token " + cred
    )
    assert proxy_status() == "200"

    site.succeed("jq -e '.site.studio.listen_addr == \"127.0.0.1:8789\" and .site.worker_api.listen_addr == \"127.0.0.1:8787\"' " + native)
    site.succeed("mkdir -p /var/lib/chobits/.config/chobits")
    write("/var/lib/chobits/.config/chobits/config.json", "invalid stale config")
    site.succeed("systemctl restart chobits")
    site.wait_until_succeeds(f"curl -fsS {proxy_ready}", timeout=30)

    # 2. Wrapped Studio SPA (CHOBITS_STUDIO_DIST -> $out/share/chobits/studio) works without setting studioDist.
    studio_html = site.succeed(
        "curl -fsS -H 'X-Auth-Issuer: https://idp.example.com' -H 'X-Auth-Subject: alice' http://127.0.0.1:8789/"
    )
    assert '<div id="root"></div>' in studio_html, studio_html[:300]
    entry = re.search(r'<script[^>]+type="module"[^>]+src="(/assets/[^"]+\.js)"', studio_html)
    assert entry, studio_html[:300]
    site.succeed(f"curl -fsS -D /tmp/js-headers -o /tmp/entry.js http://127.0.0.1:8789{quote(entry[1])}")
    site.succeed("grep -iq '^content-type: .*javascript' /tmp/js-headers && test -s /tmp/entry.js")

    # Loading the correct file alone does not prove the worker listener enforces its contents.
    def claim_status(token):
        payload = json.dumps(dict(worker_id="probe", worker_instance_id="11111111-1111-4111-8111-111111111111",
                                  harness="codex", supports_steer=False, lease_seconds=30, wait_ms=0))
        return site.succeed(
            "curl -sS -o /dev/null -w '%{http_code}' -H 'Content-Type: application/json' "
            f"-H 'Authorization: Bearer {token}' -d {quote(payload)} http://127.0.0.1:8787/fed/v1/worker/claim"
        ).strip()

    assert claim_status("wrong-token") == "401"
    assert claim_status("dummy-worker") == "204"

    # 3. Worker module bundles default harnesses and allows host-side harnessPackages override.
    assert site.succeed("codex").strip() == "host-override-codex"
    assert site.succeed("omp").strip() == "bundled-default-omp"
    worker_env = site.succeed("systemctl show -p Environment --value chobits-worker@codex.service")
    assert "${overrideDummyCodex}/bin:${testWorkerBundle}/bin:" in worker_env, worker_env

    # 4. Empty trusted_proxies list denies all requests on the TCP proxy listener (403).
    write(native, json.dumps({
        "site": {
            "id": "runtime.example.com",
            "http": {
                "proxy_listen_addr": "127.0.0.1:8789",
                "trusted_proxies": [],
                "enable_proxy_socket": False,
            },
        },
    }))
    site.succeed("systemctl restart chobits")
    site.wait_until_succeeds("curl -fsS http://127.0.0.1:8787/readyz", timeout=30)
    assert proxy_status() == "403"
    assert site.succeed(
        "curl -sS -o /dev/null -w '%{http_code}' -H 'X-Forwarded-For: 127.0.0.1' "
        "-H 'X-Auth-Issuer: demo' -H 'X-Auth-Subject: alice' http://127.0.0.1:8789/fed/v1/studio/bootstrap"
    ).strip() == "403"
    site.succeed("chobits status --json | jq -e '.healthy'")

    # 5. Malformed configuration stops startup cleanly.
    write(native, "invalid {\n")
    site.fail("chobits status --json")
    site.succeed("systemctl restart chobits || true")
    site.wait_until_fails("systemctl is-active chobits")
    assert site.succeed("systemctl is-failed chobits || true").strip() == "failed"

    # 6. Explicit CHOBITS_CONFIG_FILE in /etc/chobits/chobits.env works cleanly.
    site.succeed(f"rm -f {native}")
    write(base + "/other.json", json.dumps({
        "site": {
            "id": "runtime.example.com",
            "state_dir": "/var/lib/chobits",
            "runtime_dir": "/run/chobits",
            "http": {"listen_addr": "127.0.0.1:18877"},
        },
    }))
    write(base + "/chobits.env", "CHOBITS_CONFIG_FILE=/etc/chobits/other.json\nCHOBITS_WORKER_TOKEN=dummy-env\n")
    site.succeed("chmod 0600 " + base + "/chobits.env")
    site.succeed("systemctl reset-failed chobits; systemctl start chobits")
    site.wait_until_succeeds("curl -fsS http://127.0.0.1:18877/readyz", timeout=30)
    site.succeed("chobits status --json | jq -e '.healthy'")
  '';
}
