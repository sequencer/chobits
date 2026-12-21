{ config, lib, pkgs, ... }:

{
  imports = [
    ./common.nix
  ];

  networking.hostName = lib.mkDefault "chobits-worker";

  environment.systemPackages = [
    pkgs.chobits-workers
    pkgs.git
    pkgs.python3
    pkgs.curl
    pkgs.jq
    pkgs.openssh
  ];

  users.groups.chobits-worker = { };
  users.users.chobits-worker = {
    isSystemUser = true;
    group = "chobits-worker";
    home = "/var/lib/chobits";
  };

  systemd.tmpfiles.rules = [
    "d /etc/chobits 0755 root root -"
    "d /var/lib/chobits 0750 chobits-worker chobits-worker -"
    "d /var/lib/chobits/workspaces 0750 chobits-worker chobits-worker -"
  ];

  systemd.services."chobits-worker@" = {
    description = "Chobits external %i worker adapter";
    after = [ "network-online.target" ];
    wants = [ "network-online.target" ];
    path = [ pkgs.git pkgs.python3 pkgs.openssh ];
    unitConfig = {
      ConditionPathExists = "/etc/chobits/worker.env";
    };
    environment = {
      CHOBITS_WORKSPACES_DIR = "/var/lib/chobits/workspaces";
    };
    serviceConfig = {
      User = "chobits-worker";
      Group = "chobits-worker";
      WorkingDirectory = "/var/lib/chobits/workspaces";
      EnvironmentFile = "/etc/chobits/worker.env";
      ExecStart = "${pkgs.chobits-workers}/bin/chobits-worker-%i";
      Restart = "on-failure";
      RestartSec = 5;
    };
  };
}
