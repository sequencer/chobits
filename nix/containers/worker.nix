{ lib, ... }:

{
  imports = [
    ./common.nix
    ../modules/worker.nix
  ];

  networking.hostName = lib.mkDefault "chobits-worker";
  services.chobits.worker.enable = lib.mkDefault true;
}
