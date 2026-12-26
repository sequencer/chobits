{
  lib,
  runCommand,
  chobits,
  chobits-workers,
  git,
  python3Packages,
}:

let
  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.fileFilter (file: file.hasExt "py") ./.;
  };
in
runCommand "chobits-workers-e2e"
  {
    nativeBuildInputs = [
      chobits
      chobits-workers
      git
      python3Packages.pytest
    ];
    env = {
      CHOBITS_BIN = "${chobits}/bin/chobits";
      CHOBITS_WORKERS_BIN_DIR = "${chobits-workers}/bin";
      # The Nix build sandbox provides outer isolation where nested bwrap is unavailable;
      # real bwrap isolation is exercised by the NixOS VM tests and host pytest runs.
      CHOBITS_OUTER_ISOLATION = "1";
    };
  }
  ''
    pytest -v -p no:cacheprovider ${src}
    touch "$out"
  ''
