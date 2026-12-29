{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.services.chobits.worker;
  coLocatedSite = config.services.chobits.enable or false;
  coLocatedWorkspace =
    coLocatedSite
    && (config.services.chobits.workspace.enable or true)
    && cfg.workspacesDir == config.services.chobits.workspacesDir;
in
{
  imports = [
    ./settings.nix
  ];

  options.services.chobits.worker = {
    enable = lib.mkEnableOption "Chobits worker node environment and chobits-worker@ template service";

    fsIsolate = lib.mkEnableOption "Bubblewrap filesystem write protection for worker harnesses";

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
      default = "chobits-worker";
      description = ''
        Dedicated Unix user running `chobits-worker@` instances. Kept distinct from
        `chobits`, `chobits-share`, and `chobits-workspace` even when co-located on a site host
        so harnesses never inherit access to `site.db`, `blobs/`, or site/service keys.
      '';
    };

    group = lib.mkOption {
      type = lib.types.singleLineStr;
      default = "chobits-worker";
      description = "Dedicated Unix group running `chobits-worker@` instances.";
    };

    workspaceGroup = lib.mkOption {
      type = lib.types.singleLineStr;
      default =
        if coLocatedSite then config.services.chobits.workspaceGroup else "chobits-worktree";
      defaultText = lib.literalExpression ''if config.services.chobits.enable or false then config.services.chobits.workspaceGroup else "chobits-worktree"'';
      description = ''
        Shared Unix group granting `chobits-worker` persistent traversal/read-write access to
        published `<workspaces_dir>/<workspace_id>` trees independently of whether
        `aigis.service` is running.
      '';
    };

    stateDir = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/chobits-worker";
      description = "Private worker state directory storing worker-owned `accounts/` (`0700`, separate from the site's `stateDir`).";
    };

    workspacesDir = lib.mkOption {
      type = lib.types.str;
      default =
        if coLocatedSite then config.services.chobits.workspacesDir else "/var/lib/chobits/workspaces";
      defaultText = lib.literalExpression ''if config.services.chobits.enable or false then config.services.chobits.workspacesDir else "/var/lib/chobits/workspaces"'';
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
    environment.systemPackages =
      (map lib.hiPrio cfg.harnessPackages)
      ++ [ cfg.workersPackage ]
      ++ cfg.extraSystemPackages;

    users.groups.${cfg.group} = lib.mkIf (cfg.group == "chobits-worker") {
      gid = lib.mkDefault 977;
    };

    users.groups.${cfg.workspaceGroup} = {
      gid = lib.mkDefault 978;
    };

    users.users.${cfg.user} = lib.mkIf (cfg.user == "chobits-worker") {
      isSystemUser = true;
      uid = lib.mkDefault 977;
      group = cfg.group;
      extraGroups = [ cfg.workspaceGroup ];
      home = cfg.stateDir;
      createHome = false;
    };

    systemd.tmpfiles.rules =
      lib.optional (!coLocatedSite) "d /etc/chobits 0755 root root -"
      ++ lib.optional (cfg.stateDir != "/var/lib/chobits-worker")
        "d '${cfg.stateDir}' 0700 ${cfg.user} ${cfg.group} -"
      ++ lib.optional (!coLocatedWorkspace)
        "d '${cfg.workspacesDir}' 0710 root ${cfg.workspaceGroup} -"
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
      environment =
        {
          CHOBITS_STATE_DIR = cfg.stateDir;
          CHOBITS_WORKSPACES_DIR = cfg.workspacesDir;
          DISABLE_AUTOUPDATER = "1";
          NO_UPDATE_NOTIFIER = "1";
        }
        // lib.optionalAttrs (config.services.chobits.settings != { }) {
          CHOBITS_CONFIG_FILE = "/etc/chobits/config.json";
        }
        // cfg.extraEnvironment;
      serviceConfig =
        {
          User = cfg.user;
          Group = cfg.group;
          SupplementaryGroups = [ cfg.workspaceGroup ];
          WorkingDirectory = cfg.stateDir;
          UMask = "0007";
          LoadCredential = [
            (
              if cfg.workerTokenFile != null then
                "worker-token:${cfg.workerTokenFile}"
              else
                "worker-token:chobits-worker-token"
            )
          ];
          ExecStart = "${cfg.workersPackage}/bin/%i-chan connect${lib.optionalString cfg.fsIsolate " --fs-isolate"}";
          Restart = "on-failure";
          RestartPreventExitStatus = [ 78 ];
          RestartSec = 5;
        }
        // lib.optionalAttrs (cfg.stateDir == "/var/lib/chobits-worker") {
          StateDirectory = "chobits-worker";
          StateDirectoryMode = "0700";
        }
        // lib.optionalAttrs (cfg.environmentFile != null) {
          EnvironmentFile = [ "-${cfg.environmentFile}" ];
        };
    };
  };
}
