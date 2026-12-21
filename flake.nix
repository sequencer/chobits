{
  description = "Chobits federation agent framework and local Codex conversation harness";
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    llm-agents.url = "github:numtide/llm-agents.nix";
  };

  outputs = inputs@{ self, nixpkgs, ... }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forEachSystem =
        f:
        nixpkgs.lib.genAttrs systems (
          system:
          f (import nixpkgs {
            inherit system;
            overlays = [ self.overlays.default ];
          })
        );
      mkContainerSystem =
        system: module:
        nixpkgs.lib.nixosSystem {
          inherit system;
          specialArgs = { inherit inputs; };
          modules = [
            { nixpkgs.overlays = [ self.overlays.default ]; }
            module
          ];
        };
    in {
      overlays = {
        default = import ./nix/overlay.nix;
        chobits = self.overlays.default;
      };

      packages = forEachSystem (pkgs: {
        inherit (pkgs)
          chobits
          chobits-studio
          chobits-workers
          chobitsctl
          ;
        default = pkgs.chobits;

        site-container-tarball =
          (mkContainerSystem pkgs.stdenv.hostPlatform.system ./nix/containers/site.nix).config.system.build.tarball;

        worker-container-tarball =
          (mkContainerSystem pkgs.stdenv.hostPlatform.system ./nix/containers/worker.nix).config.system.build.tarball;
      });

      nixosConfigurations = {
        site = mkContainerSystem "x86_64-linux" ./nix/containers/site.nix;
        worker = mkContainerSystem "x86_64-linux" ./nix/containers/worker.nix;
        site-aarch64 = mkContainerSystem "aarch64-linux" ./nix/containers/site.nix;
        worker-aarch64 = mkContainerSystem "aarch64-linux" ./nix/containers/worker.nix;
      };

      nixosModules = {
        chobits = ./nix/modules/chobits.nix;
        worker = ./nix/modules/worker.nix;
        stack = ./nix/modules/stack.nix;
        bao = ./nix/modules/bao.nix;
        default = self.nixosModules.chobits;
      };

      checks = forEachSystem (pkgs:
        let
          sys = pkgs.stdenv.hostPlatform.system;
          siteCfgKey = if sys == "aarch64-linux" then "site-aarch64" else "site";
          workerCfgKey = if sys == "aarch64-linux" then "worker-aarch64" else "worker";
        in
        {
        # Re-export deliverable packages and container closures into `checks` so
        # `nix flake check` / `nix-fast-build --flake .#checks` builds & verifies
        # every release artifact in one pass.
        pkg-chobits = pkgs.chobits;
        pkg-chobits-studio = pkgs.chobits-studio;
        pkg-chobits-workers = pkgs.chobits-workers;
        pkg-chobitsctl = pkgs.chobitsctl;
        container-site = self.nixosConfigurations.${siteCfgKey}.config.system.build.toplevel;
        container-worker = self.nixosConfigurations.${workerCfgKey}.config.system.build.toplevel;

        federation-demo = import ./nix/federation-demo.nix {
          inherit pkgs;
          chobitsPkg = pkgs.chobits;
          chobitsModule = self.nixosModules.chobits;
        };

        local-deployment = import ./nix/local-deployment-test.nix {
          inherit pkgs;
          chobitsPkg = pkgs.chobits;
          chobitsModule = self.nixosModules.chobits;
        };

        spiffe-openbao = import ./nix/spiffe-openbao-test.nix {
          inherit pkgs;
          chobitsPkg = pkgs.chobits;
          chobitsModule = self.nixosModules.chobits;
          baoModule = self.nixosModules.bao;
        };

        stack-integration = import ./nix/stack-test.nix {
          inherit pkgs;
          stackModule = self.nixosModules.stack;
        };
      });

      apps = forEachSystem (pkgs:
        let
          sys = pkgs.stdenv.hostPlatform.system;
        in {
          federation-demo-interactive = {
            type = "app";
            program = "${self.checks.${sys}.federation-demo.driverInteractive}/bin/nixos-test-driver";
          };
        });

      devShells = forEachSystem (pkgs: {
        default = pkgs.mkShell {
          packages = with pkgs; [ cargo rustc rustfmt nodejs_24 codex bubblewrap sqlite python3 ];
        };
      });
    };
}
