# Containers and CI

Chobits requires an OIDC frontend for human access.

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

The site closure runs Chobits and Studio. The worker closure includes the
`chobits-worker@<adapter>.service` template and harness tools.

## Site configuration

The service and `chobitsctl status` select the first matching configuration
in the following order.

1. The native file specified by `CHOBITS_CONFIG_FILE`.
2. `/etc/chobits/config.toml`, `config.json`, `chobits.toml`, or `chobits.json`, in that order.
3. `/etc/chobits/stack.toml`. Startup validates the stack and renders
   `/etc/chobits/generated/chobits.json`. Invalid settings stop startup.
4. An existing `/etc/chobits/generated/chobits.json` when no other source is present.

The service reads optional environment overrides from `/etc/chobits/chobits.env`.
Run `chobitsctl status` as root to include settings in a root-only environment file.
An empty `trusted_proxies` list denies all requests to the HTTP proxy listener.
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
3. The systemd worker credential
4. `worker.token_file` in the native configuration
5. An existing inline `worker.token`

Explicit token file paths must be readable by the service user. A missing or
empty explicit file stops startup. Keep secrets out of the Nix store.

### Upgrades and health checks

Back up `/etc/chobits` and persist `/var/lib/chobits` across upgrades. Stop the
service before copying the database, blobs, site identity key and workspaces.
The runtime directory `/run/chobits` is ephemeral.

When upgrading a legacy stack, preview changes with
`chobitsctl --mode app migrate --strict --dry-run`. Migration backs up a
writable stack before rewriting it. A native configuration takes precedence
and skips automatic stack migration.

Check the running site with `chobitsctl status --json`. The default worker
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
