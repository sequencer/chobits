{ inputs, ... }:
{
  perSystem =
    { pkgs, ... }:
    let
      mkContainerSystem =
        module:
        inputs.nixpkgs.lib.nixosSystem {
          specialArgs = { inherit inputs; };
          modules = [
            inputs.nixpkgs.nixosModules.readOnlyPkgs
            { nixpkgs.pkgs = pkgs; }
            module
          ];
        };
      siteSystem = mkContainerSystem ./site.nix;
      workerSystem = mkContainerSystem ./worker.nix;
    in
    {
      packages = {
        site-system-closure = siteSystem.config.system.build.toplevel;
        worker-system-closure = workerSystem.config.system.build.toplevel;
        site-container-toplevel = siteSystem.config.system.build.toplevel;
        site-container-tarball = siteSystem.config.system.build.tarball;
        worker-container-toplevel = workerSystem.config.system.build.toplevel;
        worker-container-tarball = workerSystem.config.system.build.tarball;
      };
    };
}
