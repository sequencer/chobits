{ self ? null }:
{ config, lib, pkgs, ... }:

let
  mcpCfg = config.services.misaka-bao-mcp;
  gateCfg = config.services.misaka-bao-gate;

  defaultPkg =
    if self != null then
      self.packages.${pkgs.stdenv.hostPlatform.system}.misakas
    else
      pkgs.misakas;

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
  options.services.misaka-bao-mcp = {
    enable = lib.mkEnableOption "Standalone SPIFFE + OpenBao Streamable HTTP MCP daemon (`misaka-bao-mcp`)";

    package = lib.mkOption {
      type = lib.types.package;
      default = defaultPkg;
      defaultText = lib.literalExpression "pkgs.misakas";
      description = "The Misakas package providing `misaka-bao-mcp`.";
    };

    listenAddress = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1";
      description = "IP address for `misaka-bao-mcp` Streamable HTTP MCP listener.";
    };

    port = lib.mkOption {
      type = lib.types.port;
      default = 8792;
      description = "TCP port for `misaka-bao-mcp` Streamable HTTP MCP listener.";
    };

    allowNonLoopback = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = ''
        Allow binding `misaka-bao-mcp` outside loopback (`MISAKAS_BAO_MCP_ALLOW_NON_LOOPBACK=1`).
        Requires `tokenFile` to be set.
      '';
    };

    openFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Whether to open `services.misaka-bao-mcp.port` in the NixOS firewall.";
    };

    openbaoUrl = lib.mkOption {
      type = lib.types.str;
      default = "https://127.0.0.1:8200";
      description = "OpenBao API base URL (`MISAKAS_BAO_URL`).";
    };

    openbaoCertRole = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "OpenBao `auth/cert` role name (`MISAKAS_BAO_CERT_ROLE`).";
    };

    openbaoCaCertFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "PEM CA certificate path verifying OpenBao's HTTPS listener (`MISAKAS_BAO_CA_CERT`).";
    };

    openbaoSpiffePath = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Optional OpenBao SPIFFE path if OpenBao presents an X.509-SVID (`MISAKAS_BAO_SPIFFE_PATH`).";
    };

    gateUrl = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Optional `misaka-bao-gate` URL for attaching caller/argv context (`MISAKAS_BAO_GATE_URL`).";
    };

    gateSpiffePath = lib.mkOption {
      type = lib.types.str;
      default = "/bao-gate";
      description = "Expected SPIFFE path of `misaka-bao-gate` (`MISAKAS_BAO_GATE_SPIFFE_PATH`).";
    };

    allowedPrefixes = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ "secret/data/" ];
      description = "Allowlisted OpenBao secret path prefixes exposed via `bao_list` / `bao_exec`.";
    };

    approvalTimeoutSecs = lib.mkOption {
      type = lib.types.ints.positive;
      default = 180;
      description = "Seconds to wait for OpenBao control-group human approval (`MISAKAS_BAO_APPROVAL_TIMEOUT_SECS`).";
    };

    commandTimeoutSecs = lib.mkOption {
      type = lib.types.ints.positive;
      default = 120;
      description = "Subprocess execution timeout in seconds for `bao_exec` (`MISAKAS_BAO_MCP_COMMAND_TIMEOUT_SECS`).";
    };

    tokenFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Optional bearer/capability token file protecting `misaka-bao-mcp` (`MISAKAS_BAO_MCP_TOKEN`).";
    };

    callerId = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Default caller identifier attached to IM approval cards (`MISAKAS_BAO_MCP_CALLER_ID`).";
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = "misaka-bao-mcp";
      description = "Unix user running `misaka-bao-mcp.service`.";
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "misaka-bao-mcp";
      description = "Unix group running `misaka-bao-mcp.service`.";
    };

    workingDirectory = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/misaka-bao-mcp";
      description = "Working directory for `misaka-bao-mcp.service` and default relative `cwd` for `bao_exec`.";
    };

    sandboxIsolateSpire = lib.mkOption {
      type = lib.types.bool;
      default = mcpCfg.spiffe.enable;
      defaultText = lib.literalExpression "config.services.misaka-bao-mcp.spiffe.enable";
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
      description = "Runtime helper packages exposed on `PATH` to `misaka-bao-mcp.service`.";
    };

    spiffe = spiffeOptions;

    extraEnvironment = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      default = { };
      description = "Additional environment variables passed to `misaka-bao-mcp.service`.";
    };
  };

  options.services.misaka-bao-gate = {
    enable = lib.mkEnableOption "Misakas OpenBao Control-Group IM approval gate (`misaka-bao-gate`)";

    package = lib.mkOption {
      type = lib.types.package;
      default = defaultPkg;
      defaultText = lib.literalExpression "pkgs.misakas";
      description = "The Misakas package providing `misaka-bao-gate`.";
    };

    listenAddress = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1";
      description = "IP address for `misaka-bao-gate` main HTTPS/HTTP listener.";
    };

    port = lib.mkOption {
      type = lib.types.port;
      default = 8790;
      description = "TCP port for `misaka-bao-gate` main listener.";
    };

    auditListenAddress = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = "127.0.0.1:8791";
      description = ''
        Optional loopback HTTP listener (`host:port`) dedicated solely to OpenBao's synchronous
        HTTP audit backend (`MISAKAS_BAO_GATE_AUDIT_LISTEN_ADDR`).
      '';
    };

    openFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Whether to open `services.misaka-bao-gate.port` in the NixOS firewall.";
    };

    openbaoUrl = lib.mkOption {
      type = lib.types.str;
      default = "https://127.0.0.1:8200";
      description = "OpenBao API base URL (`MISAKAS_BAO_URL`).";
    };

    openbaoCertRole = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "OpenBao `auth/cert` role belonging to `human-approvers` (`MISAKAS_BAO_CERT_ROLE`).";
    };

    openbaoCaCertFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "PEM CA file verifying OpenBao's HTTPS listener (`MISAKAS_BAO_CA_CERT`).";
    };

    openbaoSpiffePath = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Optional OpenBao SPIFFE path (`MISAKAS_BAO_SPIFFE_PATH`).";
    };

    imWebhookUrl = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Webhook URL for forwarding unforgeable OpenBao control-group requests (`MISAKAS_IM_WEBHOOK_URL`).";
    };

    publicUrl = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Public/IM-reachable base URL advertised in approval cards (`MISAKAS_BAO_GATE_PUBLIC_URL`).";
    };

    decisionTokenFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Bearer token file protecting `/gate/v1/requests/*` (`MISAKAS_GATE_DECISION_TOKEN`).";
    };

    auditTokenFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Optional shared secret checked on `x-bao-audit-token` (`MISAKAS_GATE_AUDIT_TOKEN`).";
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
      description = "Additional environment variables passed to `misaka-bao-gate.service`.";
    };
  };

  config = {
    assertions = [
      {
        assertion =
          mcpCfg.enable -> (isLoopback mcpCfg.listenAddress || (mcpCfg.allowNonLoopback && mcpCfg.tokenFile != null));
        message = ''
          services.misaka-bao-mcp.listenAddress (${mcpCfg.listenAddress}) is not a loopback address.
          Set both services.misaka-bao-mcp.allowNonLoopback = true and services.misaka-bao-mcp.tokenFile
          to expose misaka-bao-mcp outside localhost.
        '';
      }
    ];

    users.users.misaka-bao-mcp = lib.mkIf (mcpCfg.enable && mcpCfg.user == "misaka-bao-mcp") {
      isSystemUser = true;
      group = mcpCfg.group;
      home = mcpCfg.workingDirectory;
      createHome = true;
    };

    users.groups.misaka-bao-mcp = lib.mkIf (mcpCfg.enable && mcpCfg.group == "misaka-bao-mcp") { };

    systemd.tmpfiles.rules = lib.optional (
      mcpCfg.enable && mcpCfg.workingDirectory != "/var/lib/misaka-bao-mcp"
    ) "d '${mcpCfg.workingDirectory}' 0750 ${mcpCfg.user} ${mcpCfg.group} -";

    systemd.services = {
      misaka-bao-mcp = lib.mkIf mcpCfg.enable {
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
            MISAKAS_BAO_MCP_LISTEN_ADDR = "${formatHost mcpCfg.listenAddress}:${toString mcpCfg.port}";
            MISAKAS_BAO_URL = mcpCfg.openbaoUrl;
            MISAKAS_BAO_GATE_SPIFFE_PATH = mcpCfg.gateSpiffePath;
            MISAKAS_BAO_ALLOWED_PREFIXES = lib.concatStringsSep "," mcpCfg.allowedPrefixes;
            MISAKAS_BAO_APPROVAL_TIMEOUT_SECS = toString mcpCfg.approvalTimeoutSecs;
            MISAKAS_BAO_MCP_COMMAND_TIMEOUT_SECS = toString mcpCfg.commandTimeoutSecs;
          }
          // lib.optionalAttrs mcpCfg.allowNonLoopback {
            MISAKAS_BAO_MCP_ALLOW_NON_LOOPBACK = "1";
          }
          // lib.optionalAttrs (mcpCfg.openbaoCertRole != null) {
            MISAKAS_BAO_CERT_ROLE = mcpCfg.openbaoCertRole;
          }
          // lib.optionalAttrs (mcpCfg.openbaoCaCertFile != null) {
            MISAKAS_BAO_CA_CERT = mcpCfg.openbaoCaCertFile;
          }
          // lib.optionalAttrs (mcpCfg.openbaoSpiffePath != null) {
            MISAKAS_BAO_SPIFFE_PATH = mcpCfg.openbaoSpiffePath;
          }
          // lib.optionalAttrs (mcpCfg.gateUrl != null) {
            MISAKAS_BAO_GATE_URL = mcpCfg.gateUrl;
          }
          // lib.optionalAttrs (mcpCfg.callerId != null) {
            MISAKAS_BAO_MCP_CALLER_ID = mcpCfg.callerId;
          }
          // lib.optionalAttrs mcpCfg.sandboxIsolateSpire {
            MISAKAS_BWRAP_BIN = "${mcpCfg.bwrapPackage}/bin/bwrap";
            MISAKAS_SANDBOX_MASK_PATHS = lib.concatStringsSep ":" mcpCfg.sandboxMaskPaths;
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
                "${mcpCfg.package}/bin/misaka-bao-mcp"
              else
                "${pkgs.writeShellScript "misaka-bao-mcp-start" ''
                  set -eu
                  if [ -n "''${CREDENTIALS_DIRECTORY:-}" ] && [ -r "$CREDENTIALS_DIRECTORY/bao-mcp-token" ]; then
                    MISAKAS_BAO_MCP_TOKEN="$(${pkgs.coreutils}/bin/tr -d '\r\n' < "$CREDENTIALS_DIRECTORY/bao-mcp-token")"
                    export MISAKAS_BAO_MCP_TOKEN
                  fi
                  exec ${lib.escapeShellArg "${mcpCfg.package}/bin/misaka-bao-mcp"}
                ''}";
            Restart = "on-failure";
            RestartSec = "1s";
          }
          // lib.optionalAttrs (mcpCfg.workingDirectory == "/var/lib/misaka-bao-mcp") {
            StateDirectory = "misaka-bao-mcp";
            StateDirectoryMode = "0750";
          }
          // lib.optionalAttrs (mcpCfg.tokenFile != null) {
            LoadCredential = "bao-mcp-token:${mcpCfg.tokenFile}";
          };
      };

      misaka-bao-gate = lib.mkIf gateCfg.enable {
        description = "Misakas OpenBao Control-Group IM Approval Gate";
        after =
          [ "network-online.target" ]
          ++ lib.optional gateCfg.spiffe.enable "spire-agent.service";
        wants =
          [ "network-online.target" ]
          ++ lib.optional gateCfg.spiffe.enable "spire-agent.service";
        wantedBy = [ "multi-user.target" ];
        environment =
          {
            MISAKAS_BAO_GATE_LISTEN_ADDR = "${formatHost gateCfg.listenAddress}:${toString gateCfg.port}";
            MISAKAS_BAO_URL = gateCfg.openbaoUrl;
          }
          // lib.optionalAttrs (gateCfg.auditListenAddress != null) {
            MISAKAS_BAO_GATE_AUDIT_LISTEN_ADDR = gateCfg.auditListenAddress;
          }
          // lib.optionalAttrs (gateCfg.openbaoCertRole != null) {
            MISAKAS_BAO_CERT_ROLE = gateCfg.openbaoCertRole;
          }
          // lib.optionalAttrs (gateCfg.openbaoCaCertFile != null) {
            MISAKAS_BAO_CA_CERT = gateCfg.openbaoCaCertFile;
          }
          // lib.optionalAttrs (gateCfg.openbaoSpiffePath != null) {
            MISAKAS_BAO_SPIFFE_PATH = gateCfg.openbaoSpiffePath;
          }
          // lib.optionalAttrs (gateCfg.imWebhookUrl != null) {
            MISAKAS_IM_WEBHOOK_URL = gateCfg.imWebhookUrl;
          }
          // lib.optionalAttrs (gateCfg.publicUrl != null) {
            MISAKAS_BAO_GATE_PUBLIC_URL = gateCfg.publicUrl;
          }
          // lib.optionalAttrs gateCfg.plaintext {
            MISAKAS_BAO_GATE_PLAINTEXT = "1";
          }
          // spiffeEnv gateCfg.spiffe
          // gateCfg.extraEnvironment;
        serviceConfig =
          {
            DynamicUser = true;
            ExecStart =
              if gateCfg.decisionTokenFile == null && gateCfg.auditTokenFile == null then
                "${gateCfg.package}/bin/misaka-bao-gate"
              else
                "${pkgs.writeShellScript "misaka-bao-gate-start" ''
                  set -eu
                  if [ -n "''${CREDENTIALS_DIRECTORY:-}" ] && [ -r "$CREDENTIALS_DIRECTORY/decision-token" ]; then
                    MISAKAS_GATE_DECISION_TOKEN="$(${pkgs.coreutils}/bin/tr -d '\r\n' < "$CREDENTIALS_DIRECTORY/decision-token")"
                    export MISAKAS_GATE_DECISION_TOKEN
                  fi
                  if [ -n "''${CREDENTIALS_DIRECTORY:-}" ] && [ -r "$CREDENTIALS_DIRECTORY/audit-token" ]; then
                    MISAKAS_GATE_AUDIT_TOKEN="$(${pkgs.coreutils}/bin/tr -d '\r\n' < "$CREDENTIALS_DIRECTORY/audit-token")"
                    export MISAKAS_GATE_AUDIT_TOKEN
                  fi
                  exec ${lib.escapeShellArg "${gateCfg.package}/bin/misaka-bao-gate"}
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
