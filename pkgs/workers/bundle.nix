{
  lib,
  buildEnv,
  chobits-workers,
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
  paths = (map lib.hiPrio harnessPackages) ++ [ chobits-workers ];
  pathsToLink = [ "/bin" ];
  passthru = {
    workers = chobits-workers;
    inherit harnessPackages;
  };
  meta = chobits-workers.meta // {
    description = "Chobits Rust worker adapters bundled with default harness CLIs";
  };
}
