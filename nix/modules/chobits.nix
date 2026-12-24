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
      description = "SPIRE Agent Workload API Unix socket path (`spiffe.socket`).";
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
    else if cfg.spiffe.enable then
      "0.0.0.0"
    else
      null;

  hasSupervisedWorkerEntries =
    ((cfg.settings.site or { }).workers or { }).entries or [ ] != [ ];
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

    workersPackage = lib.mkPackageOption pkgs "chobits-worker-package" {
      extraDescription = "Must provide `codex-chan`, `agy-chan`, `omp-chan`, and `claude-chan` (plus default harness CLIs unless overridden via `harnessPackages`) when `site.workers.entries` is used.";
    };

    harnessPackages = lib.mkOption {
      type = lib.types.listOf lib.types.package;
      default = [ ];
      description = ''
        Optional host-side harness CLI packages prepended ahead of `workersPackage` on
        `chobits.service`'s `PATH` when `site.workers.entries` is non-empty.
      '';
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

    proxyListenAddress = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Optional dedicated IP address for the human/Studio HTTP proxy listener (`site.http.proxy_listen_addr`).
        Independent of the worker/agent TCP listener and SPIFFE peer listener. Requires explicit
        `services.chobits.trustedProxies` entries (default-deny when empty).
      '';
    };

    proxyPort = lib.mkOption {
      type = lib.types.port;
      default = 8789;
      description = "TCP port for the dedicated human/Studio HTTP proxy listener when `proxyListenAddress != null`.";
    };

    trustedProxies = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      example = [
        "127.0.0.1"
        "::1"
        "10.233.1.1/32"
      ];
      description = ''
        Explicitly trusted reverse-proxy socket peer IPs or CIDRs (`site.http.trusted_proxies`)
        allowed on the dedicated human/Studio HTTP proxy listener (`X-Forwarded-*` is ignored
        for trust; default-deny when empty).
      '';
    };

    openProxyFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Whether to open `services.chobits.proxyPort` in the NixOS firewall when `proxyListenAddress != null`.";
    };

    proxySocket = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.runtimeDir}/proxy/http.sock";
      defaultText = lib.literalExpression ''"''${config.services.chobits.runtimeDir}/proxy/http.sock"'';
      description = ''
        Unix domain socket path (`site.http.proxy_socket`) exposed exclusively to a local
        reverse auth proxy for human/Studio HTTP requests. Can coexist with `proxyListenAddress`.
      '';
    };

    enableProxySocket = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Whether to bind `services.chobits.proxySocket` (`site.http.enable_proxy_socket`).";
    };

    adminSocket = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.runtimeDir}/admin.sock";
      defaultText = lib.literalExpression ''"''${config.services.chobits.runtimeDir}/admin.sock"'';
      description = ''
        Local console control Unix domain socket path (`site.http.admin_socket`, mode `0600`)
        used by `chobits peer` commands without OIDC user credentials.
      '';
    };

    enableAdminSocket = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Whether to bind `services.chobits.adminSocket` (`site.http.enable_admin_socket`).";
    };

    proxyGroup = lib.mkOption {
      type = lib.types.str;
      default = "chobits-proxy";
      description = "Unix group granted read/write access to `services.chobits.proxySocket`.";
    };

    createProxyGroup = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Whether to create `services.chobits.proxyGroup` automatically.";
    };

    peerListenAddress = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Optional dedicated IP address for the peer federation listener (`site.http.peer_listen_addr`).
        When `null` and `spiffe.enable = true`, defaults to `0.0.0.0`.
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
        Allow binding to a non-loopback address (`site.http.allow_non_loopback`).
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
      description = "Reachable HTTP(S) base URL advertised to peer federation sites (`site.http.public_url`).";
    };

    directoryUrl = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "http://127.0.0.1:8700";
      description = "Shared federation directory base URL (`site.directory_url`).";
    };

    stateDir = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/chobits";
      description = "Persistent state directory storing `site.db`, `blobs/`, `credentials/`, `workspaces/`, and `accounts/` (`site.state_dir`).";
    };

    runtimeDir = lib.mkOption {
      type = lib.types.str;
      default = "/run/chobits";
      description = "Ephemeral runtime directory for `admin.sock` and `proxy/http.sock` (`site.runtime_dir`).";
    };

    workspacesDir = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.stateDir}/workspaces";
      defaultText = lib.literalExpression ''"''${config.services.chobits.stateDir}/workspaces"'';
      description = "Shared per-thread/conversation workspaces root directory (`site.workspaces_dir`).";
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

    autoCompact = {
      maxTurns = lib.mkOption {
        type = lib.types.nullOr lib.types.ints.positive;
        default = null;
        description = "Optional automatic compaction threshold by uncompacted completed turns (`site.compaction.max_turns`).";
      };

      maxChars = lib.mkOption {
        type = lib.types.nullOr lib.types.ints.positive;
        default = null;
        description = "Optional automatic compaction threshold by uncompacted canonical history characters (`site.compaction.max_chars`).";
      };
    };

    spiffe = spiffeOptions // {
      requireForPeers = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Require verified SPIFFE `/site/<origin_site>` mTLS on `/fed/v1/inbox` and `/fed/v1/peer/*`.";
      };

      directorySpiffePath = lib.mkOption {
        type = lib.types.str;
        default = "/directory";
        description = "Expected SPIFFE URI path when dialing `directoryUrl` (`site.directory_spiffe_path`).";
      };

      autoAcceptPeers = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        description = "SPIFFE ID or site patterns automatically accepted for inbound peer pairing (`spiffe.auto_accept_peers`).";
      };

      peers = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        description = "Declarative peer HTTPS endpoints automatically bootstrapped over SPIFFE mTLS (`spiffe.peers`).";
      };
    };

    databasePath = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Optional SQLite database path (`site.database_url`). When `null`, defaults to `<stateDir>/site.db`.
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
        assertion = cfg.enable -> (isLoopback cfg.listenAddress || cfg.allowNonLoopback);
        message = ''
          services.chobits.listenAddress (${cfg.listenAddress}) is not a loopback address.
          Set services.chobits.allowNonLoopback = true to expose Chobits outside localhost.
        '';
      }
      {
        assertion =
          (cfg.enable && cfg.proxyListenAddress != null)
          -> !(
            cfg.proxyPort == cfg.port
            && (
              cfg.proxyListenAddress == cfg.listenAddress
              || cfg.proxyListenAddress == "0.0.0.0"
              || cfg.listenAddress == "0.0.0.0"
              || cfg.proxyListenAddress == "::"
              || cfg.listenAddress == "::"
            )
          );
        message = "services.chobits.proxyListenAddress/proxyPort must not collide with services.chobits.listenAddress/port.";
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

    users.groups.${cfg.proxyGroup} = lib.mkIf (
      cfg.enable && cfg.enableProxySocket && cfg.createProxyGroup
    ) { };

    environment.systemPackages = lib.optional cfg.enable cfg.package;

    # Populate `/etc/chobits/config.json` declaratively via `services.chobits.settings`
    # so `chobits.service`, supervised workers, and console subcommands (`chobits status`,
    # `chobits configure --admin`, `chobits peer`) share one single source of truth.
    services.chobits.settings = lib.mkIf cfg.enable (
      {
        site =
          {
            id = lib.mkDefault cfg.siteId;
            state_dir = lib.mkDefault cfg.stateDir;
            runtime_dir = lib.mkDefault cfg.runtimeDir;
            workspaces_dir = lib.mkDefault cfg.workspacesDir;
            http =
              {
                listen_addr = lib.mkDefault "${formatHost cfg.listenAddress}:${toString cfg.port}";
                proxy_socket = lib.mkDefault cfg.proxySocket;
                enable_proxy_socket = lib.mkDefault cfg.enableProxySocket;
                admin_socket = lib.mkDefault cfg.adminSocket;
                enable_admin_socket = lib.mkDefault cfg.enableAdminSocket;
                allow_non_loopback = lib.mkDefault cfg.allowNonLoopback;
              }
              // lib.optionalAttrs (cfg.proxyListenAddress != null) {
                proxy_listen_addr = lib.mkDefault "${formatHost cfg.proxyListenAddress}:${toString cfg.proxyPort}";
              }
              // lib.optionalAttrs (cfg.trustedProxies != [ ]) {
                trusted_proxies = lib.mkDefault cfg.trustedProxies;
              }
              // lib.optionalAttrs (effectivePeerListenAddress != null) {
                peer_listen_addr = lib.mkDefault "${formatHost effectivePeerListenAddress}:${toString cfg.peerPort}";
              }
              // lib.optionalAttrs (cfg.siteEndpoint != null) {
                public_url = lib.mkDefault cfg.siteEndpoint;
              };
          }
          // lib.optionalAttrs (cfg.directoryUrl != null) {
            directory_url = lib.mkDefault cfg.directoryUrl;
          }
          // lib.optionalAttrs (cfg.databasePath != null) {
            database_url = lib.mkDefault cfg.databasePath;
          }
          // lib.optionalAttrs (cfg.studioDist != null) {
            studio_dist = lib.mkDefault (toString cfg.studioDist);
          }
          // lib.optionalAttrs (cfg.autoCompact.maxTurns != null || cfg.autoCompact.maxChars != null) {
            compaction =
              lib.optionalAttrs (cfg.autoCompact.maxTurns != null) {
                max_turns = lib.mkDefault cfg.autoCompact.maxTurns;
              }
              // lib.optionalAttrs (cfg.autoCompact.maxChars != null) {
                max_chars = lib.mkDefault cfg.autoCompact.maxChars;
              };
          }
          // lib.optionalAttrs cfg.spiffe.enable {
            require_spiffe_peers = lib.mkDefault cfg.spiffe.requireForPeers;
            directory_spiffe_path = lib.mkDefault cfg.spiffe.directorySpiffePath;
          };
      }
      // lib.optionalAttrs (cfg.spiffe.enable || cfg.spiffe.autoAcceptPeers != [ ] || cfg.spiffe.peers != [ ] || cfg.spiffe.trustDomains != [ ]) {
        spiffe =
          lib.optionalAttrs cfg.spiffe.enable {
            socket = lib.mkDefault cfg.spiffe.socketPath;
          }
          // lib.optionalAttrs (cfg.spiffe.trustDomains != [ ]) {
            trust_domains = lib.mkDefault cfg.spiffe.trustDomains;
          }
          // lib.optionalAttrs (cfg.spiffe.autoAcceptPeers != [ ]) {
            auto_accept_peers = lib.mkDefault cfg.spiffe.autoAcceptPeers;
          }
          // lib.optionalAttrs (cfg.spiffe.peers != [ ]) {
            peers = lib.mkDefault cfg.spiffe.peers;
          };
      }
    );

    systemd.tmpfiles.rules =
      lib.optional (cfg.enable && cfg.stateDir != "/var/lib/chobits")
        "d '${cfg.stateDir}' 0750 ${cfg.user} ${cfg.group} -"
      ++ lib.optional cfg.enable
        "d '${cfg.runtimeDir}' 0751 ${cfg.user} ${cfg.group} -"
      ++ lib.optional (
        cfg.enable && cfg.enableProxySocket && lib.hasPrefix "${cfg.runtimeDir}/proxy/" cfg.proxySocket
      ) "d '${cfg.runtimeDir}/proxy' 2750 ${cfg.user} ${cfg.proxyGroup} -";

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
        path =
          [ pkgs.gitMinimal ]
          ++ lib.optionals hasSupervisedWorkerEntries (
            cfg.harnessPackages
            ++ [
              cfg.workersPackage
              pkgs.bubblewrap
              "/run/current-system/sw"
            ]
          );
        environment =
          lib.optionalAttrs (cfg.studioDist != null) {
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
        cfg.enable && cfg.proxyListenAddress != null && cfg.openProxyFirewall
      ) cfg.proxyPort
      ++ lib.optional (
        cfg.enable && effectivePeerListenAddress != null && cfg.openPeerFirewall
      ) cfg.peerPort
      ++ lib.optional (dirCfg.enable && dirCfg.openFirewall) dirCfg.port;
  };
}
