{ config, lib, pkgs, ... }:

let
  cfg = config.services.misakas;
  dirCfg = config.services.misaka-directory;

  spiffeOptions = {
    enable = lib.mkEnableOption "SPIFFE X.509-SVID mTLS identity via SPIRE Workload API";

    socketPath = lib.mkOption {
      type = lib.types.str;
      default = "/run/spire/agent/public/api.sock";
      description = "SPIRE Agent Workload API Unix socket path (`MISAKAS_SPIFFE_SOCKET`).";
    };

    trustDomains = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      description = ''
        Allowed SPIFFE trust domains (`MISAKAS_SPIFFE_TRUST_DOMAINS`). When empty, defaults
        to the trust domain of the workload's own X.509-SVID.
      '';
    };
  };

  spiffeEnv =
    spCfg:
    lib.optionalAttrs spCfg.enable (
      {
        MISAKAS_SPIFFE_SOCKET = spCfg.socketPath;
      }
      // lib.optionalAttrs (spCfg.trustDomains != [ ]) {
        MISAKAS_SPIFFE_TRUST_DOMAINS = lib.concatStringsSep "," spCfg.trustDomains;
      }
    );

  sandboxWorkerOptions = {
    sandboxIsolateSpire = lib.mkOption {
      type = lib.types.bool;
      default = cfg.spiffe.enable;
      defaultText = lib.literalExpression "config.services.misakas.spiffe.enable";
      description = ''
        Wrap the inner harness subprocess in `bubblewrap` masking runtime secret/identity
        directories so sandboxed commands never access host SPIFFE sockets or OpenBao state.
      '';
    };

    bwrapPackage = lib.mkOption {
      type = lib.types.package;
      default = pkgs.bubblewrap;
      defaultText = lib.literalExpression "pkgs.bubblewrap";
      description = "Bubblewrap package used when `sandboxIsolateSpire = true`.";
    };

    sandboxMaskPaths = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [
        "/run/spire"
        "/run/openbao"
      ];
      description = "Directories overmounted with an empty tmpfs inside the inner `bwrap` sandbox.";
    };
  };

  mcpServerSubmodule =
    { name, ... }:
    {
      options = {
        url = lib.mkOption {
          type = lib.types.str;
          description = "Streamable HTTP MCP endpoint URL (`mcpServers.${name}.url`).";
        };

        toolTimeoutSecs = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.positive;
          default = 210;
          description = "Optional tool timeout in seconds advertised to the harness (`tool_timeout_sec`).";
        };
      };
    };

  sandboxWorkerEnv =
    wCfg:
    lib.optionalAttrs wCfg.sandboxIsolateSpire {
      MISAKAS_BWRAP_BIN = "${wCfg.bwrapPackage}/bin/bwrap";
      MISAKAS_SANDBOX_MASK_PATHS = lib.concatStringsSep ":" wCfg.sandboxMaskPaths;
    };

  mcpServersEnv =
    mcpServers:
    lib.optionalAttrs (mcpServers != { }) {
      MISAKAS_MCP_SERVERS = builtins.toJSON (
        lib.mapAttrsToList (
          name: mcfg:
          {
            inherit name;
            url = mcfg.url;
          }
          // lib.optionalAttrs (mcfg.toolTimeoutSecs != null) {
            tool_timeout_secs = mcfg.toolTimeoutSecs;
          }
        ) mcpServers
      );
    };

  formatHost =
    host:
    if lib.hasInfix ":" host && !(lib.hasPrefix "[" host) then "[${host}]" else host;

  localConnectHost =
    host:
    if host == "0.0.0.0" then
      "127.0.0.1"
    else if host == "::" || host == "[::]" then
      "[::1]"
    else
      formatHost host;

  isLoopback =
    host:
    host == "127.0.0.1"
    || host == "::1"
    || host == "[::1]"
    || lib.hasPrefix "127." host;

  mkExecStart =
    { name, bin, tokenFile }:
    if tokenFile == null then
      bin
    else
      "${pkgs.writeShellScript name ''
        set -eu
        if [ -n "''${CREDENTIALS_DIRECTORY:-}" ] && [ -r "$CREDENTIALS_DIRECTORY/worker-token" ]; then
          MISAKAS_WORKER_TOKEN="$(${pkgs.coreutils}/bin/tr -d '\r\n' < "$CREDENTIALS_DIRECTORY/worker-token")"
          export MISAKAS_WORKER_TOKEN
        fi
        exec ${lib.escapeShellArg bin}
      ''}";

  anySiteUnitEnabled =
    cfg.enable
    || (enabledCodexWorkers != { })
    || (enabledAgyWorkers != { })
    || (enabledOmpWorkers != { });

  enabledCodexWorkers = lib.filterAttrs (_: w: w.enable) cfg.codexWorkers;
  enabledAgyWorkers = lib.filterAttrs (_: w: w.enable) cfg.agyWorkers;
  enabledOmpWorkers = lib.filterAttrs (_: w: w.enable) cfg.ompWorkers;

  anyUsesDefaultCodexDir = lib.any (
    w: lib.hasPrefix "${cfg.stateDir}/codex/" w.codexHome
  ) (lib.attrValues enabledCodexWorkers);

  anyUsesDefaultAgyDir = lib.any (
    w: lib.hasPrefix "${cfg.stateDir}/agy/" w.agyHome
  ) (lib.attrValues enabledAgyWorkers);

  anyUsesDefaultOmpDir = lib.any (
    w: lib.hasPrefix "${cfg.stateDir}/omp/" w.ompHome
  ) (lib.attrValues enabledOmpWorkers);

  usesDefaultMisakasUser =
    (anySiteUnitEnabled && cfg.user == "misakas")
    || lib.any (w: w.user == "misakas") (lib.attrValues enabledCodexWorkers)
    || lib.any (w: w.user == "misakas") (lib.attrValues enabledAgyWorkers)
    || lib.any (w: w.user == "misakas") (lib.attrValues enabledOmpWorkers);

  usesDefaultMisakasGroup =
    (anySiteUnitEnabled && cfg.group == "misakas")
    || lib.any (w: w.group == "misakas") (lib.attrValues enabledCodexWorkers)
    || lib.any (w: w.group == "misakas") (lib.attrValues enabledAgyWorkers)
    || lib.any (w: w.group == "misakas") (lib.attrValues enabledOmpWorkers);

  effectivePeerListenAddress =
    if cfg.peerListenAddress != null then
      cfg.peerListenAddress
    else if cfg.spiffe.enable then
      "0.0.0.0"
    else
      null;

  codexWorkerSubmodule =
    { name, config, ... }:
    let
      wcfg = config;
    in
    {
      options = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = "Whether to enable this Codex worker instance (`misaka-codex-${name}.service`).";
        };

        harnessName = lib.mkOption {
          type = lib.types.str;
          default = "codex-${name}";
          description = ''
            Explicit harness / account queue name advertised by this worker (`MISAKAS_HARNESS_NAME`).
            Distinct names isolate dedicated accounts so work never silently crosses accounts.
          '';
        };

        workerId = lib.mkOption {
          type = lib.types.str;
          default = "codex-${name}-${cfg.siteId}";
          defaultText = lib.literalExpression ''"codex-<name>-''${config.services.misakas.siteId}"'';
          description = "Worker identifier reported to the Misakas server (`MISAKAS_WORKER_ID`).";
        };

        conversationAddress = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional `local@site` filter restricting this worker to one conversation (`MISAKAS_CONVERSATION_ADDRESS`).";
        };

        serverUrl = lib.mkOption {
          type = lib.types.str;
          default = "http://${localConnectHost cfg.listenAddress}:${toString cfg.port}";
          defaultText = lib.literalExpression ''"http://<listenAddress>:<port>"'';
          description = "Misakas local HTTP base URL polled by this worker (`MISAKAS_SERVER_URL`).";
        };

        codexPackage = lib.mkOption {
          type = lib.types.nullOr lib.types.package;
          default = pkgs.codex;
          defaultText = lib.literalExpression "pkgs.codex";
          description = "Codex CLI package added to `PATH` and used as default `codexBin`. Set to `null` if providing a custom `codexBin`.";
        };

        codexBin = lib.mkOption {
          type = lib.types.str;
          default =
            if wcfg.codexPackage != null then
              "${wcfg.codexPackage}/bin/codex"
            else
              "codex";
          defaultText = lib.literalExpression ''"''${codexPackage}/bin/codex"'';
          description = "Executable invoked by `misaka-codex` (`MISAKAS_CODEX_BIN`).";
        };

        codexHome = lib.mkOption {
          type = lib.types.str;
          default = "${cfg.stateDir}/codex/${name}";
          defaultText = lib.literalExpression ''"''${config.services.misakas.stateDir}/codex/<name>"'';
          description = "Isolated `CODEX_HOME` directory holding this account's OpenAI credentials and Codex threads.";
        };

        workingDirectory = lib.mkOption {
          type = lib.types.str;
          default = cfg.workingDirectory;
          defaultText = lib.literalExpression "config.services.misakas.workingDirectory";
          description = "Working directory passed to `misaka-worker-codex` and Codex sessions.";
        };

        workspacesDir = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional root directory for isolated per-conversation workspace directories (`MISAKAS_WORKSPACES_DIR`).";
        };

        user = lib.mkOption {
          type = lib.types.str;
          default = cfg.user;
          defaultText = lib.literalExpression "config.services.misakas.user";
          description = "Unix user running this Codex worker instance.";
        };

        group = lib.mkOption {
          type = lib.types.str;
          default = cfg.group;
          defaultText = lib.literalExpression "config.services.misakas.group";
          description = "Unix group running this Codex worker instance.";
        };

        renewIntervalMs = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.positive;
          default = null;
          description = "Optional lease renewal interval in milliseconds (`MISAKAS_RENEW_INTERVAL_MS`).";
        };

        pollIntervalMs = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.positive;
          default = null;
          description = "Optional worker claim poll interval in milliseconds (`MISAKAS_POLL_INTERVAL_MS`).";
        };

        workerTokenFile = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = cfg.workerTokenFile;
          defaultText = lib.literalExpression "config.services.misakas.workerTokenFile";
          description = "Bearer token file path for this worker (defaults to `services.misakas.workerTokenFile`).";
        };

        environmentFile = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = cfg.environmentFile;
          defaultText = lib.literalExpression "config.services.misakas.environmentFile";
          description = "EnvironmentFile for this worker (defaults to `services.misakas.environmentFile`).";
        };

        extraPackages = lib.mkOption {
          type = lib.types.listOf lib.types.package;
          default = [
            pkgs.bubblewrap
            pkgs.git
          ];
          defaultText = lib.literalExpression "[ pkgs.bubblewrap pkgs.git ]";
          description = "Runtime helper packages exposed on `PATH` to this Codex worker.";
        };

        extraEnvironment = lib.mkOption {
          type = lib.types.attrsOf lib.types.str;
          default = { };
          description = "Additional environment variables passed to `misaka-codex-${name}.service`.";
        };

        mcpServers = lib.mkOption {
          type = lib.types.attrsOf (lib.types.submodule mcpServerSubmodule);
          default = { };
          description = "External Streamable HTTP MCP servers wired into `codex app-server` (`MISAKAS_MCP_SERVERS`).";
        };
      } // sandboxWorkerOptions;
    };

  agyWorkerSubmodule =
    { name, config, ... }:
    let
      wcfg = config;
    in
    {
      options = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = "Whether to enable this Antigravity CLI worker instance (`misaka-agy-${name}.service`).";
        };

        harnessName = lib.mkOption {
          type = lib.types.str;
          default = "agy-${name}";
          description = ''
            Explicit harness / account queue name advertised by this worker (`MISAKAS_HARNESS_NAME`).
            Distinct names isolate dedicated accounts so work never silently crosses accounts.
          '';
        };

        workerId = lib.mkOption {
          type = lib.types.str;
          default = "agy-${name}-${cfg.siteId}";
          defaultText = lib.literalExpression ''"agy-<name>-''${config.services.misakas.siteId}"'';
          description = "Worker identifier reported to the Misakas server (`MISAKAS_WORKER_ID`).";
        };

        conversationAddress = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional `local@site` filter restricting this worker to one conversation (`MISAKAS_CONVERSATION_ADDRESS`).";
        };

        serverUrl = lib.mkOption {
          type = lib.types.str;
          default = "http://${localConnectHost cfg.listenAddress}:${toString cfg.port}";
          defaultText = lib.literalExpression ''"http://<listenAddress>:<port>"'';
          description = "Misakas local HTTP base URL polled by this worker (`MISAKAS_SERVER_URL`).";
        };

        agyPackage = lib.mkOption {
          type = lib.types.nullOr lib.types.package;
          default = null;
          description = "Antigravity CLI (`agy`) package added to `PATH` and used as default `agyBin`. Set to `null` if `agy` is provided on `PATH` or via `agyBin`.";
        };

        agyBin = lib.mkOption {
          type = lib.types.str;
          default =
            if wcfg.agyPackage != null then
              "${wcfg.agyPackage}/bin/agy"
            else
              "agy";
          defaultText = lib.literalExpression ''if agyPackage != null then "''${agyPackage}/bin/agy" else "agy"'';
          description = "Executable invoked by `misaka-worker-agy` (`MISAKAS_AGY_BIN`).";
        };

        agyHome = lib.mkOption {
          type = lib.types.str;
          default = "${cfg.stateDir}/agy/${name}";
          defaultText = lib.literalExpression ''"''${config.services.misakas.stateDir}/agy/<name>"'';
          description = "Isolated Antigravity CLI state directory (`ANTIGRAVITY_APP_DATA_DIR` / `MISAKAS_HARNESS_STATE_DIRS`).";
        };

        workingDirectory = lib.mkOption {
          type = lib.types.str;
          default = cfg.workingDirectory;
          defaultText = lib.literalExpression "config.services.misakas.workingDirectory";
          description = "Working directory passed to `misaka-worker-agy`.";
        };

        workspacesDir = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional root directory for isolated per-conversation workspace directories (`MISAKAS_WORKSPACES_DIR`).";
        };

        user = lib.mkOption {
          type = lib.types.str;
          default = cfg.user;
          defaultText = lib.literalExpression "config.services.misakas.user";
          description = "Unix user running this Antigravity CLI worker instance.";
        };

        group = lib.mkOption {
          type = lib.types.str;
          default = cfg.group;
          defaultText = lib.literalExpression "config.services.misakas.group";
          description = "Unix group running this Antigravity CLI worker instance.";
        };

        permission = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional fallback permission tier (`MISAKAS_AGENT_PERMISSION`: `read-only` | `workspace-write` | `full-access`).";
        };

        heartbeatIntervalMs = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.positive;
          default = null;
          description = "Optional worker heartbeat interval in milliseconds (`MISAKAS_HEARTBEAT_INTERVAL_MS`).";
        };

        pollIntervalMs = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.positive;
          default = null;
          description = "Optional worker claim poll interval in milliseconds (`MISAKAS_POLL_INTERVAL_MS`).";
        };

        maxConcurrency = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.positive;
          default = null;
          description = "Optional maximum concurrent active turns (`MISAKAS_WORKER_MAX_CONCURRENCY`).";
        };

        workerTokenFile = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = cfg.workerTokenFile;
          defaultText = lib.literalExpression "config.services.misakas.workerTokenFile";
          description = "Bearer token file path for this worker (defaults to `services.misakas.workerTokenFile`).";
        };

        environmentFile = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = cfg.environmentFile;
          defaultText = lib.literalExpression "config.services.misakas.environmentFile";
          description = "EnvironmentFile for this worker (defaults to `services.misakas.environmentFile`).";
        };

        extraPackages = lib.mkOption {
          type = lib.types.listOf lib.types.package;
          default = [
            pkgs.bubblewrap
            pkgs.git
          ];
          defaultText = lib.literalExpression "[ pkgs.bubblewrap pkgs.git ]";
          description = "Runtime helper packages exposed on `PATH` to this Antigravity CLI worker.";
        };

        extraEnvironment = lib.mkOption {
          type = lib.types.attrsOf lib.types.str;
          default = { };
          description = "Additional environment variables passed to `misaka-agy-${name}.service`.";
        };
      } // sandboxWorkerOptions;
    };

  ompWorkerSubmodule =
    { name, config, ... }:
    let
      wcfg = config;
    in
    {
      options = {
        enable = lib.mkOption {
          type = lib.types.bool;
          default = true;
          description = "Whether to enable this Oh My Pi CLI worker instance (`misaka-omp-${name}.service`).";
        };

        harnessName = lib.mkOption {
          type = lib.types.str;
          default = "omp-${name}";
          description = ''
            Explicit harness / account queue name advertised by this worker (`MISAKAS_HARNESS_NAME`).
            Distinct names isolate dedicated accounts so work never silently crosses accounts.
          '';
        };

        workerId = lib.mkOption {
          type = lib.types.str;
          default = "omp-${name}-${cfg.siteId}";
          defaultText = lib.literalExpression ''"omp-<name>-''${config.services.misakas.siteId}"'';
          description = "Worker identifier reported to the Misakas server (`MISAKAS_WORKER_ID`).";
        };

        conversationAddress = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional `local@site` filter restricting this worker to one conversation (`MISAKAS_CONVERSATION_ADDRESS`).";
        };

        serverUrl = lib.mkOption {
          type = lib.types.str;
          default = "http://${localConnectHost cfg.listenAddress}:${toString cfg.port}";
          defaultText = lib.literalExpression ''"http://<listenAddress>:<port>"'';
          description = "Misakas local HTTP base URL polled by this worker (`MISAKAS_SERVER_URL`).";
        };

        ompPackage = lib.mkOption {
          type = lib.types.nullOr lib.types.package;
          default = null;
          description = "Oh My Pi (`omp`) package added to `PATH` and used as default `ompBin`. Set to `null` if `omp` is provided on `PATH` or via `ompBin`.";
        };

        ompBin = lib.mkOption {
          type = lib.types.str;
          default =
            if wcfg.ompPackage != null then
              "${wcfg.ompPackage}/bin/omp"
            else
              "omp";
          defaultText = lib.literalExpression ''if ompPackage != null then "''${ompPackage}/bin/omp" else "omp"'';
          description = "Executable invoked by `misaka-worker-omp` (`MISAKAS_OMP_BIN`).";
        };

        ompHome = lib.mkOption {
          type = lib.types.str;
          default = "${cfg.stateDir}/omp/${name}";
          defaultText = lib.literalExpression ''"''${config.services.misakas.stateDir}/omp/<name>"'';
          description = "Isolated Oh My Pi state directory (`PI_CODING_AGENT_DIR` / `OMP_CODING_AGENT_DIR`).";
        };

        ompSessionDir = lib.mkOption {
          type = lib.types.str;
          default = "${wcfg.ompHome}/sessions";
          defaultText = lib.literalExpression ''"''${ompHome}/sessions"'';
          description = "Isolated Oh My Pi session transcript directory (`MISAKAS_OMP_SESSION_DIR`).";
        };

        workingDirectory = lib.mkOption {
          type = lib.types.str;
          default = cfg.workingDirectory;
          defaultText = lib.literalExpression "config.services.misakas.workingDirectory";
          description = "Working directory passed to `misaka-worker-omp`.";
        };

        workspacesDir = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional root directory for isolated per-conversation workspace directories (`MISAKAS_WORKSPACES_DIR`).";
        };

        user = lib.mkOption {
          type = lib.types.str;
          default = cfg.user;
          defaultText = lib.literalExpression "config.services.misakas.user";
          description = "Unix user running this Oh My Pi worker instance.";
        };

        group = lib.mkOption {
          type = lib.types.str;
          default = cfg.group;
          defaultText = lib.literalExpression "config.services.misakas.group";
          description = "Unix group running this Oh My Pi worker instance.";
        };

        permission = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional fallback permission tier (`MISAKAS_OMP_PERMISSION` / `MISAKAS_AGENT_PERMISSION`).";
        };

        heartbeatIntervalMs = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.positive;
          default = null;
          description = "Optional worker heartbeat interval in milliseconds (`MISAKAS_HEARTBEAT_INTERVAL_MS`).";
        };

        pollIntervalMs = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.positive;
          default = null;
          description = "Optional worker claim poll interval in milliseconds (`MISAKAS_POLL_INTERVAL_MS`).";
        };

        maxConcurrency = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.positive;
          default = null;
          description = "Optional maximum concurrent active turns (`MISAKAS_WORKER_MAX_CONCURRENCY`).";
        };

        maxWarmSessions = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.unsigned;
          default = null;
          description = "Optional maximum warm-idle `omp` child processes (`MISAKAS_MAX_WARM_SESSIONS`).";
        };

        sessionIdleTtlSecs = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.positive;
          default = null;
          description = "Optional idle TTL in seconds for warm-idle `omp` child processes (`MISAKAS_SESSION_IDLE_TTL_SECS`).";
        };

        workerTokenFile = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = cfg.workerTokenFile;
          defaultText = lib.literalExpression "config.services.misakas.workerTokenFile";
          description = "Bearer token file path for this worker (defaults to `services.misakas.workerTokenFile`).";
        };

        environmentFile = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = cfg.environmentFile;
          defaultText = lib.literalExpression "config.services.misakas.environmentFile";
          description = "EnvironmentFile for this worker (defaults to `services.misakas.environmentFile`).";
        };

        extraPackages = lib.mkOption {
          type = lib.types.listOf lib.types.package;
          default = [
            pkgs.bubblewrap
            pkgs.git
          ];
          defaultText = lib.literalExpression "[ pkgs.bubblewrap pkgs.git ]";
          description = "Runtime helper packages exposed on `PATH` to this Oh My Pi worker.";
        };

        extraEnvironment = lib.mkOption {
          type = lib.types.attrsOf lib.types.str;
          default = { };
          description = "Additional environment variables passed to `misaka-omp-${name}.service`.";
        };
      } // sandboxWorkerOptions;
    };
