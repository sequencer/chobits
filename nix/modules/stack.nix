{ config, lib, pkgs, ... }:

let
  cfg = config.services.chobits.stack;

  splitAddr =
    raw:
    let
      m6 = builtins.match "\\[([0-9a-fA-F:%._-]+)]:([0-9]+)" raw;
      m4 = builtins.match "([^:]+):([0-9]+)" raw;
    in
    if m6 != null then
      {
        host = builtins.elemAt m6 0;
        port = lib.toInt (builtins.elemAt m6 1);
      }
    else if m4 != null then
      {
        host = builtins.elemAt m4 0;
        port = lib.toInt (builtins.elemAt m4 1);
      }
    else
      null;

  siteAddr = splitAddr cfg.site.listenAddr;
  siteHost = if siteAddr != null then siteAddr.host else "127.0.0.1";
  sitePort = if siteAddr != null then siteAddr.port else 8787;

  kanidmOrigin = if cfg.kanidm.origin != "" then cfg.kanidm.origin else "https://${cfg.idpDomain}";
  kanidmIssuer = "${lib.removeSuffix "/" kanidmOrigin}/oauth2/openid/${cfg.kanidm.oauth2ClientId}";

  legoCertPaths =
    domain:
    let
      stem = builtins.replaceStrings [ "*" ] [ "_" ] domain;
    in
    {
      crt = "${cfg.acme.certDir}/certificates/${stem}.crt";
      key = "${cfg.acme.certDir}/certificates/${stem}.key";
    };

  idpCert = legoCertPaths cfg.idpDomain;
  appCert = legoCertPaths cfg.domain;

  acmeDomains = lib.unique (
    [ cfg.domain ] ++ lib.optional (!cfg.kanidm.useRemote) cfg.idpDomain
  );
  acmeServer =
    if cfg.acme.server != "" then
      cfg.acme.server
    else if cfg.acme.staging then
      "https://acme-staging-v02.api.letsencrypt.org/directory"
    else
      "";

  extraSiteConfigFile = (pkgs.formats.json { }).generate "chobits-extra-site.json" {
    site = cfg.site.extraConfig;
  };
