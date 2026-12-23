{
  lib,
  buildNpmPackage,
  nodejs_24,
  baseUrl ? "/",
}:

buildNpmPackage {
  pname = "chobits-studio-demo";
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
  npmBuildScript = "build:demo";

  env.VITE_BASE_URL = baseUrl;

  # Unit & SSR tests run in `chobits-studio` (`doCheck = true`); skip duplicate Vitest pass here.
  doCheck = false;

  installPhase = ''
    runHook preInstall
    mkdir -p "$out"
    cp -r dist-demo/. "$out/"
    runHook postInstall
  '';

  meta = {
    description = "Pure static Chobits Studio product showcase and interactive browser sandbox";
    license = lib.licenses.asl20;
    platforms = lib.platforms.all;
  };
}
