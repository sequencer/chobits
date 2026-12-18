{ config, lib, pkgs, modulesPath, ... }:

{
  imports = [
    (modulesPath + "/profiles/minimal.nix")
  ];

  boot.isNspawnContainer = true;
  nix.enable = false;
  system.stateVersion = "26.11";
  networking.useDHCP = false;
  networking.firewall.enable = false;

  system.build.tarball = pkgs.callPackage (modulesPath + "/../lib/make-system-tarball.nix") {
    fileName = "${config.networking.hostName}-container-${pkgs.stdenv.hostPlatform.system}";
    compressCommand = "zstd -T0";
    compressionExtension = ".zst";
    extraInputs = [ pkgs.zstd ];
    extraArgs = "--owner=0";
    storeContents = [
      {
        object = config.system.build.toplevel;
        symlink = "none";
      }
    ];
    contents = [
      {
        source = config.system.build.toplevel + "/init";
        target = "/sbin/init";
      }
      {
        source = config.system.build.toplevel + "/etc/os-release";
        target = "/etc/os-release";
      }
    ];
    extraCommands = "mkdir -p proc sys dev";
  };
}