in
{
  imports = [
    ./chobits.nix
  ];

  options.services.chobits.stack = {
    enable = lib.mkEnableOption "Chobits unified site stack (Chobits + Kanidm + oauth2-proxy + Caddy + lego)";

    studioPackage = lib.mkPackageOption pkgs "chobits-studio" { };

    domain = lib.mkOption {
      type = lib.types.singleLineStr;
      default = "";
      description = "Primary HTTPS domain serving Chobits Studio (for example `chobits.example.com`).";
    };

    idpDomain = lib.mkOption {
      type = lib.types.singleLineStr;
      default = "";
      description = "HTTPS domain serving Kanidm WebAuthn login (for example `id.example.com`).";
    };

    localHosts = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Manage a 127.0.0.1 `/etc/hosts` marker block for `domain` and `idpDomain`.";
    };

    site = {
      id = lib.mkOption {
        type = lib.types.singleLineStr;
        default = "local";
        description = "Chobits site identifier.";
      };

      listenAddr = lib.mkOption {
        type = lib.types.singleLineStr;
        default = "127.0.0.1:8787";
        description = "Worker and per-turn agent HTTP listener address (`IP:port`).";
      };

      allowNonLoopback = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Allow binding `site.listenAddr` to a non-loopback address.";
      };

      stateDir = lib.mkOption {
        type = lib.types.str;
        default = "/var/lib/chobits";
        description = "Persistent Chobits state directory.";
      };

      runtimeDir = lib.mkOption {
        type = lib.types.str;
        default = "/run/chobits";
        description = "Ephemeral Chobits runtime directory hosting `proxy/http.sock`.";
      };

      workspacesDir = lib.mkOption {
        type = lib.types.str;
        default = "/var/lib/chobits/workspaces";
        description = "Root directory for per-thread and per-conversation workspaces.";
      };

      managedWorkers = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Whether the Chobits server spawns and supervises local workers.";
      };

      workerTokenFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Runtime path to a file containing the Chobits worker bearer token (`CHOBITS_WORKER_TOKEN`), loaded via systemd `LoadCredential`.";
      };

      admins = lib.mkOption {
        type = lib.types.listOf lib.types.singleLineStr;
        default = [ ];
        description = "Site administrator identities (for example `oidc:<issuer>|<sub>`).";
      };

      extraConfig = lib.mkOption {
        type = lib.types.attrsOf lib.types.anything;
        default = { };
        description = "Extra settings merged into generated `site` configuration JSON.";
      };
    };

    acme = {
      email = lib.mkOption {
        type = lib.types.singleLineStr;
        default = "";
        description = "ACME account contact email for `lego`.";
      };

      provider = lib.mkOption {
        type = lib.types.singleLineStr;
        default = "";
        description = "`lego` DNS-01 provider code (for example `cloudflare`, `route53`, `hetzner`).";
      };

      tokenEnvVar = lib.mkOption {
        type = lib.types.singleLineStr;
        default = "";
        description = "Environment variable name expected by `lego` for the DNS provider token.";
      };

      tokenFile = lib.mkOption {
        type = lib.types.str;
        default = "/etc/chobits/credentials/dns-token";
        description = "Path to mode-0600 file containing the raw DNS API token.";
      };

      resolvers = lib.mkOption {
        type = lib.types.listOf lib.types.singleLineStr;
        default = [ "1.1.1.1" "8.8.8.8" ];
        description = "Recursive DNS resolvers used by `lego` during DNS-01 propagation checks.";
      };

      staging = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Use Let's Encrypt staging ACME directory for testing.";
      };

      server = lib.mkOption {
        type = lib.types.singleLineStr;
        default = "";
        description = "Optional custom ACME directory URL (overrides `acme.staging` when non-empty).";
      };

      propagationWait = lib.mkOption {
        type = lib.types.singleLineStr;
        default = "";
        description = "Optional `lego` DNS-01 propagation wait duration (for example `30s`) to bypass local UDP/53 polling.";
      };

      certDir = lib.mkOption {
        type = lib.types.str;
        default = "/var/lib/chobits-acme";
        description = "`lego` state directory storing issued certificates and ACME account keys.";
      };
    };

    caddy = {
      enabled = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Whether Caddy terminates TLS and proxies `domain` and `idpDomain`.";
      };

      httpPort = lib.mkOption {
        type = lib.types.port;
        default = 80;
        description = "HTTP port bound by Caddy.";
      };

      httpsPort = lib.mkOption {
        type = lib.types.port;
        default = 443;
        description = "HTTPS port bound by Caddy.";
      };

      extraConfig = lib.mkOption {
        type = lib.types.lines;
        default = "";
        description = "Optional raw Caddyfile snippet appended to the generated Caddyfile.";
      };
    };

    kanidm = {
      useRemote = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Authenticate against an existing remote Kanidm IdP (`origin` / `https://<idpDomain>`) instead of running a local `kanidmd` server and `idpDomain` Caddy virtual host.";
      };

      package = lib.mkPackageOption pkgs "kanidm_1_12" { };

      bindAddress = lib.mkOption {
        type = lib.types.singleLineStr;
        default = "127.0.0.1:8443";
        description = "Loopback bind address for Kanidm HTTPS server.";
      };

      origin = lib.mkOption {
        type = lib.types.singleLineStr;
        default = "";
        description = "Kanidm WebAuthn origin URL (defaults to `https://<idpDomain>` when empty).";
      };

      tlsChain = lib.mkOption {
        type = lib.types.str;
        default = "/etc/chobits/kanidm/loopback.crt";
        description = "Loopback TLS certificate chain path for Kanidm.";
      };

      tlsKey = lib.mkOption {
        type = lib.types.str;
        default = "/etc/chobits/kanidm/loopback.key";
        description = "Loopback TLS private key path for Kanidm.";
      };

      dbPath = lib.mkOption {
        type = lib.types.str;
        default = "/var/lib/kanidm/kanidm.db";
        description = "Kanidm SQLite database file path.";
      };

      oauth2ClientId = lib.mkOption {
        type = lib.types.singleLineStr;
        default = "chobits";
        description = "OAuth2/OIDC client ID registered in Kanidm.";
      };

      extraSettings = lib.mkOption {
        type = lib.types.attrsOf lib.types.anything;
        default = { };
        description = "Additional settings merged into `services.kanidm.server.settings`.";
      };
    };

    oauth2Proxy = {
      httpAddress = lib.mkOption {
        type = lib.types.singleLineStr;
        default = "127.0.0.1:4180";
        description = "Loopback listen address for `oauth2-proxy`.";
      };

      cookieDomains = lib.mkOption {
        type = lib.types.listOf lib.types.singleLineStr;
        default = [ ];
        description = "Optional session cookie domains.";
      };

      whitelistDomains = lib.mkOption {
        type = lib.types.listOf lib.types.singleLineStr;
        default = [ ];
        description = "Optional allowed redirect domains.";
      };

      secretsFile = lib.mkOption {
        type = lib.types.str;
        default = "/etc/chobits/credentials/oauth2-proxy.env";
        description = "Environment file holding `OAUTH2_PROXY_CLIENT_SECRET` and `OAUTH2_PROXY_COOKIE_SECRET`.";
      };

      extraConfig = lib.mkOption {
        type = lib.types.attrsOf lib.types.anything;
        default = { };
        description = "Additional settings merged into `services.oauth2-proxy.extraConfig`.";
      };
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = cfg.domain != "" && cfg.idpDomain != "";
        message = "services.chobits.stack.domain and services.chobits.stack.idpDomain must be non-empty when enabled.";
      }
      {
        assertion = siteAddr != null;
        message = "services.chobits.stack.site.listenAddr must be in '<ip>:<port>' or '[<ipv6>]:<port>' form (got '${cfg.site.listenAddr}').";
      }
      {
        assertion =
          cfg.site.allowNonLoopback
          || siteHost == "127.0.0.1"
          || siteHost == "::1"
          || lib.hasPrefix "127." siteHost;
        message = "services.chobits.stack.site.listenAddr '${cfg.site.listenAddr}' requires services.chobits.stack.site.allowNonLoopback = true.";
      }
      {
        assertion = cfg.kanidm.useRemote || cfg.kanidm.dbPath == "/var/lib/kanidm/kanidm.db";
        message = "services.chobits.stack.kanidm.dbPath must be '/var/lib/kanidm/kanidm.db' on NixOS (services.kanidm.server.settings.db_path is read-only).";
      }
      {
        assertion =
          (!cfg.caddy.enabled)
          || (
            cfg.acme.email != ""
            && cfg.acme.provider != ""
            && builtins.match "[A-Za-z_][A-Za-z0-9_]*" cfg.acme.tokenEnvVar != null
          );
        message = "services.chobits.stack.acme.{email,provider,tokenEnvVar} must be set (and tokenEnvVar must be a valid environment variable name) when caddy.enabled is true.";
      }
    ];

    services.chobits = {
      enable = lib.mkDefault true;
      siteId = lib.mkDefault cfg.site.id;
      listenAddress = lib.mkDefault siteHost;
      port = lib.mkDefault sitePort;
      allowNonLoopback = lib.mkDefault cfg.site.allowNonLoopback;
      stateDir = lib.mkDefault cfg.site.stateDir;
      runtimeDir = lib.mkDefault cfg.site.runtimeDir;
      workerTokenFile = lib.mkIf (cfg.site.workerTokenFile != null) (
        lib.mkDefault cfg.site.workerTokenFile
      );
      studioDist = lib.mkDefault "${cfg.studioPackage}/share/chobits/studio";
      extraEnvironment =
        {
          CHOBITS_MANAGED_WORKERS = lib.mkDefault (if cfg.site.managedWorkers then "1" else "0");
          CHOBITS_WORKSPACES_DIR = lib.mkDefault cfg.site.workspacesDir;
        }
        // lib.optionalAttrs (cfg.site.admins != [ ]) {
          CHOBITS_SITE_ADMINS = lib.mkDefault (lib.concatStringsSep "," cfg.site.admins);
        }
        // lib.optionalAttrs (cfg.site.extraConfig != { }) {
          CHOBITS_CONFIG_FILE = lib.mkDefault (toString extraSiteConfigFile);
        };
    };

    services.kanidm = lib.mkIf (!cfg.kanidm.useRemote) {
      package = lib.mkDefault cfg.kanidm.package;
      server = {
        enable = lib.mkDefault true;
        settings = lib.mapAttrs (_: lib.mkDefault) (
          {
            domain = cfg.idpDomain;
            origin = kanidmOrigin;
            bindaddress = cfg.kanidm.bindAddress;
            tls_chain = cfg.kanidm.tlsChain;
            tls_key = cfg.kanidm.tlsKey;
          }
          // cfg.kanidm.extraSettings
        );
      };
    };

    services.oauth2-proxy = {
      enable = lib.mkDefault true;
      provider = lib.mkDefault "oidc";
      oidcIssuerUrl = lib.mkDefault kanidmIssuer;
      clientID = lib.mkDefault cfg.kanidm.oauth2ClientId;
      keyFile = lib.mkDefault cfg.oauth2Proxy.secretsFile;
      httpAddress = lib.mkDefault cfg.oauth2Proxy.httpAddress;
      reverseProxy = lib.mkDefault true;
      trustedProxyIP = lib.mkDefault [
        "127.0.0.1"
        "::1"
      ];
      setXauthrequest = lib.mkDefault true;
      email.domains = lib.mkDefault [ "*" ];
      scope = lib.mkDefault "openid profile email";
      cookie.secure = lib.mkDefault true;
      extraConfig = lib.mapAttrs (_: lib.mkDefault) (
        {
          code-challenge-method = "S256";
          cookie-samesite = "lax";
          skip-provider-button = true;
        }
        // lib.optionalAttrs (cfg.oauth2Proxy.cookieDomains != [ ]) {
          cookie-domain = cfg.oauth2Proxy.cookieDomains;
        }
        // lib.optionalAttrs (cfg.oauth2Proxy.whitelistDomains != [ ]) {
          whitelist-domain = cfg.oauth2Proxy.whitelistDomains;
        }
        // cfg.oauth2Proxy.extraConfig
      );
    };

    users.users.${config.services.caddy.user}.extraGroups = lib.mkIf cfg.caddy.enabled [
      config.services.chobits.proxyGroup
    ];

    services.caddy = lib.mkIf cfg.caddy.enabled {
      enable = lib.mkDefault true;
      globalConfig = lib.mkDefault ''
        auto_https off
        http_port ${toString cfg.caddy.httpPort}
        https_port ${toString cfg.caddy.httpsPort}
      '';
      extraConfig = lib.mkDefault cfg.caddy.extraConfig;
      virtualHosts =
        lib.optionalAttrs (!cfg.kanidm.useRemote) {
          ${cfg.idpDomain}.extraConfig = lib.mkDefault ''
            tls ${idpCert.crt} ${idpCert.key}
            reverse_proxy https://${cfg.kanidm.bindAddress} {
              transport http {
                tls_insecure_skip_verify
              }
            }
          '';
        }
        // {
          ${cfg.domain}.extraConfig = lib.mkDefault ''
            tls ${appCert.crt} ${appCert.key}
            request_header -x-chobits-*
            request_header -x-auth-*

            handle /oauth2/* {
              reverse_proxy ${cfg.oauth2Proxy.httpAddress}
            }

            handle {
              forward_auth ${cfg.oauth2Proxy.httpAddress} {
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
    };

    networking.hosts = lib.mkIf cfg.localHosts {
      "127.0.0.1" = lib.unique (
        [ cfg.domain ] ++ lib.optional (!cfg.kanidm.useRemote) cfg.idpDomain
      );
    };

    systemd.tmpfiles.rules =
      [
        "d '/etc/chobits' 0755 root root -"
        "d '/etc/chobits/credentials' 0700 root root -"
      ]
      ++ lib.optional (!cfg.kanidm.useRemote) "d '/etc/chobits/kanidm' 0750 root kanidm -"
      ++ lib.optional cfg.caddy.enabled "d '${cfg.acme.certDir}' 0750 root ${config.services.caddy.group} -";

    systemd.services.chobits-kanidm-loopback-cert = lib.mkIf (!cfg.kanidm.useRemote) {
      description = "Generate loopback TLS certificate for Kanidm";
      wantedBy = [ "kanidm.service" ];
      before = [ "kanidm.service" ];
      unitConfig = {
        ConditionPathExists = "!${cfg.kanidm.tlsChain}";
      };
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
      };
      script = ''
        parent_dir="$(dirname ${lib.escapeShellArg cfg.kanidm.tlsChain})"
        mkdir -p "$parent_dir"
        chmod 0750 "$parent_dir"
        chown root:kanidm "$parent_dir"
        ${lib.getExe pkgs.openssl} req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 \
          -days 3650 -nodes -subj "/CN=${cfg.idpDomain}" \
          -addext "subjectAltName=DNS:localhost,IP:127.0.0.1" \
          -keyout ${lib.escapeShellArg cfg.kanidm.tlsKey} \
          -out ${lib.escapeShellArg cfg.kanidm.tlsChain}
        chmod 0644 ${lib.escapeShellArg cfg.kanidm.tlsChain}
        chmod 0640 ${lib.escapeShellArg cfg.kanidm.tlsKey}
        chown root:kanidm ${lib.escapeShellArg cfg.kanidm.tlsKey}
      '';
    };

    systemd.services.chobits-acme =
      let
        caddyGroup = config.services.caddy.group;
      in
      lib.mkIf cfg.caddy.enabled {
        description = "Obtain/renew Chobits TLS certificates via lego DNS-01";
        after = [ "network-online.target" ];
        wants = [ "network-online.target" ];
        path = [
          pkgs.lego
          pkgs.coreutils
        ];
        serviceConfig = {
          Type = "oneshot";
          ExecStartPost = "+${lib.getExe' pkgs.systemd "systemctl"} try-reload-or-restart caddy.service";
        };
        script = ''
          set -euo pipefail
          token_file=${lib.escapeShellArg cfg.acme.tokenFile}
          if [ ! -f "$token_file" ]; then
            echo "DNS token file not found at $token_file" >&2
            exit 1
          fi
          token="$(<"$token_file")"
          token="''${token#"''${token%%[![:space:]]*}"}"
          token="''${token%"''${token##*[![:space:]]}"}"
          if [ -z "$token" ]; then
            echo "DNS token file $token_file is empty" >&2
            exit 1
          fi
          export ${cfg.acme.tokenEnvVar}="$token"
          ${lib.optionalString (cfg.acme.propagationWait != "") ''
            export LEGO_DNS_PROPAGATION_WAIT="''${LEGO_DNS_PROPAGATION_WAIT:-${cfg.acme.propagationWait}}"
          ''}

          cert_dir=${lib.escapeShellArg cfg.acme.certDir}
          mkdir -p "$cert_dir"

          ${lib.concatMapStringsSep "\n" (
            domain:
            let
              certPaths = legoCertPaths domain;
              legoFlags =
                [
                  "run"
                  "--accept-tos"
                  "--no-random-sleep"
                  "--email"
                  cfg.acme.email
                  "--path"
                  cfg.acme.certDir
                  "--dns"
                  cfg.acme.provider
                ]
                ++ lib.concatMap (r: [ "--dns.resolvers" r ]) cfg.acme.resolvers
                ++ lib.optionals (acmeServer != "") [ "--server" acmeServer ]
                ++ [ "--domains" domain ];
            in
            ''
              extra_args=()
              if [ -e ${lib.escapeShellArg certPaths.crt} ]; then
                extra_args+=(--renew-days 30)
              fi
              ${lib.getExe pkgs.lego} ${lib.escapeShellArgs legoFlags} "''${extra_args[@]}"
              chmod 0750 "$cert_dir"
              chgrp ${lib.escapeShellArg caddyGroup} "$cert_dir"
              if [ -d "$cert_dir/certificates" ]; then
                chmod 0750 "$cert_dir/certificates"
                chgrp ${lib.escapeShellArg caddyGroup} "$cert_dir/certificates"
              fi
              if [ -e ${lib.escapeShellArg certPaths.crt} ]; then
                chmod 0644 ${lib.escapeShellArg certPaths.crt}
              fi
              if [ -e ${lib.escapeShellArg certPaths.key} ]; then
                chmod 0640 ${lib.escapeShellArg certPaths.key}
                chgrp ${lib.escapeShellArg caddyGroup} ${lib.escapeShellArg certPaths.key}
              fi
            ''
          ) acmeDomains}
        '';
      };

    systemd.timers.chobits-acme = lib.mkIf cfg.caddy.enabled {
      description = "Daily lego DNS-01 certificate renewal for Chobits";
      wantedBy = [ "timers.target" ];
      timerConfig = {
        OnCalendar = "daily";
        RandomizedDelaySec = "1h";
        Persistent = true;
      };
    };
  };
}
