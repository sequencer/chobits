{ self, ... }:
{
  perSystem =
    {
      self',
      pkgs,
      ...
    }:
    {
      # Re-export deliverable packages, decoupled integration checks, container
      # tarballs, and NixOS VM tests into `checks` so `nix flake check` and
      # `nixbot` build & verify every release artifact in one pass.
      checks = {
        pkg-chobits = pkgs.chobits;
        pkg-chobits-studio = pkgs.chobits-studio;
        pkg-chobits-workers = pkgs.chobits-workers;
        pkg-chobitsctl = pkgs.chobitsctl;

        python-workers-e2e =
          let
            e2eSrc = pkgs.lib.fileset.toSource {
              root = ../workers/e2e;
              fileset = ../workers/e2e;
            };
          in
          pkgs.runCommand "chobits-python-workers-e2e"
            {
              nativeBuildInputs = [
                pkgs.chobits
                pkgs.chobits-workers
                pkgs.git
                pkgs.python3Packages.pytest
              ];
              env = {
                CHOBITS_BIN = "${pkgs.chobits}/bin/chobits";
                CHOBITS_WORKERS_BIN_DIR = "${pkgs.chobits-workers}/bin";
              };
            }
            ''
              pytest -v -p no:cacheprovider ${e2eSrc}
              touch "$out"
            '';

        container-site-tarball = self'.packages.site-container-tarball;
        container-worker-tarball = self'.packages.worker-container-tarball;

        federation-demo = import ./federation-demo.nix {
          inherit pkgs;
          chobitsPkg = pkgs.chobits;
          chobitsModule = self.nixosModules.chobits;
        };

        local-deployment = import ./local-deployment-test.nix {
          inherit pkgs;
          chobitsPkg = pkgs.chobits;
          chobitsModule = self.nixosModules.chobits;
        };

        spiffe-openbao = import ./spiffe-openbao-test.nix {
          inherit pkgs;
          chobitsPkg = pkgs.chobits;
          chobitsModule = self.nixosModules.chobits;
          baoModule = self.nixosModules.bao;
        };

        stack-integration = import ./stack-test.nix {
          inherit pkgs;
          stackModule = self.nixosModules.stack;
        };
      };
    };
}
