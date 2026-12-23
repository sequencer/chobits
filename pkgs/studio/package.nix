{
  lib,
  buildNpmPackage,
  nodejs_24,
}:

buildNpmPackage {
  pname = "chobits-studio";
  version = "0.1.0";
  nodejs = nodejs_24;

  src = lib.fileset.toSource {
    root = ../../studio;
    fileset = lib.fileset.unions [
      ../../studio/package.json
      ../../studio/package-lock.json
      ../../studio/index.html
      ../../studio/tsconfig.json
      ../../studio/vite.config.ts
      ../../studio/src
    ];
  };

  npmDepsHash = "sha256-p9YcPUc9UPj7S3sDoxVZ5eVc3PsgOwYS+RDD0Oe0anc=";
  npmBuildScript = "build";

  doCheck = true;
  checkPhase = ''
    runHook preCheck
    npm test
    runHook postCheck
  '';

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/share/chobits"
    cp -r dist "$out/share/chobits/studio"
    runHook postInstall
  '';

  meta = {
    description = "Chobits Studio web frontend";
    license = lib.licenses.agpl3Plus;
    platforms = lib.platforms.all;
  };
}
