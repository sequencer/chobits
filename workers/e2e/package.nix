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
runCommand "chobits-python-workers-e2e"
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
    };
  }
  ''
    pytest -v -p no:cacheprovider ${src}
    touch "$out"
  ''
