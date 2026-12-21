{
  lib,
  stdenvNoCC,
  makeWrapper,
  python3,
}:

stdenvNoCC.mkDerivation {
  pname = "chobits-workers";
  version = "0.1.0";

  src = lib.fileset.toSource {
    root = ../../workers;
    fileset = lib.fileset.unions [
      ../../workers/chobits_worker.py
      ../../workers/chobits-worker-codex
      ../../workers/chobits-worker-agy
      ../../workers/chobits-worker-omp
      ../../workers/test_chobits_worker.py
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
    mkdir -p "$out/lib/chobits" "$out/bin"
    cp chobits_worker.py "$out/lib/chobits/chobits_worker.py"
    for script in chobits-worker-codex chobits-worker-agy chobits-worker-omp; do
      install -m 0755 "$script" "$out/bin/$script"
      substituteInPlace "$out/bin/$script" \
        --replace-fail "#!/usr/bin/env python3" "#!${python3.interpreter}"
      wrapProgram "$out/bin/$script" \
        --prefix PYTHONPATH : "$out/lib/chobits"
    done
    runHook postInstall
  '';

  meta = {
    description = "Python stdlib worker adapters for Chobits";
    license = lib.licenses.agpl3Plus;
    platforms = lib.platforms.linux;
  };
}
