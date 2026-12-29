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

The [test suites](#verify) cover the v3 server, Studio wire adapters, and Rust workers,
including SPIFFE mTLS between sites, bound secret redemption, streaming blob limits,
and Bubblewrap-isolated worker execution.

Each site owns its SQLite database ([sql/001_chobits_v3.sql](sql/001_chobits_v3.sql)) and Apache OpenDAL content-addressed blob store
(`fs`, `s3`, or `memory`). Sites authenticate peers through SPIFFE mTLS.
Each harness has a worker process that claims turns through the
[HTTP API](src/federation/http.rs).

**Studio (`studio/`)** is the React/TypeScript web UI. `packages.<system>.chobits` (`chobits-site-package`) bundles
`share/chobits/studio` and serves it automatically; local dev builds use `studio/dist/index.html` (or an explicit
`CHOBITS_STUDIO_DIST` / `site.studio_assets_dir` override).

Studio can also run [workspace preview plugins](docs/workspace-previews.md) for web
development, Offshape and LEF/DEF Viewer. The site operator installs the plugins
and a site administrator enables them in Studio. Run [`just demo-ui`](docs/workspace-previews.md#try-the-static-demo)
and open `/?demo_scenario=preview` to try all three with bundled example data.

## Specifications

The [site services](docs/architecture.md#44-site-services) separate local
working trees from immutable thread attachments. See the
[deployment guide](docs/deployment-and-ci.md#share-server-and-workspace-rollout)
for operating the services and the
[manual collection contract](docs/server-spec.md#manual-garbage-collection)
for the target retention behavior.

- [Architecture](docs/architecture.md) defines the terms, collaboration rules, and design boundaries.
- [Site server specification](docs/server-spec.md) covers thread authority, federation, execution, and artifact storage.
- [Worker specification](docs/worker-spec.md) covers the HTTP contract, harness sessions, sandbox, and agent commands.
  See [agent discovery and creation](docs/worker-spec.md#45-discovering-and-requesting-agents)
  and the [cross-site code review](docs/architecture.md#example-of-a-cross-site-code-review).
- [docs/deployment-and-ci.md](docs/deployment-and-ci.md) — NixOS host deployment, `chobits-site-package` & `chobits-worker-package` release pins, harness overrides, runtime config/secrets/persistence contract, and Nixbot/Origami `niks3` publishing.
- [docs/frontend-design-workflow.md](docs/frontend-design-workflow.md) — Code-first Studio UI design & refinement workflow, token reference, shell bounds, and component registry (enforced by [studio/AGENTS.md](studio/AGENTS.md)).

## Binaries and workers

The [site workspace](Cargo.toml) builds three services with separate
entry points and a [shared protocol crate](crates/chobits-protocol).
Each service runs in its own process. The directory is optional.

- [`chobits`](src/main.rs) — site server (`serve`, default), status check (`status`), interactive setup and scripted edits
  (`config`), human login & admin management (`person`), and console-only SPIFFE peer
  pairing (`peer`). Splits the local loopback
  HTTP listener (default `127.0.0.1:8787`) from the optional peer SPIFFE mTLS listener, serves Studio static
  assets, and runs outbox and recovery loops. Start workers independently with `connect`.
- [`aigis`](crates/aigis/src/main.rs) manages working trees, Git, Files and previews.
- [`babylon`](crates/babylon/src/main.rs) stores and transfers verified artifacts.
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

- Point the OIDC gateway at `site.auth_gateway`. For TCP, set `listen_addr` and
  `trusted_ips` to the actual source IPs or CIDRs of the gateway.
  The gateway supplies `X-Auth-Issuer` and `X-Auth-Subject`.
- Workers and agents use `site.worker_api`. The API accepts bearer credentials
  and rejects human identity headers. The default Chobits permission
  `workspace-write` governs the claim and agent API. Harnesses run with
  the worker account's filesystem access by default.
- Peering uses a dedicated SPIFFE mTLS listener under `site.federation`.

See the [configuration guide](docs/configuration/README.md) for required
fields, defaults, examples and migration. Inspect keys and documentation with
`chobits config describe`. See [deployment and CI](docs/deployment-and-ci.md)
for service configuration and release checks.

## Connect a project repository

1. For a private remote, save a read-only token, password or SSH deploy key in
   **User Settings → Secrets**. Choose multiline input before pasting an SSH
   key. Use an unencrypted key and install the verified SSH host key in the
   Aigis account's known hosts or the system known hosts.
2. Open **Project Settings → Git repository → Connect repository**. Enter a
   credential-free HTTPS or SSH clone URL. For HTTPS authentication, enter the
   Git username expected by the host. Choose your saved secret, then **Test
   connection** to list branches. Select the default branch and either the
   latest commit or full history. **Save** verifies the connection again.
3. Create a thread. Keep the project default, select another branch or choose
   **Empty workspace**. Opening Files or starting an agent prepares the
   checkout. If it fails, fix access and click **Retry** in the thread.

Aigis needs Git and, for SSH, OpenSSH. A checkout shares source
with everyone who can access the local thread workspace. Use trusted members
and worker accounts. Disconnecting stops pending checkouts and leaves existing
files in place. See [repository access](docs/server-spec.md#project-repositories).

## Run locally

Inside `nix develop` (provides Rust, SQLite, `zstd`, Node 24, Python 3, `codex`, and `bubblewrap`):

```sh
# Optional static Studio build (or set CHOBITS_STUDIO_DIST)
(cd studio && npm ci && npm run build)

cargo build --locked --workspace --bins
cargo build --manifest-path workers/Cargo.toml --locked --bins

# Run the interactive site wizard once and generate a shared token file.
target/debug/chobits config init --site-id workstation.example.com --generate-worker-token
target/debug/chobits config set site.auth_gateway.socket_path "$PWD/.chobits/run/proxy/http.sock"
target/debug/chobits serve --check
target/debug/aigis --check
target/debug/babylon --check
# Once, before first startup
target/debug/chobits person bootstrap --issuer https://dev.local --subject dev-user --name dev
```

Run these foreground commands in separate terminals from the repository root.
On first startup let core initialize the local development certificates before
starting Aigis and Babylon. The development proxy listens on loopback.
Open Studio at `http://127.0.0.1:8080`. The local proxy supplies the development
identity above.

```sh
target/debug/chobits serve
CHOBITS_STUDIO_ORIGIN=http://127.0.0.1:8080 target/debug/aigis
CHOBITS_STUDIO_ORIGIN=http://127.0.0.1:8080 target/debug/babylon
python3 scripts/dev-auth-proxy.py
workers/target/debug/codex-chan connect
```

For a disposable development site, run `just dev-bootstrap` once to create
the local administrator, then `just dev` to build and run the three binaries
and proxy together with site ID `dev` and state in `.chobits/`.
Use `just dev-core`, `just dev-aigis` or `just dev-babylon` to work on one
service at a time. See [service configuration](docs/configuration/README.md#choose-a-listener)
for ports and origins.

Manage people and [pair sites](docs/configuration/README.md#pair-two-sites) through
the running server's local admin socket. The setup command above is only for
creating the first administrator offline.

Every adapter uses `connect [SERVER_URL] [--token-file PATH] [--config PATH] [--fs-isolate] [--check]`.
Harnesses run unattended without a Chobits sandbox by default. For a home
service, run e.g. `workers/target/debug/codex-chan connect --fs-isolate`
to protect home files against accidental writes while keeping the active
workspace and harness state writable. See [worker permissions](docs/configuration/README.md#workers-and-permissions).
Use `connect --check` to check local settings and the harness executable without
claiming turns. A worker can read the same configuration as the site, including
`worker.token_file`. Start `target/debug/chobits-directory` separately if needed.

## NixOS

The flake exports `packages.<system>.{chobits,chobits-site-package,chobits-worker-package,chobits-workers,chobits-studio}`,
`overlays.default`, `nixosModules.chobits` (`nixosModules.default`), and `nixosModules.worker`:

```nix
# In your NixOS flake configuration (inputs.chobits.url = "github:xinpian-tech/chobits"):
# Either apply `overlays.default` to build against host `pkgs`, or pass `package` / `worker.workersPackage`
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
nix develop -c cargo test --locked --workspace
nix develop -c bash scripts/check-site-dependencies.sh
nix develop -c cargo test --manifest-path workers/Cargo.toml --locked
# After building the site and worker binaries as above
nix develop -c pytest -q workers/e2e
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
