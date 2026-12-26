{
  lib,
  rustPlatform,
  git,
  python3,
  zstd,
}:

rustPlatform.buildRustPackage {
  pname = "chobits-workers";
  version = "0.1.0";

  src = lib.fileset.toSource {
    root = ../../workers;
    fileset = lib.fileset.unions [
      ../../workers/Cargo.toml
      ../../workers/Cargo.lock
      ../../workers/crates
    ];
  };

  cargoLock.lockFile = ../../workers/Cargo.lock;

  doCheck = true;
  nativeCheckInputs = [
    git
    python3
    zstd
  ];

  meta = {
    description = "Rust worker adapters for Chobits";
    license = lib.licenses.agpl3Plus;
    platforms = lib.platforms.linux;
  };
}
