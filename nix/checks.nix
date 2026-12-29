{ self, inputs, ... }:
{
  perSystem =
    {
      self',
      pkgs,
      system,
      ...
    }:
    {
      # Re-export deliverable packages, decoupled integration checks, and NixOS
      # VM tests into `checks` so `nix flake check` and `nixbot` build & verify
      # every release artifact in one pass.
      checks = {
        pkg-chobits = self'.packages.chobits;
        pkg-chobits-site-package = self'.packages.chobits-site-package;
        pkg-chobits-studio = self'.packages.chobits-studio;
        pkg-chobits-studio-demo = self'.packages.chobits-studio-demo;
        pkg-chobits-workers = self'.packages.chobits-workers;
        pkg-chobits-worker-package = self'.packages.chobits-worker-package;

        overlay-eval =
          let
            overlaidPkgs = import inputs.nixpkgs {
              inherit system;
              overlays = [ self.overlays.default ];
            };
            workerSys = inputs.nixpkgs.lib.nixosSystem {
              inherit system;
              modules = [
                self.nixosModules.worker
                {
                  nixpkgs.overlays = [ self.overlays.default ];
                  fileSystems."/" = {
                    device = "/dev/sda1";
                    fsType = "ext4";
                  };
                  boot.loader.grub.enable = false;
                  system.stateVersion = "25.05";
                  services.chobits.worker = {
                    enable = true;
                    instances = [ "codex" ];
                  };
                }
              ];
            };
          in
          assert overlaidPkgs.chobits.drvPath == self'.packages.chobits.drvPath;
          assert overlaidPkgs.chobits-site-package.drvPath == self'.packages.chobits-site-package.drvPath;
          assert overlaidPkgs.chobits-worker-package.drvPath == self'.packages.chobits-worker-package.drvPath;
          assert builtins.elem "chobits-worker@codex.service" workerSys.config.systemd.targets.multi-user.wants;
          assert workerSys.config.systemd.services."chobits-worker@".serviceConfig.ExecStart
            == "${overlaidPkgs.chobits-worker-package}/bin/%i-chan connect";
          assert !(workerSys.config.systemd.units ? "chobits-worker@codex.service");
          pkgs.runCommand "chobits-overlay-eval-check" { } ''
            touch "$out"
          '';

        workers-e2e = pkgs.callPackage ../workers/e2e/package.nix {
          inherit (self'.packages) chobits chobits-workers;
        };

        site-package-minimal =
          let
            sitePkg = self'.packages.chobits-site-package;
            refs = "${pkgs.closureInfo { rootPaths = [ sitePkg ]; }}/store-paths";
          in
          pkgs.runCommand "chobits-site-package-minimal-check" { } ''
            set -euo pipefail
            test -x "${sitePkg}/bin/chobits"
            test -x "${sitePkg}/bin/aigis"
            test -x "${sitePkg}/bin/babylon"
            test -x "${sitePkg}/bin/chobits-directory"
            test -f "${sitePkg}/share/chobits/studio/index.html"

            for excluded_pkg in nodejs caddy lego oauth2-proxy kanidm python3 chobitsctl; do
              if grep -E "/nix/store/[0-9a-z]{32}-''${excluded_pkg}(-|$)" ${refs} >&2; then
                echo "Site package closure must not include $excluded_pkg" >&2
                exit 1
              fi
            done
            touch "$out"
          '';

        worker-package-bundle =
          let
            workerPkg = self'.packages.chobits-worker-package;
            overrideCodex = pkgs.writeShellScriptBin "codex" ''
              echo "custom-host-codex"
            '';
            overriddenWorkerPkg = workerPkg.override {
              harnessPackages = [ overrideCodex ];
            };
          in
          pkgs.runCommand "chobits-worker-package-bundle-check" { } ''
            set -euo pipefail
            for bin in codex-chan agy-chan omp-chan claude-chan chobits-agent zstd codex agy omp claude; do
              test -x "${workerPkg}/bin/$bin"
            done

            test -x "${overriddenWorkerPkg}/bin/codex-chan"
            test "$("${overriddenWorkerPkg}/bin/codex")" = "custom-host-codex"
            touch "$out"
          '';

        site-runtime = import ./site-runtime-test.nix {
          inherit pkgs;
          chobitsPkg = self'.packages.chobits;
          workerBundlePkg = self'.packages.chobits-worker-package;
          chobitsModule = self.nixosModules.chobits;
          workerModule = self.nixosModules.worker;
        };

        federation-demo = import ./federation-demo.nix {
          inherit pkgs;
          workerModule = self.nixosModules.worker;
          chobitsPkg = self'.packages.chobits;
          workersPkg = self'.packages.chobits-workers;
          chobitsModule = self.nixosModules.chobits;
        };

        local-deployment = import ./local-deployment-test.nix {
          inherit pkgs;
          chobitsPkg = self'.packages.chobits;
          workersPkg = self'.packages.chobits-workers;
          chobitsModule = self.nixosModules.chobits;
        };

        spiffe-zero-trust = import ./spiffe-zero-trust-test.nix {
          inherit pkgs;
          chobitsPkg = self'.packages.chobits;
          workersPkg = self'.packages.chobits-workers;
          chobitsModule = self.nixosModules.chobits;
          workerModule = self.nixosModules.worker;
        };

        stack-integration = import ./stack-test.nix {
          pkgs = pkgs.extend self.overlays.default;
          chobitsModule = self.nixosModules.chobits;
        };
      };
    };
}
