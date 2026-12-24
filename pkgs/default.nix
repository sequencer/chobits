{
  pkgs,
  llmAgents,
  rev ? null,
}:
let
  chobits-studio = pkgs.callPackage ./studio/package.nix { };
  chobits-studio-demo = pkgs.callPackage ./studio/demo.nix { };
  chobits = pkgs.callPackage ./chobits/package.nix {
    inherit chobits-studio rev;
  };
  chobits-workers = pkgs.callPackage ./workers/package.nix { };
  chobits-worker-package = pkgs.callPackage ./workers/bundle.nix {
    inherit chobits-workers;
    inherit (llmAgents) codex antigravity-cli omp claude-code;
  };
in
{
  inherit
    chobits
    chobits-studio
    chobits-studio-demo
    chobits-workers
    chobits-worker-package
    ;
  chobits-site-package = chobits;
}
