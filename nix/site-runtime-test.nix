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
    stack = base + "/stack.toml"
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

    # Dummy credentials only. The service must receive exactly the worker token.
    site.succeed("mkdir -p /run/credstore")
    write(cred, "dummy-worker")
    write(base + "/credentials/dns-token", "dummy-dns")
    write(base + "/credentials/oauth2-proxy.env", "dummy-oauth")
    write(stack, "invalid [")
    write(native, "[site.http]\nproxy_listen_addr = \"127.0.0.1:8789\"\ntrusted_proxies = [\"127.0.0.1\"]\nenable_proxy_socket = false\n")
    start()
    site.succeed("chobitsctl status --json | jq -e '.healthy'")
    site.succeed("test ! -e /etc/chobits/generated/chobits.json")
    site.succeed("pid=$(systemctl show -p MainPID --value chobits); "
                 "cd /proc/$pid/root/run/credentials/chobits.service && "
                 "test \"$(ls -A)\" = worker-token && cmp worker-token " + cred)
    assert proxy_status() == "200"

    # A stack change must replace the active list even when the new list is empty.
    site.succeed("rm " + native)
    config = 'mode = "app"\n[site]\nenable_proxy_socket = false\nproxy_listen_addr = "127.0.0.1:8789"\n'
    write(stack, config + 'trusted_proxies = ["127.0.0.1"]\n')
    start()
    assert proxy_status() == "200"
    write(stack, config + "trusted_proxies = []\n")
    start()
    assert proxy_status() == "403"
    write(stack, 'mode = "app"\n[site]\nenable_proxy_socket = false\n')
    site.fail("systemctl restart chobits")
    site.fail("systemctl is-active chobits")

    # An explicit native configuration works without a named credential.
    site.succeed("rm " + cred)
    write(base + "/other.json", json.dumps({"site": {"http": {"listen_addr": "127.0.0.1:18877"}}}))
    write(base + "/chobits.env", "CHOBITS_CONFIG_FILE=/etc/chobits/other.json\nCHOBITS_WORKER_TOKEN=dummy-env\n")
    site.succeed("systemctl reset-failed chobits; systemctl start chobits")
    site.wait_until_succeeds("curl -fsS http://127.0.0.1:18877/readyz", timeout=30)
    site.succeed("chobitsctl status --json | jq -e '.healthy'")
  '';
}
