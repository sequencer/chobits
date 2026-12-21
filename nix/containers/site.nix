{ config, lib, pkgs, ... }:

{
  imports = [
    ./common.nix
  ];

  networking.hostName = lib.mkDefault "misakas-site";

  users.motd = lib.mkDefault ''
    Misakas Site Container
    ----------------------
    Common misakactl commands:
      misakactl configure             Interactive setup (writes stack.toml, DNS token, worker token, renders configs, bootstraps Kanidm, renews certs)
      misakactl set <key> <val>       Update a config key (re-runs ACME renewal when ACME settings change)
      misakactl get [key]             Inspect stack.toml configuration
      misakactl migrate               Safely migrate stack.toml and re-render service configs
      misakactl up                    Render, issue missing certs, bootstrap Kanidm, start stack
      misakactl down / restart        Stop or restart stack services
      misakactl status                Run diagnostic checks & report live health of all 4 services
      misakactl acme-renew            Issue/renew TLS certificates via lego DNS-01
      misakactl bootstrap-kanidm      Re-run declarative Kanidm OAuth2 provisioning
      misakactl user create <name>    Create Kanidm user & print passkey enrollment URL
      misakactl user reset <name>     Generate a new passkey reset URL for a user
  '';

  environment.etc.hosts.enable = lib.mkForce false;

  system.activationScripts.misakasEnsureHosts = {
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

  system.activationScripts.misakasConfig = {
    deps = [
      "etc"
      "users"
      "groups"
      "misakasEnsureHosts"
    ];
    text = ''
      if [ -f /etc/misakas/stack.toml ]; then
        ${lib.getExe pkgs.misakactl} \
          --config /etc/misakas/stack.toml \
          --output-dir /etc/misakas/generated \
          migrate
      fi
    '';
  };

  environment.systemPackages = [
    pkgs.misakas
    pkgs.misakactl
    pkgs.caddy
    pkgs.lego
    pkgs.oauth2-proxy
    pkgs.kanidmWithSecretProvisioning_1_12
    pkgs.kanidm-provision
    pkgs.openssl
    pkgs.sqlite
    pkgs.curl
    pkgs.jq
    pkgs.iproute2
  ];

  users.groups = {
    misakas = { };
    misakas-proxy = { };
    caddy = { };
    kanidm = { };
    oauth2-proxy = { };
  };

  users.users = {
    misakas = {
      isSystemUser = true;
      group = "misakas";
      home = "/var/lib/misakas";
    };
    caddy = {
      isSystemUser = true;
      group = "caddy";
      extraGroups = [ "misakas-proxy" ];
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
    "d /etc/misakas 0755 root root -"
    "d /etc/misakas/credentials 0700 root root -"
    "d /etc/misakas/kanidm 0750 root kanidm -"
    "d /etc/misakas/generated 0755 root root -"
    "d /etc/misakas/Caddyfile.d 0755 root root -"
    "d /var/lib/misakas 0750 misakas misakas -"
    "d /var/lib/misakas/workspaces 0750 misakas misakas -"
    "d /var/lib/misakas-acme 0750 root caddy -"
    "d /var/lib/kanidm 0700 kanidm kanidm -"
    "d /run/misakas 0751 misakas misakas -"
    "d /run/misakas/proxy 2750 misakas misakas-proxy -"
  ];

  systemd.services = {
    misakas-kanidm = {
      description = "Kanidm WebAuthn Identity Provider (Misakas Stack)";
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      wantedBy = [ "multi-user.target" ];
      restartTriggers = [ pkgs.misakactl ];
      unitConfig = {
        ConditionPathExists = "/etc/misakas/generated/kanidm.toml";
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
        ExecStart = "${lib.getExe' pkgs.kanidmWithSecretProvisioning_1_12 "kanidmd"} server -c /etc/misakas/generated/kanidm.toml";
        Restart = "on-failure";
        RestartSec = 5;
      };
    };

    misakas-oauth2-proxy = {
      description = "oauth2-proxy OIDC bridge (Misakas Stack)";
      after = [ "network-online.target" "misakas-kanidm.service" ];
      wants = [ "network-online.target" ];
      wantedBy = [ "multi-user.target" ];
      restartTriggers = [ pkgs.misakactl ];
      unitConfig = {
        ConditionPathExists = [
          "/etc/misakas/generated/oauth2-proxy.cfg"
          "/etc/misakas/credentials/oauth2-proxy.env"
        ];
      };
      serviceConfig = {
        User = "oauth2-proxy";
        Group = "oauth2-proxy";
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        LoadCredential = [ "env:/etc/misakas/credentials/oauth2-proxy.env" ];
        ExecStart = pkgs.writeShellScript "misakas-oauth2-proxy-start" ''
          set -euo pipefail
          set -a
          . "$CREDENTIALS_DIRECTORY/env"
          set +a
          exec ${lib.getExe pkgs.oauth2-proxy} --config /etc/misakas/generated/oauth2-proxy.cfg
        '';
        Restart = "on-failure";
        RestartSec = 5;
      };
    };

    misakas = {
      description = "Misakas site server (Misakas Stack)";
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      wantedBy = [ "multi-user.target" ];
      restartTriggers = [ pkgs.misakactl ];
      unitConfig = {
        ConditionPathExists = "/etc/misakas/generated/misakas.json";
      };
      environment = {
        MISAKAS_STUDIO_DIST = "${pkgs.misakas-studio}/share/misakas/studio";
      };
      serviceConfig = {
        User = "misakas";
        Group = "misakas";
        StateDirectory = "misakas";
        RuntimeDirectory = "misakas";
        RuntimeDirectoryMode = "0751";
        RuntimeDirectoryPreserve = "yes";
        ExecStartPre = "+${pkgs.coreutils}/bin/install -d -m 2750 -o misakas -g misakas-proxy /run/misakas/proxy";
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        ExecStart = "${lib.getExe pkgs.misakas} serve --config /etc/misakas/generated/misakas.json --no-workers";
        Restart = "on-failure";
        RestartSec = 3;
      };
    };

    misakas-caddy = {
      description = "Caddy TLS reverse proxy (Misakas Stack)";
      after = [ "network-online.target" "misakas.service" "misakas-oauth2-proxy.service" "misakas-kanidm.service" ];
      wants = [ "network-online.target" ];
      wantedBy = [ "multi-user.target" ];
      reloadTriggers = [ pkgs.misakactl ];
      unitConfig = {
        ConditionPathExists = "/etc/misakas/generated/Caddyfile";
      };
      serviceConfig = {
        User = "caddy";
        Group = "caddy";
        StateDirectory = "caddy";
        SupplementaryGroups = [ "misakas-proxy" ];
        AmbientCapabilities = [ "CAP_NET_BIND_SERVICE" ];
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        ReadWritePaths = [ "/run/misakas/proxy" ];
        ExecStart = "${lib.getExe pkgs.caddy} run --config /etc/misakas/generated/Caddyfile --adapter caddyfile";
        ExecReload = "${lib.getExe pkgs.caddy} reload --config /etc/misakas/generated/Caddyfile --adapter caddyfile --force";
        Restart = "on-failure";
        RestartSec = 5;
      };
    };

    misakas-acme = {
      description = "Obtain/renew Misakas TLS certificates via lego DNS-01";
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      path = [
        pkgs.lego
        pkgs.openssl
        pkgs.coreutils
      ];
      unitConfig = {
        ConditionPathExists = "/etc/misakas/stack.toml";
      };
      serviceConfig = {
        Type = "oneshot";
        ExecStart = "${lib.getExe pkgs.misakactl} acme-renew --no-reload";
        ExecStartPost = "+${lib.getExe' pkgs.systemd "systemctl"} try-reload-or-restart misakas-caddy.service";
      };
    };
  };

  systemd.timers.misakas-acme = {
    description = "Daily lego DNS-01 certificate renewal for Misakas";
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnCalendar = "daily";
      RandomizedDelaySec = "1h";
      Persistent = true;
    };
  };
}
