{
  description = "Chobits federation agent framework and local Codex conversation harness";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs, ... }:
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

        stack-schema =
          let
            evalSample =
              extra:
              nixpkgs.lib.nixosSystem {
                system = pkgs.stdenv.hostPlatform.system;
                modules = [
                  { nixpkgs.overlays = [ self.overlays.default ]; }
                  self.nixosModules.stack
                  { boot.isContainer = true; }
                  extra
                ];
              };

            defaultEval = evalSample { };
            sampleEval = evalSample {
              services.chobits.stack = {
                enable = true;
                domain = "chobits.example.com";
                idpDomain = "id.example.com";
                site = {
                  id = "team-a";
                  admins = [ "oidc:https://id.example.com/oauth2/openid/chobits|sub-1" ];
                };
                acme = {
                  email = "admin@example.com";
                  provider = "cloudflare";
                  tokenEnvVar = "CF_DNS_API_TOKEN";
                };
              };
            };
            remoteKanidmEval = evalSample {
              services.chobits.stack = {
                enable = true;
                domain = "canary.chobits.example.com";
                idpDomain = "id.example.com";
                localHosts = true;
                kanidm = {
                  useRemote = true;
                  oauth2ClientId = "chobits-canary";
                };
                site = {
                  id = "canary";
                  admins = [ "oidc:https://id.example.com/oauth2/openid/chobits-canary|sub-1" ];
                };
                acme = {
                  email = "admin@example.com";
                  provider = "cloudflare";
                  tokenEnvVar = "CF_DNS_API_TOKEN";
                };
              };
            };

            failedAssertions =
              map (a: a.message) (builtins.filter (a: !a.assertion) sampleEval.config.assertions)
              ++ map (a: a.message) (builtins.filter (a: !a.assertion) remoteKanidmEval.config.assertions);

            remoteInvariants = {
              kanidmServerEnabled = remoteKanidmEval.config.services.kanidm.server.enable;
              hasIdpVhost = builtins.hasAttr "id.example.com" remoteKanidmEval.config.services.caddy.virtualHosts;
              hasAppVhost = builtins.hasAttr "canary.chobits.example.com" remoteKanidmEval.config.services.caddy.virtualHosts;
              hasLoopbackCertService = builtins.hasAttr "chobits-kanidm-loopback-cert" remoteKanidmEval.config.systemd.services;
              oidcIssuerUrl = remoteKanidmEval.config.services.oauth2-proxy.oidcIssuerUrl;
              localHosts127 = remoteKanidmEval.config.networking.hosts."127.0.0.1";
            };

            defaultJson = pkgs.writeText "stack-default.json" (
              builtins.toJSON defaultEval.config.services.chobits.stack._exportedConfig
            );
            sampleJson = pkgs.writeText "stack-sample.json" (
              builtins.toJSON sampleEval.config.services.chobits.stack._exportedConfig
            );
            remoteJson = pkgs.writeText "stack-remote-kanidm.json" (
              builtins.toJSON remoteKanidmEval.config.services.chobits.stack._exportedConfig
            );
            remoteInvariantsJson = pkgs.writeText "stack-remote-invariants.json" (
              builtins.toJSON remoteInvariants
            );
            assertionsJson = pkgs.writeText "stack-assertions.json" (builtins.toJSON failedAssertions);
            py = pkgs.python3.withPackages (p: [ p.jsonschema ]);
          in
          pkgs.runCommand "check-stack-schema" { } ''
            ${py}/bin/python3 - <<'PY'
            import json
            import sys
            import jsonschema

            with open("${assertionsJson}", "r", encoding="utf-8") as f:
                failed = json.load(f)
            if failed:
                sys.stderr.write(f"Failed NixOS assertions: {failed}\n")
                sys.exit(1)

            with open("${./schema/stack.schema.json}", "r", encoding="utf-8") as f:
                json_schema = json.load(f)

            for path in ("${defaultJson}", "${sampleJson}", "${remoteJson}"):
                with open(path, "r", encoding="utf-8") as f:
                    doc = json.load(f)
                jsonschema.Draft202012Validator(json_schema).validate(doc)

            with open("${remoteInvariantsJson}", "r", encoding="utf-8") as f:
                inv = json.load(f)
            assert inv["kanidmServerEnabled"] is False, inv
            assert inv["hasIdpVhost"] is False, inv
            assert inv["hasAppVhost"] is True, inv
            assert inv["hasLoopbackCertService"] is False, inv
            assert inv["oidcIssuerUrl"] == "https://id.example.com/oauth2/openid/chobits-canary", inv
            assert inv["localHosts127"] == ["canary.chobits.example.com"], inv
            PY
            touch "$out"
          '';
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
