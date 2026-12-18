final: _prev: {
  misakas = final.callPackage ../pkgs/misakas/package.nix { };
  misakas-studio = final.callPackage ../pkgs/studio/package.nix { };
  misakas-workers = final.callPackage ../pkgs/workers/package.nix { };
  misakactl = final.python3Packages.callPackage ../pkgs/misakactl/package.nix { };
}
