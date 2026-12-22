{
  config,
  lib,
  pkgs,
  ...
}:

let
  standaloneCfg = config.services.chobits.siteContainer.standalone;

  mode = if standaloneCfg.enable then "standalone" else "app";
  resolveConfig = "${lib.getExe pkgs.chobitsctl} --mode ${mode} runtime-config";

  prepareRuntimeScript = pkgs.writeShellScript "chobits-site-prepare" ''
    set -euo pipefail
    ${pkgs.coreutils}/bin/install -d -m 2750 -o chobits -g chobits-proxy /run/chobits/proxy
    if [ -f /etc/chobits/stack.toml ]; then
      ${resolveConfig} --prepare >/dev/null
    fi
  '';

  startChobitsScript = pkgs.writeShellScript "chobits-site-start" ''
    set -euo pipefail
    config="$(${resolveConfig})"
    cfg_args=()
    if [ -n "$config" ]; then
      cfg_args=(--config "$config")
    fi
    exec ${lib.getExe pkgs.chobits} serve "''${cfg_args[@]}" --no-workers
  '';
in
{
  imports = [
    ./common.nix
  ];

  options.services.chobits.siteContainer.standalone.enable = lib.mkEnableOption ''
    legacy bundled ingress/IdP/ACME stack (Caddy, lego, oauth2-proxy, Kanidm) inside the site container.
    Disabled by default so the site nspawn closure stays minimal and application-only
  '';

  config = {
    networking.hostName = lib.mkDefault "chobits-site";

    users.motd = lib.mkDefault (
      if standaloneCfg.enable then
        ''
          Chobits Site Container (Standalone Stack Mode)
          ----------------------------------------------
          Common chobitsctl commands:
            chobitsctl configure             Interactive standalone setup
            chobitsctl migrate               Migrate stack.toml and render service configs
            chobitsctl up / down / restart   Manage stack systemd services
            chobitsctl status                Run diagnostic checks & report service health
        ''
      else
        ''
          Chobits Site Container (Application-Only)
          -----------------------------------------
          Human access requires an OIDC frontend.
            Config:  /etc/chobits/config.{toml,json} (or /etc/chobits/stack.toml -> generated/chobits.json)
            Env:     /etc/chobits/chobits.env (optional root-only 0600 EnvironmentFile)
            Secrets: systemd credential chobits-worker-token
            State:   /var/lib/chobits (site.db, blobs/, credentials/site-ml-dsa-44.key, workspaces/)
          Operator commands:
            chobitsctl status                Check app configuration, readiness, and listener health
            chobitsctl migrate               Safely migrate stack.toml to app-only chobits.json
            curl -sf http://127.0.0.1:8787/readyz
        ''
    );

    environment.etc.hosts.enable = lib.mkForce false;

    environment.variables.CHOBITSCTL_MODE = lib.mkDefault mode;

    system.activationScripts.chobitsEnsureHosts = {
      deps = [ "etc" ];
      text = ''
        if [ -L /etc/hosts ] && [ ! -e /etc/hosts ]; then
          rm -f /etc/hosts
        fi
        if [ ! -e /etc/hosts ]; then
          printf '127.0.0.1 localhost\n::1 localhost\n' > /etc/hosts
          chmod 0644 /etc/hosts
        fi
      '';
    };

    # Only the bundled services need their files before chobits.service starts.
    system.activationScripts.chobitsConfig = lib.mkIf standaloneCfg.enable {
      deps = [
        "etc"
        "users"
        "groups"
        "chobitsEnsureHosts"
      ];
      text = ''
        if [ -f /etc/chobits/stack.toml ]; then
          ${lib.getExe pkgs.chobitsctl} \
            --mode standalone \
            --config /etc/chobits/stack.toml \
            --output-dir /etc/chobits/generated \
            migrate
        fi
      '';
    };

    environment.systemPackages = [
      pkgs.chobits
      pkgs.chobitsctl
      pkgs.sqlite
      pkgs.curl
      pkgs.jq
    ]
    ++ lib.optionals standaloneCfg.enable [
      pkgs.caddy
      pkgs.lego
      pkgs.oauth2-proxy
      pkgs.kanidmWithSecretProvisioning_1_12
      pkgs.kanidm-provision
      pkgs.openssl
      pkgs.iproute2
    ];

    users.groups = {
      chobits = { };
      chobits-proxy = { };
    }
    // lib.optionalAttrs standaloneCfg.enable {
      caddy = { };
      kanidm = { };
      oauth2-proxy = { };
    };

    users.users = {
      chobits = {
        isSystemUser = true;
        group = "chobits";
        home = "/var/lib/chobits";
      };
    }
    // lib.optionalAttrs standaloneCfg.enable {
      caddy = {
        isSystemUser = true;
        group = "caddy";
        extraGroups = [ "chobits-proxy" ];
        home = "/var/lib/caddy";
        createHome = true;
      };
      kanidm = {
        isSystemUser = true;
        group = "kanidm";
        home = "/var/lib/kanidm";
      };
      oauth2-proxy = {
        isSystemUser = true;
        group = "oauth2-proxy";
      };
    };

    systemd.tmpfiles.rules = [
      "d /etc/chobits 0755 root root -"
      "d /etc/chobits/credentials 0700 root root -"
      "d /etc/chobits/generated 0755 root root -"
      "d /var/lib/chobits 0750 chobits chobits -"
      "d /var/lib/chobits/workspaces 0750 chobits chobits -"
      "d /run/chobits 0751 chobits chobits -"
      "d /run/chobits/proxy 2750 chobits chobits-proxy -"
    ]
    ++ lib.optionals standaloneCfg.enable [
      "d /etc/chobits/kanidm 0750 root kanidm -"
      "d /etc/chobits/Caddyfile.d 0755 root root -"
      "d /var/lib/chobits-acme 0750 root caddy -"
      "d /var/lib/kanidm 0700 kanidm kanidm -"
    ];

    systemd.services = {
      chobits = {
        description = "Chobits site application server";
        after = [ "network-online.target" ];
        wants = [ "network-online.target" ];
        wantedBy = [ "multi-user.target" ];
        restartTriggers = [ pkgs.chobitsctl ];
        unitConfig = {
          ConditionPathExists = [
            "|/etc/chobits/config.toml"
            "|/etc/chobits/config.json"
            "|/etc/chobits/chobits.toml"
            "|/etc/chobits/chobits.json"
            "|/etc/chobits/chobits.env"
            "|/etc/chobits/stack.toml"
            "|/etc/chobits/generated/chobits.json"
          ];
        };
        environment = {
          CHOBITS_STATE_DIR = "/var/lib/chobits";
          CHOBITS_RUNTIME_DIR = "/run/chobits";
          CHOBITS_STUDIO_DIST = "${pkgs.chobits-studio}/share/chobits/studio";
        };
        serviceConfig = {
          User = "chobits";
          Group = "chobits";
          StateDirectory = "chobits";
          StateDirectoryMode = "0750";
          RuntimeDirectory = "chobits";
          RuntimeDirectoryMode = "0751";
          RuntimeDirectoryPreserve = "yes";
          EnvironmentFile = [ "-/etc/chobits/chobits.env" ];
          # A named credential is optional when a token is supplied via another source.
          LoadCredential = [ "worker-token:chobits-worker-token" ];
          ExecStartPre = "+${prepareRuntimeScript}";
          NoNewPrivileges = true;
          PrivateTmp = true;
          ProtectSystem = "strict";
          ProtectHome = true;
          ExecStart = "${startChobitsScript}";
          Restart = "on-failure";
          RestartSec = 3;
        };
      };
    }
    // lib.optionalAttrs standaloneCfg.enable {
      chobits-kanidm = {
        description = "Kanidm WebAuthn Identity Provider (Chobits Standalone Stack)";
        after = [ "network-online.target" ];
        wants = [ "network-online.target" ];
        wantedBy = [ "multi-user.target" ];
        restartTriggers = [ pkgs.chobitsctl ];
        unitConfig = {
          ConditionPathExists = "/etc/chobits/generated/kanidm.toml";
        };
        serviceConfig = {
          User = "kanidm";
          Group = "kanidm";
          StateDirectory = "kanidm";
          StateDirectoryMode = "0700";
          RuntimeDirectory = "kanidmd";
          NoNewPrivileges = true;
          PrivateTmp = true;
          ProtectSystem = "strict";
          ProtectHome = true;
          ReadWritePaths = [ "/var/lib/kanidm" ];
          ExecStart = "${lib.getExe' pkgs.kanidmWithSecretProvisioning_1_12 "kanidmd"} server -c /etc/chobits/generated/kanidm.toml";
          Restart = "on-failure";
          RestartSec = 5;
        };
      };

      chobits-oauth2-proxy = {
        description = "oauth2-proxy OIDC bridge (Chobits Standalone Stack)";
        after = [
          "network-online.target"
          "chobits-kanidm.service"
        ];
        wants = [ "network-online.target" ];
        wantedBy = [ "multi-user.target" ];
        restartTriggers = [ pkgs.chobitsctl ];
        unitConfig = {
          ConditionPathExists = [
            "/etc/chobits/generated/oauth2-proxy.cfg"
            "/etc/chobits/credentials/oauth2-proxy.env"
          ];
        };
        serviceConfig = {
          User = "oauth2-proxy";
          Group = "oauth2-proxy";
          NoNewPrivileges = true;
          PrivateTmp = true;
          ProtectSystem = "strict";
          ProtectHome = true;
          LoadCredential = [ "env:/etc/chobits/credentials/oauth2-proxy.env" ];
          ExecStart = pkgs.writeShellScript "chobits-oauth2-proxy-start" ''
            set -euo pipefail
            set -a
            . "$CREDENTIALS_DIRECTORY/env"
            set +a
            exec ${lib.getExe pkgs.oauth2-proxy} --config /etc/chobits/generated/oauth2-proxy.cfg
          '';
          Restart = "on-failure";
          RestartSec = 5;
        };
      };

      chobits-caddy = {
        description = "Caddy TLS reverse proxy (Chobits Standalone Stack)";
        after = [
          "network-online.target"
          "chobits.service"
          "chobits-oauth2-proxy.service"
          "chobits-kanidm.service"
        ];
        wants = [ "network-online.target" ];
        wantedBy = [ "multi-user.target" ];
        reloadTriggers = [ pkgs.chobitsctl ];
        unitConfig = {
          ConditionPathExists = "/etc/chobits/generated/Caddyfile";
        };
        serviceConfig = {
          User = "caddy";
          Group = "caddy";
          StateDirectory = "caddy";
          SupplementaryGroups = [ "chobits-proxy" ];
          AmbientCapabilities = [ "CAP_NET_BIND_SERVICE" ];
          NoNewPrivileges = true;
          PrivateTmp = true;
          ProtectSystem = "strict";
          ProtectHome = true;
          ReadWritePaths = [ "/run/chobits/proxy" ];
          ExecStart = "${lib.getExe pkgs.caddy} run --config /etc/chobits/generated/Caddyfile --adapter caddyfile";
          ExecReload = "${lib.getExe pkgs.caddy} reload --config /etc/chobits/generated/Caddyfile --adapter caddyfile --force";
          Restart = "on-failure";
          RestartSec = 5;
        };
      };

      chobits-acme = {
        description = "Obtain/renew Chobits TLS certificates via lego DNS-01";
        after = [ "network-online.target" ];
        wants = [ "network-online.target" ];
        path = [
          pkgs.lego
          pkgs.openssl
          pkgs.coreutils
        ];
        unitConfig = {
          ConditionPathExists = "/etc/chobits/stack.toml";
        };
        serviceConfig = {
          Type = "oneshot";
          ExecStart = "${lib.getExe pkgs.chobitsctl} --mode standalone acme-renew --no-reload";
          ExecStartPost = "+${lib.getExe' pkgs.systemd "systemctl"} try-reload-or-restart chobits-caddy.service";
        };
      };
    };

    systemd.timers = lib.optionalAttrs standaloneCfg.enable {
      chobits-acme = {
        description = "Daily lego DNS-01 certificate renewal for Chobits";
        wantedBy = [ "timers.target" ];
        timerConfig = {
          OnCalendar = "daily";
          RandomizedDelaySec = "1h";
          Persistent = true;
        };
      };
    };
  };
}
