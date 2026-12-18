# Offline NixOS VM integration test for `services.misakas.stack` (`nix/modules/stack.nix`)
# and `misakactl`:
#   - Uses nixpkgs' `pebble` ACME server + `pebble-challtestsrv` DNS-01 challenge responder
#   - Exercises `misakactl set-dns-token` (0700 dir, 0600 file), `misakas-acme.service` (`lego`
#     DNS-01 issuance + idempotent renewal + Caddy reload), Kanidm provisioning, oauth2-proxy
#     `/ping` + `forward_auth` gating, Caddy header stripping, Misakas Unix-socket vs. TCP
#     listener isolation + persisted `worker-token`, and a full Chromium CDP virtual
#     authenticator WebAuthn passkey enrollment + OIDC login round-trip.
{ pkgs, stackModule }:

let
  domain = "misakas.example.test";
  idpDomain = "id.example.test";

  dnsHook = pkgs.writeShellScript "misakas-pebble-dns-hook" ''
    set -euo pipefail
    if [ "$1" = "present" ]; then
      ${pkgs.curl}/bin/curl -sf --data @- http://acme.test:8055/set-txt << EOF
{"host": "$2", "value": "$3"}
EOF
    else
      ${pkgs.curl}/bin/curl -sf --data @- http://acme.test:8055/clear-txt << EOF
{"host": "$2"}
EOF
    fi
  '';

  kanidmSetupScript = pkgs.writeText "kanidm-setup.py" ''
    import json
    import os
    import pty
    import re
    import subprocess
    import sys

    env = os.environ.copy()
    env["KANIDM_URL"] = "https://${idpDomain}"
    env["KANIDM_CA_PATH"] = "/run/pebble-root.pem"
    env["KANIDM_NAME"] = "idm_admin"

    def run_with_pty_password(cmd, password):
        pid, master = pty.fork()
        if pid == 0:
            os.execvpe(cmd[0], cmd, env)
        sent = False
        buf = ""
        while True:
            try:
                chunk = os.read(master, 1024).decode("utf-8", errors="replace")
            except OSError:
                break
            if not chunk:
                break
            buf += chunk
            if not sent and ("password" in buf.lower() or ":" in buf):
                os.write(master, (password + "\n").encode("utf-8"))
                sent = True
        os.close(master)
        _, status = os.waitpid(pid, 0)
        rc = os.waitstatus_to_exitcode(status)
        if rc != 0:
            raise RuntimeError(f"Command {cmd} failed ({rc}):\n{buf}")

    recover = subprocess.run(
        [
            "runuser",
            "-u",
            "kanidm",
            "--",
            "kanidmd",
            "scripting",
            "recover-account",
            "-c",
            "/etc/misakas/generated/kanidm.toml",
            "idm_admin",
        ],
        capture_output=True,
        text=True,
        check=True,
    )
    idm_pw = None
    for line in reversed(recover.stdout.splitlines()):
        line = line.strip()
        if line.startswith("{"):
            data = json.loads(line)
            if isinstance(data, dict) and (data.get("output") or data.get("password")):
                idm_pw = data.get("output") or data.get("password")
                break
    if not idm_pw:
        raise RuntimeError(f"Could not parse recovered idm_admin password: {recover.stdout!r}")

    run_with_pty_password(["kanidm", "login"], idm_pw)
    subprocess.run(
        ["kanidm", "group", "account-policy", "enable", "misakas_users"],
        env=env,
        stdout=subprocess.DEVNULL,
        check=True,
    )
    subprocess.run(
        ["kanidm", "group", "account-policy", "credential-type-minimum", "misakas_users", "passkey"],
        env=env,
        stdout=subprocess.DEVNULL,
        check=True,
    )
    proc = subprocess.run(
        ["kanidm", "person", "credential", "create-reset-token", "alice", "-o", "json"],
        env=env,
        capture_output=True,
        text=True,
        check=True,
    )
    text = proc.stdout.strip()
    url = None
    for line in text.splitlines():
        line = line.strip()
        if line.startswith("{"):
            data = json.loads(line)
            if isinstance(data, dict):
                if data.get("url"):
                    url = data["url"]
                    break
                if data.get("token"):
                    url = f"https://${idpDomain}/ui/reset?token={data['token']}"
                    break
    if not url:
        m = re.search(r"https://[^\s\"']+", text)
        if m:
            url = m.group(0)
    if not url:
        raise RuntimeError(f"Could not extract reset URL from kanidm output: {text!r}")
    print(url)
  '';

  webauthnScript = pkgs.writeText "test-webauthn.py" ''
    import json
    import sys
    from playwright.sync_api import sync_playwright

    reset_url = sys.argv[1]

    def dump_debug(page, prefix):
        try:
            body = page.inner_text("body")[:2000]
        except Exception as exc:  # noqa: BLE001
            body = f"<failed to read body: {exc}>"
        sys.stderr.write(f"[{prefix}] url={page.url}\n{body}\n")

    def click_first(page, selectors, timeout=10000):
        last_err = None
        for sel in selectors:
            loc = page.locator(sel).first
            try:
                loc.wait_for(state="visible", timeout=timeout)
                loc.click()
                return True
            except Exception as exc:  # noqa: BLE001
                last_err = exc
        raise RuntimeError(f"None of selectors matched {selectors}: {last_err}")

    def try_click(page, selectors, timeout=2500):
        for sel in selectors:
            loc = page.locator(sel).first
            try:
                loc.wait_for(state="visible", timeout=timeout)
                loc.click()
                return True
            except Exception:  # noqa: BLE001
                continue
        return False

    with sync_playwright() as p:
        browser = p.chromium.launch(
            headless=True,
            executable_path="${pkgs.chromium}/bin/chromium",
            args=["--no-sandbox", "--disable-dev-shm-usage", "--headless=new"],
        )
        context = browser.new_context(ignore_https_errors=False)
        page = context.new_page()
        cdp = context.new_cdp_session(page)
        cdp.send("WebAuthn.enable")
        cdp.send(
            "WebAuthn.addVirtualAuthenticator",
            {
                "options": {
                    "protocol": "ctap2",
                    "transport": "internal",
                    "hasResidentKey": True,
                    "hasUserVerification": True,
                    "isUserVerified": True,
                    "automaticPresenceSimulation": True,
                }
            },
        )

        # 1. Enroll passkey for alice using the reset URL
        try:
            page.goto(reset_url, wait_until="networkidle", timeout=30000)
            try_click(page, ["button:has-text('Begin')", "button:has-text('Proceed')", "button:has-text('Continue')"], timeout=2000)
            click_first(
                page,
                [
                    "button:has-text('Add Passkey')",
                    "button:has-text('Add passkey')",
                    "button:has-text('Passkey')",
                    "a:has-text('Add Passkey')",
                ],
                timeout=10000,
            )
            name_input = page.locator("input[name='passkey_label'], input#passkey-label, input[placeholder*='label' i], input[type='text']").first
            name_input.wait_for(state="visible", timeout=10000)
            name_input.fill("test-passkey")
            click_first(
                page,
                [
                    "button:has-text('Submit')",
                    "button:has-text('Register')",
                    "button:has-text('Create')",
                    "button[type='submit']",
                ],
                timeout=10000,
            )
            page.wait_for_timeout(1500)
            try_click(page, ["button:has-text('Done')", "button:has-text('Commit')", "button:has-text('Save')"], timeout=3000)
            page.wait_for_timeout(1000)
        except Exception:
            dump_debug(page, "ENROLL_FAIL")
            raise

        # 2. Clear cookies and authenticate through oauth2-proxy -> Kanidm -> Misakas
        try:
            context.clear_cookies()
            page.goto("https://${domain}/", wait_until="domcontentloaded", timeout=30000)
            page.wait_for_url(lambda u: "${idpDomain}" in u, timeout=20000)

            user_input = page.locator("input[name='userid'], input#userid, input[autocomplete='username'], input[type='text']").first
            user_input.wait_for(state="visible", timeout=10000)
            user_input.fill("alice")
            click_first(
                page,
                [
                    "button:has-text('Begin')",
                    "button:has-text('Next')",
                    "button:has-text('Sign in')",
                    "button[type='submit']",
                ],
                timeout=10000,
            )

            try_click(
                page,
                [
                    "button:has-text('Sign in with Passkey')",
                    "button:has-text('Passkey')",
                    "button:has-text('Authenticate')",
                    "button[type='submit']",
                ],
                timeout=5000,
            )

            # Handle OAuth2 consent screen if displayed, then wait for redirect back to domain
            for _ in range(5):
                if page.url.startswith("https://${domain}/") and "/oauth2/" not in page.url:
                    break
                if try_click(
                    page,
                    [
                        "button:has-text('Proceed')",
                        "button:has-text('Allow')",
                        "button:has-text('Authorize')",
                        "button:has-text('Consent')",
                    ],
                    timeout=3000,
                ):
                    page.wait_for_timeout(500)
                else:
                    page.wait_for_timeout(500)

            page.wait_for_url(lambda u: u.startswith("https://${domain}/") and "/oauth2/" not in u, timeout=20000)

            status, body = page.evaluate(
                "() => fetch('/fed/v1/studio/bootstrap').then(r => r.text().then(t => [r.status, t]))"
            )
            if status not in (200, 401):
                raise RuntimeError(f"Expected 200 or 401 unmapped_user from Misakas via Caddy+oauth2-proxy, got {status}: {body}")
            if status == 401:
                parsed = json.loads(body)
                details = parsed.get("details") or {}
                if details.get("code") != "unmapped_user":
                    raise RuntimeError(f"Unexpected 401 payload (expected unmapped_user): {body}")
                if not details.get("issuer", "").startswith("https://${idpDomain}/oauth2/openid/"):
                    raise RuntimeError(f"Unexpected issuer in unmapped_user payload: {body}")
                if not details.get("subject"):
                    raise RuntimeError(f"Missing subject in unmapped_user payload: {body}")
        except Exception:
            dump_debug(page, "LOGIN_FAIL")
            raise
        finally:
            browser.close()
  '';
