{ config, lib, pkgs, ... }:

{
  imports = [
    ./common.nix
  ];

  networking.hostName = lib.mkDefault "misakas-worker";

  environment.systemPackages = [
    pkgs.misakas-workers
    pkgs.git
    pkgs.python3
    pkgs.curl
    pkgs.jq
    pkgs.openssh
  ];

  users.groups.misakas-worker = { };
  users.users.misakas-worker = {
    isSystemUser = true;
    group = "misakas-worker";
    home = "/var/lib/misakas";
  };

  systemd.tmpfiles.rules = [
    "d /etc/misakas 0755 root root -"
    "d /var/lib/misakas 0750 misakas-worker misakas-worker -"
    "d /var/lib/misakas/workspaces 0750 misakas-worker misakas-worker -"
  ];

  systemd.services."misaka-worker@" = {
    description = "Misakas external %i worker adapter";
    after = [ "network-online.target" ];
    wants = [ "network-online.target" ];
    path = [ pkgs.git pkgs.python3 pkgs.openssh ];
    unitConfig = {
      ConditionPathExists = "/etc/misakas/worker.env";
    };
    environment = {
      MISAKAS_WORKSPACES_DIR = "/var/lib/misakas/workspaces";
    };
    serviceConfig = {
      User = "misakas-worker";
      Group = "misakas-worker";
      WorkingDirectory = "/var/lib/misakas/workspaces";
      EnvironmentFile = "/etc/misakas/worker.env";
      ExecStart = "${pkgs.misakas-workers}/bin/misaka-worker-%i";
      Restart = "on-failure";
      RestartSec = 5;
    };
  };
}
