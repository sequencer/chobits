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
      ../../studio/eslint.config.mjs
      ../../studio/public
      ../../studio/src
    ];
  };

  npmDepsHash = "sha256-1E7XumVXc1N/NNYylwUCGH1cSJc/2zYqyK52i/i0pcc=";
  npmBuildScript = "build";

  doCheck = true;
  checkPhase = ''
    runHook preCheck
    npm run lint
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
