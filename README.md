# Misakas

Misakas is a Rust and PostgreSQL agent federation server implementing [docs/harness-design.md](docs/harness-design.md).
Each site owns its own PostgreSQL database (`fed_*` in
[sql/002_federation_harness.sql](sql/002_federation_harness.sql)); peers exchange ML-DSA-44-signed envelopes over HTTP,
humans control execution via stop-control gates, and worker adapters claim turns over
[the federation HTTP API](src/federation/http.rs) instead of touching SQL.

**Studio (`studio/`)** is the frontend codebase being adapted onto `/fed/v1/*`; when present, `misakas` serves static
assets from `studio/dist` (or `MISAKAS_STUDIO_DIST`) alongside `/fed/v1/*`.

- [`misakas`](src/main.rs) — site HTTP server (`/fed/v1/*`, optional static `studio/dist`), outbox dispatcher, lease sweeper.
- [`misaka-codex`](src/bin/misaka-codex.rs) — worker polling HTTP and running `codex app-server --listen stdio://`.
- [`misaka-meka`](src/bin/misaka-meka.rs) — worker polling HTTP and driving Meka's `/v1/sessions` API.
- [`misaka-directory`](src/bin/misaka-directory.rs) — shared resource directory server (`SharedDirectoryService`).
- [`misaka-bao-mcp`](src/bin/misaka-bao-mcp.rs) — standalone SPIFFE + OpenBao Streamable HTTP MCP daemon (`bao_list`, `bao_exec`).
- [`misaka-bao-gate`](src/bin/misaka-bao-gate.rs) — standalone OpenBao `control_group` ↔ human IM approval bridge.

## Configuration

All six Misakas binaries load settings once at startup. Point `MISAKAS_CONFIG_FILE` to a
JSON file. For example, run `MISAKAS_CONFIG_FILE=./site.json misakas` with this configuration:

```json
{
  "site": {
    "id": "workstation",
    "database_url": "host=/run/postgresql dbname=misakas",
    "http": { "listen_addr": "127.0.0.1:8787", "max_body_bytes": 16777216 },
    "compaction": { "max_turns": 20 }
  },
  "worker": {
    "server_url": "http://127.0.0.1:8787",
    "mcp": { "servers": [{ "name": "tools", "url": "http://127.0.0.1:8792/mcp" }] }
  },
  "logging": { "filter": "info,misakas::federation=debug" }
}
```

The top-level sections are `site`, `directory`, `worker`, `spiffe`, `sandbox`, `openbao`, and
`logging`. Environment variables override individual fields, and omitted fields use the service
defaults. The site HTTP request body limit defaults to 16 MiB and can also be set with
`MISAKAS_MAX_BODY_BYTES`. Logs go to stderr. `RUST_LOG` overrides `logging.filter`, which
defaults to `info`. The [configuration schema and environment mappings](src/config/schema.rs)
list the available fields. Use environment or systemd credential injection for secrets when
child processes can read the configuration file.

## NixOS

The flake exports `nixosModules.misakas` (`nixosModules.default`) and `nixosModules.bao`:

```nix
# In your NixOS flake configuration (inputs.misakas.url = "github:xinpian-tech/misakas"):
imports = [
  inputs.misakas.nixosModules.default
  inputs.misakas.nixosModules.bao # optional: standalone OpenBao MCP & IM approval gate
];

services.misaka-directory.enable = true;

services.misakas = {
  enable = true;
  siteId = "workstation";
  directoryUrl = "http://127.0.0.1:8700";
  workerTokenFile = "/run/secrets/misakas-worker-token"; # or environmentFile / spiffe.enable

  # Dedicated Codex accounts (each gets its own harnessName and isolated CODEX_HOME):
  codexWorkers.work = { };
  codexWorkers.personal = { };
};
```

For multi-host federation, `mekaWorker`, external `mcpServers`, `spiffe`, and `autoCompact.{maxTurns,maxChars}`, see all
options in [nix/module.nix](nix/module.nix) and [nix/bao-module.nix](nix/bao-module.nix).

## Run locally

Inside `nix develop` (provides Rust, PostgreSQL 16, Node 24, `codex`, and `bubblewrap`):

```sh
# 1. Start a local PostgreSQL 16 cluster once
export PGDATA="$PWD/.misakas/postgres"
export PGHOST="$PWD/.misakas/pgsocket"
mkdir -p -m 700 "$PGHOST"
initdb -D "$PGDATA" --auth-local=peer --auth-host=reject
pg_ctl -D "$PGDATA" -l "$PGDATA/server.log" -o "-k '$PGHOST' -c listen_addresses=''" start
createdb misakas

# 2. Run directory, site server, and a dedicated Codex worker in separate shells
cargo run --locked --bin misaka-directory

MISAKAS_DATABASE_URL="host='$PGHOST' dbname=misakas" \
MISAKAS_SITE_ID=workstation \
MISAKAS_DIRECTORY_URL=http://127.0.0.1:8700 \
MISAKAS_WORKER_TOKEN=dev-token \
cargo run --locked --bin misakas

# Run `CODEX_HOME="$PWD/.misakas/codex-work" codex login` once before starting the worker
CODEX_HOME="$PWD/.misakas/codex-work" \
MISAKAS_HARNESS_NAME=codex-work \
MISAKAS_WORKER_ID=codex-work-local \
MISAKAS_WORKER_TOKEN=dev-token \
cargo run --locked --bin misaka-codex
```

Optional static Studio build: `(cd studio && npm ci && npm run build)` (or set `MISAKAS_STUDIO_DIST`). Compaction
checkpoints live in `fed_compactions` (triggered via `/compact [instructions]`,
`POST /fed/v1/conversations/{address}/compact`, or `MISAKAS_AUTO_COMPACT_MAX_{TURNS,CHARS}`).

## Verify

```sh
nix develop -c cargo test --locked
# Inside nix develop after `(cd studio && npm ci)`:
(cd studio && npm test)

# NixOS VM tests:
nix build --no-link -L .#checks.x86_64-linux.local-deployment
nix build --no-link -L .#checks.x86_64-linux.federation-demo
nix build --no-link -L .#checks.x86_64-linux.spiffe-openbao
nix run .#federation-demo-interactive
```

## License

[AGPL-3.0-or-later](LICENSE). See [studio/IMPORT.md](studio/IMPORT.md) and
[studio/THIRD-PARTY.md](studio/THIRD-PARTY.md).
