{
  lib,
  stdenvNoCC,
  makeWrapper,
  python3,
}:

stdenvNoCC.mkDerivation {
  pname = "misakas-workers";
  version = "0.1.0";

  src = lib.fileset.toSource {
    root = ../../workers;
    fileset = lib.fileset.unions [
      ../../workers/misaka_worker.py
      ../../workers/misaka-worker-codex
      ../../workers/misaka-worker-agy
      ../../workers/misaka-worker-omp
      ../../workers/test_misaka_worker.py
      ../../workers/test_worker_codex.py
      ../../workers/test_worker_agy.py
      ../../workers/test_worker_omp.py
    ];
  };

  nativeBuildInputs = [ makeWrapper ];
  buildInputs = [ python3 ];

  doCheck = true;
  checkPhase = ''
    runHook preCheck
    substituteInPlace test_worker_agy.py test_worker_codex.py \
      --replace-fail "#!/usr/bin/env python3" "#!${python3.interpreter}"
    PYTHONPATH=. ${python3.interpreter} -m unittest discover -s . -v
    runHook postCheck
  '';

  installPhase = ''
    runHook preInstall
    mkdir -p "$out/lib/misakas" "$out/bin"
    cp misaka_worker.py "$out/lib/misakas/misaka_worker.py"
    for script in misaka-worker-codex misaka-worker-agy misaka-worker-omp; do
      install -m 0755 "$script" "$out/bin/$script"
      substituteInPlace "$out/bin/$script" \
        --replace-fail "#!/usr/bin/env python3" "#!${python3.interpreter}"
      wrapProgram "$out/bin/$script" \
        --prefix PYTHONPATH : "$out/lib/misakas"
    done
    runHook postInstall
  '';

  meta = {
    description = "Python stdlib worker adapters for Misakas";
    license = lib.licenses.agpl3Plus;
    platforms = lib.platforms.linux;
  };
}
