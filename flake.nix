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
    offshape.url = "github:xinpian-tech/offshape/88933317e5f0b1b85c9edc23709a90eba8effbf7";
    lefdef.url = "github:xinpian-tech/lefdef-web-viewer/44968ad90f1b3d444f0816f71447066490f92418";
    origami.url = "github:xinpian-tech/origami";
  };

  outputs =
    inputs@{
      self,
      flake-parts,
      ...
    }:
    flake-parts.lib.mkFlake { inherit inputs; } {
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];

      imports = [
        ./nix/checks.nix
        ./nix/ci
      ];

      flake = {
        overlays = {
          default = import ./nix/overlay.nix { inherit self inputs; };
          chobits = self.overlays.default;
        };

        nixosModules = {
          chobits = ./nix/modules/chobits.nix;
          worker = ./nix/modules/worker.nix;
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
        let
          llmAgents = inputs.llm-agents.packages.${system};
          packages = import ./pkgs {
            inherit pkgs llmAgents inputs;
            rev = self.rev or null;
          };
        in
        {
          packages = packages // {
            default = packages.chobits;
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
              wrangler
              llmAgents.codex
              bubblewrap
              sqlite
              zstd
              python3
              python3Packages.pytest
            ];
          };
        };
    };
}
