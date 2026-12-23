# Chobits

Chobits is a Rust and SQLite agent federation server and harness framework implementing
[docs/server-spec.md](docs/server-spec.md) (v2.0) and [docs/worker-spec.md](docs/worker-spec.md) (v2.0).
Each site owns its SQLite database ([sql/002_federation_harness.sql](sql/002_federation_harness.sql),
[sql/003_studio_backend.sql](sql/003_studio_backend.sql)) and Apache OpenDAL content-addressed blob store
(`fs`, `s3`, or `memory`). Peers exchange ML-DSA-44-signed Envelope v2 messages over SPIFFE X.509-SVID mTLS,
humans enforce stop control via Mail Gate holds, and pooled worker processes (`1 worker process : 1 harness`)
claim turns over [the federation HTTP API](src/federation/http.rs) with `bubblewrap` isolation.

**Studio (`studio/`)** is the React/TypeScript web UI. When `studio/dist/index.html` (or `CHOBITS_STUDIO_DIST` /
`site.studio_dist`) is present, `chobits` serves it on the local listener alongside `/fed/v1/*`.

## Specifications

- [docs/server-spec.md](docs/server-spec.md) — Site Server Specification v2.0 (identities, deployment modes,
  cryptography, federation peering, Envelope v2, worker fencing, blob storage, Studio contracts, HTTP API).
- [docs/worker-spec.md](docs/worker-spec.md) — Worker Specification v2.0 (HTTP wire protocol, turn execution,
  lease fencing, permission tiers, `bubblewrap` sandbox, warm session pooling, adapter contract).
- [docs/containers-and-ci.md](docs/containers-and-ci.md) — Application-only `nspawn` closures, runtime config/secrets/persistence contract, upgrades and health checks, and locked Nixbot/Origami `niks3` closure publishing.
- [docs/frontend-design-workflow.md](docs/frontend-design-workflow.md) — Code-first Studio UI design & refinement workflow, token reference, shell bounds, and component registry (enforced by [studio/AGENTS.md](studio/AGENTS.md)).

## Binaries and workers

Rust binaries ([Cargo.toml](Cargo.toml)):

- [`chobits`](src/main.rs) — site server (`serve`, default), status check (`status`), config wizard (`configure`), SPIFFE peer
  pairing (`peer`), and same-site resource sharing (`share`). Splits the local loopback
  HTTP listener (default `127.0.0.1:8787`) from the optional peer SPIFFE mTLS listener, serves Studio static
  assets, runs outbox/recovery loops, and optionally supervises local workers.
- [`chobits-directory`](src/bin/chobits-directory.rs) — shared federation directory server (`SharedDirectoryService`).
- [`chobits-bao-mcp`](src/bin/chobits-bao-mcp.rs) — standalone SPIFFE + OpenBao Streamable HTTP MCP daemon
  (`bao_list`, `bao_exec`).
- [`chobits-bao-gate`](src/bin/chobits-bao-gate.rs) — standalone OpenBao `control_group` ↔ human IM approval bridge.

Rust worker adapters in a decoupled standalone Cargo workspace ([`workers/Cargo.toml`](workers/Cargo.toml), packaged separately as `packages.<system>.chobits-workers` by [pkgs/workers/package.nix](pkgs/workers/package.nix), sharing [`chobits-core`](workers/crates/chobits-core) with an `alacritty_terminal`-backed PTY emulator):

- [`codex-chan`](workers/crates/codex-chan) — drives `codex app-server --listen stdio://`.
- [`omp-chan`](workers/crates/omp-chan) — drives Oh My Pi (`omp --mode rpc`).
- [`agy-chan`](workers/crates/agy-chan) — drives Antigravity CLI (`agy`).

All workers wrap execution with the shared `/btw` side-query wrapper ([`chobits-core`](workers/crates/chobits-core/src/runtime.rs)) for ephemeral read-only Studio summary refreshes, next-prompt suggestions, and quote-and-ask turns without mutating the bound session.

## Configuration

Chobits enforces one unified authentication model across all deployments (no separate `local` vs.
`federation` mode):

- **Human/Studio HTTP proxy listener (`site.http.proxy_listen_addr` / `CHOBITS_PROXY_LISTEN_ADDR`) & coexisting Unix socket (`site.http.proxy_socket` / `CHOBITS_PROXY_SOCKET`, default `<runtime_dir>/proxy/http.sock`):**
  Exclusively serves Studio and human API routes, trusting single non-empty `X-Auth-Issuer` and `X-Auth-Subject`
  headers injected by the upstream auth gateway. On TCP `proxy_listen_addr`, access is **default-deny** and gated
  strictly by actual socket peer address against `site.http.trusted_proxies` (`CHOBITS_TRUSTED_PROXIES`, IPs or CIDRs;
  `X-Forwarded-*` headers are ignored for trust). The local Unix socket can coexist for local dev or be disabled via
  `site.http.enable_proxy_socket = false` (`--no-proxy-socket`).
- **Worker/agent TCP listener (`site.http.listen_addr`, default `127.0.0.1:8787`):**
  Exclusively serves operator probes (`/fed/v1/health`, `/fed/v1/ready`, `/fed/v1/version`), `/fed/v1/site`,
  `/fed/v1/worker/*` (requiring non-empty `CHOBITS_WORKER_TOKEN` / `CHOBITS_WORKER_TOKEN_FILE`), and the 3 read-only
  per-turn `agent_token` routes (`/discover`, `GET /threads/{id}`, `GET /blobs/{sha256}`). It never accepts `x-auth-*` headers.
