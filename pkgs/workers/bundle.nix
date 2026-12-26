{
  lib,
  buildEnv,
  chobits-workers,
  zstd,
  codex,
  antigravity-cli,
  omp,
  claude-code,
  harnessPackages ? [
    codex
    antigravity-cli
    omp
    claude-code
  ],
}:

buildEnv {
  name = "chobits-worker-package-${chobits-workers.version}";
  paths = (map lib.hiPrio harnessPackages) ++ [
    chobits-workers
    (lib.getBin zstd)
  ];
  pathsToLink = [ "/bin" ];
  passthru = {
    workers = chobits-workers;
    inherit harnessPackages;
  };
  meta = chobits-workers.meta // {
    description = "Chobits Rust worker adapters, chobits-agent, zstd, and default harness CLIs";
  };
}
