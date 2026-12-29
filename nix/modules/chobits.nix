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

  effectiveSharePeerListenAddress =
    if cfg.share.peerListenAddress != null then
      cfg.share.peerListenAddress
    else if cfg.share.peerOrigin != null then
      "0.0.0.0"
    else
      null;

  hasExplicitInternalTls =
    cfg.internal.caBundleFile != null
    || cfg.internal.coreCertFile != null
    || cfg.internal.coreKeyFile != null
    || cfg.internal.shareCertFile != null
    || cfg.internal.shareKeyFile != null
    || cfg.internal.workspaceCertFile != null
    || cfg.internal.workspaceKeyFile != null;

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

  effectiveInternalShareCert =
    if cfg.internal.shareCertFile != null then
      cfg.internal.shareCertFile
    else if autoInternalMtls then
      "${internalMtlsDir}/share/cert.pem"
    else
      null;

  effectiveInternalShareKey =
    if cfg.internal.shareKeyFile != null then
      cfg.internal.shareKeyFile
    else if autoInternalMtls then
      "${internalMtlsDir}/share/key.pem"
    else
      null;

  effectiveInternalWorkspaceCert =
    if cfg.internal.workspaceCertFile != null then
      cfg.internal.workspaceCertFile
    else if autoInternalMtls then
      "${internalMtlsDir}/workspace/cert.pem"
    else
      null;

  effectiveInternalWorkspaceKey =
    if cfg.internal.workspaceKeyFile != null then
      cfg.internal.workspaceKeyFile
    else if autoInternalMtls then
      "${internalMtlsDir}/workspace/key.pem"
    else
      null;

  coreCredentials =
    lib.optional (cfg.workerTokenFile != null) "worker-token:${cfg.workerTokenFile}"
    ++ lib.optionals (effectiveInternalCa != null) [
      "internal-mtls-ca:${effectiveInternalCa}"
      "internal-mtls-cert:${effectiveInternalCoreCert}"
      "internal-mtls-key:${effectiveInternalCoreKey}"
    ];

  shareCredentials = lib.optionals (effectiveInternalCa != null) [
    "internal-mtls-ca:${effectiveInternalCa}"
    "internal-mtls-cert:${effectiveInternalShareCert}"
    "internal-mtls-key:${effectiveInternalShareKey}"
  ];

  workspaceCredentials = lib.optionals (effectiveInternalCa != null) [
    "internal-mtls-ca:${effectiveInternalCa}"
    "internal-mtls-cert:${effectiveInternalWorkspaceCert}"
    "internal-mtls-key:${effectiveInternalWorkspaceKey}"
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
        name = "share ingress (share.ingressListenAddress/ingressPort)";
        addr = cfg.share.ingressListenAddress;
        port = cfg.share.ingressPort;
      }
      {
        name = "share internal (share.internalListenAddress/internalPort)";
        addr = cfg.share.internalListenAddress;
        port = cfg.share.internalPort;
      }
    ]
    ++ lib.optional (cfg.authGatewayListenAddress != null) {
      name = "auth gateway (authGatewayListenAddress/authGatewayPort)";
      addr = cfg.authGatewayListenAddress;
      port = cfg.authGatewayPort;
    }
    ++ lib.optional (effectivePeerListenAddress != null) {
      name = "peer mTLS (peerListenAddress/peerPort)";
      addr = effectivePeerListenAddress;
      port = cfg.peerPort;
    }
    ++ lib.optional (effectiveSharePeerListenAddress != null) {
      name = "share peer mTLS (share.peerListenAddress/peerPort)";
      addr = effectiveSharePeerListenAddress;
      port = cfg.share.peerPort;
    }
    ++ lib.optionals cfg.workspace.enable [
      {
        name = "workspace ingress (workspace.ingressListenAddress/ingressPort)";
        addr = cfg.workspace.ingressListenAddress;
        port = cfg.workspace.ingressPort;
      }
      {
        name = "workspace internal (workspace.internalListenAddress/internalPort)";
        addr = cfg.workspace.internalListenAddress;
        port = cfg.workspace.internalPort;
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
      `services.chobits.workspace.ingressListenAddress` and
      `services.chobits.workspace.ingressPort`.
    '')
  ];

  options.services.chobits = {
    enable = lib.mkEnableOption "Chobits federation site services (core, Share Server, and optional workspace)";

    package = lib.mkPackageOption pkgs "chobits" {
      extraDescription = "Must provide `chobits`, `babylon`, `aigis`, `chobits-directory`, and wrapped `share/chobits/studio`.";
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
        Select TCP with authGatewayListenAddress, or set both options to null to disable Studio.
      '';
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

    workspaceGroup = lib.mkOption {
      type = lib.types.str;
      default = "chobits-worktree";
      description = ''
        Shared Unix group granted traversal access to `workspacesDir` (`0710`) and
        read/write access to published `<workspace_id>` directories (`2770` + default POSIX ACLs).
        Contains only `chobits-workspace` and `chobits-worker`.
      '';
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

    directoryUrl = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "http://127.0.0.1:8700";
      description = "Shared federation directory base URL (`site.federation.directory_url`).";
    };

    stateDir = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/chobits";
      description = "Persistent state directory storing core's `site.db` and `credentials/`, plus `blobs/` (owned by `chobits-share`) and `workspaces/` (owned by `chobits-workspace`) (`paths.state_dir`).";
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
      description = "Shared per-ThreadRef workspaces root directory (`paths.workspaces_dir`, `<workspaces_dir>/<workspace_id>`, `0710 chobits-workspace:chobits-worktree`).";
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
        secrets are never written into `/nix/store` or exposed to `chobits-share`/`chobits-workspace`.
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

    share = {
      user = lib.mkOption {
        type = lib.types.str;
        default = "chobits-share";
        description = "Unix user account running `babylon.service`.";
      };

      group = lib.mkOption {
        type = lib.types.str;
        default = "chobits-share";
        description = "Unix group running `babylon.service`.";
      };

      stateDir = lib.mkOption {
        type = lib.types.str;
        default = "/var/lib/chobits-share";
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
        description = "IP address for the Share Server client artifact ingress listener (`site.share.listen_addr`).";
      };

      ingressPort = lib.mkOption {
        type = lib.types.port;
        default = 8791;
        description = "TCP port for the Share Server client artifact ingress listener.";
      };

      allowNonLoopbackIngress = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Allow binding the Share Server client ingress listener outside loopback.";
      };

      openIngressFirewall = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Whether to open `services.chobits.share.ingressPort` in the NixOS firewall.";
      };

      publicOrigin = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "https://share.example.org";
        description = "Public origin advertised to Studio and workers (`site.share.public_origin`, `shareOrigin`).";
      };

      peerListenAddress = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = ''
          Optional IP address for the Share Server peer blob mTLS listener (`site.share.peer_listen_addr`).
          Defaults to `0.0.0.0` when `services.chobits.share.peerOrigin` is set.
        '';
      };

      peerPort = lib.mkOption {
        type = lib.types.port;
        default = 8793;
        description = "TCP port for the Share Server peer blob mTLS listener.";
      };

      openPeerFirewall = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Whether to open `services.chobits.share.peerPort` in the NixOS firewall.";
      };

      peerOrigin = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "https://site-a.internal:8793";
        description = "Reachable HTTPS Share Server peer origin advertised to federated peers as `features.share_origin` (`site.share.peer_origin`).";
      };

      internalListenAddress = lib.mkOption {
        type = lib.types.str;
        default = "127.0.0.1";
        description = "Loopback IP address for the Share Server internal mTLS listener (`site.share.internal_listen_addr`). Must be loopback.";
      };

      internalPort = lib.mkOption {
        type = lib.types.port;
        default = 18791;
        description = "Loopback TCP port for the Share Server internal mTLS listener.";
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

    workspace = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Whether to enable `aigis.service` (workspace file APIs, Git operations,
          and unified preview gateway). When `false`, `site.workspace` is emitted as `null`
          (disabled), no workspace service is started, and core reports `"workspace": "disabled"`.
        '';
      };

      user = lib.mkOption {
        type = lib.types.str;
        default = "chobits-workspace";
        description = "Unix user account running `aigis.service`.";
      };

      group = lib.mkOption {
        type = lib.types.str;
        default = "chobits-workspace";
        description = "Unix group running `aigis.service`.";
      };

      stateDir = lib.mkOption {
        type = lib.types.str;
        default = "/var/lib/chobits-workspace";
        description = "Private persistent state and temporary staging/Git credential directory owned exclusively by `aigis.service` (`0700`).";
      };

      ingressListenAddress = lib.mkOption {
        type = lib.types.str;
        default = "127.0.0.1";
        description = "IP address for the unified Workspace + Preview host ingress listener (`site.workspace.listen_addr`).";
      };

      ingressPort = lib.mkOption {
        type = lib.types.port;
        default = 8790;
        description = "TCP port for the unified Workspace + Preview host ingress listener.";
      };

      allowNonLoopbackIngress = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Allow binding the Workspace ingress listener outside loopback.";
      };

      openIngressFirewall = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Whether to open `services.chobits.workspace.ingressPort` in the NixOS firewall.";
      };

      publicOrigin = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "https://workspace.example.org";
        description = "Public origin advertised to Studio (`site.workspace.public_origin`, `workspaceOrigin`).";
      };

      maxUploadBytes = lib.mkOption {
        type = lib.types.nullOr lib.types.int;
        default = null;
        description = "Optional maximum workspace file upload size in bytes (`site.workspace.max_upload_bytes`, default 512 MiB).";
      };

      internalListenAddress = lib.mkOption {
        type = lib.types.str;
        default = "127.0.0.1";
        description = "Loopback IP address for the Workspace internal mTLS listener (`site.workspace.internal_listen_addr`). Must be loopback.";
      };

      internalPort = lib.mkOption {
        type = lib.types.port;
        default = 18792;
        description = "Loopback TCP port for the Workspace internal mTLS listener.";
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

      shareCertFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional path to Share Server's internal mTLS leaf certificate PEM (loaded via systemd `LoadCredential`).";
      };

      shareKeyFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional path to Share Server's internal mTLS private key PEM (loaded via systemd `LoadCredential`).";
      };

      workspaceCertFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional path to Workspace's internal mTLS leaf certificate PEM (loaded via systemd `LoadCredential`).";
      };

      workspaceKeyFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Optional path to Workspace's internal mTLS private key PEM (loaded via systemd `LoadCredential`).";
      };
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
        assertion =
          cfg.enable -> (cfg.authGatewayListenAddress == null || cfg.authGatewaySocket == null);
        message = "Choose either authGatewaySocket or authGatewayListenAddress.";
      }
      {
        assertion = (cfg.enable && effectivePeerListenAddress != null) -> cfg.siteEndpoint != null;
        message = "Federation requires services.chobits.siteEndpoint (the advertised HTTPS origin).";
      }
      {
        assertion =
          (cfg.enable && effectiveSharePeerListenAddress != null) -> cfg.share.peerOrigin != null;
        message = "Share Server peer mTLS requires services.chobits.share.peerOrigin (the advertised HTTPS origin).";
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
          cfg.enable -> (isLoopback cfg.share.ingressListenAddress || cfg.share.allowNonLoopbackIngress);
        message = ''
          services.chobits.share.ingressListenAddress (${cfg.share.ingressListenAddress}) is not a loopback address.
          Set services.chobits.share.allowNonLoopbackIngress = true to expose Share Server ingress outside localhost.
        '';
      }
      {
        assertion =
          (cfg.enable && cfg.workspace.enable)
          -> (isLoopback cfg.workspace.ingressListenAddress || cfg.workspace.allowNonLoopbackIngress);
        message = ''
          services.chobits.workspace.ingressListenAddress (${cfg.workspace.ingressListenAddress}) is not a loopback address.
          Set services.chobits.workspace.allowNonLoopbackIngress = true to expose Workspace ingress outside localhost.
        '';
      }
      {
        assertion = cfg.enable -> isLoopback cfg.internal.coreListenAddress;
        message = "services.chobits.internal.coreListenAddress (${cfg.internal.coreListenAddress}) must be a loopback address.";
      }
      {
        assertion = cfg.enable -> isLoopback cfg.share.internalListenAddress;
        message = "services.chobits.share.internalListenAddress (${cfg.share.internalListenAddress}) must be a loopback address.";
      }
      {
        assertion = (cfg.enable && cfg.workspace.enable) -> isLoopback cfg.workspace.internalListenAddress;
        message = "services.chobits.workspace.internalListenAddress (${cfg.workspace.internalListenAddress}) must be a loopback address.";
      }
      {
        assertion = (cfg.enable && cfg.preview.enable) -> cfg.workspace.enable;
        message = "services.chobits.preview.enable requires services.chobits.workspace.enable = true.";
      }
      {
        assertion =
          (cfg.enable && hasExplicitInternalTls)
          -> (
            cfg.internal.caBundleFile != null
            && cfg.internal.coreCertFile != null
            && cfg.internal.coreKeyFile != null
            && cfg.internal.shareCertFile != null
            && cfg.internal.shareKeyFile != null
            && (!cfg.workspace.enable || (cfg.internal.workspaceCertFile != null && cfg.internal.workspaceKeyFile != null))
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

    users.users.chobits-share = lib.mkIf (cfg.enable && cfg.share.user == "chobits-share") {
      isSystemUser = true;
      uid = lib.mkDefault 975;
      group = cfg.share.group;
      home = cfg.share.stateDir;
      createHome = false;
    };

    users.groups.chobits-share = lib.mkIf (cfg.enable && cfg.share.group == "chobits-share") {
      gid = lib.mkDefault 975;
    };

    users.users.chobits-workspace =
      lib.mkIf (cfg.enable && cfg.workspace.enable && cfg.workspace.user == "chobits-workspace") {
        isSystemUser = true;
        uid = lib.mkDefault 976;
        group = cfg.workspace.group;
        extraGroups = [ cfg.workspaceGroup ];
        home = cfg.workspace.stateDir;
        createHome = false;
      };

    users.groups.chobits-workspace =
      lib.mkIf (cfg.enable && cfg.workspace.enable && cfg.workspace.group == "chobits-workspace") {
        gid = lib.mkDefault 976;
      };

    users.groups.${cfg.workspaceGroup} = lib.mkIf (cfg.enable && cfg.workspace.enable) {
      gid = lib.mkDefault 978;
    };

    users.groups.${cfg.authGatewayGroup} = lib.mkIf (
      cfg.enable && cfg.authGatewaySocket != null && cfg.createAuthGatewayGroup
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
            share =
              {
                internal_listen_addr = lib.mkDefault "${formatHost cfg.share.internalListenAddress}:${toString cfg.share.internalPort}";
                listen_addr = lib.mkDefault "${formatHost cfg.share.ingressListenAddress}:${toString cfg.share.ingressPort}";
              }
              // lib.optionalAttrs (cfg.share.publicOrigin != null) {
                public_origin = lib.mkDefault cfg.share.publicOrigin;
              }
              // lib.optionalAttrs (effectiveSharePeerListenAddress != null) {
                peer_listen_addr = lib.mkDefault "${formatHost effectiveSharePeerListenAddress}:${toString cfg.share.peerPort}";
              }
              // lib.optionalAttrs (cfg.share.peerOrigin != null) {
                peer_origin = lib.mkDefault cfg.share.peerOrigin;
              };
            workspace = lib.mkDefault (
              if cfg.workspace.enable then
                {
                  internal_listen_addr = "${formatHost cfg.workspace.internalListenAddress}:${toString cfg.workspace.internalPort}";
                  listen_addr = "${formatHost cfg.workspace.ingressListenAddress}:${toString cfg.workspace.ingressPort}";
                }
                // lib.optionalAttrs (cfg.workspace.publicOrigin != null) {
                  public_origin = cfg.workspace.publicOrigin;
                }
                // lib.optionalAttrs (cfg.workspace.maxUploadBytes != null) {
                  max_upload_bytes = cfg.workspace.maxUploadBytes;
                }
                // lib.optionalAttrs cfg.preview.enable {
                  preview = {
                    studio_origin = cfg.preview.studioOrigin;
                    inherit (cfg.preview) domain plugins;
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
                share_cert = lib.mkDefault effectiveInternalShareCert;
                share_key = lib.mkDefault effectiveInternalShareKey;
              }
              // lib.optionalAttrs (effectiveInternalCa != null && cfg.workspace.enable) {
                workspace_cert = lib.mkDefault effectiveInternalWorkspaceCert;
                workspace_key = lib.mkDefault effectiveInternalWorkspaceKey;
              };
          }
          // lib.optionalAttrs (cfg.share.blobsDir != "${cfg.stateDir}/blobs") {
            blobs = {
              root_dir = lib.mkDefault cfg.share.blobsDir;
            };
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
        "d '${cfg.share.blobsDir}' 0700 ${cfg.share.user} ${cfg.share.group} -"
      ]
      ++ lib.optional (cfg.enable && cfg.share.stateDir != "/var/lib/chobits-share")
        "d '${cfg.share.stateDir}' 0700 ${cfg.share.user} ${cfg.share.group} -"
      ++ lib.optionals (cfg.enable && cfg.workspace.enable) (
        [
          "d '${cfg.workspacesDir}' 0710 ${cfg.workspace.user} ${cfg.workspaceGroup} -"
        ]
        ++ lib.optional (cfg.workspace.stateDir != "/var/lib/chobits-workspace")
          "d '${cfg.workspace.stateDir}' 0700 ${cfg.workspace.user} ${cfg.workspace.group} -"
      )
      ++ lib.optional (
        cfg.enable
        && cfg.authGatewaySocket != null
        && lib.hasPrefix "${cfg.runtimeDir}/proxy/" cfg.authGatewaySocket
      ) "d '${cfg.runtimeDir}/proxy' 2750 ${cfg.user} ${cfg.authGatewayGroup} -";

    systemd.services = {
      chobits-internal-mtls-init = lib.mkIf (cfg.enable && autoInternalMtls) {
        description = "Provision local internal loopback mTLS certificates for Chobits site services";
        before =
          [
            "chobits.service"
            "babylon.service"
          ]
          ++ lib.optional cfg.workspace.enable "aigis.service";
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

          issue_leaf() {
            local role="$1"
            local owner="$2"
            local grp="$3"
            local spiffe_path="$4"
            local dir="$base/$role"
            install -d -m 0700 -o "$owner" -g "$grp" "$dir"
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
              chown "$owner:$grp" "$dir/key.pem" "$dir/cert.pem"
            fi
          }

          issue_leaf core ${lib.escapeShellArg cfg.user} ${lib.escapeShellArg cfg.group} ${lib.escapeShellArg "/site/${cfg.siteId}"}
          issue_leaf share ${lib.escapeShellArg cfg.share.user} ${lib.escapeShellArg cfg.share.group} ${lib.escapeShellArg "/site/${cfg.siteId}/share"}
          ${lib.optionalString cfg.workspace.enable ''
            issue_leaf workspace ${lib.escapeShellArg cfg.workspace.user} ${lib.escapeShellArg cfg.workspace.group} ${lib.escapeShellArg "/site/${cfg.siteId}/workspace"}
          ''}
        '';
      };

      chobits = lib.mkIf cfg.enable {
        description = "Chobits core site server (${cfg.siteId})";
        after =
          [ "network-online.target" ]
          ++ lib.optional dirCfg.enable "chobits-directory.service"
          ++ lib.optional cfg.spiffe.enable "spire-agent.service"
          ++ lib.optional autoInternalMtls "chobits-internal-mtls-init.service";
        wants =
          [ "network-online.target" ]
          ++ lib.optional dirCfg.enable "chobits-directory.service"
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
          // cfg.share.extraEnvironment;
        serviceConfig =
          {
            User = cfg.share.user;
            Group = cfg.share.group;
            WorkingDirectory = cfg.share.stateDir;
            ExecStart = "${cfg.package}/bin/babylon";
            Restart = "on-failure";
            RestartSec = cfg.share.restartSec;
            UMask = "0077";
            LimitNOFILE = 65536;
            TasksMax = cfg.share.tasksMax;
            NoNewPrivileges = true;
            PrivateTmp = true;
            ProtectHome = true;
          }
          // lib.optionalAttrs (cfg.share.memoryMax != null) {
            MemoryMax = cfg.share.memoryMax;
          }
          // lib.optionalAttrs (cfg.share.stateDir == "/var/lib/chobits-share") {
            StateDirectory = "chobits-share";
            StateDirectoryMode = "0700";
          }
          // lib.optionalAttrs (shareCredentials != [ ]) {
            LoadCredential = shareCredentials;
          }
          // lib.optionalAttrs (cfg.share.environmentFile != null) {
            EnvironmentFile = cfg.share.environmentFile;
          };
      };

      aigis = lib.mkIf (cfg.enable && cfg.workspace.enable) {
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
          // cfg.workspace.extraEnvironment;
        serviceConfig =
          {
            User = cfg.workspace.user;
            Group = cfg.workspace.group;
            SupplementaryGroups = [ cfg.workspaceGroup ];
            WorkingDirectory = cfg.workspace.stateDir;
            ExecStart = "${cfg.package}/bin/aigis";
            Restart = "on-failure";
            RestartSec = cfg.workspace.restartSec;
            UMask = "0007";
            LimitNOFILE = 65536;
            TasksMax = cfg.workspace.tasksMax;
            PrivateTmp = true;
            ProtectHome = true;
          }
          // lib.optionalAttrs (!cfg.preview.enable) {
            NoNewPrivileges = true;
          }
          // lib.optionalAttrs (cfg.workspace.memoryMax != null) {
            MemoryMax = cfg.workspace.memoryMax;
          }
          // lib.optionalAttrs (cfg.workspace.stateDir == "/var/lib/chobits-workspace") {
            StateDirectory = "chobits-workspace";
            StateDirectoryMode = "0700";
          }
          // lib.optionalAttrs (workspaceCredentials != [ ]) {
            LoadCredential = workspaceCredentials;
          }
          // lib.optionalAttrs (cfg.workspace.environmentFile != null) {
            EnvironmentFile = cfg.workspace.environmentFile;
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
      ++ lib.optional (cfg.enable && cfg.share.openIngressFirewall) cfg.share.ingressPort
      ++ lib.optional (
        cfg.enable && effectiveSharePeerListenAddress != null && cfg.share.openPeerFirewall
      ) cfg.share.peerPort
      ++ lib.optional (
        cfg.enable && cfg.workspace.enable && cfg.workspace.openIngressFirewall
      ) cfg.workspace.ingressPort
      ++ lib.optional (dirCfg.enable && dirCfg.openFirewall) dirCfg.port;
  };
}
