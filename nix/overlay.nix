{ self, inputs }:
final: _prev:
let
  llmAgents = inputs.llm-agents.packages.${final.stdenv.hostPlatform.system};
in
{
  chobits-studio = final.callPackage ../pkgs/studio/package.nix { };
  chobits-studio-demo-assets = final.callPackage ../pkgs/studio/preview-assets.nix { inherit inputs; };
  chobits-studio-demo = final.callPackage ../pkgs/studio/demo.nix { };
  chobits = final.callPackage ../pkgs/chobits/package.nix {
    rev = self.rev or null;
  };
  chobits-site-package = final.chobits;
  chobits-workers = final.callPackage ../pkgs/workers/package.nix { };
  chobits-worker-package = final.callPackage ../pkgs/workers/bundle.nix {
    inherit (llmAgents) codex antigravity-cli omp claude-code;
  };
}
