final: _prev: {
  chobits = final.callPackage ../pkgs/chobits/package.nix { };
  chobits-studio = final.callPackage ../pkgs/studio/package.nix { };
  chobits-workers = final.callPackage ../pkgs/workers/package.nix { };
}
