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

  npmDepsHash = "sha256-eZt1g1S9UrZPegrGcuFowK2DwVnYrZV3rlZIvcWSIyQ=";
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
