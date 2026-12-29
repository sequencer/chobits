# Example Workload: WebAuthn Authentication with Kanidm, oauth2-proxy, and Caddy (NixOS)

Chobits ships as a decoupled application server (`nixosModules.chobits` / `chobits-site-package`) and worker fleet (`nixosModules.worker` / `chobits-worker-package`). It does not bundle an opinionated ingress proxy or identity provider; instead, any OIDC-capable reverse proxy may sit in front of the Chobits auth gateway listener.

This document provides a complete, CI-tested **example NixOS workload** composing standard `nixpkgs` modules (`services.kanidm`, `services.oauth2-proxy`, and `services.caddy`) with `services.chobits`.

```text
Browser (Face ID / YubiKey)
  └─HTTPS─► Caddy (TLS + header stripping + forward_auth)
              ├─subrequest─► oauth2-proxy ──OIDC──► Kanidm (passkey-only)
              └─unix socket─► /run/chobits/proxy/http.sock (X-Auth-Issuer, X-Auth-Subject)
```

The local proxy connects to `/run/chobits/proxy/http.sock` (mode `0660`).
The NixOS module creates the parent directory with mode `2750` and group
`chobits-proxy`. A TCP proxy can use `authGatewayListenAddress` with
`trustedAuthGateways`. The loopback worker listener at `127.0.0.1:8787` serves
operator probes, workers, and the attempt-scoped agent bridge. Human
identity headers are accepted only at the proxy boundary.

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
    config.services.chobits.authGatewayGroup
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

      # Direct grants authorize these requests at Aigis and Babylon.
      @workspace path_regexp ^/fed/v1/threads/[^/]+/(files(/.*)?|folders|files-rename|git/status)$
      handle @workspace {
        reverse_proxy 127.0.0.1:${toString config.services.chobits.workspace.ingressPort} {
          header_up -Cookie
          flush_interval -1
        }
      }
      @blobs path /fed/v1/blobs /fed/v1/blobs/*
      handle @blobs {
        reverse_proxy 127.0.0.1:${toString config.services.chobits.share.ingressPort} {
          header_up -Cookie
          flush_interval -1
        }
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

        reverse_proxy unix/${config.services.chobits.authGatewaySocket} {
          header_up X-Auth-Issuer "${kanidmIssuer}"
          header_up X-Auth-Subject {http.request.header.X-Auth-Request-User}
          flush_interval -1
        }
      }
    '';
  };

  # 4. Decoupled Chobits site server (serves bundled Studio automatically; grant admins via console after first OIDC login)
  services.chobits = {
    enable = true;
    siteId = "team-a.example.com";
    workspace.publicOrigin = "https://${domain}";
    share.publicOrigin = "https://${domain}";
    workerTokenFile = "/run/secrets/chobits-worker-token";
  };
}
```

After Alice logs into Studio via Kanidm or you provision her mapping with
`chobits person login`, select her account on the site host. This command
uses the running server’s local admin socket.

```sh
sudo -u chobits chobits person admin
```

---

## 2. Connecting to a Remote Kanidm IdP or Remote Ingress Proxy

- **Central / Remote Kanidm IdP:** Skip `services.kanidm` and the `${idpDomain}` Caddy virtual host on the Chobits node. Register a dedicated OAuth2 client (for example `chobits-canary`) on your central Kanidm server and point `services.oauth2-proxy.oidcIssuerUrl` and Caddy's `X-Auth-Issuer` header at `https://id.team.example.com/oauth2/openid/chobits-canary`.
- **Proxying over a Dedicated Network / WireGuard Interface:** If your OIDC reverse proxy runs on a separate gateway host, select the TCP listener and restrict `trustedAuthGateways` to that host. Selecting TCP disables the default Unix socket.

```nix
services.chobits = {
  enable = true;
  siteId = "team-a.example.com";
  authGatewayListenAddress = "10.233.1.2";
  authGatewayPort = 8789;
  trustedAuthGateways = [ "10.233.1.1/32" ];
  workerTokenFile = "/run/secrets/chobits-worker-token";
};
```

Verify readiness on the site host with `chobits status --json`, and manage human logins and site admins from the console via `chobits person` (`list`, `login`, `admin`, `archive`, `unarchive`, `delete`).
