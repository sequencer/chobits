# Interactive Claude Code worker

`misaka-worker-claude` starts an interactive Claude Code session on a private Linux PTY.
The worker loads this Mod with `--plugin-dir` for each child. It never uses print mode,
sends keystrokes, or exposes a terminal for attachment.

## Setup

The site supervisor automatically starts `claude@<site>` on the `claude-code`
queue when it finds both `misaka-worker-claude` and `claude`. Managed workers
and automatic discovery are enabled by default.

1. Install Claude Code separately on the site service's `PATH`. The Nix
   `misakas-workers` package provides the wrapper and Mod. Claude Code
   2.1.353 was tested with the Mod hooks and `--restricted`.
2. As the worker OS user, sign in and complete onboarding in the workspaces
   root. Only grant trust if appropriate for every workspace below it.
   Check `claude auth status` in the same environment as the service. The
   worker uses `CLAUDE_CONFIG_DIR` or the account's default `~/.claude` profile.
   Use a dedicated profile outside the site state and workspaces for a shared site.
3. Start or restart the site. The supervisor runs the same startup checks as
   for other managed workers. A failed login check can prevent site startup.

To disable only Claude, add this entry to the site configuration.

```toml
[[site.workers.entries]]
name = "claude"
enabled = false
```

To customize the paths, use `misakas configure --claude-wrapper <path> --claude-bin <path>`
or supply an entry like the following instead. Explicit entries take precedence
over automatic discovery.

```toml
[[site.workers.entries]]
name = "claude"
harness = "claude-code"
wrapper = "misaka-worker-claude"
harness_bin = "/opt/bin/claude"
permission = "read-only"
env = { CLAUDE_CONFIG_DIR = "/var/lib/claude-worker" }
```

For an external worker, set `MISAKAS_CLAUDE_BIN` or `worker.claude.binary` in the worker
JSON file. Otherwise the wrapper looks up `claude` on `PATH`. The standard worker
settings for server URL, token, state directory, concurrency and session pooling apply.

## Permissions

The wrapper uses `--restricted`, `--permission-mode dontAsk`, an explicit tool list,
`--strict-mcp-config` and `--no-chrome`. It passes model and effort hints to the CLI.

| Effective permission | Available tools |
| --- | --- |
| `read-only` | Read, Glob, Grep |
| `workspace-write` | Read tools plus Edit, Write and NotebookEdit. Bash is enabled only with bubblewrap. |
| `full-access` | Read and edit tools plus Bash |

Configure `sandbox.bwrap_bin` for filesystem isolation. The worker makes its private
socket directory and the bundled Mod visible inside that sandbox. If you override
`sandbox.harness_state_dirs`, include the Claude profile so the CLI can persist
credentials and sessions. Choose a profile appropriate for the worker's access level.

## Turn handling

The Mod reports the interactive session ID and polls a private Unix socket.
After the running checkpoint, the worker delivers each prompt once with a random
ticket. The Mod matches the top-level `turn.start`, streams redacted thinking/text
progress (`turn.step`), tool arguments/duration/errors (`tool.call`), subagent and
compaction activity, and token/context usage, and returns only the matching
`turn.complete` answer. The worker emits v1 status events, structured `claude/*`
debug frames, and real usage metrics while keeping raw PTY screen contents and
prompts out of checkpoints and raw frames.

A steer is acknowledged once Claude accepts it. Cancellation retracts an undelivered
prompt or targets the matching native turn and retires the process. The shared pool
retains successful sessions while idle. A cold turn uses `--resume` with the stored ID.
Only a failed startup explicitly reporting that ID missing triggers `session_lost`.

If a turn times out during startup, check the CLI version, login and workspace trust
under the worker account. The worker never answers UI prompts. Failed and cancelled
sessions leave the warm pool.

## Testing

Run from the repository root. The first command uses a stand-in CLI. The second also
runs the real Mod with a disposable profile, a dummy API key and a loopback model server.

```sh
python3 -m unittest discover -s workers -p test_worker_claude.py
MISAKAS_TEST_CLAUDE_BIN="$(command -v claude)" python3 -m unittest discover -s workers -p test_worker_claude.py
```
