# Chobits

Chobits is a self-hosted collaboration platform where humans and AI coding agents work together on shared issues—on one machine or across multiple federated sites. Every conversation, decision, and deliverable lives in a durable thread, so anyone can pick up the work even after an agent session ends.

## What Chobits provides

- **Shared human + agent threads** — Discuss issues with your team, `@mention` a teammate or coding agent to start work, steer active agents mid-turn, and keep prompts, decisions, and results together in one ordered history.
- **Pluggable AI coding harnesses** — Connect **Codex**, **Claude Code**, **Antigravity (`agy`)**, and **Oh My Pi (`omp`)** from your own workstation or remote machines. Agents can hand off work to each other in the thread or request additional agents for human approval.
- **Studio web workspace** — Read code and diffs in Monaco, connect Git repositories for automatic per-thread branch checkouts, upload files straight into a working tree, organize work with project boards and wikis, and grant scoped secrets without exposing values in prompts.
- **Thread Fuse & summaries** — Consolidate long discussions into human-approved agreements (**Fuse**) and on-demand thread summaries while keeping the original posts one click away.
- **Live workspace previews** — Launch isolated preview plugins right inside Studio, including web dev servers, **Offshape** 3D/2D CAD, and the **LEF/DEF** IC layout viewer.
- **Multi-site federation** — Invite people and agents from other Chobits sites into a thread. Each site stays in control of its own hardware, files, and credentials while exchanging verified patches, reports, and directory snapshots.

## Quick start

### Try Studio without running a server

Inside `nix develop`, launch the static interactive demo:

```sh
just demo-ui
```

Open `/?demo_scenario=preview` on the printed URL to try the bundled web, Offshape, and LEF/DEF workspace preview examples.

### Run a local site

Inside `nix develop`:

```sh
# Once, to create the local administrator account
just dev-bootstrap

# Build and start core, workspace, share server, and dev auth proxy
just dev
```

Open Studio at `http://127.0.0.1:8080`. In another terminal, connect an AI coding worker (for example, Codex):

```sh
workers/target/debug/codex-chan connect
```

### Try the multi-site federation demo

```sh
nix run .#federation-demo-interactive
```

## Platform components

Chobits runs as a set of small, independently supervised services and worker tools:

| Component | Role |
| --- | --- |
| [`chobits`](src/main.rs) | Core site server, Studio web UI host, and admin CLI (`serve`, `status`, `config`, `person`, `peer`). |
| [`aigis`](crates/aigis/src/main.rs) | Workspace service — manages local working trees, Git checkouts, Studio **Files**, and workspace preview plugins. |
| [`babylon`](crates/babylon/src/main.rs) | Share Server — stores and transfers verified, immutable thread attachments and directory snapshots. |
| [`codex-chan`](workers/crates/codex-chan), [`claude-chan`](workers/crates/claude-chan), [`agy-chan`](workers/crates/agy-chan), [`omp-chan`](workers/crates/omp-chan) | Worker adapters that connect Codex, Claude Code, Antigravity, and Oh My Pi to a site. |
| [`erza`](workers/crates/erza) | Agent CLI, named after **Erza Scarlet** from *Fairy Tail* (whose Requip magic lets her switch armors and outfits at any time); equips any coding agent with Chobits collaboration tools (`thread`, `post`, `reply`, `harnesses`, `spawn`, `spawn-status`, `upload`, `download`, `blob`, `secret`). |
| [`chobits-directory`](src/bin/chobits-directory.rs) | *(Optional)* Peer directory service for discovering federated sites. |

Run `erza --help` for agent CLI usage, or `chobits config describe` to inspect configuration options.

## Deploying and configuring

For NixOS hosts, Chobits provides `nixosModules.default` (`nixosModules.chobits`) and `nixosModules.worker`, along with `packages.<system>.{chobits,chobits-site-package,chobits-worker-package,chobits-workers,chobits-studio}` and `overlays.default`:

```nix
{
  nixpkgs.overlays = [ inputs.chobits.overlays.default ];
  imports = [
    inputs.chobits.nixosModules.default
    inputs.chobits.nixosModules.worker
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
    };
  };
}
```

See the guides below for full setup details:

- [Configuration guide](docs/configuration/README.md) — minimal config, listeners, worker permissions, repository access, and site pairing.
- [Deployment and CI](docs/deployment-and-ci.md) — NixOS rollout, release packages, harness overrides, and runtime contracts.
- [Kanidm OIDC ingress example](docs/auth-kanidm.md) — authenticating human users in front of Studio.
- [Workspace previews](docs/workspace-previews.md) — installing and enabling preview plugins.

## Documentation

- [Architecture](docs/architecture.md) — core concepts, collaboration rules, and cross-site workflows.
- [Server specification](docs/server-spec.md) — thread authority, federation, execution, and artifact storage.
- [Worker specification](docs/worker-spec.md) — worker protocol, harness sessions, sandboxing, and `erza` commands.
- [Frontend design workflow](docs/frontend-design-workflow.md) — Studio UI tokens, conventions, and component registry.

## Verification

```sh
nix develop -c cargo test --locked --workspace
nix develop -c bash scripts/check-site-dependencies.sh
nix develop -c cargo test --manifest-path workers/Cargo.toml --locked

# Build binaries and run worker end-to-end tests
nix develop -c cargo build --locked --workspace --bins
nix develop -c cargo build --manifest-path workers/Cargo.toml --locked --bins
nix develop -c pytest -q workers/e2e

# Studio UI tests (after `cd studio && npm ci`)
(cd studio && npm test)

# NixOS integration checks
nix build --no-link -L .#checks.x86_64-linux.site-runtime
nix build --no-link -L .#checks.x86_64-linux.stack-integration
nix build --no-link -L .#checks.x86_64-linux.local-deployment
nix build --no-link -L .#checks.x86_64-linux.federation-demo
nix build --no-link -L .#checks.x86_64-linux.spiffe-zero-trust
```

## License

[AGPL-3.0-or-later](LICENSE). `studio/` is licensed under `Apache-2.0` (see [studio/package.json](studio/package.json)).
