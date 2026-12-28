# Deployment and CI

Chobits is delivered as NixOS host modules (`nixosModules.chobits`, `nixosModules.worker`) backed by two self-contained binary packages published to `niks3` on every push to `master`.
Human access requires an OIDC frontend reverse proxy (see [auth-kanidm.md](auth-kanidm.md) for an example workload).

## Deliverable packages

Build the site and worker release packages for `x86_64-linux` or `aarch64-linux` with:

```sh
nix build .#chobits-site-package .#chobits-worker-package
```

| Role | Package | `niks3` release pin | Contents |
| --- | --- | --- | --- |
| Site | `chobits-site-package` (`chobits`) | `chobits-site-package` | `chobits`, `chobits-directory`, and `$out/share/chobits/studio` SPA (`bin/chobits` is wrapped with `--set-default CHOBITS_STUDIO_DIST "$out/share/chobits/studio"`) |
| Worker | `chobits-worker-package` | `chobits-worker-package` | `codex-chan`, `agy-chan`, `omp-chan`, `claude-chan`, and `chobits-agent` (`chobits-workers`), `zstd` (for `.tar.zst` directory snapshots), and default `codex`, `agy` (`antigravity-cli`), `omp`, and `claude` harness CLIs |

Both `nixosModules.chobits` and `nixosModules.worker` assign matching UID/GID `974` by default (`chobits` on site hosts, `chobits` when co-located, or `chobits-worker` on standalone worker hosts) so `/var/lib/chobits` and `/var/lib/chobits/workspaces` share consistent ownership.

### Overriding bundled harnesses on a host

`services.chobits.worker.workersPackage` defaults to `chobits-worker-package`, providing `codex`, `agy`, `omp`, and `claude`. To override any harness CLI on the host (for example, to test or pin a newer `codex` build without rebuilding `chobits-worker-package`), set `services.chobits.worker.harnessPackages`:

```nix
services.chobits.worker = {
  enable = true;
  instances = [ "codex" "agy" "omp" ];
  harnessPackages = [ myNewerCodex ]; # placed ahead of workersPackage on PATH and hiPrio in systemPackages
};
```

You can also override the package derivation directly with `chobits-worker-package.override { harnessPackages = [ ... ]; }` or set per-harness paths in `/etc/chobits/config.json` (`worker.harnesses.<name>.cli_binary`).

## Worker configuration and startup

Each `chobits-worker@<name>.service` runs `<name>-chan connect` with the
worker account's file access. To protect host files against accidental
writes, set `services.chobits.worker.fsIsolate = true;`. This adds
`--fs-isolate` to all instances. The default is off. When upgrading a
deployment that relies on Bubblewrap masks, enable this option explicitly.
Configuring the binary alone no longer activates masking.
The site service runs `chobits serve` independently. When upgrading, move
worker packages and harness overrides under `services.chobits.worker` and
list the desired adapters in `services.chobits.worker.instances`. Configure
their environment with `services.chobits.worker.extraEnvironment` or
`services.chobits.worker.environmentFile`.

