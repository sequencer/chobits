# Example Workload: WebAuthn Authentication with Kanidm, oauth2-proxy, and Caddy (NixOS)

Chobits ships as a decoupled application server (`nixosModules.chobits` / `site-system-closure`) and worker fleet (`nixosModules.worker` / `worker-system-closure`). It does not bundle an opinionated ingress proxy or identity provider; instead, any OIDC-capable reverse proxy may sit in front of Chobits' human proxy listener.

This document provides a complete, CI-tested **example NixOS workload** composing standard `nixpkgs` modules (`services.kanidm`, `services.oauth2-proxy`, and `services.caddy`) with `services.chobits`.

```text
Browser (Face ID / YubiKey)
  └─HTTPS─► Caddy (TLS + header stripping + forward_auth)
              ├─subrequest─► oauth2-proxy ──OIDC──► Kanidm (passkey-only)
              └─unix socket─► /run/chobits/proxy/http.sock (X-Auth-Issuer, X-Auth-Subject)
```

- `chobits` listens on `/run/chobits/proxy/http.sock` (`2750 chobits:chobits-proxy`)—or an explicit TCP `proxyListenAddress` gated by `trustedProxies`—for human/Studio requests, and on `127.0.0.1:8787` strictly for workers (`CHOBITS_WORKER_TOKEN`) and per-turn `agent_token`s.
- No shared proxy bearer token is needed on the Unix socket because the kernel restricts socket access to `chobits-proxy`, and `bubblewrap` masks `/run/chobits` from agent turns.

---

## 1. Example NixOS Configuration (Single-Host Reference)

Replace `team.example.com`, `id.team.example.com`, secret file paths (managed via `sops-nix`, `agenix`, or `systemd` credentials), and the admin Kanidm UUID with your domain and user UUID.

```nix
{ config, pkgs, ... }:

let
  domain = "chobits.team.example.com";
  idpDomain = "id.team.example.com";
  kanidmIssuer = "https://${idpDomain}/oauth2/openid/chobits";
in
{
  # 1. Kanidm (passkey-first OIDC IdP using standard nixpkgs module)
  services.kanidm = {
    package = pkgs.kanidmWithSecretProvisioning_1_12;
    server = {
      enable = true;
      settings = {
        domain = idpDomain;
        origin = "https://${idpDomain}";
        bindaddress = "127.0.0.1:8443";
        # Internal loopback TLS cert (e.g. self-signed via `openssl req -x509`);
        # `loopback.key`, `idmAdminPasswordFile`, and `basicSecretFile` must be readable by user/group `kanidm`:
        tls_chain = "/etc/kanidm/loopback.crt";
        tls_key = "/etc/kanidm/loopback.key";
      };
    };

    provision = {
      enable = true;
      idmAdminPasswordFile = "/run/secrets/kanidm-idm-admin-password";
      groups.chobits_users = { };
      persons.alice = {
        displayName = "Alice";
        mailAddresses = [ "alice@team.example.com" ];
        groups = [ "chobits_users" ];
      };
      systems.oauth2.chobits = {
        displayName = "Chobits Studio";
        originUrl = "https://${domain}/oauth2/callback";
        originLanding = "https://${domain}/";
        basicSecretFile = "/run/secrets/kanidm-chobits-oauth2-secret";
        scopeMaps.chobits_users = [
          "openid"
          "profile"
          "email"
        ];
      };
    };
  };

  # Create invite/recovery links for Face ID + backup YubiKey enrollment:
  #   kanidm person credential create-reset-token alice

  # 2. oauth2-proxy (OIDC Relying Party + forward-auth endpoint)
  services.oauth2-proxy = {
    enable = true;
    provider = "oidc";
    oidcIssuerUrl = kanidmIssuer;
    clientID = "chobits";
    # Environment file with OAUTH2_PROXY_CLIENT_SECRET and OAUTH2_PROXY_COOKIE_SECRET:
    keyFile = "/run/secrets/oauth2-proxy.env";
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

  # 3. Caddy (TLS + header sanitization + forward_auth -> Chobits Unix socket)
  users.users.${config.services.caddy.user}.extraGroups = [
    config.services.chobits.proxyGroup
  ];

  services.caddy = {
    enable = true;
    virtualHosts.${idpDomain}.extraConfig = ''
      reverse_proxy https://127.0.0.1:8443 {
        transport http {
          tls_insecure_skip_verify
        }
      }
    '';

    virtualHosts.${domain}.extraConfig = ''
      # Never let clients spoof internal proxy/actor headers.
      request_header -x-chobits-*
      request_header -x-auth-*

      handle /oauth2/* {
        reverse_proxy 127.0.0.1:4180
      }

      handle {
        forward_auth 127.0.0.1:4180 {
          uri /oauth2/auth
          copy_headers X-Auth-Request-User X-Auth-Request-Email
          @unauthorized status 401
          handle_response @unauthorized {
            redir * /oauth2/start?rd={uri}
          }
        }

        reverse_proxy unix/${config.services.chobits.proxySocket} {
          header_up X-Auth-Issuer "${kanidmIssuer}"
          header_up X-Auth-Subject {http.request.header.X-Auth-Request-User}
          flush_interval -1
        }
      }
    '';
  };

  # 4. Decoupled Chobits site server
  services.chobits = {
    enable = true;
    siteId = "team-a";
    workerTokenFile = "/run/secrets/chobits-worker-token";
    studioDist = "${pkgs.chobits-studio}/share/chobits/studio";
    # Replace <kanidm-sub-uuid> with Alice's OIDC `sub` UUID from Kanidm:
    extraEnvironment.CHOBITS_SITE_ADMINS = "oidc:${kanidmIssuer}|<kanidm-sub-uuid>";
  };
}
```

