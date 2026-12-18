{
  lib,
  buildNpmPackage,
  nodejs_24,
}:

buildNpmPackage {
  pname = "misakas-studio";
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

  npmDepsHash = "sha256-yyYyud69vrklRPaYhlctWQuei+3jClSP+xuHfic44mQ=";
  npmBuildScript = "build";

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/share/misakas"
    cp -r dist "$out/share/misakas/studio"
    runHook postInstall
  '';

  meta = {
    description = "Misakas Studio web frontend";
    license = lib.licenses.agpl3Plus;
    platforms = lib.platforms.all;
  };
}