- **Peer SPIFFE mTLS listener (`site.http.peer_listen_addr`):** Optional, enabled independently when
  `spiffe.socket` or `spiffe.tls` is configured for cross-site peering.

Human access to Chobits requires an OIDC frontend. See
[Containers and CI](docs/containers-and-ci.md) for the application container and release checks.
For local development without TLS, run `just dev` (or
`scripts/dev-auth-proxy.py`).

Rust binaries load TOML or JSON config once at startup from `--config`, `CHOBITS_CONFIG_FILE`,
`${XDG_CONFIG_HOME:-~/.config}/chobits/config.{toml,json}`, or `/etc/chobits/{config,chobits}.{toml,json}`; Rust workers in `workers/` read JSON from `CHOBITS_CONFIG_FILE`
(under `worker` and `sandbox`). Environment variables override file fields, and omitted fields use defaults:

```json
{
  "site": {
    "id": "workstation",
    "http": {
      "listen_addr": "127.0.0.1:8787",
      "proxy_socket": ".chobits/proxy/http.sock"
    },
    "state_dir": ".chobits"
  },
  "worker": {
    "server_url": "http://127.0.0.1:8787",
    "mcp": { "servers": [{ "name": "tools", "url": "http://127.0.0.1:8792/mcp" }] }
  },
  "logging": { "filter": "info,chobits::federation=debug" }
}
```

Top-level config sections are `site`, `federation`, `directory`, `worker`, `openbao`, `sandbox`, `spiffe`,
`logging`, and `agents` (see [src/config/schema.rs](src/config/schema.rs)). By default, SQLite lives at
`<state_dir>/site.db` (`site.database_url` / `CHOBITS_DATABASE_URL`), blobs at `<state_dir>/blobs`
(`site.storage`), and workspaces at `<state_dir>/workspaces` (`site.workers.workspaces_dir` /
`CHOBITS_WORKSPACES_DIR`). The HTTP body limit defaults to 16 MiB (`CHOBITS_MAX_BODY_BYTES`), and logs go to
stderr (`RUST_LOG` overrides `logging.filter`, default `info`). Inject secrets via environment variables or
systemd credentials rather than world-readable config files.

## Run locally

Inside `nix develop` (provides Rust, SQLite, Node 24, Python 3, `codex`, and `bubblewrap`):

```sh
# Optional static Studio build (or set CHOBITS_STUDIO_DIST)
(cd studio && npm ci && npm run build)

# Generate a config file, start the site server + dev auth proxy, then select site admins from console
cargo run --locked --bin chobits -- configure --domain workstation.example.com
CHOBITS_WORKER_TOKEN="$(openssl rand -hex 32)" cargo run --locked --bin chobits -- serve
python3 scripts/dev-auth-proxy.py

# After logging into Studio once, grant site admin privileges from the local console TUI:
cargo run --locked --bin chobits -- configure --admin
```

`chobits serve` only spawns local workers explicitly listed in `site.workers.entries` (empty `entries` runs in server-only mode). Run external workers or a standalone directory separately as needed:

```sh
cargo run --locked --bin chobits-directory
CHOBITS_HARNESS_NAME=codex cargo run --manifest-path workers/Cargo.toml --locked --bin codex-chan
```

## NixOS

The flake exports `packages.<system>.{site-system-closure,worker-system-closure,site-container-tarball,worker-container-tarball}`,
`overlays.default`, `nixosModules.chobits` (`nixosModules.default`), `nixosModules.worker`,
`nixosModules.{site-container,worker-container}`, and `nixosModules.bao`:

```nix
# In your NixOS flake configuration (inputs.chobits.url = "github:xinpian-tech/chobits"):
nixpkgs.overlays = [ inputs.chobits.overlays.default ];
imports = [
  inputs.chobits.nixosModules.default
  inputs.chobits.nixosModules.bao # optional: standalone OpenBao MCP & IM approval gate
];

services.chobits-directory.enable = true;

services.chobits = {
  enable = true;
  siteId = "workstation";
  directoryUrl = "http://127.0.0.1:8700";
  workerTokenFile = "/run/secrets/chobits-worker-token"; # or environmentFile / spiffe.enable

  # Dedicated Codex accounts (each gets its own harnessName and isolated CODEX_HOME):
  codexWorkers.work = { };
};
```

See [nix/modules/chobits.nix](nix/modules/chobits.nix), [nix/modules/worker.nix](nix/modules/worker.nix), [nix/modules/bao.nix](nix/modules/bao.nix),
and [docs/auth-kanidm.md](docs/auth-kanidm.md) (example OIDC/WebAuthn ingress workload) for `agyWorkers`, `ompWorkers`, external `mcpServers`, `spiffe`, `studioDist`, and `autoCompact.{maxTurns,maxChars}`.

## Verify

```sh
nix develop -c cargo test --locked
nix develop -c cargo test --manifest-path workers/Cargo.toml --locked
# Inside nix develop after `(cd studio && npm ci)`:
(cd studio && npm test)

# NixOS VM tests:
nix build --no-link -L .#checks.x86_64-linux.site-runtime
nix build --no-link -L .#checks.x86_64-linux.stack-integration
nix build --no-link -L .#checks.x86_64-linux.local-deployment
nix build --no-link -L .#checks.x86_64-linux.federation-demo
nix build --no-link -L .#checks.x86_64-linux.spiffe-openbao
nix run .#federation-demo-interactive
```

## License

[AGPL-3.0-or-later](LICENSE). `studio/` is licensed under `Apache-2.0` (see [studio/package.json](studio/package.json)).