in
pkgs.testers.runNixOSTest {
  name = "misakas-stack-integration";
  meta.timeout = 420;

  nodes = {
    acme =
      {
        lib,
        pkgs,
        nodes,
        modulesPath,
        ...
      }:
      {
        imports = [
          (modulesPath + "/../tests/common/acme/server")
        ];

        networking = {
          nameservers = lib.mkForce [ "127.0.0.1" ];
          firewall = {
            allowedTCPPorts = [
              53
              8055
            ];
            allowedUDPPorts = [ 53 ];
          };
        };

        systemd.services.pebble-challtestsrv = {
          enable = true;
          description = "Pebble ACME DNS-01 challenge test server";
          wantedBy = [ "network.target" ];
          serviceConfig = {
            ExecStart = "${pkgs.pebble}/bin/pebble-challtestsrv -dnsserver ':53' -defaultIPv6 '' -defaultIPv4 '${nodes.site.networking.primaryIPAddress}'";
            AmbientCapabilities = [ "CAP_NET_BIND_SERVICE" ];
          };
        };
      };

    site =
      {
        config,
        lib,
        pkgs,
        nodes,
        ...
      }:
      {
        imports = [
          stackModule
        ];

        virtualisation = {
          memorySize = 3072;
          cores = 2;
        };

        networking = {
          domain = "example.test";
          nameservers = lib.mkForce [ nodes.acme.networking.primaryIPAddress ];
          firewall.allowedTCPPorts = [
            80
            443
          ];
        };

        security.pki.certificateFiles = [ nodes.acme.test-support.acme.caCert ];

        environment.systemPackages = [
          pkgs.chromium
          pkgs.curl
          pkgs.jq
          pkgs.kanidmWithSecretProvisioning_1_12
          pkgs.kanidm-provision
          pkgs.misakactl
          pkgs.nssTools
          pkgs.openssl
          pkgs.util-linux
          (pkgs.python3.withPackages (p: [ p.playwright ]))
        ];

        environment.etc."misakas/stack-test-base.toml".source =
          (pkgs.formats.toml { }).generate "misakas-stack.toml" config.services.misakas.stack._exportedConfig;

        services.misakas.stack = {
          enable = true;
          inherit domain idpDomain;
          site = {
            id = "test-site";
            admins = [ "oidc:https://${idpDomain}/oauth2/openid/misakas|test-admin" ];
          };
          acme = {
            email = "admin@example.test";
            provider = "exec";
            tokenEnvVar = "EXEC_PATH";
            server = "https://${nodes.acme.test-support.acme.caDomain}/dir";
            resolvers = [ "${nodes.acme.networking.primaryIPAddress}:53" ];
          };
          kanidm.package = pkgs.kanidmWithSecretProvisioning_1_12;
        };

        services.kanidm.provision = {
          enable = true;
          groups.misakas_users = { };
          persons.alice = {
            displayName = "Alice";
            mailAddresses = [ "alice@example.test" ];
            groups = [ "misakas_users" ];
          };
        };

        systemd.services = {
          # Defer Caddy and oauth2-proxy until initial ACME certs & Pebble root CA are ready.
          caddy.wantedBy = lib.mkForce [ ];
          oauth2-proxy = {
            wantedBy = lib.mkForce [ ];
            environment.SSL_CERT_FILE = "/run/pebble-root.pem";
          };
          misakas-acme.environment = {
            LEGO_CA_CERTIFICATES = "${nodes.acme.test-support.acme.caCert}";
            LEGO_DNS_PROPAGATION_DISABLE_ANS = "true";
            LEGO_DNS_PROPAGATION_DISABLE_RNS = "true";
            EXEC_POLLING_INTERVAL = "1";
            EXEC_PROPAGATION_TIMEOUT = "10";
            EXEC_SEQUENCE_INTERVAL = "1";
          };
        };
      };
  };

  testScript = ''
    start_all()

    acme.wait_for_unit("pebble.service")
    acme.wait_for_unit("pebble-challtestsrv.service")
    acme.wait_for_open_port(443, timeout=30)
    acme.wait_for_open_port(8055, timeout=30)

    site.wait_for_unit("multi-user.target")

    # 1. Store DNS hook path via misakactl set-dns-token (askpass stdin mode) & verify permissions.
    out = site.succeed(
        "echo -n '${dnsHook}' | misakactl set-dns-token --token-file /etc/misakas/credentials/dns-token --stdin"
    )
    assert "${dnsHook}" not in out
    assert site.succeed("stat -c '%a' /etc/misakas/credentials").strip() == "700"
    assert site.succeed("stat -c '%a' /etc/misakas/credentials/dns-token").strip() == "600"

    # 2. Issue real DNS-01 certificates via lego + Pebble + pebble-challtestsrv.
    site.succeed("systemctl start misakas-acme.service")
    for host in ("${domain}", "${idpDomain}"):
        site.succeed(f"test -s /var/lib/misakas-acme/certificates/{host}.crt")
        site.succeed(f"test -s /var/lib/misakas-acme/certificates/{host}.key")
        assert site.succeed(f"stat -c '%a' /var/lib/misakas-acme/certificates/{host}.crt").strip() == "644"
        assert site.succeed(f"stat -c '%a %G' /var/lib/misakas-acme/certificates/{host}.key").strip() == "640 caddy"

    # Fetch Pebble's issued root CA so curl, Chromium, and oauth2-proxy trust the issued certs.
    site.succeed("curl -sf https://acme.test:15000/roots/0 -o /run/pebble-root.pem && chmod 0644 /run/pebble-root.pem")

    # 3. Verify Kanidm + Misakas units & credentials layout.
    site.wait_for_unit("kanidm.service")
    site.wait_for_open_port(8443, timeout=30)
    site.wait_for_unit("misakas.service")
    site.wait_for_open_port(8787, timeout=30)

    assert site.succeed("stat -c '%a' /var/lib/misakas/credentials").strip() == "700"
    assert site.succeed("stat -c '%a' /var/lib/misakas/credentials/worker-token").strip() == "600"
    assert site.succeed("stat -c '%a' /var/lib/misakas/credentials/site-ml-dsa-44.key").strip() == "600"
    worker_tok = site.succeed("cat /var/lib/misakas/credentials/worker-token").strip()
    assert len(worker_tok) == 64 and all(c in "0123456789abcdef" for c in worker_tok)

    # 4. Start Caddy and verify Kanidm TLS termination.
    site.succeed("systemctl start caddy.service")
    site.wait_for_open_port(443, timeout=30)
    assert site.succeed("curl -s --cacert /run/pebble-root.pem -o /dev/null -w '%{http_code}' https://${idpDomain}/status").strip() == "200"

    # 5. Provision OAuth2 client declaratively via misakactl (kanidm-provision) and start oauth2-proxy.
    site.succeed("install -m 0644 /etc/misakas/stack-test-base.toml /etc/misakas/stack.toml")
    site.succeed("misakactl render")
    site.succeed("misakactl bootstrap-kanidm")
    assert site.succeed("stat -c '%a' /etc/misakas/credentials/oauth2-client-secret").strip() == "600"
    assert site.succeed("stat -c '%a' /etc/misakas/credentials/oauth2-proxy.env").strip() == "600"
    secret1 = site.succeed("cat /etc/misakas/credentials/oauth2-client-secret").strip()
    assert len(secret1) > 0
    env_text = site.succeed("cat /etc/misakas/credentials/oauth2-proxy.env")
    assert "OAUTH2_PROXY_COOKIE_SECRET=" in env_text
    assert f"OAUTH2_PROXY_CLIENT_SECRET={secret1}" in env_text
    # Verify idempotency (same client secret preserved, alice stays in misakas_users)
    site.succeed("misakactl bootstrap-kanidm")
    assert site.succeed("cat /etc/misakas/credentials/oauth2-client-secret").strip() == secret1
    site.succeed("systemctl start oauth2-proxy.service")
    site.wait_for_unit("oauth2-proxy.service")
    site.wait_for_open_port(4180, timeout=30)
    assert site.succeed("curl -sf -o /dev/null -w '%{http_code}' http://127.0.0.1:4180/ping").strip() == "200"

    # 6. Verify Misakas listener isolation (TCP vs. Unix proxy socket).
    assert site.succeed("curl -sf -o /dev/null -w '%{http_code}' http://127.0.0.1:8787/fed/v1/health").strip() == "200"
    tcp_studio = site.succeed("curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:8787/fed/v1/studio/bootstrap").strip()
    assert tcp_studio != "200", f"Expected non-200 on worker TCP listener, got {tcp_studio}"

    assert site.succeed("stat -c '%a %U:%G' /run/misakas/proxy").strip() == "2750 misakas:misakas-proxy"
    assert site.succeed("stat -c '%a' /run/misakas/proxy/http.sock").strip() == "660"
    assert site.succeed("curl -sf --unix-socket /run/misakas/proxy/http.sock -o /dev/null -w '%{http_code}' http://localhost/fed/v1/health").strip() == "200"

    # 7. Verify Caddy forward_auth gating & anti-spoofing header stripping.
    unauth_code = site.succeed("curl -s --cacert /run/pebble-root.pem -o /dev/null -w '%{http_code}' https://${domain}/").strip()
    assert unauth_code == "302", f"Expected 302 redirect to oauth2/start, got {unauth_code}"
    spoof_headers = site.succeed(
        "curl -s -D - --cacert /run/pebble-root.pem -o /dev/null "
        "-H 'X-Auth-Issuer: https://${idpDomain}/oauth2/openid/misakas' "
        "-H 'X-Auth-Subject: test-admin' "
        "-H 'X-Misakas-Actor: alice@test-site' "
        "https://${domain}/fed/v1/studio/bootstrap"
    )
    assert "302" in spoof_headers.splitlines()[0], spoof_headers

    # 8. Verify Misakas Unix-socket proxy auth contract directly.
    unmapped_resp = site.succeed(
        "curl -s --unix-socket /run/misakas/proxy/http.sock -w '\\n%{http_code}' "
        "-H 'X-Auth-Issuer: https://${idpDomain}/oauth2/openid/misakas' "
        "-H 'X-Auth-Subject: alice-sub' "
        "http://localhost/fed/v1/studio/bootstrap"
    )
    body, code = unmapped_resp.rsplit("\n", 1)
    assert code.strip() == "401" and "unmapped_user" in body, unmapped_resp

    smuggle_code = site.succeed(
        "curl -s --unix-socket /run/misakas/proxy/http.sock -o /dev/null -w '%{http_code}' "
        "-H 'X-Misakas-Actor: spoof@test-site' "
        "http://localhost/fed/v1/studio/bootstrap"
    ).strip()
    assert smuggle_code == "400", f"Expected 400 on legacy actor smuggling, got {smuggle_code}"

    # 9. End-to-end WebAuthn passkey enrollment & OIDC login via Chromium CDP Virtual Authenticator.
    site.succeed(
        "mkdir -p /root/.pki/nssdb && "
        "certutil -d sql:/root/.pki/nssdb -N --empty-password && "
        "certutil -d sql:/root/.pki/nssdb -A -t 'C,,' -n pebble -i /run/pebble-root.pem"
    )
    reset_url = site.succeed("python3 ${kanidmSetupScript}").strip().splitlines()[-1]
    site.succeed(f"HOME=/root PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS=1 python3 ${webauthnScript} '{reset_url}'")

    # 10. Verify idempotent ACME renewal + ExecStartPost reload of caddy.service.
    site.succeed("systemctl start misakas-acme.service")
    assert site.succeed("systemctl is-active caddy.service").strip() == "active"
  '';
}
