{ config, lib, pkgs, inputs ? { }, ... }:

let
  cfg = config.services.chobits;
  dirCfg = config.services.chobits-directory;
  sys = pkgs.stdenv.hostPlatform.system;
  llmAgentsFlake = inputs.llm-agents or (inputs.chobits.inputs.llm-agents or null);
  agentPkgs = if llmAgentsFlake != null then (llmAgentsFlake.packages.${sys} or { }) else { };

  spiffeOptions = {
    enable = lib.mkEnableOption "SPIFFE X.509-SVID mTLS identity via SPIRE Workload API";

    socketPath = lib.mkOption {
      type = lib.types.str;
      default = "/run/spire/agent/public/api.sock";
      description = "SPIRE Agent Workload API Unix socket path (`CHOBITS_SPIFFE_SOCKET`).";
    };

    trustDomains = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      description = ''
        Allowed SPIFFE trust domains (`CHOBITS_SPIFFE_TRUST_DOMAINS`). When empty, defaults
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

  sandboxWorkerOptions = {
    sandboxIsolateSpire = lib.mkOption {
      type = lib.types.bool;
      default = cfg.spiffe.enable;
      defaultText = lib.literalExpression "config.services.chobits.spiffe.enable";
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
      CHOBITS_BWRAP_BIN = "${wCfg.bwrapPackage}/bin/bwrap";
      CHOBITS_SANDBOX_MASK_PATHS = lib.concatStringsSep ":" wCfg.sandboxMaskPaths;
    };

  mcpServersEnv =
    mcpServers:
    lib.optionalAttrs (mcpServers != { }) {
      CHOBITS_MCP_SERVERS = builtins.toJSON (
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
          CHOBITS_WORKER_TOKEN="$(${pkgs.coreutils}/bin/tr -d '\r\n' < "$CREDENTIALS_DIRECTORY/worker-token")"
          export CHOBITS_WORKER_TOKEN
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

  usesDefaultChobitsUser =
    (anySiteUnitEnabled && cfg.user == "chobits")
    || lib.any (w: w.user == "chobits") (lib.attrValues enabledCodexWorkers)
    || lib.any (w: w.user == "chobits") (lib.attrValues enabledAgyWorkers)
    || lib.any (w: w.user == "chobits") (lib.attrValues enabledOmpWorkers);

  usesDefaultChobitsGroup =
    (anySiteUnitEnabled && cfg.group == "chobits")
    || lib.any (w: w.group == "chobits") (lib.attrValues enabledCodexWorkers)
    || lib.any (w: w.group == "chobits") (lib.attrValues enabledAgyWorkers)
    || lib.any (w: w.group == "chobits") (lib.attrValues enabledOmpWorkers);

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
          description = "Whether to enable this Codex worker instance (`chobits-codex-${name}.service`).";
        };

        harnessName = lib.mkOption {
          type = lib.types.str;
          default = "codex-${name}";
          description = ''
            Explicit harness / account queue name advertised by this worker (`CHOBITS_HARNESS_NAME`).
            Distinct names isolate dedicated accounts so work never silently crosses accounts.
          '';
        };

        workerId = lib.mkOption {
          type = lib.types.str;
          default = "codex-${name}-${cfg.siteId}";
          defaultText = lib.literalExpression ''"codex-<name>-''${config.services.chobits.siteId}"'';
          description = "Worker identifier reported to the Chobits server (`CHOBITS_WORKER_ID`).";
        };

        conversationAddress = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional `local@site` filter restricting this worker to one conversation (`CHOBITS_CONVERSATION_ADDRESS`).";
        };

        serverUrl = lib.mkOption {
          type = lib.types.str;
          default = "http://${localConnectHost cfg.listenAddress}:${toString cfg.port}";
          defaultText = lib.literalExpression ''"http://<listenAddress>:<port>"'';
          description = "Chobits local HTTP base URL polled by this worker (`CHOBITS_SERVER_URL`).";
        };

        codexPackage = lib.mkOption {
          type = lib.types.nullOr lib.types.package;
          default = null;
          description = ''
            Optional per-instance Codex CLI package override. When `null` (default), `codex`
            is installed via `environment.systemPackages` from `llm-agents.nix` and resolved
            through `/run/current-system/sw/bin` so CLI upgrades do not restart the worker unit.
          '';
        };

        codexBin = lib.mkOption {
          type = lib.types.str;
          default =
            if wcfg.codexPackage != null then
              "${wcfg.codexPackage}/bin/codex"
            else
              "codex";
          defaultText = lib.literalExpression ''if codexPackage != null then "''${codexPackage}/bin/codex" else "codex"'';
          description = "Executable invoked by `codex-chan` (`CHOBITS_CODEX_BIN`).";
        };

        codexHome = lib.mkOption {
          type = lib.types.str;
          default = "${cfg.stateDir}/codex/${name}";
          defaultText = lib.literalExpression ''"''${config.services.chobits.stateDir}/codex/<name>"'';
          description = "Isolated `CODEX_HOME` directory holding this account's OpenAI credentials and Codex threads.";
        };

        workingDirectory = lib.mkOption {
          type = lib.types.str;
          default = cfg.workingDirectory;
          defaultText = lib.literalExpression "config.services.chobits.workingDirectory";
          description = "Working directory passed to `codex-chan` and Codex sessions.";
        };

        workspacesDir = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional root directory for isolated per-conversation workspace directories (`CHOBITS_WORKSPACES_DIR`).";
        };

        user = lib.mkOption {
          type = lib.types.str;
          default = cfg.user;
          defaultText = lib.literalExpression "config.services.chobits.user";
          description = "Unix user running this Codex worker instance.";
        };

        group = lib.mkOption {
          type = lib.types.str;
          default = cfg.group;
          defaultText = lib.literalExpression "config.services.chobits.group";
          description = "Unix group running this Codex worker instance.";
        };

        renewIntervalMs = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.positive;
          default = null;
          description = "Optional lease renewal interval in milliseconds (`CHOBITS_RENEW_INTERVAL_MS`).";
        };

        pollIntervalMs = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.positive;
          default = null;
          description = "Optional worker claim poll interval in milliseconds (`CHOBITS_POLL_INTERVAL_MS`).";
        };

        workerTokenFile = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = cfg.workerTokenFile;
          defaultText = lib.literalExpression "config.services.chobits.workerTokenFile";
          description = "Bearer token file path for this worker (defaults to `services.chobits.workerTokenFile`).";
        };

        environmentFile = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = cfg.environmentFile;
          defaultText = lib.literalExpression "config.services.chobits.environmentFile";
          description = "EnvironmentFile for this worker (defaults to `services.chobits.environmentFile`).";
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
          description = "Additional environment variables passed to `chobits-codex-${name}.service`.";
        };

        mcpServers = lib.mkOption {
          type = lib.types.attrsOf (lib.types.submodule mcpServerSubmodule);
          default = { };
          description = "External Streamable HTTP MCP servers wired into `codex app-server` (`CHOBITS_MCP_SERVERS`).";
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
          description = "Whether to enable this Antigravity CLI worker instance (`chobits-agy-${name}.service`).";
        };

        harnessName = lib.mkOption {
          type = lib.types.str;
          default = "agy-${name}";
          description = ''
            Explicit harness / account queue name advertised by this worker (`CHOBITS_HARNESS_NAME`).
            Distinct names isolate dedicated accounts so work never silently crosses accounts.
          '';
        };

        workerId = lib.mkOption {
          type = lib.types.str;
          default = "agy-${name}-${cfg.siteId}";
          defaultText = lib.literalExpression ''"agy-<name>-''${config.services.chobits.siteId}"'';
          description = "Worker identifier reported to the Chobits server (`CHOBITS_WORKER_ID`).";
        };

        conversationAddress = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional `local@site` filter restricting this worker to one conversation (`CHOBITS_CONVERSATION_ADDRESS`).";
        };

        serverUrl = lib.mkOption {
          type = lib.types.str;
          default = "http://${localConnectHost cfg.listenAddress}:${toString cfg.port}";
          defaultText = lib.literalExpression ''"http://<listenAddress>:<port>"'';
          description = "Chobits local HTTP base URL polled by this worker (`CHOBITS_SERVER_URL`).";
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
          description = "Executable invoked by `agy-chan` (`CHOBITS_AGY_BIN`).";
        };

        agyHome = lib.mkOption {
          type = lib.types.str;
          default = "${cfg.stateDir}/agy/${name}";
          defaultText = lib.literalExpression ''"''${config.services.chobits.stateDir}/agy/<name>"'';
          description = "Isolated Antigravity CLI state directory (`ANTIGRAVITY_APP_DATA_DIR` / `CHOBITS_HARNESS_STATE_DIRS`).";
        };

        workingDirectory = lib.mkOption {
          type = lib.types.str;
          default = cfg.workingDirectory;
          defaultText = lib.literalExpression "config.services.chobits.workingDirectory";
          description = "Working directory passed to `agy-chan`.";
        };

        workspacesDir = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional root directory for isolated per-conversation workspace directories (`CHOBITS_WORKSPACES_DIR`).";
        };

        user = lib.mkOption {
          type = lib.types.str;
          default = cfg.user;
          defaultText = lib.literalExpression "config.services.chobits.user";
          description = "Unix user running this Antigravity CLI worker instance.";
        };

        group = lib.mkOption {
          type = lib.types.str;
          default = cfg.group;
          defaultText = lib.literalExpression "config.services.chobits.group";
          description = "Unix group running this Antigravity CLI worker instance.";
        };

        permission = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional fallback permission tier (`CHOBITS_AGENT_PERMISSION`: `read-only` | `workspace-write` | `full-access`).";
        };

        heartbeatIntervalMs = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.positive;
          default = null;
          description = "Optional worker heartbeat interval in milliseconds (`CHOBITS_HEARTBEAT_INTERVAL_MS`).";
        };

        pollIntervalMs = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.positive;
          default = null;
          description = "Optional worker claim poll interval in milliseconds (`CHOBITS_POLL_INTERVAL_MS`).";
        };

        maxConcurrency = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.positive;
          default = null;
          description = "Optional maximum concurrent active turns (`CHOBITS_WORKER_MAX_CONCURRENCY`).";
        };

        workerTokenFile = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = cfg.workerTokenFile;
          defaultText = lib.literalExpression "config.services.chobits.workerTokenFile";
          description = "Bearer token file path for this worker (defaults to `services.chobits.workerTokenFile`).";
        };

        environmentFile = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = cfg.environmentFile;
          defaultText = lib.literalExpression "config.services.chobits.environmentFile";
          description = "EnvironmentFile for this worker (defaults to `services.chobits.environmentFile`).";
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
          description = "Additional environment variables passed to `chobits-agy-${name}.service`.";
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
          description = "Whether to enable this Oh My Pi CLI worker instance (`chobits-omp-${name}.service`).";
        };

        harnessName = lib.mkOption {
          type = lib.types.str;
          default = "omp-${name}";
          description = ''
            Explicit harness / account queue name advertised by this worker (`CHOBITS_HARNESS_NAME`).
            Distinct names isolate dedicated accounts so work never silently crosses accounts.
          '';
        };

        workerId = lib.mkOption {
          type = lib.types.str;
          default = "omp-${name}-${cfg.siteId}";
          defaultText = lib.literalExpression ''"omp-<name>-''${config.services.chobits.siteId}"'';
          description = "Worker identifier reported to the Chobits server (`CHOBITS_WORKER_ID`).";
        };

        conversationAddress = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional `local@site` filter restricting this worker to one conversation (`CHOBITS_CONVERSATION_ADDRESS`).";
        };

        serverUrl = lib.mkOption {
          type = lib.types.str;
          default = "http://${localConnectHost cfg.listenAddress}:${toString cfg.port}";
          defaultText = lib.literalExpression ''"http://<listenAddress>:<port>"'';
          description = "Chobits local HTTP base URL polled by this worker (`CHOBITS_SERVER_URL`).";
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
          description = "Executable invoked by `omp-chan` (`CHOBITS_OMP_BIN`).";
        };

        ompHome = lib.mkOption {
          type = lib.types.str;
          default = "${cfg.stateDir}/omp/${name}";
          defaultText = lib.literalExpression ''"''${config.services.chobits.stateDir}/omp/<name>"'';
          description = "Isolated Oh My Pi state directory (`PI_CODING_AGENT_DIR` / `OMP_CODING_AGENT_DIR`).";
        };

        ompSessionDir = lib.mkOption {
          type = lib.types.str;
          default = "${wcfg.ompHome}/sessions";
          defaultText = lib.literalExpression ''"''${ompHome}/sessions"'';
          description = "Isolated Oh My Pi session transcript directory (`CHOBITS_OMP_SESSION_DIR`).";
        };

        workingDirectory = lib.mkOption {
          type = lib.types.str;
          default = cfg.workingDirectory;
          defaultText = lib.literalExpression "config.services.chobits.workingDirectory";
          description = "Working directory passed to `omp-chan`.";
        };

        workspacesDir = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional root directory for isolated per-conversation workspace directories (`CHOBITS_WORKSPACES_DIR`).";
        };

        user = lib.mkOption {
          type = lib.types.str;
          default = cfg.user;
          defaultText = lib.literalExpression "config.services.chobits.user";
          description = "Unix user running this Oh My Pi worker instance.";
        };

        group = lib.mkOption {
          type = lib.types.str;
          default = cfg.group;
          defaultText = lib.literalExpression "config.services.chobits.group";
          description = "Unix group running this Oh My Pi worker instance.";
        };

        permission = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Optional fallback permission tier (`CHOBITS_OMP_PERMISSION` / `CHOBITS_AGENT_PERMISSION`).";
        };

        heartbeatIntervalMs = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.positive;
          default = null;
          description = "Optional worker heartbeat interval in milliseconds (`CHOBITS_HEARTBEAT_INTERVAL_MS`).";
        };

        pollIntervalMs = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.positive;
          default = null;
          description = "Optional worker claim poll interval in milliseconds (`CHOBITS_POLL_INTERVAL_MS`).";
        };

        maxConcurrency = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.positive;
          default = null;
          description = "Optional maximum concurrent active turns (`CHOBITS_WORKER_MAX_CONCURRENCY`).";
        };

        maxWarmSessions = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.unsigned;
          default = null;
          description = "Optional maximum warm-idle `omp` child processes (`CHOBITS_MAX_WARM_SESSIONS`).";
        };

        sessionIdleTtlSecs = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.positive;
          default = null;
          description = "Optional idle TTL in seconds for warm-idle `omp` child processes (`CHOBITS_SESSION_IDLE_TTL_SECS`).";
        };

        workerTokenFile = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = cfg.workerTokenFile;
          defaultText = lib.literalExpression "config.services.chobits.workerTokenFile";
          description = "Bearer token file path for this worker (defaults to `services.chobits.workerTokenFile`).";
        };

        environmentFile = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = cfg.environmentFile;
          defaultText = lib.literalExpression "config.services.chobits.environmentFile";
          description = "EnvironmentFile for this worker (defaults to `services.chobits.environmentFile`).";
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
          description = "Additional environment variables passed to `chobits-omp-${name}.service`.";
        };
      } // sandboxWorkerOptions;
    };
