{ config, lib, pkgs, ... }:

{
  imports = [
    ./common.nix
  ];

  networking.hostName = lib.mkDefault "chobits-site";

  users.motd = lib.mkDefault ''
    Chobits Site Container
    ----------------------
    Common chobitsctl commands:
      chobitsctl configure             Interactive setup (writes stack.toml, DNS token, worker token, renders configs, bootstraps Kanidm, renews certs)
      chobitsctl set <key> <val>       Update a config key (re-runs ACME renewal when ACME settings change)
      chobitsctl get [key]             Inspect stack.toml configuration
      chobitsctl migrate               Safely migrate stack.toml and re-render service configs
      chobitsctl up                    Render, issue missing certs, bootstrap Kanidm, start stack
      chobitsctl down / restart        Stop or restart stack services
      chobitsctl status                Run diagnostic checks & report live health of all 4 services
      chobitsctl acme-renew            Issue/renew TLS certificates via lego DNS-01
      chobitsctl bootstrap-kanidm      Re-run declarative Kanidm OAuth2 provisioning
      chobitsctl user create <name>    Create Kanidm user & print passkey enrollment URL
      chobitsctl user reset <name>     Generate a new passkey reset URL for a user
  '';

  environment.etc.hosts.enable = lib.mkForce false;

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

  system.activationScripts.chobitsConfig = {
    deps = [
      "etc"
      "users"
      "groups"
      "chobitsEnsureHosts"
    ];
    text = ''
      if [ -f /etc/chobits/stack.toml ]; then
        ${lib.getExe pkgs.chobitsctl} \
          --config /etc/chobits/stack.toml \
          --output-dir /etc/chobits/generated \
          migrate
      fi
    '';
  };

  environment.systemPackages = [
    pkgs.chobits
    pkgs.chobitsctl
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
    chobits = { };
    chobits-proxy = { };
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
    "d /etc/chobits/kanidm 0750 root kanidm -"
    "d /etc/chobits/generated 0755 root root -"
    "d /etc/chobits/Caddyfile.d 0755 root root -"
    "d /var/lib/chobits 0750 chobits chobits -"
    "d /var/lib/chobits/workspaces 0750 chobits chobits -"
    "d /var/lib/chobits-acme 0750 root caddy -"
    "d /var/lib/kanidm 0700 kanidm kanidm -"
    "d /run/chobits 0751 chobits chobits -"
    "d /run/chobits/proxy 2750 chobits chobits-proxy -"
  ];

  systemd.services = {
    chobits-kanidm = {
      description = "Kanidm WebAuthn Identity Provider (Chobits Stack)";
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
      description = "oauth2-proxy OIDC bridge (Chobits Stack)";
      after = [ "network-online.target" "chobits-kanidm.service" ];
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

    chobits = {
      description = "Chobits site server (Chobits Stack)";
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      wantedBy = [ "multi-user.target" ];
      restartTriggers = [ pkgs.chobitsctl ];
      unitConfig = {
        ConditionPathExists = "/etc/chobits/generated/chobits.json";
      };
      environment = {
        CHOBITS_STUDIO_DIST = "${pkgs.chobits-studio}/share/chobits/studio";
      };
      serviceConfig = {
        User = "chobits";
        Group = "chobits";
        StateDirectory = "chobits";
        RuntimeDirectory = "chobits";
        RuntimeDirectoryMode = "0751";
        RuntimeDirectoryPreserve = "yes";
        ExecStartPre = "+${pkgs.coreutils}/bin/install -d -m 2750 -o chobits -g chobits-proxy /run/chobits/proxy";
        NoNewPrivileges = true;
        PrivateTmp = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        ExecStart = "${lib.getExe pkgs.chobits} serve --config /etc/chobits/generated/chobits.json --no-workers";
        Restart = "on-failure";
        RestartSec = 3;
      };
    };

    chobits-caddy = {
      description = "Caddy TLS reverse proxy (Chobits Stack)";
      after = [ "network-online.target" "chobits.service" "chobits-oauth2-proxy.service" "chobits-kanidm.service" ];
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
        ExecStart = "${lib.getExe pkgs.chobitsctl} acme-renew --no-reload";
        ExecStartPost = "+${lib.getExe' pkgs.systemd "systemctl"} try-reload-or-restart chobits-caddy.service";
      };
    };
  };

  systemd.timers.chobits-acme = {
    description = "Daily lego DNS-01 certificate renewal for Chobits";
    wantedBy = [ "timers.target" ];
    timerConfig = {
      OnCalendar = "daily";
      RandomizedDelaySec = "1h";
      Persistent = true;
    };
  };
}
