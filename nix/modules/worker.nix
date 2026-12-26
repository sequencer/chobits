{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.chobits.worker;
  coLocatedSite = config.services.chobits.enable or false;
in
{
  imports = [
    ./settings.nix
  ];

  options.services.chobits.worker = {
    enable = lib.mkEnableOption "Chobits worker node environment and chobits-worker@ template service";

    workersPackage = lib.mkPackageOption pkgs "chobits-worker-package" {
      extraDescription = ''
        By default (`chobits-worker-package`), bundles `codex-chan`, `agy-chan`, `omp-chan`, `claude-chan`,
        `chobits-agent`, and `zstd` together with default `codex`, `antigravity-cli` (`agy`), `omp`, and
        `claude-code` (`claude`) harness CLIs.
      '';
    };

    harnessPackages = lib.mkOption {
      type = lib.types.listOf lib.types.package;
      default = [ ];
      example = lib.literalExpression "[ pkgs.codex ]";
      description = ''
        Optional host-side harness CLI packages that override the default harnesses bundled in
        `workersPackage` (for example, to provide a newer `codex`, `antigravity-cli`, or `omp`
        build on the host). Prepended ahead of `workersPackage` in `chobits-worker@.service`
        `PATH` and installed with higher priority in `environment.systemPackages`.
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
        zstd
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
          zstd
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
        "claude"
      ];
      description = "Optional list of `chobits-worker@<adapter>` units automatically enabled under `multi-user.target`.";
    };

    user = lib.mkOption {
      type = lib.types.singleLineStr;
      default = if coLocatedSite then config.services.chobits.user else "chobits-worker";
      defaultText = lib.literalExpression ''if config.services.chobits.enable or false then config.services.chobits.user else "chobits-worker"'';
      description = "Unix user running `chobits-worker@` instances.";
    };

    group = lib.mkOption {
      type = lib.types.singleLineStr;
      default = if coLocatedSite then config.services.chobits.group else "chobits-worker";
      defaultText = lib.literalExpression ''if config.services.chobits.enable or false then config.services.chobits.group else "chobits-worker"'';
      description = "Unix group running `chobits-worker@` instances.";
    };

    stateDir = lib.mkOption {
      type = lib.types.str;
      default = if coLocatedSite then config.services.chobits.stateDir else "/var/lib/chobits";
      defaultText = lib.literalExpression ''if config.services.chobits.enable or false then config.services.chobits.stateDir else "/var/lib/chobits"'';
      description = "Base worker state directory storing `accounts/` and `workspaces/`.";
    };

    workspacesDir = lib.mkOption {
      type = lib.types.str;
      default = if coLocatedSite then config.services.chobits.workspacesDir else "${cfg.stateDir}/workspaces";
      defaultText = lib.literalExpression ''"''${config.services.chobits.worker.stateDir}/workspaces"'';
      description = "Workspace root passed to worker adapters (`CHOBITS_WORKSPACES_DIR`).";
    };

    workerTokenFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = if coLocatedSite then config.services.chobits.workerTokenFile else null;
      defaultText = lib.literalExpression ''if config.services.chobits.enable or false then config.services.chobits.workerTokenFile else null'';
      description = ''
        Optional bearer token file loaded as systemd credential `worker-token`. When `null`,
        defaults to inheriting the `chobits-worker-token` systemd credential if present.
      '';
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
    assertions = map (instance: {
      assertion = !(config.services.chobits.settings.worker.harnesses.${instance}.managed or false);
      message = "Harness ${instance} cannot run under both systemd and the Chobits supervisor.";
    }) cfg.instances;

    environment.systemPackages =
      (map lib.hiPrio cfg.harnessPackages)
      ++ [ cfg.workersPackage ]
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
      lib.optionals (!coLocatedSite) [
        "d /etc/chobits 0755 root root -"
        "d '${cfg.stateDir}' 0750 ${cfg.user} ${cfg.group} -"
      ]
      ++ lib.optional (
        coLocatedSite && cfg.stateDir != config.services.chobits.stateDir
      ) "d '${cfg.stateDir}' 0750 ${cfg.user} ${cfg.group} -"
      ++ [
        "d '${cfg.workspacesDir}' 0750 ${cfg.user} ${cfg.group} -"
      ]
      ++ lib.optional (
        cfg.environmentFile != null && builtins.dirOf cfg.environmentFile != "/etc/chobits"
      ) "d '${builtins.dirOf cfg.environmentFile}' 0755 root root -";

    systemd.targets.multi-user.wants = map (inst: "chobits-worker@${inst}.service") cfg.instances;

    systemd.services."chobits-worker@" = {
      description = "Chobits external %i worker adapter";
      after =
        [ "network-online.target" ]
        ++ lib.optional coLocatedSite "chobits.service";
      wants =
        [ "network-online.target" ]
        ++ lib.optional coLocatedSite "chobits.service";
      # Host-supplied `harnessPackages` come first so operators can override
      # any bundled harness CLI (`codex`, `agy`, `omp`), followed by the
      # bundled `workersPackage` and `/run/current-system/sw` workspace tools.
      path = cfg.harnessPackages ++ [
        cfg.workersPackage
        "/run/current-system/sw"
      ];
      environment = {
        CHOBITS_STATE_DIR = cfg.stateDir;
        CHOBITS_WORKSPACES_DIR = cfg.workspacesDir;
        DISABLE_AUTOUPDATER = "1";
        NO_UPDATE_NOTIFIER = "1";
      } // lib.optionalAttrs (config.services.chobits.settings != { }) {
        CHOBITS_CONFIG_FILE = "/etc/chobits/config.json";
      } // cfg.extraEnvironment;
      serviceConfig =
        {
          User = cfg.user;
          Group = cfg.group;
          WorkingDirectory = cfg.stateDir;
          LoadCredential = [
            (
              if cfg.workerTokenFile != null then
                "worker-token:${cfg.workerTokenFile}"
              else
                "worker-token:chobits-worker-token"
            )
          ];
          ExecStart = "${cfg.workersPackage}/bin/%i-chan";
          Restart = "on-failure";
          RestartPreventExitStatus = [ 78 ];
          RestartSec = 5;
        }
        // lib.optionalAttrs (cfg.environmentFile != null) {
          EnvironmentFile = [ "-${cfg.environmentFile}" ];
        };
    };
  };
}
