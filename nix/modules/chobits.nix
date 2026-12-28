{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.chobits;
  dirCfg = config.services.chobits-directory;

  spiffeOptions = {
    enable = lib.mkEnableOption "SPIFFE X.509-SVID mTLS identity via SPIRE Workload API";

    socketPath = lib.mkOption {
      type = lib.types.str;
      default = "/run/spire/agent/public/api.sock";
      description = "SPIRE Agent Workload API Unix socket path (`spiffe.workload_socket`).";
    };

    trustDomains = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      description = ''
        Allowed SPIFFE trust domains (`spiffe.trust_domains`). When empty, defaults
        to the trust domain of the workload's own X.509-SVID.
      '';
    };
  };

  spiffeEnv =
    spCfg:
    lib.optionalAttrs spCfg.enable (
      {
        CHOBITS_SPIFFE_SOCKET = spCfg.socketPath;
      }
      // lib.optionalAttrs (spCfg.trustDomains != [ ]) {
        CHOBITS_SPIFFE_TRUST_DOMAINS = lib.concatStringsSep "," spCfg.trustDomains;
      }
    );

  formatHost =
    host:
    if lib.hasInfix ":" host && !(lib.hasPrefix "[" host) then "[${host}]" else host;

  isLoopback =
    host:
    host == "127.0.0.1"
    || host == "::1"
    || host == "[::1]"
    || lib.hasPrefix "127." host;

  effectivePeerListenAddress =
    if cfg.peerListenAddress != null then
      cfg.peerListenAddress
    else if cfg.spiffe.enable && cfg.siteEndpoint != null then
      "0.0.0.0"
    else
      null;
