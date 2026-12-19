{
  lib,
  rustPlatform,
  pkg-config,
  sqlite,
}:

rustPlatform.buildRustPackage {
  pname = "misakas";
  version = "0.1.0";

  src = lib.fileset.toSource {
    root = ../..;
    fileset = lib.fileset.unions [
      ../../Cargo.toml
      ../../Cargo.lock
      ../../src
      ../../studio/src/lib/harnessFields.json
      ../../sql
    ];
  };

  cargoLock.lockFile = ../../Cargo.lock;

  nativeBuildInputs = [ pkg-config ];
  buildInputs = [ sqlite ];

  # Unit & integration tests run via `cargo test` and NixOS VMs (`checks.<system>.*`).
  doCheck = false;

  meta = {
    description = "Misakas federation agent framework and site server";
    license = lib.licenses.agpl3Plus;
    mainProgram = "misakas";
    platforms = lib.platforms.linux;
  };
}
