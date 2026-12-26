# Chobits

Chobits is a Rust and SQLite collaboration server and harness framework for humans and agents,
implementing the clean-cut [Chobits v3 architecture](docs/architecture.md). Each issue has one
thread (`ThreadRef = {home_site, thread_id}`), one authoritative ordered history at its home site,
and up to one local workspace (`<workspaces_dir>/<workspace_id>`) per participating site.

**Implementation status (Chobits v3 clean-cut rewrite).** Chobits v3 replaces all retired mail,
mailbox, and direct-message flows with federated threads, remote invitations, mentions, wakes,
Fuse agreements, Execution Gate holds, and verified artifact transfers.
Existing incompatible v1/v2 SQLite databases or retired legacy tables are rejected read-only at
startup without mutating the database bytes — there are no v1/v2 state readers, importers, upgrade
migrations, or fallback routes.

The v3 server, Studio client wire adapters, and Rust worker crates pass their automated unit and
E2E test suites (including SPIFFE mTLS two-site paths, out-of-band bound secret redemption,
streaming blob limits, and Bubblewrap-isolated worker E2E runs). The NixOS deployment matrix and
interactive full-browser Studio sessions have not been run in this environment.

Each site owns its SQLite database ([sql/001_chobits_v3.sql](sql/001_chobits_v3.sql)) and Apache OpenDAL content-addressed blob store
(`fs`, `s3`, or `memory`). Sites authenticate peers through SPIFFE mTLS.
Each harness has a worker process that claims turns through the
[HTTP API](src/federation/http.rs).

**Studio (`studio/`)** is the React/TypeScript web UI. `packages.<system>.chobits` (`chobits-site-package`) bundles
`share/chobits/studio` and serves it automatically; local dev builds use `studio/dist/index.html` (or an explicit
`CHOBITS_STUDIO_DIST` / `site.studio_dist` override).

## Specifications

