# Offline NixOS VM integration test exercising the documented example OIDC/WebAuthn
# ingress workload (`docs/auth-kanidm.md`) using standard nixpkgs modules:
#   - `services.kanidm` (declarative `provision` of `chobits_users`, `alice`, and OAuth2 client)
#   - `services.oauth2-proxy` (`forward_auth` OIDC relying party)
#   - `services.caddy` (TLS termination, `request_header -x-auth-*` anti-spoofing, Unix socket proxy)
#   - `nixosModules.chobits` (Unix proxy socket vs. TCP worker listener isolation + `chobits status`)
#   - Pebble ACME server + `lego` DNS-01 certificate issuance + Chromium CDP virtual WebAuthn passkey login
{ pkgs, chobitsModule }:

let
  inherit (pkgs) lib;
  domain = "chobits.example.test";
  idpDomain = "id.example.test";
  kanidmIssuer = "https://${idpDomain}/oauth2/openid/chobits";

  oauth2ClientSecret = "chobits-test-oauth2-client-secret-0123456789abcdef";
  oauth2CookieSecret = "0123456789abcdef0123456789abcdef";
  idmAdminPassword = "chobits-test-idm-admin-password-0123456789";

  dnsHook = pkgs.writeShellScript "chobits-pebble-dns-hook" ''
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

  createResetUrlScript = pkgs.writeText "kanidm-create-reset-url.py" ''
    import json
    import ssl
    import sys
    import urllib.request

    idp_url = "https://127.0.0.1:8443"
    idm_pw = sys.argv[1]
    person = sys.argv[2]

    ctx = ssl.create_default_context()
    ctx.check_hostname = False
    ctx.verify_mode = ssl.CERT_NONE

    def req(method, path, payload=None, headers=None):
        hdrs = {"Accept": "application/json"}
        if headers:
            hdrs.update(headers)
        data = None
        if payload is not None:
            data = json.dumps(payload).encode("utf-8")
            hdrs["Content-Type"] = "application/json"
        r = urllib.request.Request(idp_url + path, data=data, headers=hdrs, method=method)
        with urllib.request.urlopen(r, context=ctx, timeout=15) as resp:
            raw = resp.read().decode("utf-8")
            return resp.headers, (json.loads(raw) if raw.strip() else {})

    hdrs1, _ = req(
        "POST",
        "/v1/auth",
        {"step": {"init2": {"username": "idm_admin", "issue": "token", "privileged": True}}},
    )
    session_hdr = hdrs1.get("x-kanidm-auth-session-id")
    if not session_hdr:
        raise RuntimeError("Missing x-kanidm-auth-session-id header from /v1/auth init2")
    auth_hdrs = {"x-kanidm-auth-session-id": session_hdr}
    req(
        "POST",
        "/v1/auth",
        {"step": {"begin": "password"}},
        headers=auth_hdrs,
    )
    _, body2 = req(
        "POST",
        "/v1/auth",
        {"step": {"cred": {"password": idm_pw}}},
        headers=auth_hdrs,
    )
    bearer = body2.get("state", {}).get("success")
    if not bearer:
        raise RuntimeError(f"Kanidm idm_admin auth failed: {body2}")

    _, intent = req(
        "GET",
        f"/v1/person/{person}/_credential/_update_intent/600",
        headers={"Authorization": f"Bearer {bearer}"},
    )
    token = intent.get("token")
    if not token:
        raise RuntimeError(f"Missing credential reset token: {intent}")
    print(f"https://${idpDomain}/ui/reset?token={token}")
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

        # 2. Clear cookies and authenticate through Studio sign-in -> oauth2-proxy -> Kanidm -> Chobits
        try:
            context.clear_cookies()
            page.goto("https://${domain}/", wait_until="domcontentloaded", timeout=30000)
            sign_in = page.locator(".cb-sign-in")
            sign_in.wait_for(state="visible", timeout=20000)
            assert "{}" not in (sign_in.inner_text() or ""), sign_in.inner_text()
            sign_in.locator("a[href^='/oauth2/start']").first.click()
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

            # A new OIDC identity must onboard through the packaged Studio.
            bootstrap = "https://${domain}/api/v1/studio/bootstrap"
            first = context.request.get(bootstrap, max_redirects=0)
            assert first.status == 401, first.status
            assert first.json()["details"]["code"] == "unmapped_user"
            page.locator("#chobits-onboard-id").fill("alice")
            page.locator("#chobits-onboard-display").fill("Alice")
            with page.expect_response(lambda r: r.url.endswith("/api/v1/users/map") and r.request.method == "POST") as mapped:
                page.locator(".cb-auth-screen button[type=submit]").click()
            assert mapped.value.status == 200, mapped.value.status
            address = mapped.value.json()["address"]
            assert address.startswith("alice@test-site~"), address
            page.locator(".cb-auth-screen").wait_for(state="detached")
            for headers in [{}, {"X-Auth-Subject": "someone-else", "X-Auth-Issuer": "untrusted",
                                 "X-Auth-Request-User": "someone-else", "X-Chobits-Actor": "mallory@test-site"}]:
                response = context.request.get(bootstrap, headers=headers, max_redirects=0)
                assert response.status == 200, response.status
                assert response.json()["viewer"] == address, "Proxy changed the authenticated identity"

            # Persist through the real ingress, then require the rendered client to find the thread.
            created = context.request.post("https://${domain}/api/v1/threads", data={
                "title": "Passkey integration check", "body": "First authenticated post",
            })
            assert created.ok, created.status
            page.reload(wait_until="domcontentloaded")
            page.get_by_text("Passkey integration check", exact=True).first.wait_for(state="visible")

            # Verify topbar account menu opens on Activity Dashboard, signs out to Studio sign-in, and persists across refresh.
            page.locator("button.cb-header-viewer").click()
            sign_out_item = page.locator("[role='menuitem']").first
            sign_out_item.wait_for(state="visible", timeout=10000)
            sign_out_item.click()
            sign_in = page.locator(".cb-sign-in")
            sign_in.wait_for(state="visible", timeout=20000)
            assert "{}" not in (sign_in.inner_text() or ""), sign_in.inner_text()

            page.reload(wait_until="domcontentloaded")
            sign_in.wait_for(state="visible", timeout=20000)
            assert "{}" not in (sign_in.inner_text() or ""), sign_in.inner_text()
            after_sign_out = context.request.get(bootstrap, max_redirects=0)
            assert after_sign_out.status == 401, after_sign_out.status
        except Exception:
            dump_debug(page, "LOGIN_FAIL")
            raise
        finally:
            browser.close()
  '';
