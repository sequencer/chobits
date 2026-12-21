# WebAuthn Authentication with Kanidm, oauth2-proxy, and Caddy (NixOS)

Chobits delegates human login and passkey management (iPhone Face ID, YubiKey) to an external OIDC
Identity Provider behind a reverse auth proxy on a Unix domain socket:

```text
Browser (Face ID / YubiKey)
  └─HTTPS─► Caddy (TLS + header stripping + forward_auth)
              ├─subrequest─► oauth2-proxy ──OIDC──► Kanidm (passkey-only)
              └─unix socket─► /run/chobits/proxy/http.sock (x-auth-issuer, x-auth-subject)
```

- `chobits` listens on `/run/chobits/proxy/http.sock` (`2750 chobits:chobits-proxy`) for human/Studio
  requests and `127.0.0.1:8787` strictly for workers (`CHOBITS_WORKER_TOKEN`) and per-turn `agent_token`s.
- No shared `CHOBITS_AUTH_PROXY_TOKEN` is needed on the Unix socket because the kernel restricts socket
  access to `chobits-proxy`, and `bubblewrap` masks `/run/chobits` from agent turns.

---

## 1. NixOS Reference Configuration

Replace `team.example.com`, `id.team.example.com`, and the admin Kanidm UUID with your domain and user UUID.

```nix
{ config, pkgs, ... }:

let
  domain = "chobits.team.example.com";
  idpDomain = "id.team.example.com";
  kanidmIssuer = "https://${idpDomain}/oauth2/openid/chobits";
in
{
  # 1. Kanidm (passkey-first OIDC IdP)
  services.kanidm = {
    enableServer = true;
    serverSettings = {
      domain = idpDomain;
      origin = "https://${idpDomain}";
      bindaddress = "127.0.0.1:8443";
      # Terminate TLS at Caddy, or configure Kanidm TLS certs directly.
    };

    enableClient = false;
    provision = {
      enable = true;
      groups.chobits_users = { };
      persons.alice = {
        displayName = "Alice";
        mail = "alice@team.example.com";
        groups = [ "chobits_users" ];
      };
      systems.oauth2.chobits = {
        displayName = "Chobits Studio";
        originUrl = "https://${domain}/oauth2/callback";
        originLanding = "https://${domain}/";
        scopeMaps.chobits_users = [ "openid" "profile" "email" ];
        # Obtain the generated secret with `kanidm system oauth2 show-basic-secret chobits`
        # or configure basicSecretFile from sops-nix/agenix.
      };
    };
  };

  # Enforce passkey-only login in Kanidm (run once as idm_admin or automate):
  #   kanidm group account-policy enable chobits_users
  #   kanidm group account-policy credential-type-minimum chobits_users passkey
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
    httpAddress = "http://127.0.0.1:4180";
    reverseProxy = true;
    setXauthrequest = true;
    email.domains = [ "*" ];
    scope = "openid profile email";
    extraConfig = {
      code-challenge-method = "S256";
      cookie-secure = "true";
      cookie-samesite = "lax";
      skip-provider-button = "true";
    };
  };

  # 3. Caddy (TLS + header sanitization + forward_auth -> Unix socket)
  users.users.caddy.extraGroups = [ config.services.chobits.proxyGroup ];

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

  # 4. Chobits site server (SPIFFE peering optional; independent of human login)
  services.chobits = {
    enable = true;
    siteId = "team-a";
    workerTokenFile = "/run/secrets/chobits-worker-token";
    # Replace <kanidm-sub-uuid> with Alice's OIDC `sub` UUID from Kanidm:
    extraEnvironment.CHOBITS_SITE_ADMINS = "oidc:${kanidmIssuer}|<kanidm-sub-uuid>";
  };
}
```

---

## 2. Migrating an Existing `local-owner` Database

If you are upgrading an existing state database that previously ran with the implicit `local` / `local-owner` row and want to keep ownership of all existing projects, threads, and agents:

1. Stop `chobits`.
2. Back up `<state_dir>/site.db`.
3. Rebind the `local-owner` row in `fed_users` to your Kanidm `(issuer, subject)`:

```sh
sqlite3 /var/lib/chobits/site.db <<'SQL'
UPDATE fed_users
SET issuer = 'https://id.team.example.com/oauth2/openid/chobits',
    subject = '<kanidm-sub-uuid>'
WHERE issuer = 'local' AND subject = 'local-owner';
SQL
```

---

## 3. Sharing a Remote Kanidm Across Canary or Multi-Host NixOS Fleets (`kanidm.useRemote`)

When running a Canary instance (`canary.chobits.team.example.com`) or multiple NixOS Chobits hosts that authenticate against one central Kanidm IdP (`id.team.example.com`), register a dedicated OAuth2 client (e.g. `chobits-canary`) on the central Kanidm host and set `kanidm.useRemote = true` (`kanidm.use_remote = true` in `stack.toml`):

```nix
services.chobits.stack = {
  enable = true;
  domain = "canary.chobits.team.example.com";
  idpDomain = "id.team.example.com";
  kanidm = {
    useRemote = true;
    oauth2ClientId = "chobits-canary";
  };
  site.id = "canary";
  acme = {
    email = "admin@team.example.com";
    provider = "cloudflare";
    tokenEnvVar = "CF_DNS_API_TOKEN";
  };
};
```

With `useRemote = true`, the node disables its local `kanidmd` server, loopback certificate generator, and `idpDomain` Caddy virtual host / ACME renewal while keeping `oauth2-proxy` and `X-Auth-Issuer` bound to the remote Kanidm issuer (`https://id.team.example.com/oauth2/openid/chobits-canary`).


4. Add `"oidc:https://id.team.example.com/oauth2/openid/chobits|<kanidm-sub-uuid>"` (or your `<name>@<site>~<id>` address) to `CHOBITS_SITE_ADMINS` / `site.admins`.
5. Start `chobits`.