With `services.chobits.worker.instances = [ ]`, the module installs
`chobits-worker@.service` without starting an adapter. Start the desired
instance, for example `systemctl start chobits-worker@claude`, and configure
its credentials in Studio's account pool. Instance names are harnesses.
The [v3 agent catalog](worker-spec.md#45-discovering-and-requesting-agents)
describes how agents select models and reasoning effort within a harness.

On a separate worker host set `services.chobits.settings.worker.api_url`
to the site's reachable worker API. Outside systemd, pass the URL directly
or use the same [configuration lookup](#site-configuration) as the site.

```sh
codex-chan connect https://worker-api.example.org --token-file /run/secrets/chobits-worker-token
```

Add `--check` for a local preflight without polling the site. To verify
connectivity, run the adapter normally and check Studio's worker catalog.

`zstd` is required at runtime on worker hosts for `chobits-agent` `.tar.zst` directory snapshot upload and extraction; both `chobits-worker-package` and `nixosModules.worker`'s default `extraSystemPackages` include `zstd`.

`/etc/chobits/worker.env` is optional (`EnvironmentFile=-/etc/chobits/worker.env`), and `chobits-worker@.service` loads the `worker-token` systemd credential (`services.chobits.worker.workerTokenFile`, or `chobits-worker-token` from the system credstore).

## Site configuration

`chobits serve` and `chobits status` select the first matching configuration in the following order:

1. Explicit `--config <PATH>`.
2. `CHOBITS_CONFIG_FILE`.
3. XDG configuration (`$XDG_CONFIG_HOME/chobits/config.json` or `~/.config/chobits/config.json`).
4. `/etc/chobits/config.json` (generated declaratively from `services.chobits.settings`).

The NixOS site and worker units select the generated configuration through
`CHOBITS_CONFIG_FILE` when present. An explicit service environment override
can select a different file. This keeps old user configuration under the
service account's home from overriding the deployed settings.

The NixOS site uses `services.chobits.authGatewaySocket` for a local OIDC
frontend. To use TCP, set `authGatewayListenAddress`, `authGatewayPort`
and `trustedAuthGateways`. Selecting TCP switches off the default socket.
Set both `authGatewaySocket` and `authGatewayListenAddress` to `null` for a
headless site. The two transports are mutually exclusive.

When updating an existing NixOS deployment, remove `enableProxySocket` and
rename the following options under `services.chobits`.

| Previous option | Current option |
|---|---|
| `proxySocket` | `authGatewaySocket` |
| `proxyListenAddress`, `proxyPort` | `authGatewayListenAddress`, `authGatewayPort` |
| `trustedProxies` | `trustedAuthGateways` |
| `openProxyFirewall` | `openAuthGatewayFirewall` |
| `proxyGroup`, `createProxyGroup` | `authGatewayGroup`, `createAuthGatewayGroup` |

Restart after configuration or credential changes. For an OAuth2 upstream
error, check the Studio listener from the proxy host. The worker health
endpoint alone cannot confirm that Studio is reachable.

See the [configuration guide](configuration/README.md) for the schema,
migration table and examples. Use `chobits config init` for interactive site
setup, `chobits config set` for scripted edits and `chobits person` for human
access. Run `person` and `peer` as the service user with access to the live
admin socket. Use [explicit pairing](configuration/README.md#pair-two-sites)
for new peers. Remove `services.chobits.spiffe.peers` from NixOS settings.
Run `chobits serve --check` with the site's credentials to check
its startup settings without starting listeners.

### Worker token

Supply a non-empty worker token at runtime via `services.chobits.workerTokenFile` (loaded into systemd as `$CREDENTIALS_DIRECTORY/worker-token`). Keep the source file owned by root with mode `0600`.

The server and workers check sources in descending priority.

1. Worker `connect --token-file PATH`
2. `CHOBITS_WORKER_TOKEN`
3. `CHOBITS_WORKER_TOKEN_FILE`
4. The systemd worker credential (`$CREDENTIALS_DIRECTORY/worker-token`)
5. `site.worker_api.token_file` for the site only
6. `worker.token_file` in `config.json`
7. Inline `worker.token` in previous-format files only

Explicit token file paths must be readable by the service user. A missing or empty explicit file stops startup. Keep secrets out of the Nix store.

### Upgrades and health checks

Chobits v3 ships with a clean-cut v3-only SQLite baseline (`sql/001_chobits_v3.sql`). There are no v1/v2 state readers, importers, or upgrade migrations; incompatible v1/v2 databases or retired legacy tables are rejected clearly at startup without modifying existing files.

Persist `/var/lib/chobits` (`site.db`, `blobs/`, `credentials/`, `workspaces/`, `accounts/`) across v3 upgrades. Stop the workers and site before copying the database, blobs, site identity key, and workspaces. `/run/chobits` is ephemeral.

Check the running site with `chobits status --json`. The worker listener (default `http://127.0.0.1:8787`) provides `/healthz` for liveness, `/readyz` for readiness, and `/version` for the build version and Git revision.

## CI publication

[Nixbot](../nixbot.toml) builds all flake `checks`. Pull requests have effects disabled. Successful pushes to `master` run [the publication effect](../nix/ci/default.nix) under the `chobits-closures` lock.

[Origami](https://github.com/xinpian-tech/origami) supplies `mkPublishClosuresEffect`. It uploads and verifies both `x86_64-linux` package closures before updating the `chobits-site-package` and `chobits-worker-package` pins in `https://niks3.wuh.xinpian.tech`. Each changed pin retains its previous target under the `-previous` suffix (`chobits-site-package-previous`, `chobits-worker-package-previous`).