in
{
  options.services.chobits = {
    enable = lib.mkEnableOption "Chobits federation site server";

    package = lib.mkPackageOption pkgs "chobits" {
      extraDescription = "Must provide `chobits` and `chobits-directory`.";
    };

    workersPackage = lib.mkPackageOption pkgs "chobits-workers" {
      extraDescription = "Must provide `codex-chan`, `agy-chan`, and `omp-chan`.";
    };

    extraHarnessPackages = lib.mkOption {
      type = lib.types.listOf lib.types.package;
      default = [ ];
      description = "Additional harness CLI packages installed into `environment.systemPackages` when any Chobits worker is enabled.";
    };

    listenAddress = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1";
      description = "IP address for the Chobits local HTTP server to bind to.";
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
        Optional dedicated IP address for the human/Studio HTTP proxy listener (`CHOBITS_PROXY_LISTEN_ADDR`).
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
        Explicitly trusted reverse-proxy socket peer IPs or CIDRs (`CHOBITS_TRUSTED_PROXIES`)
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
        Unix domain socket path (`CHOBITS_PROXY_SOCKET`) exposed exclusively to a local
        reverse auth proxy for human/Studio HTTP requests. Can coexist with `proxyListenAddress`.
      '';
    };

    enableProxySocket = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Whether to bind `services.chobits.proxySocket` (`CHOBITS_ENABLE_PROXY_SOCKET`).";
    };

    adminSocket = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.runtimeDir}/admin.sock";
      defaultText = lib.literalExpression ''"''${config.services.chobits.runtimeDir}/admin.sock"'';
      description = ''
        Local console control Unix domain socket path (`CHOBITS_ADMIN_SOCKET`, mode `0600`)
        used by `chobits peer` commands without OIDC user credentials.
      '';
    };

    enableAdminSocket = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Whether to bind `services.chobits.adminSocket` (`CHOBITS_ENABLE_ADMIN_SOCKET`).";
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
        Optional dedicated IP address for the peer federation listener (`CHOBITS_PEER_LISTEN_ADDR`).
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
        Allow binding to a non-loopback address (`CHOBITS_FEDERATION_ALLOW_NON_LOOPBACK=1`).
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
      description = "Federation site domain / address suffix (`CHOBITS_SITE_ID`, e.g. `team.example.com` or `site-a`).";
    };

    siteEndpoint = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "http://site-a.internal:8787";
      description = "Reachable HTTP base URL advertised to peer federation sites (`CHOBITS_SITE_ENDPOINT`).";
    };

    directoryUrl = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "http://127.0.0.1:8700";
      description = "Shared federation directory base URL (`CHOBITS_DIRECTORY_URL`).";
    };

    stateDir = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/chobits";
      description = "Persistent data/state directory storing site.db, blobs, credentials, and workspaces (`CHOBITS_STATE_DIR`).";
    };

    runtimeDir = lib.mkOption {
      type = lib.types.str;
      default = "/run/chobits";
      description = "Ephemeral runtime directory for sockets and runtime artifacts (`CHOBITS_RUNTIME_DIR`).";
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
      description = "Optional path to prebuilt `studio/dist` static assets (`CHOBITS_STUDIO_DIST`).";
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = "chobits";
      description = "Unix user account running `chobits` and its local worker services.";
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "chobits";
      description = "Unix group running `chobits` and its local worker services.";
    };

    workerTokenFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Runtime path to a file containing the raw bearer token shared between the Chobits site
        server and its HTTP workers (`CHOBITS_WORKER_TOKEN`). Loaded via systemd `LoadCredential`
        so secrets are not written into `/nix/store`. Required unless `worker.token` or
        `CHOBITS_WORKER_TOKEN` is supplied via config or `environmentFile`.
      '';
    };

    environmentFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Runtime path to a systemd `EnvironmentFile` (`KEY=VALUE` lines) for passing secrets such as
        `CHOBITS_WORKER_TOKEN`, `CHOBITS_DATABASE_URL`, or provider keys.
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
        description = "Optional automatic compaction threshold by uncompacted completed turns (`CHOBITS_AUTO_COMPACT_MAX_TURNS`).";
      };

      maxChars = lib.mkOption {
        type = lib.types.nullOr lib.types.ints.positive;
        default = null;
        description = "Optional automatic compaction threshold by uncompacted canonical history characters (`CHOBITS_AUTO_COMPACT_MAX_CHARS`).";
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
        description = "Expected SPIFFE URI path when dialing `directoryUrl` (`CHOBITS_DIRECTORY_SPIFFE_PATH`).";
      };

      autoAcceptPeers = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        description = "SPIFFE ID or site patterns automatically accepted for inbound peer pairing (`CHOBITS_SPIFFE_AUTO_ACCEPT_PEERS`).";
      };

      peers = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        description = "Declarative peer HTTPS endpoints automatically bootstrapped over SPIFFE mTLS (`CHOBITS_SPIFFE_PEERS`).";
      };
    };

    databasePath = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = ''
        Optional SQLite database path (`CHOBITS_DATABASE_URL`). When `null`, defaults
        to `<stateDir>/site.db`.
      '';
    };

    codexWorkers = lib.mkOption {
      type = lib.types.attrsOf (lib.types.submodule codexWorkerSubmodule);
      default = { };
      description = ''
        Dedicated `chobits-codex-<name>` worker instances, each isolated with its own `CODEX_HOME`,
        explicit `harnessName`, and optional Unix user/bwrap wrapper.
      '';
    };

    agyWorkers = lib.mkOption {
      type = lib.types.attrsOf (lib.types.submodule agyWorkerSubmodule);
      default = { };
      description = ''
        Dedicated `chobits-agy-<name>` worker instances, each isolated with its own `ANTIGRAVITY_APP_DATA_DIR`,
        explicit `harnessName`, and optional Unix user/bwrap wrapper.
      '';
    };

    ompWorkers = lib.mkOption {
      type = lib.types.attrsOf (lib.types.submodule ompWorkerSubmodule);
      default = { };
      description = ''
        Dedicated `chobits-omp-<name>` worker instances, each isolated with its own `PI_CODING_AGENT_DIR` /
        `OMP_CODING_AGENT_DIR`, session directory, explicit `harnessName`, and optional Unix user/bwrap wrapper.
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
    assertions =
      [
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
      ]
      ++ lib.flatten (
        lib.mapAttrsToList (name: wcfg: [
          {
            assertion = wcfg.codexBin != "";
            message = "services.chobits.codexWorkers.${name}.codexBin must not be empty.";
          }
          {
            assertion = wcfg.harnessName != "";
            message = "services.chobits.codexWorkers.${name}.harnessName must not be empty.";
          }
        ]) enabledCodexWorkers
      )
      ++ lib.flatten (
        lib.mapAttrsToList (name: wcfg: [
          {
            assertion = wcfg.agyBin != "";
            message = "services.chobits.agyWorkers.${name}.agyBin must not be empty.";
          }
          {
            assertion = wcfg.harnessName != "";
            message = "services.chobits.agyWorkers.${name}.harnessName must not be empty.";
          }
        ]) enabledAgyWorkers
      )
      ++ lib.flatten (
        lib.mapAttrsToList (name: wcfg: [
          {
            assertion = wcfg.ompBin != "";
            message = "services.chobits.ompWorkers.${name}.ompBin must not be empty.";
          }
          {
            assertion = wcfg.harnessName != "";
            message = "services.chobits.ompWorkers.${name}.harnessName must not be empty.";
          }
        ]) enabledOmpWorkers
      );

    users.users.chobits = lib.mkIf usesDefaultChobitsUser {
      isSystemUser = true;
      group = cfg.group;
      home = cfg.stateDir;
      createHome = true;
    };

    environment.systemPackages =
      let
        needsSystemCodex = lib.any (
          w: w.codexPackage == null && w.codexBin == "codex"
        ) (lib.attrValues enabledCodexWorkers);
        needsSystemAgy = lib.any (
          w: w.agyPackage == null && w.agyBin == "agy"
        ) (lib.attrValues enabledAgyWorkers);
        needsSystemOmp = lib.any (
          w: w.ompPackage == null && w.ompBin == "omp"
        ) (lib.attrValues enabledOmpWorkers);
        anyWorkerEnabled =
          (enabledCodexWorkers != { })
          || (enabledAgyWorkers != { })
          || (enabledOmpWorkers != { });
        codexPkg = agentPkgs.codex or pkgs.codex;
      in
      lib.optional cfg.enable cfg.package
      ++ lib.optional needsSystemCodex codexPkg
      ++ lib.optional (needsSystemAgy && (agentPkgs ? antigravity-cli)) agentPkgs.antigravity-cli
      ++ lib.optional (needsSystemOmp && (agentPkgs ? omp)) agentPkgs.omp
      ++ lib.optionals anyWorkerEnabled cfg.extraHarnessPackages;

    users.groups.chobits = lib.mkIf usesDefaultChobitsGroup { };

    users.groups.${cfg.proxyGroup} = lib.mkIf (cfg.enable && cfg.enableProxySocket && cfg.createProxyGroup) { };

    # Materialize non-secret declarative `services.chobits` defaults at `/etc/chobits/chobits.json`
    # (lowest-precedence system config fallback beneath `--config`, `CHOBITS_CONFIG_FILE`, XDG config,
    # and `/etc/chobits/{config.toml,config.json,chobits.toml}`) so console subcommands (`chobits status`,
    # `chobits configure --admin`, `chobits peer`) work out-of-the-box on declarative NixOS hosts.
    environment.etc."chobits/chobits.json" = lib.mkIf cfg.enable {
      text = lib.mkDefault (
        builtins.toJSON {
          site =
            {
              id = cfg.siteId;
              state_dir = cfg.stateDir;
              runtime_dir = cfg.runtimeDir;
              http =
                {
                  listen_addr = "${formatHost cfg.listenAddress}:${toString cfg.port}";
                  proxy_socket = cfg.proxySocket;
                  enable_proxy_socket = cfg.enableProxySocket;
                  admin_socket = cfg.adminSocket;
                  enable_admin_socket = cfg.enableAdminSocket;
                  allow_non_loopback = cfg.allowNonLoopback;
                }
                // lib.optionalAttrs (cfg.proxyListenAddress != null) {
                  proxy_listen_addr = "${formatHost cfg.proxyListenAddress}:${toString cfg.proxyPort}";
                }
                // lib.optionalAttrs (cfg.trustedProxies != [ ]) {
                  trusted_proxies = cfg.trustedProxies;
                }
                // lib.optionalAttrs (effectivePeerListenAddress != null) {
                  peer_listen_addr = "${formatHost effectivePeerListenAddress}:${toString cfg.peerPort}";
                }
                // lib.optionalAttrs (cfg.siteEndpoint != null) {
                  public_url = cfg.siteEndpoint;
                };
            }
            // lib.optionalAttrs (cfg.directoryUrl != null) {
              directory_url = cfg.directoryUrl;
            }
            // lib.optionalAttrs (cfg.databasePath != null) {
              database_url = cfg.databasePath;
            };
        }
      );
    };

    systemd.tmpfiles.rules =
      lib.optional (cfg.enable && cfg.stateDir != "/var/lib/chobits")
        "d '${cfg.stateDir}' 0750 ${cfg.user} ${cfg.group} -"
      ++ lib.optionals (cfg.enable && cfg.enableProxySocket && lib.hasPrefix "${cfg.runtimeDir}/proxy/" cfg.proxySocket) [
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
          path = [ pkgs.gitMinimal ];
          environment =
            {
              CHOBITS_LISTEN_ADDR = "${formatHost cfg.listenAddress}:${toString cfg.port}";
              CHOBITS_PROXY_SOCKET = cfg.proxySocket;
              CHOBITS_ENABLE_PROXY_SOCKET = if cfg.enableProxySocket then "1" else "0";
              CHOBITS_ADMIN_SOCKET = cfg.adminSocket;
              CHOBITS_ENABLE_ADMIN_SOCKET = if cfg.enableAdminSocket then "1" else "0";
              CHOBITS_RUNTIME_DIR = cfg.runtimeDir;
              CHOBITS_SITE_ID = cfg.siteId;
              CHOBITS_STATE_DIR = cfg.stateDir;
            }
            // lib.optionalAttrs (cfg.proxyListenAddress != null) {
              CHOBITS_PROXY_LISTEN_ADDR = "${formatHost cfg.proxyListenAddress}:${toString cfg.proxyPort}";
            }
            // lib.optionalAttrs (cfg.trustedProxies != [ ]) {
              CHOBITS_TRUSTED_PROXIES = lib.concatStringsSep "," cfg.trustedProxies;
            }
            // lib.optionalAttrs cfg.allowNonLoopback {
              CHOBITS_FEDERATION_ALLOW_NON_LOOPBACK = "1";
            }
            // lib.optionalAttrs (effectivePeerListenAddress != null) {
              CHOBITS_PEER_LISTEN_ADDR = "${formatHost effectivePeerListenAddress}:${toString cfg.peerPort}";
            }
            // lib.optionalAttrs (cfg.siteEndpoint != null) {
              CHOBITS_SITE_ENDPOINT = cfg.siteEndpoint;
            }
            // lib.optionalAttrs (cfg.directoryUrl != null) {
              CHOBITS_DIRECTORY_URL = cfg.directoryUrl;
            }
            // lib.optionalAttrs (cfg.databasePath != null) {
              CHOBITS_DATABASE_URL = cfg.databasePath;
            }
            // lib.optionalAttrs (cfg.studioDist != null) {
              CHOBITS_STUDIO_DIST = toString cfg.studioDist;
            }
            // lib.optionalAttrs (cfg.autoCompact.maxTurns != null) {
              CHOBITS_AUTO_COMPACT_MAX_TURNS = toString cfg.autoCompact.maxTurns;
            }
            // lib.optionalAttrs (cfg.autoCompact.maxChars != null) {
              CHOBITS_AUTO_COMPACT_MAX_CHARS = toString cfg.autoCompact.maxChars;
            }
            // spiffeEnv cfg.spiffe
            // lib.optionalAttrs cfg.spiffe.enable {
              CHOBITS_REQUIRE_SPIFFE_PEERS = if cfg.spiffe.requireForPeers then "1" else "0";
              CHOBITS_DIRECTORY_SPIFFE_PATH = cfg.spiffe.directorySpiffePath;
            }
            // lib.optionalAttrs (cfg.spiffe.autoAcceptPeers != [ ]) {
              CHOBITS_SPIFFE_AUTO_ACCEPT_PEERS = lib.concatStringsSep "," cfg.spiffe.autoAcceptPeers;
            }
            // lib.optionalAttrs (cfg.spiffe.peers != [ ]) {
              CHOBITS_SPIFFE_PEERS = lib.concatStringsSep "," cfg.spiffe.peers;
            }
            // cfg.extraEnvironment;
          serviceConfig =
            {
              User = cfg.user;
              Group = cfg.group;
              WorkingDirectory = cfg.workingDirectory;
              ExecStart = mkExecStart {
                name = "chobits-start";
                bin = "${cfg.package}/bin/chobits";
                tokenFile = cfg.workerTokenFile;
              };
              Restart = "on-failure";
              RestartSec = "1s";
            }
            // lib.optionalAttrs (cfg.stateDir == "/var/lib/chobits") {
              StateDirectory = "chobits";
              StateDirectoryMode = "0750";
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
      }
      (lib.mapAttrs' (
        name: wcfg:
        lib.nameValuePair "chobits-codex-${name}" {
          description = "Chobits Codex worker adapter (${name} / ${cfg.siteId})";
          after =
            [ "network-online.target" ]
            ++ lib.optional cfg.enable "chobits.service";
          wants =
            [ "network-online.target" ]
            ++ lib.optional cfg.enable "chobits.service";
          wantedBy = [ "multi-user.target" ];
          path =
            [ "/run/current-system/sw" ]
            ++ lib.optional (wcfg.codexPackage != null) wcfg.codexPackage
            ++ lib.optional wcfg.sandboxIsolateSpire wcfg.bwrapPackage
            ++ wcfg.extraPackages;
          environment =
            {
              CHOBITS_SITE_ID = cfg.siteId;
              CHOBITS_SERVER_URL = wcfg.serverUrl;
              CHOBITS_HARNESS_NAME = wcfg.harnessName;
              CHOBITS_WORKER_ID = wcfg.workerId;
              CHOBITS_CODEX_BIN = wcfg.codexBin;
              CODEX_HOME = wcfg.codexHome;
              CHOBITS_HARNESS_STATE_DIRS = wcfg.codexHome;
              DISABLE_AUTOUPDATER = "1";
              NO_UPDATE_NOTIFIER = "1";
            }
            // lib.optionalAttrs (wcfg.conversationAddress != null) {
              CHOBITS_CONVERSATION_ADDRESS = wcfg.conversationAddress;
            }
            // lib.optionalAttrs (wcfg.renewIntervalMs != null) {
              CHOBITS_RENEW_INTERVAL_MS = toString wcfg.renewIntervalMs;
            }
            // lib.optionalAttrs (wcfg.pollIntervalMs != null) {
              CHOBITS_POLL_INTERVAL_MS = toString wcfg.pollIntervalMs;
            }
            // lib.optionalAttrs (wcfg.workspacesDir != null) {
              CHOBITS_WORKSPACES_DIR = wcfg.workspacesDir;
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
                name = "chobits-codex-${name}-start";
                bin = lib.getExe' cfg.workersPackage "codex-chan";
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
        lib.nameValuePair "chobits-agy-${name}" {
          description = "Chobits Antigravity CLI worker adapter (${name} / ${cfg.siteId})";
          after =
            [ "network-online.target" ]
            ++ lib.optional cfg.enable "chobits.service";
          wants =
            [ "network-online.target" ]
            ++ lib.optional cfg.enable "chobits.service";
          wantedBy = [ "multi-user.target" ];
          path =
            [ "/run/current-system/sw" ]
            ++ lib.optional (wcfg.agyPackage != null) wcfg.agyPackage
            ++ lib.optional wcfg.sandboxIsolateSpire wcfg.bwrapPackage
            ++ wcfg.extraPackages;
          environment =
            {
              CHOBITS_SITE_ID = cfg.siteId;
              CHOBITS_SERVER_URL = wcfg.serverUrl;
              CHOBITS_HARNESS_NAME = wcfg.harnessName;
              CHOBITS_WORKER_ID = wcfg.workerId;
              CHOBITS_AGY_BIN = wcfg.agyBin;
              ANTIGRAVITY_APP_DATA_DIR = wcfg.agyHome;
              CHOBITS_HARNESS_STATE_DIRS = wcfg.agyHome;
              DISABLE_AUTOUPDATER = "1";
              NO_UPDATE_NOTIFIER = "1";
            }
            // lib.optionalAttrs (wcfg.conversationAddress != null) {
              CHOBITS_CONVERSATION_ADDRESS = wcfg.conversationAddress;
            }
            // lib.optionalAttrs (wcfg.permission != null) {
              CHOBITS_AGENT_PERMISSION = wcfg.permission;
            }
            // lib.optionalAttrs (wcfg.heartbeatIntervalMs != null) {
              CHOBITS_HEARTBEAT_INTERVAL_MS = toString wcfg.heartbeatIntervalMs;
            }
            // lib.optionalAttrs (wcfg.pollIntervalMs != null) {
              CHOBITS_POLL_INTERVAL_MS = toString wcfg.pollIntervalMs;
            }
            // lib.optionalAttrs (wcfg.maxConcurrency != null) {
              CHOBITS_WORKER_MAX_CONCURRENCY = toString wcfg.maxConcurrency;
            }
            // lib.optionalAttrs (wcfg.workspacesDir != null) {
              CHOBITS_WORKSPACES_DIR = wcfg.workspacesDir;
            }
            // sandboxWorkerEnv wcfg
            // wcfg.extraEnvironment;
          serviceConfig =
            {
              User = wcfg.user;
              Group = wcfg.group;
              WorkingDirectory = wcfg.workingDirectory;
              ExecStart = mkExecStart {
                name = "chobits-agy-${name}-start";
                bin = lib.getExe' cfg.workersPackage "agy-chan";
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
        lib.nameValuePair "chobits-omp-${name}" {
          description = "Chobits Oh My Pi CLI worker adapter (${name} / ${cfg.siteId})";
          after =
            [ "network-online.target" ]
            ++ lib.optional cfg.enable "chobits.service";
          wants =
            [ "network-online.target" ]
            ++ lib.optional cfg.enable "chobits.service";
          wantedBy = [ "multi-user.target" ];
          path =
            [ "/run/current-system/sw" ]
            ++ lib.optional (wcfg.ompPackage != null) wcfg.ompPackage
            ++ lib.optional wcfg.sandboxIsolateSpire wcfg.bwrapPackage
            ++ wcfg.extraPackages;
          environment =
            {
              CHOBITS_SITE_ID = cfg.siteId;
              CHOBITS_SERVER_URL = wcfg.serverUrl;
              CHOBITS_HARNESS_NAME = wcfg.harnessName;
              CHOBITS_WORKER_ID = wcfg.workerId;
              CHOBITS_OMP_BIN = wcfg.ompBin;
              CHOBITS_OMP_SESSION_DIR = wcfg.ompSessionDir;
              PI_CODING_AGENT_DIR = wcfg.ompHome;
              OMP_CODING_AGENT_DIR = wcfg.ompHome;
              CHOBITS_HARNESS_STATE_DIRS = "${wcfg.ompHome}:${wcfg.ompSessionDir}";
              DISABLE_AUTOUPDATER = "1";
              NO_UPDATE_NOTIFIER = "1";
            }
            // lib.optionalAttrs (wcfg.conversationAddress != null) {
              CHOBITS_CONVERSATION_ADDRESS = wcfg.conversationAddress;
            }
            // lib.optionalAttrs (wcfg.permission != null) {
              CHOBITS_AGENT_PERMISSION = wcfg.permission;
              CHOBITS_OMP_PERMISSION = wcfg.permission;
            }
            // lib.optionalAttrs (wcfg.heartbeatIntervalMs != null) {
              CHOBITS_HEARTBEAT_INTERVAL_MS = toString wcfg.heartbeatIntervalMs;
            }
            // lib.optionalAttrs (wcfg.pollIntervalMs != null) {
              CHOBITS_POLL_INTERVAL_MS = toString wcfg.pollIntervalMs;
            }
            // lib.optionalAttrs (wcfg.maxConcurrency != null) {
              CHOBITS_WORKER_MAX_CONCURRENCY = toString wcfg.maxConcurrency;
            }
            // lib.optionalAttrs (wcfg.maxWarmSessions != null) {
              CHOBITS_MAX_WARM_SESSIONS = toString wcfg.maxWarmSessions;
            }
            // lib.optionalAttrs (wcfg.sessionIdleTtlSecs != null) {
              CHOBITS_SESSION_IDLE_TTL_SECS = toString wcfg.sessionIdleTtlSecs;
            }
            // lib.optionalAttrs (wcfg.workspacesDir != null) {
              CHOBITS_WORKSPACES_DIR = wcfg.workspacesDir;
            }
            // sandboxWorkerEnv wcfg
            // wcfg.extraEnvironment;
          serviceConfig =
            {
              User = wcfg.user;
              Group = wcfg.group;
              WorkingDirectory = wcfg.workingDirectory;
              ExecStart = mkExecStart {
                name = "chobits-omp-${name}-start";
                bin = lib.getExe' cfg.workersPackage "omp-chan";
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
      ++ lib.optional (cfg.enable && cfg.proxyListenAddress != null && cfg.openProxyFirewall) cfg.proxyPort
      ++ lib.optional (cfg.enable && effectivePeerListenAddress != null && cfg.openPeerFirewall) cfg.peerPort
      ++ lib.optional (dirCfg.enable && dirCfg.openFirewall) dirCfg.port;
  };
}
