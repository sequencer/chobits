{ pkgs }:
pkgs.testers.runNixOSTest {
  name = "chobits-site-runtime";

  nodes.site = { lib, ... }: {
    # Exercise the actual site unit under a VM's systemd.
    imports = [ ./containers/site.nix ];
    disabledModules = [ ./containers/common.nix ];
    documentation.enable = false;
    networking.hostName = lib.mkForce "site";
    systemd.services.chobits.serviceConfig.Restart = lib.mkForce "no";
  };

  testScript = ''
    import json
    from shlex import quote

    site.wait_for_unit("multi-user.target")
    base = "/etc/chobits"
    native = base + "/config.toml"
    cred = "/run/credstore/chobits-worker-token"
    proxy = "http://127.0.0.1:8789/readyz"

    def write(path, text):
        site.succeed(f"umask 022; printf %s {quote(text)} > {path}")

    def start():
        site.succeed("systemctl restart chobits")
        site.wait_until_succeeds("curl -fsS http://127.0.0.1:8787/readyz", timeout=30)

    def proxy_status():
        return site.succeed(f"curl -s -o /dev/null -w '%{{http_code}}' {proxy}").strip()

    # 1. Systemd credential supplies strictly worker-token; native /etc/chobits/config.toml is discovered automatically.
    site.succeed("mkdir -p /run/credstore")
    write(cred, "dummy-worker")
    write(base + "/credentials/extra-secret", "not-loaded")
    write(native, "[site]\nid = \"runtime.example.com\"\n[site.http]\nproxy_listen_addr = \"127.0.0.1:8789\"\ntrusted_proxies = [\"127.0.0.1\"]\nenable_proxy_socket = false\n")
    start()
    site.succeed("chobits status --json | jq -e '.healthy'")
    site.succeed("pid=$(systemctl show -p MainPID --value chobits); "
                 "cd /proc/$pid/root/run/credentials/chobits.service && "
                 "test \"$(ls -A)\" = worker-token && cmp worker-token " + cred)
    assert proxy_status() == "200"

    # 2. Empty trusted_proxies list denies all requests on the TCP proxy listener (403); chobits status sees gate active.
    write(native, "[site]\nid = \"runtime.example.com\"\n[site.http]\nproxy_listen_addr = \"127.0.0.1:8789\"\ntrusted_proxies = []\nenable_proxy_socket = false\n")
    start()
    assert proxy_status() == "403"
    site.succeed("chobits status --json | jq -e '.healthy'")

    # 3. Malformed configuration stops startup cleanly.
    write(native, "invalid [\n")
    site.fail("chobits status --json")
    site.succeed("systemctl restart chobits")
    site.wait_until_fails("systemctl is-active chobits")
    assert site.succeed("systemctl is-failed chobits || true").strip() == "failed"

    # 4. An explicit CHOBITS_CONFIG_FILE in /etc/chobits/chobits.env works without a named credential.
    site.succeed("rm " + cred + " " + native)
    write(base + "/other.json", json.dumps({"site": {"domain": "runtime.example.com", "http": {"listen_addr": "127.0.0.1:18877"}}}))
    write(base + "/chobits.env", "CHOBITS_CONFIG_FILE=/etc/chobits/other.json\nCHOBITS_WORKER_TOKEN=dummy-env\n")
    site.succeed("chmod 0600 " + base + "/chobits.env")
    site.succeed("systemctl reset-failed chobits; systemctl start chobits")
    site.wait_until_succeeds("curl -fsS http://127.0.0.1:18877/readyz", timeout=30)
    site.succeed("chobits status --json | jq -e '.healthy'")
  '';
}