in
{
  imports = [
    ./settings.nix
  ];

  options.services.chobits = {
    enable = lib.mkEnableOption "Chobits federation site server";

    package = lib.mkPackageOption pkgs "chobits" {
      extraDescription = "Must provide `chobits`, `chobits-directory`, and wrapped `share/chobits/studio`.";
    };

    listenAddress = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1";
      description = "IP address for the Chobits worker/agent HTTP listener to bind to.";
    };

    port = lib.mkOption {
      type = lib.types.port;
      default = 8787;
      description = "TCP port for the Chobits worker/agent HTTP listener.";
    };

    preview = {
      enable = lib.mkEnableOption "the isolated Chobits preview gateway";
      domain = lib.mkOption {
        type = lib.types.str;
        description = "Preview DNS suffix without a wildcard, e.g. preview.example.org.";
      };
      studioOrigin = lib.mkOption {
        type = lib.types.str;
        description = "Public HTTPS Studio origin without a trailing slash.";
      };
      port = lib.mkOption {
        type = lib.types.port;
        default = 8790;
        description = "Loopback HTTP listener for the wildcard TLS proxy.";
      };
      plugins = lib.mkOption {
        type = lib.types.listOf (lib.types.submodule {
          options = {
            directory = lib.mkOption { type = lib.types.str; };
            bin = lib.mkOption { type = lib.types.nullOr lib.types.str; default = null; };
            assets = lib.mkOption { type = lib.types.nullOr lib.types.str; default = null; };
          };
        });
        default = [ ];
        description = "Installed plugin directories and optional tool and asset paths. Site admins enable individual plugins in Studio.";
      };
    };

    authGatewayListenAddress = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Optional dedicated IP address for the Studio auth gateway listener (`site.auth_gateway.listen_addr`).
        Independent of the worker/agent TCP listener and SPIFFE peer listener. Requires explicit
        `services.chobits.trustedAuthGateways` entries (default-deny when empty).
      '';
    };

    authGatewayPort = lib.mkOption {
      type = lib.types.port;
      default = 8789;
      description = "TCP port for the dedicated Studio auth gateway listener when `authGatewayListenAddress != null`.";
    };

    trustedAuthGateways = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      example = [
        "127.0.0.1"
        "::1"
        "10.233.1.1/32"
      ];
      description = ''
        Explicitly trusted reverse-proxy socket peer IPs or CIDRs (`site.auth_gateway.trusted_ips`)
        allowed on the dedicated Studio auth gateway listener (`X-Forwarded-*` is ignored
        for trust; default-deny when empty).
      '';
    };

    openAuthGatewayFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Whether to open `services.chobits.authGatewayPort` in the NixOS firewall when `authGatewayListenAddress != null`.";
    };

    authGatewaySocket = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default =
        if cfg.authGatewayListenAddress == null then "${cfg.runtimeDir}/proxy/http.sock" else null;
      defaultText = lib.literalExpression ''"${config.services.chobits.runtimeDir}/proxy/http.sock" unless TCP is configured'';
      description = ''
        Unix socket for a local authentication gateway (`site.auth_gateway.socket_path`).
        Select TCP with authGatewayListenAddress, or set both options to null to disable Studio.
      '';
    };

    adminSocket = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.runtimeDir}/admin.sock";
      defaultText = lib.literalExpression ''"''${config.services.chobits.runtimeDir}/admin.sock"'';
      description = ''
        Local console control Unix domain socket path (`site.admin_socket_path`, mode `0600`)
        used by `chobits peer` commands without OIDC user credentials.
      '';
    };

    enableAdminSocket = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Whether to bind `services.chobits.adminSocket` (`site.admin_socket_path`).";
    };

    authGatewayGroup = lib.mkOption {
      type = lib.types.str;
      default = "chobits-proxy";
      description = "Unix group granted read/write access to `services.chobits.authGatewaySocket`.";
    };

    createAuthGatewayGroup = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Whether to create `services.chobits.authGatewayGroup` automatically.";
    };

    peerListenAddress = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Optional dedicated IP address for the peer federation listener (`site.federation.listen_addr`).
        Defaults to `0.0.0.0` when SPIFFE and siteEndpoint are configured.
      '';
    };

    peerPort = lib.mkOption {
      type = lib.types.port;
      default = 8788;
      description = "TCP port for the dedicated peer federation listener when enabled.";
    };

    openPeerFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Whether to open `services.chobits.peerPort` in the NixOS firewall.";
    };

    allowNonLoopback = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = ''
        Allow binding to a non-loopback address (`site.worker_api.allow_non_loopback`).
        Required for multi-host or multi-VM federation where peer sites reach `/fed/v1/*`.
      '';
    };

    openFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Whether to open `services.chobits.port` in the NixOS firewall.";
    };

    siteId = lib.mkOption {
      type = lib.types.str;
      example = "team.example.com";
      description = "Federation site domain / address suffix (`site.id`, e.g. `team.example.com` or `site-a`).";
    };

    siteEndpoint = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "https://site-a.internal:8788";
      description = "Reachable HTTPS origin advertised to peer federation sites (`site.federation.advertised_url`).";
    };

    directoryUrl = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "http://127.0.0.1:8700";
      description = "Shared federation directory base URL (`site.federation.directory_url`).";
    };

    stateDir = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/chobits";
      description = "Persistent state directory storing `site.db`, `blobs/`, `credentials/`, `workspaces/`, and `accounts/` (`paths.state_dir`).";
    };

    runtimeDir = lib.mkOption {
      type = lib.types.str;
      default = "/run/chobits";
      description = "Ephemeral runtime directory for `admin.sock` and `proxy/http.sock` (`paths.runtime_dir`).";
    };

    workspacesDir = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.stateDir}/workspaces";
      defaultText = lib.literalExpression ''"''${config.services.chobits.stateDir}/workspaces"'';
      description = "Shared per-ThreadRef workspaces root directory (`paths.workspaces_dir`, `<workspaces_dir>/<workspace_id>`).";
    };

    workingDirectory = lib.mkOption {
      type = lib.types.str;
      default = cfg.stateDir;
      defaultText = lib.literalExpression "config.services.chobits.stateDir";
      description = "Working directory for `chobits.service`.";
    };

    studioDist = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      description = "Optional path to prebuilt `studio/dist` static assets (`site.studio_dist`).";
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = "chobits";
      description = "Unix user account running `chobits.service`.";
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "chobits";
      description = "Unix group running `chobits.service`.";
    };

    workerTokenFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Runtime path to a file containing the raw bearer token shared between the Chobits site
        server and its HTTP workers. Loaded via systemd `LoadCredential` (`worker-token`) so
        secrets are never written into `/nix/store`.
      '';
    };

    environmentFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Runtime path to a systemd `EnvironmentFile` (`KEY=VALUE` lines) for passing secrets such as
        `CHOBITS_WORKER_TOKEN` or `CHOBITS_DATABASE_URL`.
      '';
    };

    extraEnvironment = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      default = { };
      description = "Additional environment variables passed to `chobits.service`.";
    };

    spiffe = spiffeOptions // {
      requireForPeers = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Require verified SPIFFE `/site/<origin_site>` mTLS on `/fed/v1/peer/threads/*` and other `/fed/v1/peer/*` routes.";
      };

      directorySpiffePath = lib.mkOption {
        type = lib.types.str;
        default = "/directory";
        description = "Expected SPIFFE URI path when dialing `directoryUrl` (`site.federation.directory_spiffe_path`).";
      };

      autoAcceptPeers = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        description = "SPIFFE ID or site patterns automatically accepted for inbound peer pairing (`site.federation.auto_accept_peers`).";
      };
    };

    databasePath = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Optional SQLite database path (`site.database_path`). When `null`, defaults to `<stateDir>/site.db`.
      '';
    };
  };

  options.services.chobits-directory = {
    enable = lib.mkEnableOption "Chobits shared federation directory service";

    package = lib.mkPackageOption pkgs "chobits" {
      extraDescription = "Must provide `chobits-directory`.";
    };

    listenAddress = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1";
      description = "IP address for `chobits-directory` to bind to.";
    };

    port = lib.mkOption {
      type = lib.types.port;
      default = 8700;
      description = "TCP port for `chobits-directory`.";
    };

    openFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Whether to open `services.chobits-directory.port` in the NixOS firewall.";
    };

    extraEnvironment = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      default = { };
      description = "Additional environment variables passed to `chobits-directory.service`.";
    };

    databasePath = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/chobits-directory/directory.db";
      description = "SQLite database path for `chobits-directory` (`CHOBITS_DIRECTORY_DB_PATH`).";
    };

    spiffe = spiffeOptions // {
      requireRead = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Require SPIFFE client certs on `GET /fed/v1/directory/resources` as well as `POST`.";
      };
    };
  };

  config = {
    assertions = [
      {
        assertion = !cfg.enable || cfg.spiffe.requireForPeers;
        message = "Peer connections always require SPIFFE authentication.";
      }
      {
        assertion =
          cfg.enable -> (cfg.authGatewayListenAddress != null) == (cfg.trustedAuthGateways != [ ]);
        message = "Set services.chobits.authGatewayListenAddress and trustedAuthGateways together.";
      }
      {
        assertion = cfg.enable -> (cfg.authGatewayListenAddress == null || cfg.authGatewaySocket == null);
        message = "Choose either authGatewaySocket or authGatewayListenAddress.";
      }
      {
        assertion = (cfg.enable && effectivePeerListenAddress != null) -> cfg.siteEndpoint != null;
        message = "Federation requires services.chobits.siteEndpoint (the advertised HTTPS origin).";
      }
      {
        assertion = cfg.enable -> (isLoopback cfg.listenAddress || cfg.allowNonLoopback);
        message = ''
          services.chobits.listenAddress (${cfg.listenAddress}) is not a loopback address.
          Set services.chobits.allowNonLoopback = true to expose Chobits outside localhost.
        '';
      }
      {
        assertion =
          (cfg.enable && cfg.authGatewayListenAddress != null)
          -> !(
            cfg.authGatewayPort == cfg.port
            && (
              cfg.authGatewayListenAddress == cfg.listenAddress
              || cfg.authGatewayListenAddress == "0.0.0.0"
              || cfg.listenAddress == "0.0.0.0"
              || cfg.authGatewayListenAddress == "::"
              || cfg.listenAddress == "::"
            )
          );
        message = "services.chobits.authGatewayListenAddress/authGatewayPort must not collide with services.chobits.listenAddress/port.";
      }
    ];

    users.users.chobits = lib.mkIf (cfg.enable && cfg.user == "chobits") {
      isSystemUser = true;
      uid = lib.mkDefault 974;
      group = cfg.group;
      home = cfg.stateDir;
      createHome = true;
    };

    users.groups.chobits = lib.mkIf (cfg.enable && cfg.group == "chobits") {
      gid = lib.mkDefault 974;
    };

    users.groups.${cfg.authGatewayGroup} = lib.mkIf (
      cfg.enable && cfg.authGatewaySocket != null && cfg.createAuthGatewayGroup
    ) { };

    environment.systemPackages = lib.optional cfg.enable cfg.package;

    # Populate `/etc/chobits/config.json` declaratively via `services.chobits.settings`
    # so `chobits.service`, worker units, and console subcommands (`chobits status`,
    # `chobits person admin`, `chobits peer`) share one single source of truth.
    services.chobits.settings = lib.mkIf cfg.enable (
      {
        paths = {
          state_dir = lib.mkDefault cfg.stateDir;
          runtime_dir = lib.mkDefault cfg.runtimeDir;
          workspaces_dir = lib.mkDefault cfg.workspacesDir;
        };
        site = {
          id = lib.mkDefault cfg.siteId;
          worker_api = {
            listen_addr = lib.mkDefault "${formatHost cfg.listenAddress}:${toString cfg.port}";
            allow_non_loopback = lib.mkDefault cfg.allowNonLoopback;
          };
          admin_socket_path = lib.mkDefault (if cfg.enableAdminSocket then cfg.adminSocket else null);
          auth_gateway = lib.mkDefault (
            if cfg.authGatewayListenAddress != null then
              {
                listen_addr = "${formatHost cfg.authGatewayListenAddress}:${toString cfg.authGatewayPort}";
                trusted_ips = cfg.trustedAuthGateways;
              }
            else if cfg.authGatewaySocket != null then
              {
                socket_path = cfg.authGatewaySocket;
              }
            else
              null
          );
        }
        // lib.optionalAttrs (cfg.databasePath != null) {
          database_path = lib.mkDefault cfg.databasePath;
        }
        // lib.optionalAttrs (cfg.studioDist != null) {
          studio_assets_dir = lib.mkDefault (toString cfg.studioDist);
        }
        // lib.optionalAttrs (effectivePeerListenAddress != null || cfg.directoryUrl != null) {
          federation =
            lib.optionalAttrs (effectivePeerListenAddress != null) {
              listen_addr = lib.mkDefault "${formatHost effectivePeerListenAddress}:${toString cfg.peerPort}";
              advertised_url = lib.mkDefault cfg.siteEndpoint;
            }
            // lib.optionalAttrs (cfg.directoryUrl != null) {
              directory_url = lib.mkDefault cfg.directoryUrl;
              directory_spiffe_path = lib.mkDefault cfg.spiffe.directorySpiffePath;
            }
            // lib.optionalAttrs (cfg.spiffe.autoAcceptPeers != [ ]) {
              auto_accept_peers = lib.mkDefault cfg.spiffe.autoAcceptPeers;
            };
        };
      }
      // lib.optionalAttrs cfg.spiffe.enable {
        spiffe = {
          workload_socket = lib.mkDefault cfg.spiffe.socketPath;
        } // lib.optionalAttrs (cfg.spiffe.trustDomains != [ ]) {
          trust_domains = lib.mkDefault cfg.spiffe.trustDomains;
        };
      }
    );

    systemd.tmpfiles.rules =
      lib.optional (cfg.enable && cfg.stateDir != "/var/lib/chobits")
        "d '${cfg.stateDir}' 0750 ${cfg.user} ${cfg.group} -"
      ++ lib.optional cfg.enable
        "d '${cfg.runtimeDir}' 0751 ${cfg.user} ${cfg.group} -"
      ++ lib.optional (
        cfg.enable
        && cfg.authGatewaySocket != null
        && lib.hasPrefix "${cfg.runtimeDir}/proxy/" cfg.authGatewaySocket
      ) "d '${cfg.runtimeDir}/proxy' 2750 ${cfg.user} ${cfg.authGatewayGroup} -";

    systemd.services = {
      chobits = lib.mkIf cfg.enable {
        description = "Chobits federation site server (${cfg.siteId})";
        after =
          [ "network-online.target" ]
          ++ lib.optional dirCfg.enable "chobits-directory.service"
          ++ lib.optional cfg.spiffe.enable "spire-agent.service";
        wants =
          [ "network-online.target" ]
          ++ lib.optional dirCfg.enable "chobits-directory.service"
          ++ lib.optional cfg.spiffe.enable "spire-agent.service";
        wantedBy = [ "multi-user.target" ];
        path = [ pkgs.gitMinimal pkgs.openssh ]
          ++ lib.optionals cfg.preview.enable [ pkgs.bubblewrap pkgs.python3 ];
        environment =
          { CHOBITS_CONFIG_FILE = "/etc/chobits/config.json"; }
          // lib.optionalAttrs cfg.preview.enable {
            CHOBITS_PREVIEW_CONFIG = pkgs.writeText "chobits-previews.json" (builtins.toJSON {
              listen_addr = "127.0.0.1:${toString cfg.preview.port}";
              studio_origin = cfg.preview.studioOrigin;
              inherit (cfg.preview) domain plugins;
            });
          }
          // lib.optionalAttrs (cfg.studioDist != null) {
            CHOBITS_STUDIO_DIST = toString cfg.studioDist;
          }
          // cfg.extraEnvironment;
        serviceConfig =
          {
            User = cfg.user;
            Group = cfg.group;
            WorkingDirectory = cfg.workingDirectory;
            ExecStart = "${cfg.package}/bin/chobits serve";
            Restart = "on-failure";
            RestartSec = "1s";
          }
          // lib.optionalAttrs (cfg.stateDir == "/var/lib/chobits") {
            StateDirectory = "chobits";
            StateDirectoryMode = "0750";
          }
          // lib.optionalAttrs (cfg.runtimeDir == "/run/chobits") {
            RuntimeDirectory = "chobits";
            RuntimeDirectoryMode = "0751";
            RuntimeDirectoryPreserve = "yes";
          }
          // lib.optionalAttrs (cfg.workerTokenFile != null) {
            LoadCredential = "worker-token:${cfg.workerTokenFile}";
          }
          // lib.optionalAttrs (cfg.environmentFile != null) {
            EnvironmentFile = cfg.environmentFile;
          };
      };

      chobits-directory = lib.mkIf dirCfg.enable {
        description = "Chobits shared federation directory";
        after =
          [ "network-online.target" ]
          ++ lib.optional dirCfg.spiffe.enable "spire-agent.service";
        wants =
          [ "network-online.target" ]
          ++ lib.optional dirCfg.spiffe.enable "spire-agent.service";
        wantedBy = [ "multi-user.target" ];
        environment =
          {
            CHOBITS_DIRECTORY_LISTEN_ADDR = "${formatHost dirCfg.listenAddress}:${toString dirCfg.port}";
            CHOBITS_DIRECTORY_DB_PATH = dirCfg.databasePath;
          }
          // spiffeEnv dirCfg.spiffe
          // lib.optionalAttrs dirCfg.spiffe.enable {
            CHOBITS_DIRECTORY_REQUIRE_SPIFFE_READ = if dirCfg.spiffe.requireRead then "1" else "0";
          }
          // dirCfg.extraEnvironment;
        serviceConfig =
          {
            DynamicUser = true;
            StateDirectory = "chobits-directory";
            StateDirectoryMode = "0750";
            ExecStart = "${dirCfg.package}/bin/chobits-directory";
            Restart = "on-failure";
            RestartSec = "1s";
            NoNewPrivileges = true;
            PrivateTmp = true;
            ProtectSystem = "strict";
            ProtectHome = true;
            RestrictAddressFamilies =
              [
                "AF_INET"
                "AF_INET6"
              ]
              ++ lib.optional dirCfg.spiffe.enable "AF_UNIX";
          }
          // lib.optionalAttrs dirCfg.spiffe.enable {
            BindReadOnlyPaths = [ "-${builtins.dirOf dirCfg.spiffe.socketPath}" ];
          };
      };
    };

    networking.firewall.allowedTCPPorts =
      lib.optional (cfg.enable && cfg.openFirewall) cfg.port
      ++ lib.optional (
        cfg.enable && cfg.authGatewayListenAddress != null && cfg.openAuthGatewayFirewall
      ) cfg.authGatewayPort
      ++ lib.optional (
        cfg.enable && effectivePeerListenAddress != null && cfg.openPeerFirewall
      ) cfg.peerPort
      ++ lib.optional (dirCfg.enable && dirCfg.openFirewall) dirCfg.port;
  };
}