---

## 2. Connecting to an Existing Remote Kanidm IdP or `systemd-nspawn` Site Container

- **Central / Remote Kanidm IdP:** Skip `services.kanidm` and the `${idpDomain}` Caddy virtual host on the Chobits node. Register a dedicated OAuth2 client (for example `chobits-canary`) on your central Kanidm server and point `services.oauth2-proxy.oidcIssuerUrl` and Caddy's `X-Auth-Issuer` header at `https://id.team.example.com/oauth2/openid/chobits-canary`.
- **Proxying into a `systemd-nspawn` Site Container:** If Caddy runs on the host (or in a separate ingress container) and `chobits` runs inside `site-system-closure`, either bind-mount `/run/chobits/proxy` into Caddy's mount namespace or enable the dedicated TCP proxy listener in `/etc/chobits/config.toml` inside the site container:

```toml
[site]
id = "team-a"
admins = ["oidc:https://id.team.example.com/oauth2/openid/chobits|<kanidm-sub-uuid>"]

[site.http]
listen_addr = "0.0.0.0:8787"
enable_proxy_socket = false
proxy_listen_addr = "10.233.1.2:8789"
trusted_proxies = ["10.233.1.1/32"]
```

Verify readiness inside the site container with `chobits status --json`.

---

## 3. Migrating a Local Development `local-owner` Database to OIDC

If you are moving a local development `site.db` (`local` / `local-owner`) behind OIDC and want to keep ownership of existing projects, threads, and agents:

1. Stop `chobits`.
2. Back up `<state_dir>/site.db`.
3. Rebind the `local-owner` row in `fed_users` to your OIDC `(issuer, subject)`:

```sh
sqlite3 /var/lib/chobits/site.db <<'SQL'
UPDATE fed_users
SET issuer = 'https://id.team.example.com/oauth2/openid/chobits',
    subject = '<kanidm-sub-uuid>'
WHERE issuer = 'local' AND subject = 'local-owner';
SQL
```

4. Add `"oidc:https://id.team.example.com/oauth2/openid/chobits|<kanidm-sub-uuid>"` to `site.admins` / `CHOBITS_SITE_ADMINS` and start `chobits`.