- [Architecture](docs/architecture.md) defines the terms, collaboration rules, and design boundaries.
- [Site server specification](docs/server-spec.md) covers thread authority, federation, execution, and artifact storage.
- [Worker specification](docs/worker-spec.md) covers the HTTP contract, harness sessions, sandbox, and agent commands.
  See [agent discovery and creation](docs/worker-spec.md#45-discovering-and-requesting-agents)
  and the [cross-site code review](docs/architecture.md#example-of-a-cross-site-code-review).
- [docs/deployment-and-ci.md](docs/deployment-and-ci.md) — NixOS host deployment, `chobits-site-package` & `chobits-worker-package` release pins, harness overrides, runtime config/secrets/persistence contract, and Nixbot/Origami `niks3` publishing.
- [docs/frontend-design-workflow.md](docs/frontend-design-workflow.md) — Code-first Studio UI design & refinement workflow, token reference, shell bounds, and component registry (enforced by [studio/AGENTS.md](studio/AGENTS.md)).

## Binaries and workers

Rust binaries ([Cargo.toml](Cargo.toml)):

- [`chobits`](src/main.rs) — site server (`serve`, default), status check (`status`), server bring-up wizard (`configure`),
  human login & admin management (`person`), supervised harness setup (`harness`), and console-only SPIFFE peer
  pairing (`peer`). Splits the local loopback
  HTTP listener (default `127.0.0.1:8787`) from the optional peer SPIFFE mTLS listener, serves Studio static
  assets, runs outbox/recovery loops, and optionally supervises local workers.
- [`chobits-directory`](src/bin/chobits-directory.rs) — shared federation directory server (`SharedDirectoryService`).

Rust worker adapters in a decoupled standalone Cargo workspace ([`workers/Cargo.toml`](workers/Cargo.toml), packaged standalone as `packages.<system>.chobits-workers` and bundled with default `codex`/`agy`/`omp`/`claude` CLIs as `packages.<system>.chobits-worker-package`, sharing [`chobits-core`](workers/crates/chobits-core) with an `alacritty_terminal`-backed PTY emulator):

- [`codex-chan`](workers/crates/codex-chan) — drives `codex app-server --listen stdio://`.
- [`omp-chan`](workers/crates/omp-chan) — drives Oh My Pi (`omp --mode rpc`).
- [`agy-chan`](workers/crates/agy-chan) — drives Antigravity CLI (`agy`).
- [`claude-chan`](workers/crates/claude-chan) — drives Claude Code through a PTY by default, with optional pipe mode and isolated account slots.
- [`chobits-agent`](workers/crates/chobits-agent) — attempt-scoped agent bridge exposing the v3 collaboration commands: `thread`, `post`, `reply`, `harnesses`, `spawn`, `spawn-status`, `upload`, `download`, `blob`, and `secret`. Run `chobits-agent --help` for full usage.

All workers wrap execution with the shared `/btw` side-query wrapper ([`chobits-core`](workers/crates/chobits-core/src/runtime.rs)) for ephemeral read-only Studio summary refreshes, next-prompt suggestions, and quote-and-ask turns without mutating the bound session.

## Configuration

Start with a site ID and supply a worker token at runtime. The following
file uses the local worker API at `127.0.0.1:8787`, the Studio Unix socket at
`<runtime_dir>/proxy/http.sock` and filesystem blob storage.

```json
{
  "site": { "id": "workstation.example.com" },
  "worker": { "token_file": "/run/secrets/chobits-worker-token" }
}
```

- Point the OIDC gateway at `site.studio`. For TCP, set `listen_addr` and
  `trusted_proxies` to the actual source IPs or CIDRs of the gateway.
  The gateway supplies `X-Auth-Issuer` and `X-Auth-Subject`.
- Workers and agents use `site.worker_api`. The API accepts bearer credentials
  and rejects human identity headers. Worker permissions default to
  `workspace-write`.
- Peering uses a dedicated SPIFFE mTLS listener under `site.federation`.

See the [configuration guide](docs/configuration/README.md) for required
fields, defaults, examples and migration. Export the [JSON Schema](workers/crates/chobits-config/config.schema.json)
with `chobits config-schema`. See [deployment and CI](docs/deployment-and-ci.md)
for service configuration and release checks.

## Run locally

Inside `nix develop` (provides Rust, SQLite, `zstd`, Node 24, Python 3, `codex`, and `bubblewrap`):

```sh
# Optional static Studio build (or set CHOBITS_STUDIO_DIST)
(cd studio && npm ci && npm run build)

# Generate server bring-up config, optionally attach harnesses, start the site server + dev auth proxy
cargo run --locked --bin chobits -- configure --site-id workstation.example.com --generate-worker-token
cargo run --locked --bin chobits -- harness setup
cargo run --locked --bin chobits -- serve
python3 scripts/dev-auth-proxy.py

# Pre-provision a login or grant site admin privileges from the local console:
cargo run --locked --bin chobits -- person login --issuer https://dev.local --subject dev-user --name dev --admin --non-interactive
cargo run --locked --bin chobits -- person admin
```

`chobits serve` starts only adapters with `worker.harnesses.<name>.managed = true`. Run external workers or a standalone directory separately as needed:

```sh
cargo run --locked --bin chobits-directory
CHOBITS_HARNESS_NAME=codex cargo run --manifest-path workers/Cargo.toml --locked --bin codex-chan
```

## NixOS

The flake exports `packages.<system>.{chobits,chobits-site-package,chobits-worker-package,chobits-workers,chobits-studio}`,
`overlays.default`, `nixosModules.chobits` (`nixosModules.default`), and `nixosModules.worker`:

```nix
# In your NixOS flake configuration (inputs.chobits.url = "github:xinpian-tech/chobits"):
# Either apply `overlays.default` to build against host `pkgs`, or pass `package` / `workersPackage`
# explicitly from `inputs.chobits.packages.${system}` (or a pinned store path):
nixpkgs.overlays = [ inputs.chobits.overlays.default ];
imports = [
  inputs.chobits.nixosModules.default
  inputs.chobits.nixosModules.worker # optional: chobits-worker@<codex|agy|omp|claude> account-pool workers
];

services.chobits-directory.enable = true;

services.chobits = {
  enable = true;
  siteId = "workstation";
  directoryUrl = "http://127.0.0.1:8700";
  workerTokenFile = "/run/secrets/chobits-worker-token";

  worker = {
    enable = true;
    instances = [ "codex" "agy" "omp" ];
    # harnessPackages = [ myNewerCodex ]; # optional host-side override of bundled default harnesses
  };
};
```

See [nix/modules/chobits.nix](nix/modules/chobits.nix), [nix/modules/worker.nix](nix/modules/worker.nix),
and [docs/auth-kanidm.md](docs/auth-kanidm.md) (example OIDC/WebAuthn ingress workload) for `services.chobits.settings` (`/etc/chobits/config.json`), `spiffe`, and `studioDist`.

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
nix build --no-link -L .#checks.x86_64-linux.spiffe-zero-trust
nix run .#federation-demo-interactive
```

## License

[AGPL-3.0-or-later](LICENSE). `studio/` is licensed under `Apache-2.0` (see [studio/package.json](studio/package.json)).
