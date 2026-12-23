{ lib, ... }:

{
  imports = [
    ./common.nix
    ../modules/worker.nix
  ];

  networking.hostName = lib.mkDefault "chobits-worker";
  services.chobits.worker.enable = lib.mkDefault true;

  users.motd = lib.mkDefault ''
    Chobits Worker Container
    ------------------------
      Config:  /etc/chobits/config.{toml,json} (or chobits.{toml,json})
      Env:     /etc/chobits/worker.env (optional EnvironmentFile)
      Secrets: systemd credential chobits-worker-token (or worker.token_file)
      State:   /var/lib/chobits (accounts/, workspaces/)
    Operator commands:
      runuser -u chobits-worker -- codex login   Log in as worker user (or agy / omp)
      systemctl start chobits-worker@codex       Start codex, agy, or omp worker
  '';
}
