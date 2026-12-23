{
  lib,
  pkgs,
  ...
}:

let
  prepareRuntimeScript = pkgs.writeShellScript "chobits-site-prepare" ''
    set -euo pipefail
    ${pkgs.coreutils}/bin/install -d -m 2750 -o chobits -g chobits-proxy /run/chobits/proxy
  '';
in
{
  imports = [
    ./common.nix
  ];

  networking.hostName = lib.mkDefault "chobits-site";

  users.motd = lib.mkDefault ''
    Chobits Site Container (Application-Only)
    -----------------------------------------
    Human access requires an OIDC frontend.
      Config:  /etc/chobits/config.{toml,json} (or chobits.{toml,json})
      Env:     /etc/chobits/chobits.env (optional root-only 0600 EnvironmentFile)
      Secrets: systemd credential chobits-worker-token
      State:   /var/lib/chobits (site.db, blobs/, credentials/site-ml-dsa-44.key, workspaces/)
    Operator commands:
      chobits status --json            Check configuration and live listener readiness
      curl -sf http://127.0.0.1:8787/readyz
  '';

  environment.variables = {
    CHOBITS_STATE_DIR = lib.mkDefault "/var/lib/chobits";
    CHOBITS_RUNTIME_DIR = lib.mkDefault "/run/chobits";
  };

  environment.systemPackages = [
    pkgs.chobits
    pkgs.sqlite
    pkgs.curl
    pkgs.jq
  ];

  users.groups = {
    chobits = {
      gid = lib.mkDefault 974;
    };
    chobits-proxy = { };
  };

  users.users.chobits = {
    isSystemUser = true;
    uid = lib.mkDefault 974;
    group = "chobits";
    home = "/var/lib/chobits";
  };

  systemd.tmpfiles.rules = [
    "d /etc/chobits 0755 root root -"
    "d /etc/chobits/credentials 0700 root root -"
    "d /var/lib/chobits 0750 chobits chobits -"
    "d /var/lib/chobits/workspaces 0750 chobits chobits -"
    "d /run/chobits 0751 chobits chobits -"
    "d /run/chobits/proxy 2750 chobits chobits-proxy -"
  ];

  systemd.services.chobits = {
    description = "Chobits site application server";
    after = [ "network-online.target" ];
    wants = [ "network-online.target" ];
    wantedBy = [ "multi-user.target" ];
    # Studio's Git panel (`workspace_fs.rs`) shells out to `git`; `gitMinimal`
    # avoids pulling `python3` into `site-system-closure`.
    path = [ pkgs.gitMinimal ];
    unitConfig = {
      ConditionPathExists = [
        "|/etc/chobits/config.toml"
        "|/etc/chobits/config.json"
        "|/etc/chobits/chobits.toml"
        "|/etc/chobits/chobits.json"
        "|/etc/chobits/chobits.env"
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
      LoadCredential = [ "worker-token:chobits-worker-token" ];
      ExecStartPre = "+${prepareRuntimeScript}";
      NoNewPrivileges = true;
      PrivateTmp = true;
      ProtectSystem = "strict";
      ProtectHome = true;
      ExecStart = "${lib.getExe pkgs.chobits} serve";
      Restart = "on-failure";
      RestartSec = 3;
    };
  };
}
