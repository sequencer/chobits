{
  lib,
  rustPlatform,
  runCommand,
  makeBinaryWrapper,
  pkg-config,
  sqlite,
  git,
  chobits-studio,
  withStudio ? true,
  rev ? null,
}:

let
  unwrapped = rustPlatform.buildRustPackage (
    {
      pname = "chobits-unwrapped";
      version = "0.1.0";

      src = lib.fileset.toSource {
        root = ../..;
        fileset = lib.fileset.unions [
          ../../Cargo.toml
          ../../Cargo.lock
          ../../src
          ../../crates
          ../../preview-plugins
          ../../studio/src/lib/harnessFields.json
          ../../workers/crates/chobits-config
          ../../sql
          ../../tests
          ../../docs/configuration/examples
        ];
      };

      cargoLock.lockFile = ../../Cargo.lock;

      nativeBuildInputs = [ pkg-config ];
      buildInputs = [ sqlite ];

      cargoBuildFlags = [ "--workspace" "--bins" ];
      cargoTestFlags = [ "--workspace" ];
      doCheck = true;
      preCheck = "bash ${../../scripts/check-site-dependencies.sh}";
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
  );
in
if !withStudio then
  unwrapped
else
  runCommand "chobits-${unwrapped.version}"
    {
      pname = "chobits";
      inherit (unwrapped) version meta;
      nativeBuildInputs = [ makeBinaryWrapper ];
      passthru = {
        inherit unwrapped;
        studio = chobits-studio;
      };
    }
    ''
      mkdir -p "$out/bin"
      ln -s "${chobits-studio}/share" "$out/share"
      for bin in "${unwrapped}"/bin/*; do
        name="$(basename "$bin")"
        if [ "$name" = "chobits" ]; then
          makeWrapper "$bin" "$out/bin/chobits" \
            --set-default CHOBITS_STUDIO_DIST "$out/share/chobits/studio"
        else
          ln -s "$bin" "$out/bin/$name"
        fi
      done
    ''
