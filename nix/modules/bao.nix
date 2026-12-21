{ config, lib, pkgs, ... }:

let
  mcpCfg = config.services.chobits-bao-mcp;
  gateCfg = config.services.chobits-bao-gate;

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

  formatHost =
    host:
    if lib.hasInfix ":" host && !(lib.hasPrefix "[" host) then "[${host}]" else host;

  isLoopback =
    host:
    host == "127.0.0.1"
    || host == "::1"
    || host == "[::1]"
    || lib.hasPrefix "127." host;
in
{
  options.services.chobits-bao-mcp = {
    enable = lib.mkEnableOption "Standalone SPIFFE + OpenBao Streamable HTTP MCP daemon (`chobits-bao-mcp`)";

    package = lib.mkPackageOption pkgs "chobits" {
      extraDescription = "Must provide `chobits-bao-mcp`.";
    };

    listenAddress = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1";
      description = "IP address for `chobits-bao-mcp` Streamable HTTP MCP listener.";
    };

    port = lib.mkOption {
      type = lib.types.port;
      default = 8792;
      description = "TCP port for `chobits-bao-mcp` Streamable HTTP MCP listener.";
    };

    allowNonLoopback = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = ''
        Allow binding `chobits-bao-mcp` outside loopback (`CHOBITS_BAO_MCP_ALLOW_NON_LOOPBACK=1`).
        Requires `tokenFile` to be set.
      '';
    };

    openFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Whether to open `services.chobits-bao-mcp.port` in the NixOS firewall.";
    };

    openbaoUrl = lib.mkOption {
      type = lib.types.str;
      default = "https://127.0.0.1:8200";
      description = "OpenBao API base URL (`CHOBITS_BAO_URL`).";
    };

    openbaoCertRole = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "OpenBao `auth/cert` role name (`CHOBITS_BAO_CERT_ROLE`).";
    };

    openbaoCaCertFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "PEM CA certificate path verifying OpenBao's HTTPS listener (`CHOBITS_BAO_CA_CERT`).";
    };

    openbaoSpiffePath = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Optional OpenBao SPIFFE path if OpenBao presents an X.509-SVID (`CHOBITS_BAO_SPIFFE_PATH`).";
    };

    gateUrl = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Optional `chobits-bao-gate` URL for attaching caller/argv context (`CHOBITS_BAO_GATE_URL`).";
    };

    gateSpiffePath = lib.mkOption {
      type = lib.types.str;
      default = "/bao-gate";
      description = "Expected SPIFFE path of `chobits-bao-gate` (`CHOBITS_BAO_GATE_SPIFFE_PATH`).";
    };

    allowedPrefixes = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ "secret/data/" ];
      description = "Allowlisted OpenBao secret path prefixes exposed via `bao_list` / `bao_exec`.";
    };

    approvalTimeoutSecs = lib.mkOption {
      type = lib.types.ints.positive;
      default = 180;
      description = "Seconds to wait for OpenBao control-group human approval (`CHOBITS_BAO_APPROVAL_TIMEOUT_SECS`).";
    };

    commandTimeoutSecs = lib.mkOption {
      type = lib.types.ints.positive;
      default = 120;
      description = "Subprocess execution timeout in seconds for `bao_exec` (`CHOBITS_BAO_MCP_COMMAND_TIMEOUT_SECS`).";
    };

    tokenFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Optional bearer/capability token file protecting `chobits-bao-mcp` (`CHOBITS_BAO_MCP_TOKEN`).";
    };

    callerId = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Default caller identifier attached to IM approval cards (`CHOBITS_BAO_MCP_CALLER_ID`).";
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = "chobits-bao-mcp";
      description = "Unix user running `chobits-bao-mcp.service`.";
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "chobits-bao-mcp";
      description = "Unix group running `chobits-bao-mcp.service`.";
    };

    workingDirectory = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/chobits-bao-mcp";
      description = "Working directory for `chobits-bao-mcp.service` and default relative `cwd` for `bao_exec`.";
    };

    sandboxIsolateSpire = lib.mkOption {
      type = lib.types.bool;
      default = mcpCfg.spiffe.enable;
      defaultText = lib.literalExpression "config.services.chobits-bao-mcp.spiffe.enable";
      description = ''
        Wrap `bao_exec` subprocesses in `bubblewrap` masking `/run/spire` and `/run/openbao` so
        commands never access host SPIFFE sockets or OpenBao runtime state.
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
      description = "Directories overmounted with an empty tmpfs inside `bao_exec` `bwrap` sandboxes.";
    };

    extraPackages = lib.mkOption {
      type = lib.types.listOf lib.types.package;
      default = [
        pkgs.bubblewrap
        pkgs.git
      ];
      defaultText = lib.literalExpression "[ pkgs.bubblewrap pkgs.git ]";
      description = "Runtime helper packages exposed on `PATH` to `chobits-bao-mcp.service`.";
    };

    spiffe = spiffeOptions;

    extraEnvironment = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      default = { };
      description = "Additional environment variables passed to `chobits-bao-mcp.service`.";
    };
  };

  options.services.chobits-bao-gate = {
    enable = lib.mkEnableOption "Chobits OpenBao Control-Group IM approval gate (`chobits-bao-gate`)";

    package = lib.mkPackageOption pkgs "chobits" {
      extraDescription = "Must provide `chobits-bao-gate`.";
    };

    listenAddress = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1";
      description = "IP address for `chobits-bao-gate` main HTTPS/HTTP listener.";
    };

    port = lib.mkOption {
      type = lib.types.port;
      default = 8790;
      description = "TCP port for `chobits-bao-gate` main listener.";
    };

    auditListenAddress = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = "127.0.0.1:8791";
      description = ''
        Optional loopback HTTP listener (`host:port`) dedicated solely to OpenBao's synchronous
        HTTP audit backend (`CHOBITS_BAO_GATE_AUDIT_LISTEN_ADDR`).
      '';
    };

    openFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Whether to open `services.chobits-bao-gate.port` in the NixOS firewall.";
    };

    openbaoUrl = lib.mkOption {
      type = lib.types.str;
      default = "https://127.0.0.1:8200";
      description = "OpenBao API base URL (`CHOBITS_BAO_URL`).";
    };

    openbaoCertRole = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "OpenBao `auth/cert` role belonging to `human-approvers` (`CHOBITS_BAO_CERT_ROLE`).";
    };

    openbaoCaCertFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "PEM CA file verifying OpenBao's HTTPS listener (`CHOBITS_BAO_CA_CERT`).";
    };

    openbaoSpiffePath = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Optional OpenBao SPIFFE path (`CHOBITS_BAO_SPIFFE_PATH`).";
    };

    imWebhookUrl = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Webhook URL for forwarding unforgeable OpenBao control-group requests (`CHOBITS_IM_WEBHOOK_URL`).";
    };

    publicUrl = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Public/IM-reachable base URL advertised in approval cards (`CHOBITS_BAO_GATE_PUBLIC_URL`).";
    };

    decisionTokenFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Bearer token file protecting `/gate/v1/requests/*` (`CHOBITS_GATE_DECISION_TOKEN`).";
    };

    auditTokenFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Optional shared secret checked on `x-bao-audit-token` (`CHOBITS_GATE_AUDIT_TOKEN`).";
    };

    plaintext = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Force plaintext HTTP on the main listener even when `spiffe.enable = true`.";
    };

    spiffe = spiffeOptions;

    extraEnvironment = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      default = { };
      description = "Additional environment variables passed to `chobits-bao-gate.service`.";
    };
  };

  config = {
    assertions = [
      {
        assertion =
          mcpCfg.enable -> (isLoopback mcpCfg.listenAddress || (mcpCfg.allowNonLoopback && mcpCfg.tokenFile != null));
        message = ''
          services.chobits-bao-mcp.listenAddress (${mcpCfg.listenAddress}) is not a loopback address.
          Set both services.chobits-bao-mcp.allowNonLoopback = true and services.chobits-bao-mcp.tokenFile
          to expose chobits-bao-mcp outside localhost.
        '';
      }
    ];

    users.users.chobits-bao-mcp = lib.mkIf (mcpCfg.enable && mcpCfg.user == "chobits-bao-mcp") {
      isSystemUser = true;
      group = mcpCfg.group;
      home = mcpCfg.workingDirectory;
      createHome = true;
    };

    users.groups.chobits-bao-mcp = lib.mkIf (mcpCfg.enable && mcpCfg.group == "chobits-bao-mcp") { };

    systemd.tmpfiles.rules = lib.optional (
      mcpCfg.enable && mcpCfg.workingDirectory != "/var/lib/chobits-bao-mcp"
    ) "d '${mcpCfg.workingDirectory}' 0750 ${mcpCfg.user} ${mcpCfg.group} -";

    systemd.services = {
      chobits-bao-mcp = lib.mkIf mcpCfg.enable {
        description = "Standalone SPIFFE + OpenBao Streamable HTTP MCP Daemon";
        after =
          [ "network-online.target" ]
          ++ lib.optional mcpCfg.spiffe.enable "spire-agent.service";
        wants =
          [ "network-online.target" ]
          ++ lib.optional mcpCfg.spiffe.enable "spire-agent.service";
        wantedBy = [ "multi-user.target" ];
        path =
          lib.optional mcpCfg.sandboxIsolateSpire mcpCfg.bwrapPackage
          ++ mcpCfg.extraPackages;
        environment =
          {
            CHOBITS_BAO_MCP_LISTEN_ADDR = "${formatHost mcpCfg.listenAddress}:${toString mcpCfg.port}";
            CHOBITS_BAO_URL = mcpCfg.openbaoUrl;
            CHOBITS_BAO_GATE_SPIFFE_PATH = mcpCfg.gateSpiffePath;
            CHOBITS_BAO_ALLOWED_PREFIXES = lib.concatStringsSep "," mcpCfg.allowedPrefixes;
            CHOBITS_BAO_APPROVAL_TIMEOUT_SECS = toString mcpCfg.approvalTimeoutSecs;
            CHOBITS_BAO_MCP_COMMAND_TIMEOUT_SECS = toString mcpCfg.commandTimeoutSecs;
          }
          // lib.optionalAttrs mcpCfg.allowNonLoopback {
            CHOBITS_BAO_MCP_ALLOW_NON_LOOPBACK = "1";
          }
          // lib.optionalAttrs (mcpCfg.openbaoCertRole != null) {
            CHOBITS_BAO_CERT_ROLE = mcpCfg.openbaoCertRole;
          }
          // lib.optionalAttrs (mcpCfg.openbaoCaCertFile != null) {
            CHOBITS_BAO_CA_CERT = mcpCfg.openbaoCaCertFile;
          }
          // lib.optionalAttrs (mcpCfg.openbaoSpiffePath != null) {
            CHOBITS_BAO_SPIFFE_PATH = mcpCfg.openbaoSpiffePath;
          }
          // lib.optionalAttrs (mcpCfg.gateUrl != null) {
            CHOBITS_BAO_GATE_URL = mcpCfg.gateUrl;
          }
          // lib.optionalAttrs (mcpCfg.callerId != null) {
            CHOBITS_BAO_MCP_CALLER_ID = mcpCfg.callerId;
          }
          // lib.optionalAttrs mcpCfg.sandboxIsolateSpire {
            CHOBITS_BWRAP_BIN = "${mcpCfg.bwrapPackage}/bin/bwrap";
            CHOBITS_SANDBOX_MASK_PATHS = lib.concatStringsSep ":" mcpCfg.sandboxMaskPaths;
          }
          // spiffeEnv mcpCfg.spiffe
          // mcpCfg.extraEnvironment;
        serviceConfig =
          {
            User = mcpCfg.user;
            Group = mcpCfg.group;
            WorkingDirectory = mcpCfg.workingDirectory;
            ExecStart =
              if mcpCfg.tokenFile == null then
                "${mcpCfg.package}/bin/chobits-bao-mcp"
              else
                "${pkgs.writeShellScript "chobits-bao-mcp-start" ''
                  set -eu
                  if [ -n "''${CREDENTIALS_DIRECTORY:-}" ] && [ -r "$CREDENTIALS_DIRECTORY/bao-mcp-token" ]; then
                    CHOBITS_BAO_MCP_TOKEN="$(${pkgs.coreutils}/bin/tr -d '\r\n' < "$CREDENTIALS_DIRECTORY/bao-mcp-token")"
                    export CHOBITS_BAO_MCP_TOKEN
                  fi
                  exec ${lib.escapeShellArg "${mcpCfg.package}/bin/chobits-bao-mcp"}
                ''}";
            Restart = "on-failure";
            RestartSec = "1s";
          }
          // lib.optionalAttrs (mcpCfg.workingDirectory == "/var/lib/chobits-bao-mcp") {
            StateDirectory = "chobits-bao-mcp";
            StateDirectoryMode = "0750";
          }
          // lib.optionalAttrs (mcpCfg.tokenFile != null) {
            LoadCredential = "bao-mcp-token:${mcpCfg.tokenFile}";
          };
      };

      chobits-bao-gate = lib.mkIf gateCfg.enable {
        description = "Chobits OpenBao Control-Group IM Approval Gate";
        after =
          [ "network-online.target" ]
          ++ lib.optional gateCfg.spiffe.enable "spire-agent.service";
        wants =
          [ "network-online.target" ]
          ++ lib.optional gateCfg.spiffe.enable "spire-agent.service";
        wantedBy = [ "multi-user.target" ];
        environment =
          {
            CHOBITS_BAO_GATE_LISTEN_ADDR = "${formatHost gateCfg.listenAddress}:${toString gateCfg.port}";
            CHOBITS_BAO_URL = gateCfg.openbaoUrl;
          }
          // lib.optionalAttrs (gateCfg.auditListenAddress != null) {
            CHOBITS_BAO_GATE_AUDIT_LISTEN_ADDR = gateCfg.auditListenAddress;
          }
          // lib.optionalAttrs (gateCfg.openbaoCertRole != null) {
            CHOBITS_BAO_CERT_ROLE = gateCfg.openbaoCertRole;
          }
          // lib.optionalAttrs (gateCfg.openbaoCaCertFile != null) {
            CHOBITS_BAO_CA_CERT = gateCfg.openbaoCaCertFile;
          }
          // lib.optionalAttrs (gateCfg.openbaoSpiffePath != null) {
            CHOBITS_BAO_SPIFFE_PATH = gateCfg.openbaoSpiffePath;
          }
          // lib.optionalAttrs (gateCfg.imWebhookUrl != null) {
            CHOBITS_IM_WEBHOOK_URL = gateCfg.imWebhookUrl;
          }
          // lib.optionalAttrs (gateCfg.publicUrl != null) {
            CHOBITS_BAO_GATE_PUBLIC_URL = gateCfg.publicUrl;
          }
          // lib.optionalAttrs gateCfg.plaintext {
            CHOBITS_BAO_GATE_PLAINTEXT = "1";
          }
          // spiffeEnv gateCfg.spiffe
          // gateCfg.extraEnvironment;
        serviceConfig =
          {
            DynamicUser = true;
            ExecStart =
              if gateCfg.decisionTokenFile == null && gateCfg.auditTokenFile == null then
                "${gateCfg.package}/bin/chobits-bao-gate"
              else
                "${pkgs.writeShellScript "chobits-bao-gate-start" ''
                  set -eu
                  if [ -n "''${CREDENTIALS_DIRECTORY:-}" ] && [ -r "$CREDENTIALS_DIRECTORY/decision-token" ]; then
                    CHOBITS_GATE_DECISION_TOKEN="$(${pkgs.coreutils}/bin/tr -d '\r\n' < "$CREDENTIALS_DIRECTORY/decision-token")"
                    export CHOBITS_GATE_DECISION_TOKEN
                  fi
                  if [ -n "''${CREDENTIALS_DIRECTORY:-}" ] && [ -r "$CREDENTIALS_DIRECTORY/audit-token" ]; then
                    CHOBITS_GATE_AUDIT_TOKEN="$(${pkgs.coreutils}/bin/tr -d '\r\n' < "$CREDENTIALS_DIRECTORY/audit-token")"
                    export CHOBITS_GATE_AUDIT_TOKEN
                  fi
                  exec ${lib.escapeShellArg "${gateCfg.package}/bin/chobits-bao-gate"}
                ''}";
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
              ++ lib.optional gateCfg.spiffe.enable "AF_UNIX";
            LoadCredential =
              lib.optional (gateCfg.decisionTokenFile != null) "decision-token:${gateCfg.decisionTokenFile}"
              ++ lib.optional (gateCfg.auditTokenFile != null) "audit-token:${gateCfg.auditTokenFile}";
          }
          // lib.optionalAttrs gateCfg.spiffe.enable {
            BindReadOnlyPaths = [ "-${builtins.dirOf gateCfg.spiffe.socketPath}" ];
          };
      };
    };

    networking.firewall.allowedTCPPorts =
      lib.optional (mcpCfg.enable && mcpCfg.openFirewall) mcpCfg.port
      ++ lib.optional (gateCfg.enable && gateCfg.openFirewall) gateCfg.port;
  };
}
