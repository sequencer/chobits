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

        python-workers-e2e = pkgs.callPackage ../workers/e2e/package.nix { };

        site-runtime = import ./site-runtime-test.nix { inherit pkgs; };
        site-system-closure = self'.packages.site-system-closure;
        worker-system-closure = self'.packages.worker-system-closure;
        container-site-toplevel = self'.packages.site-container-toplevel;
        container-site-tarball = self'.packages.site-container-tarball;
        container-worker-toplevel = self'.packages.worker-container-toplevel;
        container-worker-tarball = self'.packages.worker-container-tarball;

        site-closure-minimal =
          let
            siteClosure = self'.packages.site-system-closure;
            refs = "${pkgs.closureInfo { rootPaths = [ siteClosure ]; }}/store-paths";
          in
          pkgs.runCommand "chobits-site-closure-minimal-check" { } ''
            set -euo pipefail
            test -x "${siteClosure}/sw/bin/chobits"
            test -x "${siteClosure}/sw/bin/chobitsctl"
            test -e "${siteClosure}/etc/systemd/system/chobits.service"

            for removed_unit in \
              chobits-kanidm.service \
              chobits-oauth2-proxy.service \
              chobits-caddy.service \
              chobits-acme.service \
              chobits-acme.timer
            do
              if [ -e "${siteClosure}/etc/systemd/system/$removed_unit" ]; then
                echo "Unexpected bundled service in minimal site closure: $removed_unit" >&2
                exit 1
              fi
            done

            for removed_pkg in caddy lego oauth2-proxy kanidm; do
              if grep -E "/nix/store/[0-9a-z]{32}-''${removed_pkg}(-|$)" ${refs} >&2; then
                echo "Minimal site closure must not include bundled $removed_pkg" >&2
                exit 1
              fi
            done
            touch "$out"
          '';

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
