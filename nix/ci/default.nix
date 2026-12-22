{
  self,
  inputs,
  lib,
  ...
}:
let
  system = "x86_64-linux";
  packages = self.packages.${system};
  cache = "https://niks3.wuh.xinpian.tech";
  closures = {
    chobits-site-system-closure = packages.site-system-closure;
    chobits-worker-system-closure = packages.worker-system-closure;
  };
in
{
  flake.herculesCI =
    { primaryRepo, ... }:
    {
      onPush.default.outputs.effects = lib.optionalAttrs ((primaryRepo.branch or null) == "master") {
        publish = inputs.origami.lib.mkPublishClosuresEffect {
          inherit cache closures;
          lock = "chobits-closures";
        };
      };
    };

  perSystem =
    { pkgs, ... }:
    {
      checks.closure-publish =
        let
          effectsFor = primaryRepo: (self.herculesCI { inherit primaryRepo; }).onPush.default.outputs.effects;
          inherit (effectsFor { branch = "master"; }) publish;
        in
        assert effectsFor { } == { };
        assert effectsFor { branch = "feature/test"; } == { };
        assert publish.lock == "chobits-closures";
        assert builtins.fromJSON publish.idTokenAudiences == [ cache ];
        assert lib.hasInfix (builtins.unsafeDiscardStringContext (
          builtins.toJSON closures
        )) publish.effectScript;
        assert builtins.elem inputs.origami.packages.${system}.publish-closures publish.nativeBuildInputs;
        pkgs.runCommand "chobits-closure-publish-check" { } ''
          touch "$out"
        '';
    };
}
