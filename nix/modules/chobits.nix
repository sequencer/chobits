{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.chobits;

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

  addrsOverlap =
    a: b:
    a == b
    || a == "0.0.0.0"
    || b == "0.0.0.0"
    || a == "::"
    || b == "::";

  effectivePeerListenAddress =
    if cfg.peerListenAddress != null then
      cfg.peerListenAddress
    else if cfg.spiffe.enable && cfg.siteEndpoint != null then
      "0.0.0.0"
    else
      null;

  effectiveBabylonPeerListenAddress =
    if cfg.babylon.peerListenAddress != null then
      cfg.babylon.peerListenAddress
    else if cfg.babylon.peerOrigin != null then
      "0.0.0.0"
    else
      null;

  hasExplicitInternalTls =
    cfg.internal.caBundleFile != null
    || cfg.internal.coreCertFile != null
    || cfg.internal.coreKeyFile != null
    || cfg.internal.babylonCertFile != null
    || cfg.internal.babylonKeyFile != null
    || cfg.internal.aigisCertFile != null
    || cfg.internal.aigisKeyFile != null;

  autoInternalMtls = !cfg.spiffe.enable && !hasExplicitInternalTls;

  internalMtlsDir = "${cfg.stateDir}/credentials/internal-mtls";

  effectiveInternalCa =
    if cfg.internal.caBundleFile != null then
      cfg.internal.caBundleFile
    else if autoInternalMtls then
      "${internalMtlsDir}/ca.pem"
    else
      null;

  effectiveInternalCoreCert =
    if cfg.internal.coreCertFile != null then
      cfg.internal.coreCertFile
    else if autoInternalMtls then
      "${internalMtlsDir}/core/cert.pem"
    else
      null;

  effectiveInternalCoreKey =
    if cfg.internal.coreKeyFile != null then
      cfg.internal.coreKeyFile
    else if autoInternalMtls then
      "${internalMtlsDir}/core/key.pem"
    else
      null;

  effectiveInternalBabylonCert =
    if cfg.internal.babylonCertFile != null then
      cfg.internal.babylonCertFile
    else if autoInternalMtls then
      "${internalMtlsDir}/babylon/cert.pem"
    else
      null;

  effectiveInternalBabylonKey =
    if cfg.internal.babylonKeyFile != null then
      cfg.internal.babylonKeyFile
    else if autoInternalMtls then
      "${internalMtlsDir}/babylon/key.pem"
    else
      null;

  effectiveInternalAigisCert =
    if cfg.internal.aigisCertFile != null then
      cfg.internal.aigisCertFile
    else if autoInternalMtls then
      "${internalMtlsDir}/aigis/cert.pem"
    else
      null;

  effectiveInternalAigisKey =
    if cfg.internal.aigisKeyFile != null then
      cfg.internal.aigisKeyFile
    else if autoInternalMtls then
      "${internalMtlsDir}/aigis/key.pem"
    else
      null;

  coreCredentials =
    lib.optional (cfg.workerTokenFile != null) "worker-token:${cfg.workerTokenFile}"
    ++ lib.optionals (effectiveInternalCa != null) [
      "internal-mtls-ca:${effectiveInternalCa}"
      "internal-mtls-cert:${effectiveInternalCoreCert}"
      "internal-mtls-key:${effectiveInternalCoreKey}"
    ];

  babylonCredentials = lib.optionals (effectiveInternalCa != null) [
    "internal-mtls-ca:${effectiveInternalCa}"
    "internal-mtls-cert:${effectiveInternalBabylonCert}"
    "internal-mtls-key:${effectiveInternalBabylonKey}"
  ];

  aigisCredentials = lib.optionals (effectiveInternalCa != null) [
    "internal-mtls-ca:${effectiveInternalCa}"
    "internal-mtls-cert:${effectiveInternalAigisCert}"
    "internal-mtls-key:${effectiveInternalAigisKey}"
  ];

  tcpListeners =
    [
      {
        name = "worker API (listenAddress/port)";
        addr = cfg.listenAddress;
        port = cfg.port;
      }
      {
        name = "core internal (internal.coreListenAddress/corePort)";
        addr = cfg.internal.coreListenAddress;
        port = cfg.internal.corePort;
      }
      {
        name = "babylon ingress (babylon.ingressListenAddress/ingressPort)";
        addr = cfg.babylon.ingressListenAddress;
        port = cfg.babylon.ingressPort;
      }
      {
        name = "babylon internal (babylon.internalListenAddress/internalPort)";
        addr = cfg.babylon.internalListenAddress;
        port = cfg.babylon.internalPort;
      }
    ]
    ++ lib.optional (cfg.authGatewayListenAddress != null) {
      name = "auth gateway (authGatewayListenAddress/authGatewayPort)";
      addr = cfg.authGatewayListenAddress;
      port = cfg.authGatewayPort;
    }
    ++ lib.optional (cfg.studioStaticListenAddress != null) {
      name = "studio static (studioStaticListenAddress/studioStaticPort)";
      addr = cfg.studioStaticListenAddress;
      port = cfg.studioStaticPort;
    }
    ++ lib.optional (effectivePeerListenAddress != null) {
      name = "peer mTLS (peerListenAddress/peerPort)";
      addr = effectivePeerListenAddress;
      port = cfg.peerPort;
    }
    ++ lib.optional (effectiveBabylonPeerListenAddress != null) {
      name = "babylon peer mTLS (babylon.peerListenAddress/peerPort)";
      addr = effectiveBabylonPeerListenAddress;
      port = cfg.babylon.peerPort;
    }
    ++ lib.optionals cfg.aigis.enable [
      {
        name = "aigis ingress (aigis.ingressListenAddress/ingressPort)";
        addr = cfg.aigis.ingressListenAddress;
        port = cfg.aigis.ingressPort;
      }
      {
        name = "aigis internal (aigis.internalListenAddress/internalPort)";
        addr = cfg.aigis.internalListenAddress;
        port = cfg.aigis.internalPort;
      }
    ];

  portCollisions = lib.concatLists (
    lib.imap0 (
      i: a:
      lib.concatLists (
        lib.imap0 (
          j: b:
          lib.optional (j > i && a.port == b.port && addrsOverlap a.addr b.addr)
            "${a.name} collides with ${b.name} on port ${toString a.port}"
        ) tcpListeners
      )
    ) tcpListeners
  );
in
{
  imports = [
    ./settings.nix
    (lib.mkRemovedOptionModule [ "services" "chobits" "preview" "port" ] ''
      The standalone preview port has been retired. Workspace previews now share
      aigis.service's unified host ingress listener configured via
      `services.chobits.aigis.ingressListenAddress` and
      `services.chobits.aigis.ingressPort`.
    '')
  ];

  options.services.chobits = {
    enable = lib.mkEnableOption "Chobits federation site services (core, Babylon, and optional Aigis)";

    package = lib.mkPackageOption pkgs "chobits" {
      extraDescription = "Must provide `chobits`, `babylon`, `aigis`, and wrapped `share/chobits/studio`.";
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
      enable = lib.mkEnableOption "the isolated Chobits preview gateway hosted on aigis.service";
      domain = lib.mkOption {
        type = lib.types.str;
        description = "Preview DNS suffix without a wildcard, e.g. preview.example.org.";
      };
      studioOrigin = lib.mkOption {
        type = lib.types.str;
        description = "Public HTTPS Studio origin without a trailing slash.";
      };
      plugins = lib.mkOption {
        type = lib.types.listOf (
          lib.types.submodule {
            options = {
              directory = lib.mkOption { type = lib.types.str; };
              bin = lib.mkOption {
                type = lib.types.nullOr lib.types.str;
                default = null;
              };
              assets = lib.mkOption {
                type = lib.types.nullOr lib.types.str;
                default = null;
              };
            };
          }
        );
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
        Select TCP with authGatewayListenAddress, or set both options to null to disable Studio APIs.
      '';
    };

    studioStaticListenAddress = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Optional dedicated IP address for unauthenticated static Studio SPA assets
        (`site.studio_static.listen_addr`). Independent of `auth_gateway` so reverse proxies
        can serve Studio HTML/JS/CSS without OAuth bypass rules or cookie forwarding.
      '';
    };

    studioStaticPort = lib.mkOption {
      type = lib.types.port;
      default = 8795;
      description = "TCP port for the dedicated Studio static asset listener when `studioStaticListenAddress != null`.";
    };

    allowNonLoopbackStudioStatic = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Allow binding `services.chobits.studioStaticListenAddress` outside loopback (`site.studio_static.allow_non_loopback`).";
    };

    openStudioStaticFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Whether to open `services.chobits.studioStaticPort` in the NixOS firewall when `studioStaticListenAddress != null`.";
    };

    studioStaticSocket = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default =
        if
          cfg.studioStaticListenAddress == null
          && (cfg.authGatewayListenAddress != null || cfg.authGatewaySocket != null)
        then
          "${cfg.runtimeDir}/studio/http.sock"
        else
          null;
      defaultText = lib.literalExpression ''"${config.services.chobits.runtimeDir}/studio/http.sock" when auth_gateway is enabled and studioStaticListenAddress is null'';
      description = ''
        Unix socket for unauthenticated static Studio SPA assets (`site.studio_static.socket_path`).
        Select TCP with `studioStaticListenAddress`, or set both options to `null` to disable static Studio serving.
      '';
    };

    studioStaticGroup = lib.mkOption {
      type = lib.types.str;
      default = cfg.authGatewayGroup;
      defaultText = lib.literalExpression "config.services.chobits.authGatewayGroup";
      description = "Unix group granted read/write access to `services.chobits.studioStaticSocket`.";
    };

    adminSocket = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.runtimeDir}/admin.sock";
      defaultText = lib.literalExpression ''"''${config.services.chobits.runtimeDir}/admin.sock"'';
      description = ''
        Local console control Unix domain socket path (`site.admin_socket_path`, mode `0600`)
        used by `chobits peer` and `chobits person` commands without OIDC user credentials.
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
        Required for multi-host or multi-VM federation where peer sites or remote workers reach the worker API.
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

    stateDir = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/chobits";
      description = "Persistent state directory storing core's `site.db` and `credentials/`, plus `blobs/` (owned by `babylon`) and `workspaces/` (owned by `aigis`) (`paths.state_dir`).";
    };

    runtimeDir = lib.mkOption {
      type = lib.types.str;
      default = "/run/chobits";
      description = "Ephemeral runtime directory for `admin.sock`, `proxy/http.sock`, and `studio/http.sock` (`paths.runtime_dir`).";
    };

    workspacesDir = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.stateDir}/workspaces";
      defaultText = lib.literalExpression ''"''${config.services.chobits.stateDir}/workspaces"'';
      description = "Per-ThreadRef workspaces root directory (`paths.workspaces_dir`, `<workspaces_dir>/<workspace_id>`, `0700 aigis:aigis`).";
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
      description = "Optional path to prebuilt `studio/dist` static assets (`site.studio_assets_dir`).";
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = "chobits";
      description = "Unix user account running `chobits.service` (core site server).";
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "chobits";
      description = "Unix group running `chobits.service` (core site server).";
    };

    workerTokenFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Runtime path to a file containing the raw bearer token shared between the Chobits core
        server and its HTTP workers. Loaded via systemd `LoadCredential` (`worker-token`) so
        secrets are never written into `/nix/store` or exposed to `babylon`/`aigis`.
      '';
    };

    environmentFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Runtime path to a systemd `EnvironmentFile` (`KEY=VALUE` lines) for passing secrets to
        `chobits.service` (e.g. `CHOBITS_WORKER_TOKEN`).
      '';
    };

    extraEnvironment = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      default = { };
      description = "Additional environment variables passed to `chobits.service`.";
    };

    restartSec = lib.mkOption {
      type = lib.types.str;
      default = "1s";
      description = "Systemd `RestartSec` for `chobits.service`.";
    };

    memoryMax = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Optional systemd `MemoryMax` resource limit for `chobits.service`.";
    };

    tasksMax = lib.mkOption {
      type = lib.types.int;
      default = 2048;
      description = "Systemd `TasksMax` resource limit for `chobits.service`.";
    };

    babylon = {
      user = lib.mkOption {
        type = lib.types.str;
        default = "babylon";
        description = "Unix user account running `babylon.service`.";
      };

      group = lib.mkOption {
        type = lib.types.str;
        default = "babylon";
        description = "Unix group running `babylon.service`.";
      };

      stateDir = lib.mkOption {
        type = lib.types.str;
        default = "/var/lib/babylon";
        description = "Private persistent state directory owned exclusively by `babylon.service` (`0700`).";
      };

      blobsDir = lib.mkOption {
        type = lib.types.str;
        default = "${cfg.stateDir}/blobs";
        defaultText = lib.literalExpression ''"''${config.services.chobits.stateDir}/blobs"'';
        description = "Filesystem blob root directory owned exclusively by `babylon.service` (`0700`).";
      };

      ingressListenAddress = lib.mkOption {
        type = lib.types.str;
        default = "127.0.0.1";
        description = "IP address for the Babylon client artifact ingress listener (`site.babylon.listen_addr`).";
      };

      ingressPort = lib.mkOption {
        type = lib.types.port;
        default = 8791;
        description = "TCP port for the Babylon client artifact ingress listener.";
      };

      allowNonLoopbackIngress = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Allow binding the Babylon client ingress listener outside loopback.";
      };

      openIngressFirewall = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Whether to open `services.chobits.babylon.ingressPort` in the NixOS firewall.";
      };

      publicOrigin = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "https://babylon.example.org";
        description = "Public origin advertised to Studio and workers (`site.babylon.public_origin`, `babylonOrigin`).";
      };

      peerListenAddress = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = ''
          Optional IP address for the Babylon peer blob mTLS listener (`site.babylon.peer_listen_addr`).
          Defaults to `0.0.0.0` when `services.chobits.babylon.peerOrigin` is set.
        '';
      };

      peerPort = lib.mkOption {
        type = lib.types.port;
        default = 8793;
        description = "TCP port for the Babylon peer blob mTLS listener.";
      };

      openPeerFirewall = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Whether to open `services.chobits.babylon.peerPort` in the NixOS firewall.";
      };

      peerOrigin = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "https://site-a.internal:8793";
        description = "Reachable HTTPS Babylon peer origin advertised to federated peers as `features.babylon_origin` (`site.babylon.peer_origin`).";
      };

      internalListenAddress = lib.mkOption {
        type = lib.types.str;
        default = "127.0.0.1";
        description = "Loopback IP address for the Babylon internal mTLS listener (`site.babylon.internal_listen_addr`). Must be loopback.";
      };

      internalPort = lib.mkOption {
        type = lib.types.port;
        default = 18791;
        description = "Loopback TCP port for the Babylon internal mTLS listener.";
      };

      environmentFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional runtime systemd `EnvironmentFile` for `babylon.service` (e.g., S3 object storage credentials).";
      };

      extraEnvironment = lib.mkOption {
        type = lib.types.attrsOf lib.types.str;
        default = { };
        description = "Additional environment variables passed to `babylon.service`.";
      };

      restartSec = lib.mkOption {
        type = lib.types.str;
        default = "1s";
        description = "Systemd `RestartSec` for `babylon.service`.";
      };

      memoryMax = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional systemd `MemoryMax` resource limit for `babylon.service`.";
      };

      tasksMax = lib.mkOption {
        type = lib.types.int;
        default = 2048;
        description = "Systemd `TasksMax` resource limit for `babylon.service`.";
      };
    };

    aigis = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Whether to enable `aigis.service` (workspace file APIs, Git operations,
          and unified preview gateway). When `false`, `site.aigis` is emitted as `null`
          (disabled), no Aigis service is started, and core reports `"aigis": "disabled"`.
        '';
      };

      user = lib.mkOption {
        type = lib.types.str;
        default = "aigis";
        description = "Unix user account running `aigis.service` (also shared by co-located `chobits-worker@` instances).";
      };

      group = lib.mkOption {
        type = lib.types.str;
        default = "aigis";
        description = "Unix group running `aigis.service` (also shared by co-located `chobits-worker@` instances).";
      };

      stateDir = lib.mkOption {
        type = lib.types.str;
        default = "/var/lib/aigis";
        description = "Private persistent state and temporary staging/Git credential directory owned exclusively by `aigis.service` (`0700`).";
      };

      ingressListenAddress = lib.mkOption {
        type = lib.types.str;
        default = "127.0.0.1";
        description = "IP address for the unified Aigis + Preview host ingress listener (`site.aigis.listen_addr`).";
      };

      ingressPort = lib.mkOption {
        type = lib.types.port;
        default = 8790;
        description = "TCP port for the unified Aigis + Preview host ingress listener.";
      };

      allowNonLoopbackIngress = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Allow binding the Aigis ingress listener outside loopback.";
      };

      openIngressFirewall = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Whether to open `services.chobits.aigis.ingressPort` in the NixOS firewall.";
      };

      publicOrigin = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "https://aigis.example.org";
        description = "Public origin advertised to Studio (`site.aigis.public_origin`, `aigisOrigin`).";
      };

      maxUploadBytes = lib.mkOption {
        type = lib.types.nullOr lib.types.int;
        default = null;
        description = "Optional maximum workspace file upload size in bytes (`site.aigis.max_upload_bytes`, default 512 MiB).";
      };

      internalListenAddress = lib.mkOption {
        type = lib.types.str;
        default = "127.0.0.1";
        description = "Loopback IP address for the Aigis internal mTLS listener (`site.aigis.internal_listen_addr`). Must be loopback.";
      };

      internalPort = lib.mkOption {
        type = lib.types.port;
        default = 18792;
        description = "Loopback TCP port for the Aigis internal mTLS listener.";
      };

      environmentFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional runtime systemd `EnvironmentFile` for `aigis.service`.";
      };

      extraEnvironment = lib.mkOption {
        type = lib.types.attrsOf lib.types.str;
        default = { };
        description = "Additional environment variables passed to `aigis.service`.";
      };

      restartSec = lib.mkOption {
        type = lib.types.str;
        default = "1s";
        description = "Systemd `RestartSec` for `aigis.service`.";
      };

      memoryMax = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional systemd `MemoryMax` resource limit for `aigis.service`.";
      };

      tasksMax = lib.mkOption {
        type = lib.types.int;
        default = 4096;
        description = "Systemd `TasksMax` resource limit for `aigis.service`.";
      };
    };

    internal = {
      coreListenAddress = lib.mkOption {
        type = lib.types.str;
        default = "127.0.0.1";
        description = "Loopback IP address for the core internal callback mTLS listener (`site.internal.core_listen_addr`). Must be loopback.";
      };

      corePort = lib.mkOption {
        type = lib.types.port;
        default = 18790;
        description = "Loopback TCP port for the core internal callback mTLS listener.";
      };

      caBundleFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = ''
          Optional path to the internal mTLS CA bundle PEM (`site.internal.ca_cert_file`).
          When `null` and SPIFFE is disabled, a local internal CA and per-service leaf certificates
          are provisioned under `<stateDir>/credentials/internal-mtls/`.
        '';
      };

      coreCertFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional path to core's internal mTLS leaf certificate PEM (loaded via systemd `LoadCredential`).";
      };

      coreKeyFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional path to core's internal mTLS private key PEM (loaded via systemd `LoadCredential`).";
      };

      babylonCertFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional path to Babylon's internal mTLS leaf certificate PEM (loaded via systemd `LoadCredential`).";
      };

      babylonKeyFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional path to Babylon's internal mTLS private key PEM (loaded via systemd `LoadCredential`).";
      };

      aigisCertFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional path to Aigis's internal mTLS leaf certificate PEM (loaded via systemd `LoadCredential`).";
      };

      aigisKeyFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional path to Aigis's internal mTLS private key PEM (loaded via systemd `LoadCredential`).";
      };
    };

    spiffe = spiffeOptions // {
      requireForPeers = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Require verified SPIFFE `/site/<origin_site>` mTLS on `/peer/v1/threads/*` and other `/peer/v1/*` routes.";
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
        assertion =
          cfg.enable -> (cfg.authGatewayListenAddress == null || cfg.authGatewaySocket == null);
        message = "Choose either authGatewaySocket or authGatewayListenAddress.";
      }
      {
        assertion =
          cfg.enable -> (cfg.studioStaticListenAddress == null || cfg.studioStaticSocket == null);
        message = "Choose either studioStaticSocket or studioStaticListenAddress.";
      }
      {
        assertion =
          (cfg.enable && cfg.studioStaticListenAddress != null)
          -> (isLoopback cfg.studioStaticListenAddress || cfg.allowNonLoopbackStudioStatic);
        message = ''
          services.chobits.studioStaticListenAddress (${cfg.studioStaticListenAddress}) is not a loopback address.
          Set services.chobits.allowNonLoopbackStudioStatic = true to expose Studio static assets outside localhost.
        '';
      }
      {
        assertion = (cfg.enable && effectivePeerListenAddress != null) -> cfg.siteEndpoint != null;
        message = "Federation requires services.chobits.siteEndpoint (the advertised HTTPS origin).";
      }
      {
        assertion =
          (cfg.enable && effectiveBabylonPeerListenAddress != null) -> cfg.babylon.peerOrigin != null;
        message = "Babylon peer mTLS requires services.chobits.babylon.peerOrigin (the advertised HTTPS origin).";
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
          cfg.enable -> (isLoopback cfg.babylon.ingressListenAddress || cfg.babylon.allowNonLoopbackIngress);
        message = ''
          services.chobits.babylon.ingressListenAddress (${cfg.babylon.ingressListenAddress}) is not a loopback address.
          Set services.chobits.babylon.allowNonLoopbackIngress = true to expose Babylon ingress outside localhost.
        '';
      }
      {
        assertion =
          (cfg.enable && cfg.aigis.enable)
          -> (isLoopback cfg.aigis.ingressListenAddress || cfg.aigis.allowNonLoopbackIngress);
        message = ''
          services.chobits.aigis.ingressListenAddress (${cfg.aigis.ingressListenAddress}) is not a loopback address.
          Set services.chobits.aigis.allowNonLoopbackIngress = true to expose Aigis ingress outside localhost.
        '';
      }
      {
        assertion = cfg.enable -> isLoopback cfg.internal.coreListenAddress;
        message = "services.chobits.internal.coreListenAddress (${cfg.internal.coreListenAddress}) must be a loopback address.";
      }
      {
        assertion = cfg.enable -> isLoopback cfg.babylon.internalListenAddress;
        message = "services.chobits.babylon.internalListenAddress (${cfg.babylon.internalListenAddress}) must be a loopback address.";
      }
      {
        assertion = (cfg.enable && cfg.aigis.enable) -> isLoopback cfg.aigis.internalListenAddress;
        message = "services.chobits.aigis.internalListenAddress (${cfg.aigis.internalListenAddress}) must be a loopback address.";
      }
      {
        assertion = (cfg.enable && cfg.preview.enable) -> cfg.aigis.enable;
        message = "services.chobits.preview.enable requires services.chobits.aigis.enable = true.";
      }
      {
        assertion =
          (cfg.enable && hasExplicitInternalTls)
          -> (
            cfg.internal.caBundleFile != null
            && cfg.internal.coreCertFile != null
            && cfg.internal.coreKeyFile != null
            && cfg.internal.babylonCertFile != null
            && cfg.internal.babylonKeyFile != null
            && (!cfg.aigis.enable || (cfg.internal.aigisCertFile != null && cfg.internal.aigisKeyFile != null))
          );
        message = "When specifying explicit services.chobits.internal TLS files, set caBundleFile and matching cert/key files for every enabled site service.";
      }
      {
        assertion = !cfg.enable || portCollisions == [ ];
        message = "Chobits listener port collision: ${lib.concatStringsSep "; " portCollisions}";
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

    users.users.babylon = lib.mkIf (cfg.enable && cfg.babylon.user == "babylon") {
      isSystemUser = true;
      uid = lib.mkDefault 975;
      group = cfg.babylon.group;
      home = cfg.babylon.stateDir;
      createHome = false;
    };

    users.groups.babylon = lib.mkIf (cfg.enable && cfg.babylon.group == "babylon") {
      gid = lib.mkDefault 975;
    };

    users.users.aigis =
      lib.mkIf (cfg.enable && cfg.aigis.enable && cfg.aigis.user == "aigis") {
        isSystemUser = true;
        uid = lib.mkDefault 976;
        group = cfg.aigis.group;
        home = lib.mkDefault cfg.aigis.stateDir;
        createHome = false;
      };

    users.groups.aigis =
      lib.mkIf (cfg.enable && cfg.aigis.enable && cfg.aigis.group == "aigis") {
        gid = lib.mkDefault 976;
      };

    users.groups.${cfg.authGatewayGroup} = lib.mkIf (
      cfg.enable
      && cfg.createAuthGatewayGroup
      && (
        cfg.authGatewaySocket != null
        || (cfg.studioStaticSocket != null && cfg.studioStaticGroup == cfg.authGatewayGroup)
      )
    ) { };

    environment.systemPackages = lib.optional cfg.enable cfg.package;

    # Populate `/etc/chobits/config.json` declaratively via `services.chobits.settings`
    # so `chobits.service`, `babylon.service`, `aigis.service`,
    # worker units, and console subcommands (`chobits status`, `chobits person`,
    # `chobits peer`) share one single source of truth.
    services.chobits.settings = lib.mkIf cfg.enable (
      {
        paths = {
          state_dir = lib.mkDefault cfg.stateDir;
          runtime_dir = lib.mkDefault cfg.runtimeDir;
          workspaces_dir = lib.mkDefault cfg.workspacesDir;
        };
        site =
          {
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
            studio_static = lib.mkDefault (
              if cfg.studioStaticListenAddress != null then
                {
                  listen_addr = "${formatHost cfg.studioStaticListenAddress}:${toString cfg.studioStaticPort}";
                  allow_non_loopback = cfg.allowNonLoopbackStudioStatic;
                }
              else if cfg.studioStaticSocket != null then
                {
                  socket_path = cfg.studioStaticSocket;
                }
              else
                null
            );
            babylon =
              {
                internal_listen_addr = lib.mkDefault "${formatHost cfg.babylon.internalListenAddress}:${toString cfg.babylon.internalPort}";
                listen_addr = lib.mkDefault "${formatHost cfg.babylon.ingressListenAddress}:${toString cfg.babylon.ingressPort}";
                allow_non_loopback = lib.mkDefault cfg.babylon.allowNonLoopbackIngress;
              }
              // lib.optionalAttrs (cfg.babylon.publicOrigin != null) {
                public_origin = lib.mkDefault cfg.babylon.publicOrigin;
              }
              // lib.optionalAttrs (effectiveBabylonPeerListenAddress != null) {
                peer_listen_addr = lib.mkDefault "${formatHost effectiveBabylonPeerListenAddress}:${toString cfg.babylon.peerPort}";
              }
              // lib.optionalAttrs (cfg.babylon.peerOrigin != null) {
                peer_origin = lib.mkDefault cfg.babylon.peerOrigin;
              };
            aigis = lib.mkDefault (
              if cfg.aigis.enable then
                {
                  internal_listen_addr = "${formatHost cfg.aigis.internalListenAddress}:${toString cfg.aigis.internalPort}";
                  listen_addr = "${formatHost cfg.aigis.ingressListenAddress}:${toString cfg.aigis.ingressPort}";
                  allow_non_loopback = cfg.aigis.allowNonLoopbackIngress;
                }
                // lib.optionalAttrs (cfg.aigis.publicOrigin != null) {
                  public_origin = cfg.aigis.publicOrigin;
                }
                // lib.optionalAttrs (cfg.aigis.maxUploadBytes != null) {
                  max_upload_bytes = cfg.aigis.maxUploadBytes;
                }
                // lib.optionalAttrs cfg.preview.enable {
                  preview = {
                    studio_origin = cfg.preview.studioOrigin;
                    inherit (cfg.preview) domain;
                    plugins = map (lib.filterAttrs (_: v: v != null)) cfg.preview.plugins;
                  };
                }
              else
                null
            );
            internal =
              {
                core_listen_addr = lib.mkDefault "${formatHost cfg.internal.coreListenAddress}:${toString cfg.internal.corePort}";
              }
              // lib.optionalAttrs (effectiveInternalCa != null) {
                ca_cert_file = lib.mkDefault effectiveInternalCa;
                core_cert = lib.mkDefault effectiveInternalCoreCert;
                core_key = lib.mkDefault effectiveInternalCoreKey;
                babylon_cert = lib.mkDefault effectiveInternalBabylonCert;
                babylon_key = lib.mkDefault effectiveInternalBabylonKey;
              }
              // lib.optionalAttrs (effectiveInternalCa != null && cfg.aigis.enable) {
                aigis_cert = lib.mkDefault effectiveInternalAigisCert;
                aigis_key = lib.mkDefault effectiveInternalAigisKey;
              };
          }
          // lib.optionalAttrs (cfg.babylon.blobsDir != "${cfg.stateDir}/blobs") {
            blobs = {
              root_dir = lib.mkDefault cfg.babylon.blobsDir;
            };
          }
          // lib.optionalAttrs (cfg.databasePath != null) {
            database_path = lib.mkDefault cfg.databasePath;
          }
          // lib.optionalAttrs (cfg.studioDist != null) {
            studio_assets_dir = lib.mkDefault (toString cfg.studioDist);
          }
          // lib.optionalAttrs (effectivePeerListenAddress != null) {
            federation =
              {
                listen_addr = lib.mkDefault "${formatHost effectivePeerListenAddress}:${toString cfg.peerPort}";
                advertised_url = lib.mkDefault cfg.siteEndpoint;
              }
              // lib.optionalAttrs (cfg.spiffe.autoAcceptPeers != [ ]) {
                auto_accept_peers = lib.mkDefault cfg.spiffe.autoAcceptPeers;
              };
          };
      }
      // lib.optionalAttrs cfg.spiffe.enable {
        spiffe =
          {
            workload_socket = lib.mkDefault cfg.spiffe.socketPath;
          }
          // lib.optionalAttrs (cfg.spiffe.trustDomains != [ ]) {
            trust_domains = lib.mkDefault cfg.spiffe.trustDomains;
          };
      }
    );

    systemd.tmpfiles.rules =
      lib.optionals cfg.enable [
        "d '${cfg.stateDir}' 0711 ${cfg.user} ${cfg.group} -"
        "d '${cfg.stateDir}/credentials' 0711 ${cfg.user} ${cfg.group} -"
        "d '${cfg.runtimeDir}' 0751 ${cfg.user} ${cfg.group} -"
        "d '${cfg.babylon.blobsDir}' 0700 ${cfg.babylon.user} ${cfg.babylon.group} -"
      ]
      ++ lib.optional (cfg.enable && cfg.babylon.stateDir != "/var/lib/babylon")
        "d '${cfg.babylon.stateDir}' 0700 ${cfg.babylon.user} ${cfg.babylon.group} -"
      ++ lib.optionals (cfg.enable && cfg.aigis.enable) (
        [
          "d '${cfg.workspacesDir}' 0700 ${cfg.aigis.user} ${cfg.aigis.group} -"
        ]
        ++ lib.optional (cfg.aigis.stateDir != "/var/lib/aigis")
          "d '${cfg.aigis.stateDir}' 0700 ${cfg.aigis.user} ${cfg.aigis.group} -"
      )
      ++ lib.optional (
        cfg.enable
        && cfg.authGatewaySocket != null
        && lib.hasPrefix "${cfg.runtimeDir}/proxy/" cfg.authGatewaySocket
      ) "d '${cfg.runtimeDir}/proxy' 2750 ${cfg.user} ${cfg.authGatewayGroup} -"
      ++ lib.optional (
        cfg.enable
        && cfg.studioStaticSocket != null
        && lib.hasPrefix "${cfg.runtimeDir}/studio/" cfg.studioStaticSocket
      ) "d '${cfg.runtimeDir}/studio' 2750 ${cfg.user} ${cfg.studioStaticGroup} -";

    systemd.services = {
      chobits-internal-mtls-init = lib.mkIf (cfg.enable && autoInternalMtls) {
        description = "Provision local internal loopback mTLS certificates for Chobits site services";
        before =
          [
            "chobits.service"
            "babylon.service"
          ]
          ++ lib.optional cfg.aigis.enable "aigis.service";
        wantedBy = [ "multi-user.target" ];
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
        };
        script = ''
          set -euo pipefail
          umask 077
          base=${lib.escapeShellArg internalMtlsDir}
          install -d -m 0711 -o ${lib.escapeShellArg cfg.user} -g ${lib.escapeShellArg cfg.group} ${lib.escapeShellArg cfg.stateDir}
          install -d -m 0711 -o ${lib.escapeShellArg cfg.user} -g ${lib.escapeShellArg cfg.group} ${lib.escapeShellArg "${cfg.stateDir}/credentials"}
          install -d -m 0711 -o root -g root "$base"

          if [ ! -f "$base/ca.pem" ] || [ ! -f "$base/ca.key" ]; then
            ${lib.getExe pkgs.openssl} req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 \
              -nodes -days 3650 -subj "/CN=chobits-internal-ca" \
              -addext "basicConstraints=critical,CA:TRUE" \
              -addext "keyUsage=critical,keyCertSign,cRLSign" \
              -keyout "$base/ca.key" -out "$base/ca.pem"
            chmod 0600 "$base/ca.key"
            chmod 0644 "$base/ca.pem"
            chown root:root "$base/ca.key" "$base/ca.pem"
          fi

          # Leaf directories and keys stay owned by root:root (0700 / 0600) and are
          # injected exclusively by systemd PID 1 via LoadCredential into each unit's
          # private mount namespace, preventing co-located worker harnesses running as
          # `aigis` from reading `aigis.service`'s internal mTLS key from disk.
          issue_leaf() {
            local role="$1"
            local spiffe_path="$2"
            local dir="$base/$role"
            install -d -m 0700 -o root -g root "$dir"
            if [ ! -f "$dir/cert.pem" ] || [ ! -f "$dir/key.pem" ]; then
              local csr ext
              csr="$(mktemp)"
              ext="$(mktemp)"
              ${lib.getExe pkgs.openssl} req -new -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 \
                -nodes -subj "/CN=chobits-$role" -keyout "$dir/key.pem" -out "$csr"
              cat > "$ext" <<EOF
basicConstraints=critical,CA:FALSE
subjectAltName=URI:spiffe://local.chobits$spiffe_path,IP:127.0.0.1,IP:::1,DNS:localhost
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth,clientAuth
EOF
              ${lib.getExe pkgs.openssl} x509 -req -in "$csr" -days 3650 \
                -CA "$base/ca.pem" -CAkey "$base/ca.key" -CAcreateserial \
                -out "$dir/cert.pem" -extfile "$ext"
              rm -f "$csr" "$ext"
              chmod 0600 "$dir/key.pem"
              chmod 0644 "$dir/cert.pem"
              chown root:root "$dir/key.pem" "$dir/cert.pem"
            fi
          }

          issue_leaf core ${lib.escapeShellArg "/site/${cfg.siteId}"}
          issue_leaf babylon ${lib.escapeShellArg "/site/${cfg.siteId}/babylon"}
          ${lib.optionalString cfg.aigis.enable ''
            issue_leaf aigis ${lib.escapeShellArg "/site/${cfg.siteId}/aigis"}
          ''}
        '';
      };

      chobits = lib.mkIf cfg.enable {
        description = "Chobits core site server (${cfg.siteId})";
        after =
          [ "network-online.target" ]
          ++ lib.optional cfg.spiffe.enable "spire-agent.service"
          ++ lib.optional autoInternalMtls "chobits-internal-mtls-init.service";
        wants =
          [ "network-online.target" ]
          ++ lib.optional cfg.spiffe.enable "spire-agent.service"
          ++ lib.optional autoInternalMtls "chobits-internal-mtls-init.service";
        wantedBy = [ "multi-user.target" ];
        environment =
          { CHOBITS_CONFIG_FILE = "/etc/chobits/config.json"; }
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
            RestartSec = cfg.restartSec;
            UMask = "0077";
            LimitNOFILE = 65536;
            TasksMax = cfg.tasksMax;
            NoNewPrivileges = true;
            PrivateTmp = true;
          }
          // lib.optionalAttrs (cfg.memoryMax != null) {
            MemoryMax = cfg.memoryMax;
          }
          // lib.optionalAttrs (cfg.stateDir == "/var/lib/chobits") {
            StateDirectory = "chobits";
            StateDirectoryMode = "0711";
          }
          // lib.optionalAttrs (cfg.runtimeDir == "/run/chobits") {
            RuntimeDirectory = "chobits";
            RuntimeDirectoryMode = "0751";
            RuntimeDirectoryPreserve = "yes";
          }
          // lib.optionalAttrs (coreCredentials != [ ]) {
            LoadCredential = coreCredentials;
          }
          // lib.optionalAttrs (cfg.environmentFile != null) {
            EnvironmentFile = cfg.environmentFile;
          };
      };

      babylon = lib.mkIf cfg.enable {
        description = "Babylon artifact storage (${cfg.siteId})";
        after =
          [ "network-online.target" ]
          ++ lib.optional cfg.spiffe.enable "spire-agent.service"
          ++ lib.optional autoInternalMtls "chobits-internal-mtls-init.service";
        wants =
          [ "network-online.target" ]
          ++ lib.optional cfg.spiffe.enable "spire-agent.service"
          ++ lib.optional autoInternalMtls "chobits-internal-mtls-init.service";
        wantedBy = [ "multi-user.target" ];
        environment =
          { CHOBITS_CONFIG_FILE = "/etc/chobits/config.json"; }
          // cfg.babylon.extraEnvironment;
        serviceConfig =
          {
            User = cfg.babylon.user;
            Group = cfg.babylon.group;
            WorkingDirectory = cfg.babylon.stateDir;
            ExecStart = "${cfg.package}/bin/babylon";
            Restart = "on-failure";
            RestartSec = cfg.babylon.restartSec;
            UMask = "0077";
            LimitNOFILE = 65536;
            TasksMax = cfg.babylon.tasksMax;
            NoNewPrivileges = true;
            PrivateTmp = true;
            ProtectHome = true;
          }
          // lib.optionalAttrs (cfg.babylon.memoryMax != null) {
            MemoryMax = cfg.babylon.memoryMax;
          }
          // lib.optionalAttrs (cfg.babylon.stateDir == "/var/lib/babylon") {
            StateDirectory = "babylon";
            StateDirectoryMode = "0700";
          }
          // lib.optionalAttrs (babylonCredentials != [ ]) {
            LoadCredential = babylonCredentials;
          }
          // lib.optionalAttrs (cfg.babylon.environmentFile != null) {
            EnvironmentFile = cfg.babylon.environmentFile;
          };
      };

      aigis = lib.mkIf (cfg.enable && cfg.aigis.enable) {
        description = "Aigis workspace and previews (${cfg.siteId})";
        after =
          [ "network-online.target" ]
          ++ lib.optional cfg.spiffe.enable "spire-agent.service"
          ++ lib.optional autoInternalMtls "chobits-internal-mtls-init.service";
        wants =
          [ "network-online.target" ]
          ++ lib.optional cfg.spiffe.enable "spire-agent.service"
          ++ lib.optional autoInternalMtls "chobits-internal-mtls-init.service";
        wantedBy = [ "multi-user.target" ];
        path =
          [
            pkgs.gitMinimal
            pkgs.openssh
          ]
          ++ lib.optionals cfg.preview.enable [
            pkgs.bubblewrap
            pkgs.python3
          ];
        environment =
          { CHOBITS_CONFIG_FILE = "/etc/chobits/config.json"; }
          // cfg.aigis.extraEnvironment;
        serviceConfig =
          {
            User = cfg.aigis.user;
            Group = cfg.aigis.group;
            WorkingDirectory = cfg.aigis.stateDir;
            ExecStart = "${cfg.package}/bin/aigis";
            Restart = "on-failure";
            RestartSec = cfg.aigis.restartSec;
            UMask = "0077";
            LimitNOFILE = 65536;
            TasksMax = cfg.aigis.tasksMax;
            PrivateTmp = true;
            ProtectHome = true;
          }
          // lib.optionalAttrs (!cfg.preview.enable) {
            NoNewPrivileges = true;
          }
          // lib.optionalAttrs (cfg.aigis.memoryMax != null) {
            MemoryMax = cfg.aigis.memoryMax;
          }
          // lib.optionalAttrs (cfg.aigis.stateDir == "/var/lib/aigis") {
            StateDirectory = "aigis";
            StateDirectoryMode = "0700";
          }
          // lib.optionalAttrs (aigisCredentials != [ ]) {
            LoadCredential = aigisCredentials;
          }
          // lib.optionalAttrs (cfg.aigis.environmentFile != null) {
            EnvironmentFile = cfg.aigis.environmentFile;
          };
      };
    };

    networking.firewall.allowedTCPPorts =
      lib.optional (cfg.enable && cfg.openFirewall) cfg.port
      ++ lib.optional (
        cfg.enable && cfg.authGatewayListenAddress != null && cfg.openAuthGatewayFirewall
      ) cfg.authGatewayPort
      ++ lib.optional (
        cfg.enable && cfg.studioStaticListenAddress != null && cfg.openStudioStaticFirewall
      ) cfg.studioStaticPort
      ++ lib.optional (
        cfg.enable && effectivePeerListenAddress != null && cfg.openPeerFirewall
      ) cfg.peerPort
      ++ lib.optional (cfg.enable && cfg.babylon.openIngressFirewall) cfg.babylon.ingressPort
      ++ lib.optional (
        cfg.enable && effectiveBabylonPeerListenAddress != null && cfg.babylon.openPeerFirewall
      ) cfg.babylon.peerPort
      ++ lib.optional (
        cfg.enable && cfg.aigis.enable && cfg.aigis.openIngressFirewall
      ) cfg.aigis.ingressPort;
  };
}