in
{
  options.services.misakas = {
    enable = lib.mkEnableOption "Misakas federation site server";

    package = lib.mkPackageOption pkgs "misakas" {
      extraDescription = "Must provide `misakas` and `misaka-directory`.";
    };

    workersPackage = lib.mkPackageOption pkgs "misakas-workers" {
      extraDescription = "Must provide `misaka-worker-codex`, `misaka-worker-agy`, and `misaka-worker-omp`.";
    };

    listenAddress = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1";
      description = "IP address for the Misakas local HTTP server to bind to.";
    };

    port = lib.mkOption {
      type = lib.types.port;
      default = 8787;
      description = "TCP port for the Misakas worker/agent HTTP listener.";
    };

    proxySocket = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.runtimeDir}/proxy/http.sock";
      defaultText = lib.literalExpression ''"''${config.services.misakas.runtimeDir}/proxy/http.sock"'';
      description = ''
        Unix domain socket path (`MISAKAS_PROXY_SOCKET`) exposed exclusively to the
        reverse auth proxy (for example Caddy) for human/Studio HTTP requests.
      '';
    };

    proxyGroup = lib.mkOption {
      type = lib.types.str;
      default = "misakas-proxy";
      description = "Unix group granted read/write access to `services.misakas.proxySocket`.";
    };

    createProxyGroup = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Whether to create `services.misakas.proxyGroup` automatically.";
    };

    peerListenAddress = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Optional dedicated IP address for the peer federation listener (`MISAKAS_PEER_LISTEN_ADDR`).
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
      description = "Whether to open `services.misakas.peerPort` in the NixOS firewall.";
    };

    allowNonLoopback = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = ''
        Allow binding to a non-loopback address (`MISAKAS_FEDERATION_ALLOW_NON_LOOPBACK=1`).
        Required for multi-host or multi-VM federation where peer sites reach `/fed/v1/*`.
      '';
    };

    openFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Whether to open `services.misakas.port` in the NixOS firewall.";
    };

    siteId = lib.mkOption {
      type = lib.types.str;
      default = "local";
      description = "Federation site identifier (`MISAKAS_SITE_ID`, e.g. `workstation` or `site-a`).";
    };

    siteEndpoint = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "http://site-a.internal:8787";
      description = "Reachable HTTP base URL advertised to peer federation sites (`MISAKAS_SITE_ENDPOINT`).";
    };

    directoryUrl = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "http://127.0.0.1:8700";
      description = "Shared federation directory base URL (`MISAKAS_DIRECTORY_URL`).";
    };

    stateDir = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/misakas";
      description = "Persistent data/state directory storing site.db, blobs, credentials, and workspaces (`MISAKAS_STATE_DIR`).";
    };

    runtimeDir = lib.mkOption {
      type = lib.types.str;
      default = "/run/misakas";
      description = "Ephemeral runtime directory for sockets and runtime artifacts (`MISAKAS_RUNTIME_DIR`).";
    };

    workingDirectory = lib.mkOption {
      type = lib.types.str;
      default = cfg.stateDir;
      defaultText = lib.literalExpression "config.services.misakas.stateDir";
      description = "Working directory for `misakas.service`.";
    };

    studioDist = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      description = "Optional path to prebuilt `studio/dist` static assets (`MISAKAS_STUDIO_DIST`).";
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = "misakas";
      description = "Unix user account running `misakas` and its local worker services.";
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "misakas";
      description = "Unix group running `misakas` and its local worker services.";
    };

    workerTokenFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Runtime path to a file containing the raw bearer token shared between the Misakas site
        server and its HTTP workers (`MISAKAS_WORKER_TOKEN`). Loaded via systemd `LoadCredential`
        so secrets are not written into `/nix/store`. Required unless `worker.token` or
        `MISAKAS_WORKER_TOKEN` is supplied via config or `environmentFile`.
      '';
    };

    environmentFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Runtime path to a systemd `EnvironmentFile` (`KEY=VALUE` lines) for passing secrets such as
        `MISAKAS_WORKER_TOKEN`, `MISAKAS_DATABASE_URL`, or provider keys.
      '';
    };

    extraEnvironment = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      default = { };
      description = "Additional environment variables passed to `misakas.service`.";
    };

    autoCompact = {
      maxTurns = lib.mkOption {
        type = lib.types.nullOr lib.types.ints.positive;
        default = null;
        description = "Optional automatic compaction threshold by uncompacted completed turns (`MISAKAS_AUTO_COMPACT_MAX_TURNS`).";
      };

      maxChars = lib.mkOption {
        type = lib.types.nullOr lib.types.ints.positive;
        default = null;
        description = "Optional automatic compaction threshold by uncompacted canonical history characters (`MISAKAS_AUTO_COMPACT_MAX_CHARS`).";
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
        description = "Expected SPIFFE URI path when dialing `directoryUrl` (`MISAKAS_DIRECTORY_SPIFFE_PATH`).";
      };
    };

    databasePath = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Optional SQLite database path (`MISAKAS_DATABASE_URL`). When `null`, defaults
        to `<stateDir>/site.db`.
      '';
    };

    codexWorkers = lib.mkOption {
      type = lib.types.attrsOf (lib.types.submodule codexWorkerSubmodule);
      default = { };
      description = ''
        Dedicated `misaka-codex-<name>` worker instances, each isolated with its own `CODEX_HOME`,
        explicit `harnessName`, and optional Unix user/bwrap wrapper.
      '';
    };

    agyWorkers = lib.mkOption {
      type = lib.types.attrsOf (lib.types.submodule agyWorkerSubmodule);
      default = { };
      description = ''
        Dedicated `misaka-agy-<name>` worker instances, each isolated with its own `ANTIGRAVITY_APP_DATA_DIR`,
        explicit `harnessName`, and optional Unix user/bwrap wrapper.
      '';
    };

    ompWorkers = lib.mkOption {
      type = lib.types.attrsOf (lib.types.submodule ompWorkerSubmodule);
      default = { };
      description = ''
        Dedicated `misaka-omp-<name>` worker instances, each isolated with its own `PI_CODING_AGENT_DIR` /
        `OMP_CODING_AGENT_DIR`, session directory, explicit `harnessName`, and optional Unix user/bwrap wrapper.
      '';
    };
  };

  options.services.misaka-directory = {
    enable = lib.mkEnableOption "Misakas shared federation directory service";

    package = lib.mkPackageOption pkgs "misakas" {
      extraDescription = "Must provide `misaka-directory`.";
    };

    listenAddress = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1";
      description = "IP address for `misaka-directory` to bind to.";
    };

    port = lib.mkOption {
      type = lib.types.port;
      default = 8700;
      description = "TCP port for `misaka-directory`.";
    };

    openFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Whether to open `services.misaka-directory.port` in the NixOS firewall.";
    };

    extraEnvironment = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      default = { };
      description = "Additional environment variables passed to `misaka-directory.service`.";
    };

    databasePath = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/misaka-directory/directory.db";
      description = "SQLite database path for `misaka-directory` (`MISAKAS_DIRECTORY_DB_PATH`).";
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
    assertions =
      [
        {
          assertion = cfg.enable -> (isLoopback cfg.listenAddress || cfg.allowNonLoopback);
          message = ''
            services.misakas.listenAddress (${cfg.listenAddress}) is not a loopback address.
            Set services.misakas.allowNonLoopback = true to expose Misakas outside localhost.
          '';
        }
      ]
      ++ lib.flatten (
        lib.mapAttrsToList (name: wcfg: [
          {
            assertion = wcfg.codexBin != "";
            message = "services.misakas.codexWorkers.${name}.codexBin must not be empty.";
          }
          {
            assertion = wcfg.harnessName != "";
            message = "services.misakas.codexWorkers.${name}.harnessName must not be empty.";
          }
        ]) enabledCodexWorkers
      )
      ++ lib.flatten (
        lib.mapAttrsToList (name: wcfg: [
          {
            assertion = wcfg.agyBin != "";
            message = "services.misakas.agyWorkers.${name}.agyBin must not be empty.";
          }
          {
            assertion = wcfg.harnessName != "";
            message = "services.misakas.agyWorkers.${name}.harnessName must not be empty.";
          }
        ]) enabledAgyWorkers
      )
      ++ lib.flatten (
        lib.mapAttrsToList (name: wcfg: [
          {
            assertion = wcfg.ompBin != "";
            message = "services.misakas.ompWorkers.${name}.ompBin must not be empty.";
          }
          {
            assertion = wcfg.harnessName != "";
            message = "services.misakas.ompWorkers.${name}.harnessName must not be empty.";
          }
        ]) enabledOmpWorkers
      );

    users.users.misakas = lib.mkIf usesDefaultMisakasUser {
      isSystemUser = true;
      group = cfg.group;
      home = cfg.stateDir;
      createHome = true;
    };

    users.groups.misakas = lib.mkIf usesDefaultMisakasGroup { };

    users.groups.${cfg.proxyGroup} = lib.mkIf (cfg.enable && cfg.createProxyGroup) { };

    systemd.tmpfiles.rules =
      lib.optional (cfg.enable && cfg.stateDir != "/var/lib/misakas")
        "d '${cfg.stateDir}' 0750 ${cfg.user} ${cfg.group} -"
      ++ lib.optionals (cfg.enable && lib.hasPrefix "${cfg.runtimeDir}/proxy/" cfg.proxySocket) [
        "d '${cfg.runtimeDir}' 0751 ${cfg.user} ${cfg.group} -"
        "d '${cfg.runtimeDir}/proxy' 2750 ${cfg.user} ${cfg.proxyGroup} -"
      ]
      ++ lib.optional anyUsesDefaultCodexDir
        "d '${cfg.stateDir}/codex' 0755 ${cfg.user} ${cfg.group} -"
      ++ lib.mapAttrsToList (
        _: wcfg: "d '${wcfg.codexHome}' 0700 ${wcfg.user} ${wcfg.group} -"
      ) enabledCodexWorkers
      ++ lib.optional anyUsesDefaultAgyDir
        "d '${cfg.stateDir}/agy' 0755 ${cfg.user} ${cfg.group} -"
      ++ lib.mapAttrsToList (
        _: wcfg: "d '${wcfg.agyHome}' 0700 ${wcfg.user} ${wcfg.group} -"
      ) enabledAgyWorkers
      ++ lib.optional anyUsesDefaultOmpDir
        "d '${cfg.stateDir}/omp' 0755 ${cfg.user} ${cfg.group} -"
      ++ lib.mapAttrsToList (
        _: wcfg: "d '${wcfg.ompHome}' 0700 ${wcfg.user} ${wcfg.group} -"
      ) enabledOmpWorkers
      ++ lib.mapAttrsToList (
        _: wcfg: "d '${wcfg.ompSessionDir}' 0700 ${wcfg.user} ${wcfg.group} -"
      ) enabledOmpWorkers;

    systemd.services = lib.mkMerge [
      {
        misakas = lib.mkIf cfg.enable {
          description = "Misakas federation site server (${cfg.siteId})";
          after =
            [ "network-online.target" ]
            ++ lib.optional dirCfg.enable "misaka-directory.service"
            ++ lib.optional cfg.spiffe.enable "spire-agent.service";
          wants =
            [ "network-online.target" ]
            ++ lib.optional dirCfg.enable "misaka-directory.service"
            ++ lib.optional cfg.spiffe.enable "spire-agent.service";
          wantedBy = [ "multi-user.target" ];
          environment =
            {
              MISAKAS_LISTEN_ADDR = "${formatHost cfg.listenAddress}:${toString cfg.port}";
              MISAKAS_PROXY_SOCKET = cfg.proxySocket;
              MISAKAS_RUNTIME_DIR = cfg.runtimeDir;
              MISAKAS_SITE_ID = cfg.siteId;
              MISAKAS_STATE_DIR = cfg.stateDir;
            }
            // lib.optionalAttrs cfg.allowNonLoopback {
              MISAKAS_FEDERATION_ALLOW_NON_LOOPBACK = "1";
            }
            // lib.optionalAttrs (effectivePeerListenAddress != null) {
              MISAKAS_PEER_LISTEN_ADDR = "${formatHost effectivePeerListenAddress}:${toString cfg.peerPort}";
            }
            // lib.optionalAttrs (cfg.siteEndpoint != null) {
              MISAKAS_SITE_ENDPOINT = cfg.siteEndpoint;
            }
            // lib.optionalAttrs (cfg.directoryUrl != null) {
              MISAKAS_DIRECTORY_URL = cfg.directoryUrl;
            }
            // lib.optionalAttrs (cfg.databasePath != null) {
              MISAKAS_DATABASE_URL = cfg.databasePath;
            }
            // lib.optionalAttrs (cfg.studioDist != null) {
              MISAKAS_STUDIO_DIST = toString cfg.studioDist;
            }
            // lib.optionalAttrs (cfg.autoCompact.maxTurns != null) {
              MISAKAS_AUTO_COMPACT_MAX_TURNS = toString cfg.autoCompact.maxTurns;
            }
            // lib.optionalAttrs (cfg.autoCompact.maxChars != null) {
              MISAKAS_AUTO_COMPACT_MAX_CHARS = toString cfg.autoCompact.maxChars;
            }
            // spiffeEnv cfg.spiffe
            // lib.optionalAttrs cfg.spiffe.enable {
              MISAKAS_REQUIRE_SPIFFE_PEERS = if cfg.spiffe.requireForPeers then "1" else "0";
              MISAKAS_DIRECTORY_SPIFFE_PATH = cfg.spiffe.directorySpiffePath;
            }
            // {
              MISAKAS_MANAGED_WORKERS = "0";
            }
            // cfg.extraEnvironment;
          serviceConfig =
            {
              User = cfg.user;
              Group = cfg.group;
              WorkingDirectory = cfg.workingDirectory;
              ExecStart = mkExecStart {
                name = "misakas-start";
                bin = "${cfg.package}/bin/misakas";
                tokenFile = cfg.workerTokenFile;
              };
              Restart = "on-failure";
              RestartSec = "1s";
            }
            // lib.optionalAttrs (cfg.stateDir == "/var/lib/misakas") {
              StateDirectory = "misakas";
              StateDirectoryMode = "0750";
            }
            // lib.optionalAttrs (cfg.workerTokenFile != null) {
              LoadCredential = "worker-token:${cfg.workerTokenFile}";
            }
            // lib.optionalAttrs (cfg.environmentFile != null) {
              EnvironmentFile = cfg.environmentFile;
            };
        };

        misaka-directory = lib.mkIf dirCfg.enable {
          description = "Misakas shared federation directory";
          after =
            [ "network-online.target" ]
            ++ lib.optional dirCfg.spiffe.enable "spire-agent.service";
          wants =
            [ "network-online.target" ]
            ++ lib.optional dirCfg.spiffe.enable "spire-agent.service";
          wantedBy = [ "multi-user.target" ];
          environment =
            {
              MISAKAS_DIRECTORY_LISTEN_ADDR = "${formatHost dirCfg.listenAddress}:${toString dirCfg.port}";
              MISAKAS_DIRECTORY_DB_PATH = dirCfg.databasePath;
            }
            // spiffeEnv dirCfg.spiffe
            // lib.optionalAttrs dirCfg.spiffe.enable {
              MISAKAS_DIRECTORY_REQUIRE_SPIFFE_READ = if dirCfg.spiffe.requireRead then "1" else "0";
            }
            // dirCfg.extraEnvironment;
          serviceConfig =
            {
              DynamicUser = true;
              StateDirectory = "misaka-directory";
              StateDirectoryMode = "0750";
              ExecStart = "${dirCfg.package}/bin/misaka-directory";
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
      }
      (lib.mapAttrs' (
        name: wcfg:
        lib.nameValuePair "misaka-codex-${name}" {
          description = "Misakas Codex worker adapter (${name} / ${cfg.siteId})";
          after =
            [ "network-online.target" ]
            ++ lib.optional cfg.enable "misakas.service";
          wants =
            [ "network-online.target" ]
            ++ lib.optional cfg.enable "misakas.service";
          wantedBy = [ "multi-user.target" ];
          path =
            lib.optional (wcfg.codexPackage != null) wcfg.codexPackage
            ++ lib.optional wcfg.sandboxIsolateSpire wcfg.bwrapPackage
            ++ wcfg.extraPackages;
          environment =
            {
              MISAKAS_SITE_ID = cfg.siteId;
              MISAKAS_SERVER_URL = wcfg.serverUrl;
              MISAKAS_HARNESS_NAME = wcfg.harnessName;
              MISAKAS_WORKER_ID = wcfg.workerId;
              MISAKAS_CODEX_BIN = wcfg.codexBin;
              CODEX_HOME = wcfg.codexHome;
            }
            // lib.optionalAttrs (wcfg.conversationAddress != null) {
              MISAKAS_CONVERSATION_ADDRESS = wcfg.conversationAddress;
            }
            // lib.optionalAttrs (wcfg.renewIntervalMs != null) {
              MISAKAS_RENEW_INTERVAL_MS = toString wcfg.renewIntervalMs;
            }
            // lib.optionalAttrs (wcfg.pollIntervalMs != null) {
              MISAKAS_POLL_INTERVAL_MS = toString wcfg.pollIntervalMs;
            }
            // lib.optionalAttrs (wcfg.workspacesDir != null) {
              MISAKAS_WORKSPACES_DIR = wcfg.workspacesDir;
            }
            // sandboxWorkerEnv wcfg
            // mcpServersEnv wcfg.mcpServers
            // wcfg.extraEnvironment;
          serviceConfig =
            {
              User = wcfg.user;
              Group = wcfg.group;
              WorkingDirectory = wcfg.workingDirectory;
              ExecStart = mkExecStart {
                name = "misaka-codex-${name}-start";
                bin = lib.getExe' cfg.workersPackage "misaka-worker-codex";
                tokenFile = wcfg.workerTokenFile;
              };
              Restart = "on-failure";
              RestartSec = "1s";
            }
            // lib.optionalAttrs (wcfg.workerTokenFile != null) {
              LoadCredential = "worker-token:${wcfg.workerTokenFile}";
            }
            // lib.optionalAttrs (wcfg.environmentFile != null) {
              EnvironmentFile = wcfg.environmentFile;
            };
        }
      ) enabledCodexWorkers)
      (lib.mapAttrs' (
        name: wcfg:
        lib.nameValuePair "misaka-agy-${name}" {
          description = "Misakas Antigravity CLI worker adapter (${name} / ${cfg.siteId})";
          after =
            [ "network-online.target" ]
            ++ lib.optional cfg.enable "misakas.service";
          wants =
            [ "network-online.target" ]
            ++ lib.optional cfg.enable "misakas.service";
          wantedBy = [ "multi-user.target" ];
          path =
            lib.optional (wcfg.agyPackage != null) wcfg.agyPackage
            ++ lib.optional wcfg.sandboxIsolateSpire wcfg.bwrapPackage
            ++ wcfg.extraPackages;
          environment =
            {
              MISAKAS_SITE_ID = cfg.siteId;
              MISAKAS_SERVER_URL = wcfg.serverUrl;
              MISAKAS_HARNESS_NAME = wcfg.harnessName;
              MISAKAS_WORKER_ID = wcfg.workerId;
              MISAKAS_AGY_BIN = wcfg.agyBin;
              ANTIGRAVITY_APP_DATA_DIR = wcfg.agyHome;
              MISAKAS_HARNESS_STATE_DIRS = wcfg.agyHome;
            }
            // lib.optionalAttrs (wcfg.conversationAddress != null) {
              MISAKAS_CONVERSATION_ADDRESS = wcfg.conversationAddress;
            }
            // lib.optionalAttrs (wcfg.permission != null) {
              MISAKAS_AGENT_PERMISSION = wcfg.permission;
            }
            // lib.optionalAttrs (wcfg.heartbeatIntervalMs != null) {
              MISAKAS_HEARTBEAT_INTERVAL_MS = toString wcfg.heartbeatIntervalMs;
            }
            // lib.optionalAttrs (wcfg.pollIntervalMs != null) {
              MISAKAS_POLL_INTERVAL_MS = toString wcfg.pollIntervalMs;
            }
            // lib.optionalAttrs (wcfg.maxConcurrency != null) {
              MISAKAS_WORKER_MAX_CONCURRENCY = toString wcfg.maxConcurrency;
            }
            // lib.optionalAttrs (wcfg.workspacesDir != null) {
              MISAKAS_WORKSPACES_DIR = wcfg.workspacesDir;
            }
            // sandboxWorkerEnv wcfg
            // wcfg.extraEnvironment;
          serviceConfig =
            {
              User = wcfg.user;
              Group = wcfg.group;
              WorkingDirectory = wcfg.workingDirectory;
              ExecStart = mkExecStart {
                name = "misaka-agy-${name}-start";
                bin = lib.getExe' cfg.workersPackage "misaka-worker-agy";
                tokenFile = wcfg.workerTokenFile;
              };
              Restart = "on-failure";
              RestartSec = "1s";
            }
            // lib.optionalAttrs (wcfg.workerTokenFile != null) {
              LoadCredential = "worker-token:${wcfg.workerTokenFile}";
            }
            // lib.optionalAttrs (wcfg.environmentFile != null) {
              EnvironmentFile = wcfg.environmentFile;
            };
        }
      ) enabledAgyWorkers)
      (lib.mapAttrs' (
        name: wcfg:
        lib.nameValuePair "misaka-omp-${name}" {
          description = "Misakas Oh My Pi CLI worker adapter (${name} / ${cfg.siteId})";
          after =
            [ "network-online.target" ]
            ++ lib.optional cfg.enable "misakas.service";
          wants =
            [ "network-online.target" ]
            ++ lib.optional cfg.enable "misakas.service";
          wantedBy = [ "multi-user.target" ];
          path =
            lib.optional (wcfg.ompPackage != null) wcfg.ompPackage
            ++ lib.optional wcfg.sandboxIsolateSpire wcfg.bwrapPackage
            ++ wcfg.extraPackages;
          environment =
            {
              MISAKAS_SITE_ID = cfg.siteId;
              MISAKAS_SERVER_URL = wcfg.serverUrl;
              MISAKAS_HARNESS_NAME = wcfg.harnessName;
              MISAKAS_WORKER_ID = wcfg.workerId;
              MISAKAS_OMP_BIN = wcfg.ompBin;
              MISAKAS_OMP_SESSION_DIR = wcfg.ompSessionDir;
              PI_CODING_AGENT_DIR = wcfg.ompHome;
              OMP_CODING_AGENT_DIR = wcfg.ompHome;
              MISAKAS_HARNESS_STATE_DIRS = "${wcfg.ompHome}:${wcfg.ompSessionDir}";
            }
            // lib.optionalAttrs (wcfg.conversationAddress != null) {
              MISAKAS_CONVERSATION_ADDRESS = wcfg.conversationAddress;
            }
            // lib.optionalAttrs (wcfg.permission != null) {
              MISAKAS_AGENT_PERMISSION = wcfg.permission;
              MISAKAS_OMP_PERMISSION = wcfg.permission;
            }
            // lib.optionalAttrs (wcfg.heartbeatIntervalMs != null) {
              MISAKAS_HEARTBEAT_INTERVAL_MS = toString wcfg.heartbeatIntervalMs;
            }
            // lib.optionalAttrs (wcfg.pollIntervalMs != null) {
              MISAKAS_POLL_INTERVAL_MS = toString wcfg.pollIntervalMs;
            }
            // lib.optionalAttrs (wcfg.maxConcurrency != null) {
              MISAKAS_WORKER_MAX_CONCURRENCY = toString wcfg.maxConcurrency;
            }
            // lib.optionalAttrs (wcfg.maxWarmSessions != null) {
              MISAKAS_MAX_WARM_SESSIONS = toString wcfg.maxWarmSessions;
            }
            // lib.optionalAttrs (wcfg.sessionIdleTtlSecs != null) {
              MISAKAS_SESSION_IDLE_TTL_SECS = toString wcfg.sessionIdleTtlSecs;
            }
            // lib.optionalAttrs (wcfg.workspacesDir != null) {
              MISAKAS_WORKSPACES_DIR = wcfg.workspacesDir;
            }
            // sandboxWorkerEnv wcfg
            // wcfg.extraEnvironment;
          serviceConfig =
            {
              User = wcfg.user;
              Group = wcfg.group;
              WorkingDirectory = wcfg.workingDirectory;
              ExecStart = mkExecStart {
                name = "misaka-omp-${name}-start";
                bin = lib.getExe' cfg.workersPackage "misaka-worker-omp";
                tokenFile = wcfg.workerTokenFile;
              };
              Restart = "on-failure";
              RestartSec = "1s";
            }
            // lib.optionalAttrs (wcfg.workerTokenFile != null) {
              LoadCredential = "worker-token:${wcfg.workerTokenFile}";
            }
            // lib.optionalAttrs (wcfg.environmentFile != null) {
              EnvironmentFile = wcfg.environmentFile;
            };
        }
      ) enabledOmpWorkers)
    ];

    networking.firewall.allowedTCPPorts =
      lib.optional (cfg.enable && cfg.openFirewall) cfg.port
      ++ lib.optional (cfg.enable && effectivePeerListenAddress != null && cfg.openPeerFirewall) cfg.peerPort
      ++ lib.optional (dirCfg.enable && dirCfg.openFirewall) dirCfg.port;
  };
}
