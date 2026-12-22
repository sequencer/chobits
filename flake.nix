{
  description = "Chobits federation agent framework and local Codex conversation harness";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-parts = {
      url = "github:hercules-ci/flake-parts";
      inputs.nixpkgs-lib.follows = "nixpkgs";
    };
    llm-agents = {
      url = "github:numtide/llm-agents.nix";
      inputs.flake-parts.follows = "flake-parts";
    };
    origami.url = "github:xinpian-tech/origami";
  };

  outputs =
    inputs@{
      self,
      nixpkgs,
      flake-parts,
      ...
    }:
    flake-parts.lib.mkFlake { inherit inputs; } {
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];

      imports = [
        ./nix/containers
        ./nix/checks.nix
        ./nix/ci
      ];

      flake = {
        overlays = {
          default =
            final: prev:
            let
              base = import ./nix/overlay.nix final prev;
            in
            base
            // {
              chobits = base.chobits.override {
                rev = self.rev or null;
              };
            };
          chobits = self.overlays.default;
        };

        nixosModules = {
          chobits = ./nix/modules/chobits.nix;
          worker = ./nix/modules/worker.nix;
          stack = ./nix/modules/stack.nix;
          bao = ./nix/modules/bao.nix;
          site-container = ./nix/containers/site.nix;
          worker-container = ./nix/containers/worker.nix;
          default = self.nixosModules.chobits;
        };
      };

      perSystem =
        {
          self',
          pkgs,
          system,
          ...
        }:
        {
          _module.args.pkgs = import nixpkgs {
            inherit system;
            overlays = [ self.overlays.default ];
          };

          packages = {
            inherit (pkgs)
              chobits
              chobits-studio
              chobits-workers
              chobitsctl
              ;
            default = pkgs.chobits;
          };

          apps.federation-demo-interactive = {
            type = "app";
            program = toString (
              pkgs.writeShellScript "chobits-federation-demo-interactive" ''
                exec ${self'.checks.federation-demo.driverInteractive}/bin/nixos-test-driver \
                  --no-interactive \
                  --test-script ${self'.checks.federation-demo.interactiveBootScript} \
                  "$@"
              ''
            );
          };

          devShells.default = pkgs.mkShell {
            packages = with pkgs; [
              cargo
              rustc
              rustfmt
              nodejs_24
              codex
              bubblewrap
              sqlite
              python3
              python3Packages.pytest
            ];
          };
        };
    };
}
