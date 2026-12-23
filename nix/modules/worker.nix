{ config, lib, pkgs, inputs ? { }, ... }:

let
  cfg = config.services.chobits.worker;
  sys = pkgs.stdenv.hostPlatform.system;
  llmAgentsFlake = inputs.llm-agents or (inputs.chobits.inputs.llm-agents or null);
  agentPkgs = if llmAgentsFlake != null then (llmAgentsFlake.packages.${sys} or { }) else { };

  defaultHarnessPackages =
    lib.optional (agentPkgs ? codex) agentPkgs.codex
    ++ lib.optional (agentPkgs ? antigravity-cli) agentPkgs.antigravity-cli
    ++ lib.optional (agentPkgs ? omp) agentPkgs.omp;
in
{
  options.services.chobits.worker = {
    enable = lib.mkEnableOption "Chobits worker node environment and chobits-worker@ template service";

    workersPackage = lib.mkPackageOption pkgs "chobits-workers" { };

    harnessPackages = lib.mkOption {
      type = lib.types.listOf lib.types.package;
      default = defaultHarnessPackages;
      defaultText = lib.literalExpression ''
        with inputs.llm-agents.packages.''${pkgs.stdenv.hostPlatform.system}; [
          codex
          antigravity-cli
          omp
        ]
      '';
      description = ''
        Fast-moving harness CLI packages (by default `codex`, `antigravity-cli` / `agy`,
        and `omp` from `llm-agents.nix`) installed into `environment.systemPackages`
        rather than embedded in systemd unit derivations so CLI version bumps take effect
        on the next turn without restarting `chobits-worker@` mid-turn.
      '';
    };

    extraSystemPackages = lib.mkOption {
      type = lib.types.listOf lib.types.package;
      default = with pkgs; [
        bubblewrap
        curl
        fd
        git
        jq
        openssh
        python3
        ripgrep
      ];
      defaultText = lib.literalExpression ''
        with pkgs; [
          bubblewrap
          curl
          fd
          git
          jq
          openssh
          python3
          ripgrep
        ]
      '';
      description = "Workspace toolchain and helper packages installed into `environment.systemPackages` on the worker host.";
    };

    instances = lib.mkOption {
      type = lib.types.listOf lib.types.singleLineStr;
      default = [ ];
      example = [
        "codex"
        "agy"
        "omp"
      ];
      description = "Optional list of `chobits-worker@<adapter>` units automatically enabled under `multi-user.target`.";
    };

    user = lib.mkOption {
      type = lib.types.singleLineStr;
      default = "chobits-worker";
      description = "Unix user running `chobits-worker@` instances.";
    };

    group = lib.mkOption {
      type = lib.types.singleLineStr;
      default = "chobits-worker";
      description = "Unix group running `chobits-worker@` instances.";
    };

    stateDir = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/chobits";
      description = "Base worker state directory.";
    };

    workspacesDir = lib.mkOption {
      type = lib.types.str;
      default = "${cfg.stateDir}/workspaces";
      defaultText = lib.literalExpression ''"''${config.services.chobits.worker.stateDir}/workspaces"'';
      description = "Workspace root passed to worker adapters (`CHOBITS_WORKSPACES_DIR`).";
    };

    environmentFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = "/etc/chobits/worker.env";
      description = "Optional runtime environment file loaded by `chobits-worker@` (`CHOBITS_SERVER_URL`, `CHOBITS_WORKER_TOKEN`, etc.).";
    };

    extraEnvironment = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      default = { };
      description = "Additional environment variables passed to `chobits-worker@`.";
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages =
      [ cfg.workersPackage ]
      ++ cfg.harnessPackages
      ++ cfg.extraSystemPackages;

    users.groups.${cfg.group} = lib.mkIf (cfg.group == "chobits-worker") {
      gid = lib.mkDefault 974;
    };
    users.users.${cfg.user} = lib.mkIf (cfg.user == "chobits-worker") {
      isSystemUser = true;
      uid = lib.mkDefault 974;
      group = cfg.group;
      home = cfg.stateDir;
    };

    systemd.tmpfiles.rules =
      [
        "d /etc/chobits 0755 root root -"
        "d '${cfg.stateDir}' 0750 ${cfg.user} ${cfg.group} -"
        "d '${cfg.workspacesDir}' 0750 ${cfg.user} ${cfg.group} -"
      ]
      ++ lib.optional (
        cfg.environmentFile != null && builtins.dirOf cfg.environmentFile != "/etc/chobits"
      ) "d '${builtins.dirOf cfg.environmentFile}' 0755 root root -";

    systemd.services =
      {
        "chobits-worker@" = {
          description = "Chobits external %i worker adapter";
          after = [ "network-online.target" ];
          wants = [ "network-online.target" ];
          # Resolve harness CLIs (`codex`, `agy`, `omp`) and workspace tools from
          # `/run/current-system/sw/bin` (`environment.systemPackages`) so bumping
          # `llm-agents` never alters this unit derivation or restarts active turns.
          path = [ "/run/current-system/sw" ];
          environment = {
            CHOBITS_STATE_DIR = cfg.stateDir;
            CHOBITS_WORKSPACES_DIR = cfg.workspacesDir;
            DISABLE_AUTOUPDATER = "1";
            NO_UPDATE_NOTIFIER = "1";
          } // cfg.extraEnvironment;
          serviceConfig =
            {
              User = cfg.user;
              Group = cfg.group;
              WorkingDirectory = cfg.workspacesDir;
              LoadCredential = [ "worker-token:chobits-worker-token" ];
              ExecStart = "${cfg.workersPackage}/bin/%i-chan";
              Restart = "on-failure";
              RestartPreventExitStatus = [ 78 ];
              RestartSec = 5;
            }
            // lib.optionalAttrs (cfg.environmentFile != null) {
              EnvironmentFile = [ "-${cfg.environmentFile}" ];
            };
        };
      }
      // lib.genAttrs (map (inst: "chobits-worker@${inst}") cfg.instances) (_: {
        wantedBy = [ "multi-user.target" ];
        overrideStrategy = "asDropin";
      });
  };
}
