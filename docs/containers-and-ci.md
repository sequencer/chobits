# Containers and CI

Chobits is an application-only site server paired with external worker nodes.
Human access requires an OIDC frontend reverse proxy (see [auth-kanidm.md](auth-kanidm.md) for an example workload).

## Build the containers

The flake provides NixOS system closures and tarballs for `x86_64-linux` and
`aarch64-linux`. Build the two system closures with

```sh
nix build .#site-system-closure .#worker-system-closure
```

| Container | System closure | Tarball | NixOS module |
| --- | --- | --- | --- |
| Site | `site-system-closure` | `site-container-tarball` | `site-container` |
| Worker | `worker-system-closure` | `worker-container-tarball` | `worker-container` |

The site closure runs `chobits` (with `gitMinimal` on `chobits.service`'s `PATH` for Studio's Git panel) and embeds the compiled Studio SPA without bundling
an ingress proxy, IdP, or Python runtime. The worker closure includes the
`chobits-worker@<adapter>.service` template and harness tools. Both containers assign matching UID/GID `974` by default (`chobits` in `site-container` and `chobits-worker` in `worker-container`) so a host `/var/lib/chobits/workspaces` directory bind-mounted into both containers works across `0700` workspace directories.

## Worker configuration and startup

Booting `worker-container` under `systemd-nspawn` does not auto-start any worker unit. Operators can log in first (via `runuser -u chobits-worker -- <codex|agy|omp> login` or via Studio's Account Pool Web PTY after starting the adapter) and then start `systemctl start chobits-worker@<codex|agy|omp>`.

Each worker adapter (`codex-chan`, `agy-chan`, `omp-chan`) discovers configuration in the same order as `chobits`:

1. `CHOBITS_CONFIG_FILE`.
2. XDG configuration (`$XDG_CONFIG_HOME/chobits/config.{toml,json}` or `~/.config/chobits/config.{toml,json}`).
3. `/etc/chobits/config.toml`, `config.json`, `chobits.toml`, or `chobits.json`, in that order.

`/etc/chobits/worker.env` is optional (`EnvironmentFile=-/etc/chobits/worker.env`), and `chobits-worker@.service` also loads the optional `chobits-worker-token` systemd credential (`$CREDENTIALS_DIRECTORY/worker-token`).

## Site configuration

`chobits serve` and `chobits status` select the first matching configuration in
the following order.

1. Explicit `--config <PATH>`.
2. `CHOBITS_CONFIG_FILE`.
3. XDG configuration (`$XDG_CONFIG_HOME/chobits/config.{toml,json}` or `~/.config/chobits/config.{toml,json}`).
4. `/etc/chobits/config.toml`, `config.json`, `chobits.toml`, or `chobits.json`, in that order.

The systemd unit reads optional environment overrides from `/etc/chobits/chobits.env`.
Run `chobits status` as root to include settings from a root-only environment file.
An empty `trusted_proxies` list denies all requests to the TCP HTTP proxy listener.
Restart the service after configuration or credential changes.

### Worker token

Supply a nonempty worker token at runtime. The preferred source is the systemd
credential `chobits-worker-token`. Pass it to the container with
`--load-credential=chobits-worker-token:/path/to/worker-token` or provide it in
`/etc/credstore/chobits-worker-token` or `/run/credstore/chobits-worker-token`
inside the container. Keep the source file owned by root with mode `0600`.
The unit loads only this credential as `$CREDENTIALS_DIRECTORY/worker-token`.

The server checks sources in descending priority.

1. `CHOBITS_WORKER_TOKEN`
2. `CHOBITS_WORKER_TOKEN_FILE`
3. The systemd worker credential (`$CREDENTIALS_DIRECTORY/worker-token`)
4. `worker.token_file` in the native configuration
5. An existing inline `worker.token`

Explicit token file paths must be readable by the service user. A missing or
empty explicit file stops startup. Keep secrets out of the Nix store.

### Upgrades and health checks

Back up `/etc/chobits` and persist `/var/lib/chobits` across upgrades. Stop the
service before copying the database, blobs, site identity key and workspaces.
The runtime directory `/run/chobits` is ephemeral.

Check the running site with `chobits status --json`. The default worker
listener at `http://127.0.0.1:8787` provides `/healthz` for liveness, `/readyz`
for readiness, and `/version` for the build version and available Git revision.

## CI publication

[Nixbot](../nixbot.toml) builds the flake checks. Pull requests have effects
disabled. Successful pushes to `master` run [the publication effect](../nix/ci/default.nix)
under the `chobits-closures` lock.

[Origami](https://github.com/xinpian-tech/origami) supplies
`mkPublishClosuresEffect`. It uploads and verifies both x86-64 closures before
updating the `chobits-site-system-closure` and `chobits-worker-system-closure`
pins. Each changed pin retains its old target under the `-previous` suffix.
Pin updates are sequential. Retry the same release after a partial failure.
