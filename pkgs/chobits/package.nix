{
  lib,
  rustPlatform,
  pkg-config,
  sqlite,
  git,
  rev ? null,
}:

rustPlatform.buildRustPackage (
  {
    pname = "chobits";
    version = "0.1.0";

    src = lib.fileset.toSource {
      root = ../..;
      fileset = lib.fileset.unions [
        ../../Cargo.toml
        ../../Cargo.lock
        ../../src
        ../../sql
        ../../tests
      ];
    };

    cargoLock.lockFile = ../../Cargo.lock;

    nativeBuildInputs = [ pkg-config ];
    buildInputs = [ sqlite ];

    doCheck = true;
    nativeCheckInputs = [ git ];

    meta = {
      description = "Chobits federation agent framework and site server";
      license = lib.licenses.agpl3Plus;
      mainProgram = "chobits";
      platforms = lib.platforms.linux;
    };
  }
  // lib.optionalAttrs (rev != null) {
    env.CHOBITS_BUILD_REV = rev;
  }
)
