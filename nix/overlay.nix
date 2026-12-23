final: _prev: {
  chobits = final.callPackage ../pkgs/chobits/package.nix { };
  chobits-studio = final.callPackage ../pkgs/studio/package.nix { };
  chobits-studio-demo = final.callPackage ../pkgs/studio/demo.nix { };
  chobits-workers = final.callPackage ../pkgs/workers/package.nix { };
}
