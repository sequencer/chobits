{ inputs, ... }:
{
  perSystem =
    { pkgs, ... }:
    let
      mkContainerTarball =
        module:
        (inputs.nixpkgs.lib.nixosSystem {
          specialArgs = { inherit inputs; };
          modules = [
            inputs.nixpkgs.nixosModules.readOnlyPkgs
            { nixpkgs.pkgs = pkgs; }
            module
          ];
        }).config.system.build.tarball;
    in
    {
      packages = {
        site-container-tarball = mkContainerTarball ./site.nix;
        worker-container-tarball = mkContainerTarball ./worker.nix;
      };
    };
}
