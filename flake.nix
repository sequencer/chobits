{
  description = "Misakas federation agent framework and local Codex conversation harness";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs, ... }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forEachSystem = f: nixpkgs.lib.genAttrs systems (system: f (import nixpkgs { inherit system; }));
    in {
      packages = forEachSystem (pkgs:
        let
          fs = pkgs.lib.fileset;
          misakas = pkgs.rustPlatform.buildRustPackage {
            pname = "misakas";
            version = "0.1.0";
            src = fs.toSource {
              root = ./.;
              fileset = fs.unions [
                ./Cargo.toml
                ./Cargo.lock
                ./src
                ./sql
                ./workers
              ];
            };
            cargoLock.lockFile = ./Cargo.lock;
            nativeBuildInputs = [ pkgs.pkg-config pkgs.makeWrapper ];
            buildInputs = [ pkgs.sqlite ];
            postInstall = ''
              mkdir -p "$out/lib/misakas"
              cp workers/misaka_worker.py "$out/lib/misakas/misaka_worker.py"
              for script in misaka-worker-codex misaka-worker-meka misaka-worker-agy; do
                install -m 0755 "workers/$script" "$out/bin/$script"
                substituteInPlace "$out/bin/$script" \
                  --replace-fail "#!/usr/bin/env python3" "#!${pkgs.python3}/bin/python3"
                wrapProgram "$out/bin/$script" \
                  --prefix PYTHONPATH : "$out/lib/misakas"
              done
            '';
            # Unit & integration tests run via `cargo test` and NixOS VMs (`checks.<system>.*`).
            doCheck = false;
          };

          studio = pkgs.buildNpmPackage {
            pname = "misakas-studio";
            version = "0.1.0";
            nodejs = pkgs.nodejs_24;
            src = fs.toSource {
              root = ./studio;
              fileset = fs.unions [
                ./studio/package.json
                ./studio/package-lock.json
                ./studio/index.html
                ./studio/tsconfig.json
                ./studio/vite.config.ts
                ./studio/src
              ];
            };
            npmDepsHash = "sha256-yyYyud69vrklRPaYhlctWQuei+3jClSP+xuHfic44mQ=";
            npmBuildScript = "build";
            installPhase = ''
              runHook preInstall
              mkdir -p "$out/share/misakas"
              cp -r dist "$out/share/misakas/studio"
              runHook postInstall
            '';
          };
        in {
          inherit misakas studio;
          default = misakas;
        });

      hydraJobs = {
        localContinuousDeployment = forEachSystem (pkgs:
          let
            sys = pkgs.stdenv.hostPlatform.system;
          in
          pkgs.symlinkJoin {
            name = "misakas-local-cd-${self.packages.${sys}.misakas.version}";
            paths = [
              self.packages.${sys}.misakas
              self.packages.${sys}.studio
            ];
          });
      };

      nixosModules = {
        misakas = import ./nix/module.nix { inherit self; };
        bao = import ./nix/bao-module.nix { inherit self; };
        default = self.nixosModules.misakas;
      };

      checks = forEachSystem (pkgs: {
        federation-demo = import ./nix/federation-demo.nix {
          inherit pkgs;
          misakasPkg = self.packages.${pkgs.stdenv.hostPlatform.system}.misakas;
          misakasModule = self.nixosModules.misakas;
        };

        local-deployment = import ./nix/local-deployment-test.nix {
          inherit pkgs;
          misakasPkg = self.packages.${pkgs.stdenv.hostPlatform.system}.misakas;
          misakasModule = self.nixosModules.misakas;
        };

        spiffe-openbao = import ./nix/spiffe-openbao-test.nix {
          inherit pkgs;
          misakasPkg = self.packages.${pkgs.stdenv.hostPlatform.system}.misakas;
          misakasModule = self.nixosModules.misakas;
          baoModule = self.nixosModules.bao;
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