in
pkgs.testers.runNixOSTest {
  name = "chobits-stack-integration";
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
          dhcpcd.extraConfig = "nohook resolv.conf";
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
      let
        certDir = "/var/lib/acme-lego";
        appCrt = "${certDir}/certificates/${domain}.crt";
        appKey = "${certDir}/certificates/${domain}.key";
        idpCrt = "${certDir}/certificates/${idpDomain}.crt";
        idpKey = "${certDir}/certificates/${idpDomain}.key";
      in
      {
        imports = [
          chobitsModule
        ];

        virtualisation = {
          memorySize = 3072;
          cores = 2;
        };

        networking = {
          domain = "example.test";
          nameservers = lib.mkForce [ nodes.acme.networking.primaryIPAddress ];
          dhcpcd.extraConfig = "nohook resolv.conf";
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
          pkgs.lego
          pkgs.nssTools
          pkgs.openssl
          pkgs.util-linux
          (pkgs.python3.withPackages (p: [ p.playwright ]))
        ];

        systemd.tmpfiles.rules = [
          "d /etc/chobits 0755 root root -"
          "d /etc/chobits/credentials 0700 root root -"
          "d /etc/chobits/kanidm 0750 root kanidm -"
          "d ${certDir} 0750 root ${config.services.caddy.group} -"
        ];

        # Runtime secrets materialized outside /nix/store before services start.
        systemd.services.chobits-test-secrets = {
          description = "Materialize test credentials and Kanidm loopback TLS cert";
          wantedBy = [
            "kanidm.service"
            "chobits.service"
          ];
          before = [
            "kanidm.service"
            "chobits.service"
            "oauth2-proxy.service"
          ];
          serviceConfig = {
            Type = "oneshot";
            RemainAfterExit = true;
          };
          script = ''
            set -euo pipefail
            install -d -m 0700 /etc/chobits/credentials
            printf '%s' '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef' > /etc/chobits/credentials/worker-token
            chmod 0600 /etc/chobits/credentials/worker-token
            install -d -m 0750 -o root -g kanidm /etc/chobits/kanidm
            printf '%s' ${lib.escapeShellArg idmAdminPassword} > /etc/chobits/kanidm/idm-admin-password
            chmod 0600 /etc/chobits/kanidm/idm-admin-password
            chown kanidm:kanidm /etc/chobits/kanidm/idm-admin-password
            printf '%s' ${lib.escapeShellArg oauth2ClientSecret} > /etc/chobits/kanidm/oauth2-client-secret
            chmod 0600 /etc/chobits/kanidm/oauth2-client-secret
            chown kanidm:kanidm /etc/chobits/kanidm/oauth2-client-secret
            cat > /etc/chobits/credentials/oauth2-proxy.env <<'EOF'
OAUTH2_PROXY_CLIENT_SECRET=${oauth2ClientSecret}
OAUTH2_PROXY_COOKIE_SECRET=${oauth2CookieSecret}
EOF
            chmod 0600 /etc/chobits/credentials/oauth2-proxy.env

            if [ ! -f /etc/chobits/kanidm/loopback.crt ]; then
              ${lib.getExe pkgs.openssl} req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 \
                -days 3650 -nodes -subj "/CN=${idpDomain}" \
                -addext "subjectAltName=DNS:localhost,IP:127.0.0.1" \
                -keyout /etc/chobits/kanidm/loopback.key \
                -out /etc/chobits/kanidm/loopback.crt
              chmod 0644 /etc/chobits/kanidm/loopback.crt
              chmod 0640 /etc/chobits/kanidm/loopback.key
              chown root:kanidm /etc/chobits/kanidm/loopback.key
            fi
          '';
        };

        # 1. Standard nixpkgs Kanidm with declarative OAuth2 & passkey user provisioning
        services.kanidm = {
          package = pkgs.kanidmWithSecretProvisioning_1_12;
          server = {
            enable = true;
            settings = {
              domain = idpDomain;
              origin = "https://${idpDomain}";
              bindaddress = "127.0.0.1:8443";
              tls_chain = "/etc/chobits/kanidm/loopback.crt";
              tls_key = "/etc/chobits/kanidm/loopback.key";
            };
          };
          provision = {
            enable = true;
            idmAdminPasswordFile = "/etc/chobits/kanidm/idm-admin-password";
            groups.chobits_users = { };
            persons.alice = {
              displayName = "Alice";
              mailAddresses = [ "alice@example.test" ];
              groups = [ "chobits_users" ];
            };
            systems.oauth2.chobits = {
              displayName = "Chobits Studio";
              originUrl = "https://${domain}/oauth2/callback";
              originLanding = "https://${domain}/";
              basicSecretFile = "/etc/chobits/kanidm/oauth2-client-secret";
              scopeMaps.chobits_users = [
                "openid"
                "profile"
                "email"
              ];
            };
          };
        };

        # 2. Standard nixpkgs oauth2-proxy
        services.oauth2-proxy = {
          enable = true;
          provider = "oidc";
          oidcIssuerUrl = kanidmIssuer;
          clientID = "chobits";
          keyFile = "/etc/chobits/credentials/oauth2-proxy.env";
          httpAddress = "127.0.0.1:4180";
          reverseProxy = true;
          trustedProxyIP = [
            "127.0.0.1"
            "::1"
          ];
          setXauthrequest = true;
          email.domains = [ "*" ];
          scope = "openid profile email";
          cookie.secure = true;
          extraConfig = {
            code-challenge-method = "S256";
            cookie-samesite = "lax";
            skip-provider-button = true;
          };
        };

        # 3. Standard nixpkgs Caddy terminating TLS and proxying to Chobits Unix socket
        users.users.${config.services.caddy.user}.extraGroups = [
          config.services.chobits.authGatewayGroup
        ];

        services.caddy = {
          enable = true;
          globalConfig = ''
            auto_https off
          '';
          virtualHosts = {
            ${idpDomain}.extraConfig = ''
              tls ${idpCrt} ${idpKey}
              reverse_proxy https://127.0.0.1:8443 {
                transport http {
                  tls_insecure_skip_verify
                }
              }
            '';
            ${domain}.extraConfig = ''
              tls ${appCrt} ${appKey}
              request_header -x-chobits-*
              request_header -x-auth-*

              handle /oauth2/* {
                reverse_proxy 127.0.0.1:4180
              }

              @workspace path_regexp ^/api/v1/threads/[^/]+/(files(/.*)?|folders|files-rename|git/status)$
              handle @workspace {
                reverse_proxy 127.0.0.1:${toString config.services.chobits.aigis.ingressPort} {
                  header_up -Cookie
                  flush_interval -1
                }
              }

              @blobs path /api/v1/blobs /api/v1/blobs/*
              handle @blobs {
                reverse_proxy 127.0.0.1:${toString config.services.chobits.babylon.ingressPort} {
                  header_up -Cookie
                  flush_interval -1
                }
              }

              handle /api/* {
                forward_auth 127.0.0.1:4180 {
                  uri /oauth2/auth
                  copy_headers X-Auth-Request-User X-Auth-Request-Email
                }

                reverse_proxy unix/${config.services.chobits.authGatewaySocket} {
                  header_up X-Auth-Issuer "${kanidmIssuer}"
                  header_up X-Auth-Subject {http.request.header.X-Auth-Request-User}
                  flush_interval -1
                }
              }

              handle {
                reverse_proxy unix/${config.services.chobits.studioStaticSocket} {
                  header_up -Cookie
                  header_up -Authorization
                }
              }
            '';
          };
        };

        # 4. Decoupled Chobits application services (core + Babylon + Aigis)
        services.chobits = {
          enable = true;
          siteId = "test-site";
          workerTokenFile = "/etc/chobits/credentials/worker-token";
          babylon.publicOrigin = "https://${domain}";
          aigis.publicOrigin = "https://${domain}";
        };

        systemd.services = {
          # Defer Caddy and oauth2-proxy until Pebble issues DNS-01 certs.
          caddy.wantedBy = lib.mkForce [ ];
          oauth2-proxy = {
            wantedBy = lib.mkForce [ ];
            environment.SSL_CERT_FILE = "/run/pebble-root.pem";
          };
        };
      };
  };

  testScript = { nodes, ... }: ''
    start_all()

    acme.wait_for_unit("pebble.service")
    acme.wait_for_unit("pebble-challtestsrv.service")
    acme.wait_for_open_port(443, timeout=30)
    acme.wait_for_open_port(8055, timeout=30)

    site.wait_for_unit("multi-user.target")
    site.wait_for_unit("kanidm.service")
    site.wait_for_open_port(8443, timeout=30)
    site.wait_for_unit("chobits.service")
    site.wait_for_unit("babylon.service")
    site.wait_for_unit("aigis.service")
    site.wait_for_open_port(8787, timeout=30)
    site.wait_for_open_port(8790, timeout=30)
    site.wait_for_open_port(8791, timeout=30)

    # 1. Issue DNS-01 certificates via lego against Pebble for both domain and idpDomain.
    for host in ("${domain}", "${idpDomain}"):
        site.succeed(
            "LEGO_CA_CERTIFICATES='${nodes.acme.test-support.acme.caCert}' "
            "LEGO_DNS_PROPAGATION_DISABLE_ANS=true "
            "LEGO_DNS_PROPAGATION_DISABLE_RNS=true "
            "LEGO_DNS_PROPAGATION_WAIT=1s "
            "EXEC_PATH='${dnsHook}' "
            "EXEC_POLLING_INTERVAL=1 EXEC_PROPAGATION_TIMEOUT=10 EXEC_SEQUENCE_INTERVAL=1 "
            f"lego run --accept-tos --no-random-sleep --email admin@example.test "
            f"--path /var/lib/acme-lego --dns exec "
            f"--dns.resolvers '${nodes.acme.networking.primaryIPAddress}:53' "
            f"--server 'https://${nodes.acme.test-support.acme.caDomain}/dir' "
            f"--domains '{host}'"
        )
        site.succeed(
            f"chmod 0750 /var/lib/acme-lego /var/lib/acme-lego/certificates && "
            f"chgrp caddy /var/lib/acme-lego /var/lib/acme-lego/certificates && "
            f"chmod 0644 /var/lib/acme-lego/certificates/{host}.crt && "
            f"chmod 0640 /var/lib/acme-lego/certificates/{host}.key && "
            f"chgrp caddy /var/lib/acme-lego/certificates/{host}.key"
        )

    site.succeed("curl -sf https://acme.test:15000/roots/0 -o /run/pebble-root.pem && chmod 0644 /run/pebble-root.pem")

    # Pebble sets certificate NotBefore = time.Now() on `acme` without backdating, while
    # QEMU guests initialize their wall clocks independently from the 1s-resolution CMOS
    # RTC at boot (`acme` can be ~0.5-1s ahead of `site`). Wait until `site`'s own clock
    # reaches NotBefore for both issued chains before starting Caddy and oauth2-proxy.
    for host in ("${domain}", "${idpDomain}"):
        site.wait_until_succeeds(
            f"openssl verify -CAfile /run/pebble-root.pem "
            f"-untrusted /var/lib/acme-lego/certificates/{host}.crt "
            f"/var/lib/acme-lego/certificates/{host}.crt",
            timeout=15,
        )

    # 2. Start Caddy and oauth2-proxy against the declarative Kanidm OAuth2 client.
    site.succeed("systemctl start caddy.service")
    site.wait_for_open_port(443, timeout=30)
    assert site.succeed("curl -s --cacert /run/pebble-root.pem -o /dev/null -w '%{http_code}' https://${idpDomain}/status").strip() == "200"

    site.succeed("systemctl start oauth2-proxy.service")
    site.wait_for_unit("oauth2-proxy.service")
    site.wait_for_open_port(4180, timeout=30)
    assert site.succeed("curl -sf -o /dev/null -w '%{http_code}' http://127.0.0.1:4180/ping").strip() == "200"

    # 3. Verify `chobits status --json`, 3-service readiness, and listener isolation (TCP vs. Unix proxy socket).
    site.succeed("chobits status --json | jq -e '.healthy'")
    site.wait_until_succeeds(
        "curl -fsS http://127.0.0.1:8787/readyz | jq -e '.ready == true and .status == \"ready\" and .database == \"ok\" and .babylon == \"ok\" and .aigis == \"ok\"'",
        timeout=30,
    )
    assert site.succeed("curl -sf -o /dev/null -w '%{http_code}' http://127.0.0.1:8787/worker/v1/health").strip() == "200"
    tcp_studio = site.succeed("curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:8787/api/v1/studio/bootstrap").strip()
    assert tcp_studio == "404", f"Expected 404 on worker TCP listener, got {tcp_studio}"

    assert site.succeed("stat -c '%a %U:%G' /run/chobits/proxy").strip() == "2750 chobits:chobits-proxy"
    assert site.succeed("stat -c '%a' /run/chobits/proxy/http.sock").strip() == "660"
    assert site.succeed("stat -c '%a %U:%G' /run/chobits/studio").strip() == "2750 chobits:chobits-proxy"
    assert site.succeed("stat -c '%a' /run/chobits/studio/http.sock").strip() == "660"
    assert site.succeed("curl -sf --unix-socket /run/chobits/proxy/http.sock -o /dev/null -w '%{http_code}' http://localhost/api/v1/health").strip() == "200"
    assert site.succeed("curl -s --unix-socket /run/chobits/proxy/http.sock -o /dev/null -w '%{http_code}' http://localhost/").strip() == "404"

    # 4. Verify Studio SPA shell is served unauthenticated via studio_static while /api/* enforces forward_auth & anti-spoofing.
    unauth_root = site.succeed("curl -s --cacert /run/pebble-root.pem -w '\\n%{http_code}' https://${domain}/")
    root_body, unauth_code = unauth_root.rsplit("\n", 1)
    assert unauth_code.strip() == "200" and '<div id="root"></div>' in root_body, unauth_root[:300]
    spoof_headers = site.succeed(
        "curl -s -D - --cacert /run/pebble-root.pem -o /dev/null "
        "-H 'X-Auth-Issuer: ${kanidmIssuer}' "
        "-H 'X-Auth-Subject: test-admin' "
        "-H 'X-Chobits-Actor: alice@test-site' "
        "https://${domain}/api/v1/studio/bootstrap"
    )
    assert "401" in spoof_headers.splitlines()[0], spoof_headers

    # 5. Verify Chobits Unix-socket proxy auth contract directly.
    unmapped_resp = site.succeed(
        "curl -s --unix-socket /run/chobits/proxy/http.sock -w '\\n%{http_code}' "
        "-H 'X-Auth-Issuer: ${kanidmIssuer}' "
        "-H 'X-Auth-Subject: alice-sub' "
        "http://localhost/api/v1/studio/bootstrap"
    )
    body, code = unmapped_resp.rsplit("\n", 1)
    assert code.strip() == "401" and "unmapped_user" in body, unmapped_resp

    smuggle_code = site.succeed(
        "curl -s --unix-socket /run/chobits/proxy/http.sock -o /dev/null -w '%{http_code}' "
        "-H 'X-Chobits-Actor: spoof@test-site' "
        "http://localhost/api/v1/studio/bootstrap"
    ).strip()
    assert smuggle_code == "400", f"Expected 400 on legacy actor smuggling, got {smuggle_code}"

    # 6. Obtain credential reset link for provisioned `alice` and run Chromium CDP WebAuthn passkey login.
    site.succeed(
        "mkdir -p /root/.pki/nssdb && "
        "certutil -d sql:/root/.pki/nssdb -N --empty-password && "
        "certutil -d sql:/root/.pki/nssdb -A -t 'C,,' -n pebble -i /run/pebble-root.pem"
    )
    reset_url = site.succeed(
        "python3 ${createResetUrlScript} ${lib.escapeShellArg idmAdminPassword} alice"
    ).strip()
    assert reset_url.startswith("https://${idpDomain}/ui/reset?token="), reset_url
    site.succeed(f"HOME=/root NODE_EXTRA_CA_CERTS=/run/pebble-root.pem PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS=1 python3 ${webauthnScript} '{reset_url}'")
  '';
}
