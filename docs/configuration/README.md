# Chobits configuration

The site and worker adapters read the same JSON format. The
executable selects its role. A shared file can describe more than one role.

The canonical schema is defined as typed Rust structs in
`workers/crates/chobits-config`. Inspect supported keys, types, nullability,
and documentation directly from the binary:

```sh
chobits config describe
chobits config describe site.auth_gateway
```

## Required settings

| Process | Required in a new file | Required at startup |
|---|---|---|
| Site (`chobits serve`) | `site.id` | Site ID and a nonempty worker token |
| Babylon (`babylon`) | `site.id` | Site ID, Share Server listeners/origins, internal mTLS credentials and `site.blobs` backend |
| Aigis (`aigis`) | `site.id` | Site ID, workspace listeners/origins, internal mTLS credentials and writable `paths.workspaces_dir` |
| Worker | `worker` when using a worker-only file | The same token as the site, a reachable worker API and the selected harness executable |

You can save a partial file with `config set`. Startup checks the settings
for the process you run. A site ID
is the address suffix in `alice@dev.example.org`. Use 1–128 lowercase ASCII
letters, digits, dots, hyphens or underscores. Keep it stable across restarts.
File and directory paths must be absolute. Omit optional fields to use
defaults. Unknown fields and duplicate keys are errors in the current format.

A [minimal site](examples/site.json) with a systemd worker credential needs only

```json
{ "site": { "id": "dev.example.org" } }
```

For local setup, run the interactive wizard. The generator writes a private
token file and refuses to overwrite an existing token.

```sh
chobits config init --site-id dev.example.org --generate-worker-token
chobits serve --check
chobits serve
```

Only `config init` prompts for input. To target a specific file, pass
`--config PATH` before or after the subcommand. This overrides
`CHOBITS_CONFIG_FILE`. A regular user's default edit target is their own
config file, even if the server currently reads a system file.

```sh
chobits config init --config /etc/chobits/config.json
chobits config --config /etc/chobits/config.json get site.id
```

For scripts, use `chobits config set` to create or update a file. Give one
key and value or several `KEY=VALUE` assignments in one operation. This
example assumes a token is already provisioned at the specified path.

```sh
chobits config set site.id=dev.example.org \
  site.worker_api.listen_addr=127.0.0.1:18787 \
  worker.token_file=/run/secrets/chobits-worker-token
chobits config get site.worker_api.listen_addr
chobits config set site.max_agent_hop_depth 32
chobits config set worker.sandbox.mask_paths '["/run/spire","/run/openbao"]'
chobits config append worker.sandbox.mask_paths /run/private
chobits config remove worker.sandbox.mask_paths /run/private
chobits config set site.studio_banner "Lab East"
chobits config unset site.description
chobits config describe worker.harnesses
chobits serve --check
```

`chobits serve --check` checks the site's startup settings and credentials
without starting listeners. Workers have their own startup checks.

`site.studio_banner` sets the sign-in heading and the dashboard link in the
Studio header. Visitors can read this text before signing in at
`/studio-banner.json`. Restart the site and reload Studio
to see changes. Leave the value blank or run `chobits config unset site.studio_banner`
to restore “Chobits Studio”.

Core and workers use the first configured worker credential source.
Aigis and Babylon never need the worker token.

1. `--token-file PATH` on a worker's `connect` command
2. `CHOBITS_WORKER_TOKEN`
3. `CHOBITS_WORKER_TOKEN_FILE`
4. `$CREDENTIALS_DIRECTORY/worker-token`
5. `site.worker_api.token_file` for the site only
6. `worker.token_file` for either process

Use a single line of printable ASCII for the token. A missing or empty
explicit token file stops startup. Keep credentials out
of the Nix store and restrict access to the account running the process.

## Choose a listener

| Purpose | Setting | Default |
|---|---|---|
| Worker and attempt API | `site.worker_api.listen_addr` | `127.0.0.1:8787` |
| Authenticated human APIs behind an auth gateway (`/api/v1/*`) | `site.auth_gateway` | Unix socket at `<runtime_dir>/proxy/http.sock` |
| Public static Studio SPA assets | `site.studio_static` | Unix socket at `<runtime_dir>/studio/http.sock` (or `null` when `auth_gateway` is `null`) |
| Local administrative commands | `site.admin_socket_path` | `<runtime_dir>/admin.sock` |
| Site peering | `site.federation` | Off |
| Babylon artifact ingress | `site.babylon.listen_addr` | `127.0.0.1:8791` |
| Babylon peer blob mTLS | `site.babylon.peer_listen_addr` | Off. NixOS uses port `8793` when `peer_origin` is set. |
| Aigis + preview unified ingress | `site.aigis.listen_addr` | `127.0.0.1:8793` (NixOS uses `8790`) |
| Internal loopback mTLS (core / babylon / aigis) | `site.internal.core_listen_addr`, `site.babylon.internal_listen_addr`, `site.aigis.internal_listen_addr` | Loopback ports `8790` / `8792` / `8794` (NixOS uses `18790` / `18791` / `18792`) |

### Auth gateway

Point your OIDC frontend at this listener. The gateway authenticates the user,
strips client-supplied identity headers, and forwards one `X-Auth-Issuer` and
one `X-Auth-Subject`. Choose a single mode.

| Mode | `site.auth_gateway` | `chobits serve` flags |
|---|---|---|
| Local gateway | Omit for the default, or set `{"socket_path":"/run/chobits/proxy/http.sock"}` | `--auth-gateway-socket PATH` |
| TCP gateway | Set `listen_addr` and a nonempty `trusted_ips` list | `--auth-gateway-listen IP:PORT --trusted-auth-gateway IP_OR_CIDR` |
| Disabled | `null` | `--no-auth-gateway` |

Disabling the gateway disables the human HTTP APIs (and disables
`site.studio_static` by default unless configured explicitly). The worker,
admin and peer listeners are independent. Use `site.admin_socket_path: null`
to disable the admin socket separately.

### Studio static assets

`site.studio_static` serves prebuilt Studio SPA files (`site.studio_assets_dir`)
with zero database or engine state and returns plain `404` on `/api`, `/oauth2`,
`/worker`, `/agent`, `/peer`, `/admin`, and `/internal` prefixes.

| Mode | `site.studio_static` | `chobits serve` flags |
|---|---|---|
| Local static socket | Omit for the default, or set `{"socket_path":"/run/chobits/studio/http.sock"}` | `--studio-static-socket PATH` |
| TCP static listener | Set `listen_addr` (plus `allow_non_loopback: true` outside loopback) | `--studio-static-listen IP:PORT [--studio-static-allow-non-loopback]` |
| Disabled | `null` | `--no-studio-static` |

Use `CHOBITS_STUDIO_STATIC_SOCKET`, or `CHOBITS_STUDIO_STATIC_LISTEN` (with
optional `CHOBITS_STUDIO_STATIC_ALLOW_NON_LOOPBACK=true`), or
`CHOBITS_NO_STUDIO_STATIC=true`.

For a local gateway, restrict access to the socket and its parent directory.
For TCP, the trust list identifies the immediate gateway peers allowed to
assert a user's identity. Forwarded client addresses and browser origins
have no effect on that decision. Repeat `--trusted-auth-gateway` or separate
entries with commas. Use a protected network link for a remote gateway.

In the [TCP gateway example](examples/tcp-gateway.json), the site listens
on `10.233.2.2:8789` and the OIDC gateway connects from `10.233.2.1`.

Use `CHOBITS_AUTH_GATEWAY_SOCKET`, or `CHOBITS_AUTH_GATEWAY_LISTEN` with
`CHOBITS_TRUSTED_AUTH_GATEWAYS` (comma-separated), or `CHOBITS_NO_AUTH_GATEWAY=true`.
Settings apply in file, environment, then CLI order. Switching modes replaces
the previous transport. Within TCP, a higher-precedence address or trust list
replaces that field. Run `chobits serve --check` with the same overrides to
check the effective mode.

To change a saved mode, replace the entire object. For example,

```sh
chobits config set site.auth_gateway '{"listen_addr":"10.233.2.2:8789","trusted_ips":["10.233.2.1"]}'
chobits config set site.auth_gateway null
chobits config unset site.auth_gateway  # Restore the default Unix socket
```

Use an IP and port for listeners. A worker API outside loopback requires
`site.worker_api.allow_non_loopback = true`. A worker uses `worker.api_url`
when specified, otherwise the local worker listener, falling back to
`http://127.0.0.1:8787`. Wildcard binds map to loopback for local clients.

## Workers and permissions

Start each worker as its own foreground process or system service. The site
accepts claims from authenticated workers. Its configuration never starts an
adapter. Run one of these commands for each harness you want to offer.

```sh
codex-chan connect
claude-chan connect
agy-chan connect
omp-chan connect
```

Use a [shared configuration](examples/shared.json) on a single host or a
[worker configuration](examples/worker.json) on a separate host. An explicit
server URL overrides `CHOBITS_SERVER_URL` and the configured API URL. The
worker and site must agree on the token. Workspace and workers mount the
same working trees at the same absolute root. Keep them inaccessible to
core and the Share Server. See
[deployment](../deployment-and-ci.md#babylon-and-aigis-rollout).

```sh
codex-chan connect --config /etc/chobits/config.json --check
codex-chan connect https://worker-api.example.org --token-file /run/secrets/chobits-worker-token
```

`connect --check` validates local worker settings and runs harness preflight
without polling the site. Start the worker without `--check` to verify
authentication and see it appear in Studio's worker catalog.

The worker selects its underlying executable with
`worker.harnesses.<name>.cli_binary`. Supply process environment variables
in the shell or service unit. Codex supports `mcp_servers`, a list of objects
with `name`, `url` and optional `tool_timeout_secs`.

```json
{
  "site": {
    "id": "dev.example.org",
    "harness_permission_limits": { "codex": "read-only" }
  },
  "worker": {
    "harnesses": {
      "codex": { "cli_binary": "/opt/bin/codex" }
    }
  }
}
```

The default Chobits permission ceiling is `workspace-write`. A harness limit
can only lower `site.max_worker_permission`. The values `read-only`,
`workspace-write` and `full-access` apply to claim authorization and agent
commands. For example, a read-only agent cannot use `erza agent spawn`.
These settings do not restrict the files a harness can change.

**By default, harnesses run unattended with the worker account's access.**
This includes side queries. Use workers only with participants you trust
with that access. A process can read and write other workspaces or account
credentials accessible to the same Unix user. Changing the working directory
or removing credentials from the child environment does not prevent this.

For a service running as your home user, add `--fs-isolate` once to the
worker command to guard against accidental writes to your files.

```sh
codex-chan connect --fs-isolate --check
codex-chan connect --fs-isolate
```

This requires Bubblewrap. The harness sees a read-only host filesystem,
a private `/tmp`, and writable mounts for the active workspace and existing
harness state directories or active account home. It shares host processes,
network and devices. Home files remain readable. Use a separate account
or machine for workloads that need a stronger boundary.

Only the flag enables this behavior. With it, the worker probes `bwrap` on
its `PATH` and fails before polling if the mount setup is unavailable.
To select another binary, set `worker.sandbox.bubblewrap_binary` or
`CHOBITS_BWRAP_BIN`. Existing deployments relying on filesystem masks must
add the flag on upgrade. Remove any old `CHOBITS_OUTER_ISOLATION` setting.

Worker defaults are four concurrent turns, eight idle sessions, a 180 second
idle timeout, 5000 ms between heartbeats and 200 ms between polls. Set
`max_idle_sessions` to zero to disable idle pooling. Heartbeats must be
shorter than the 30 second lease.

## Storage, federation and startup

| Path | User | System |
|---|---|---|
| Config | `$XDG_CONFIG_HOME/chobits/config.json` or `~/.config/chobits/config.json` | `/etc/chobits/config.json` |
| `paths.state_dir` | `$XDG_DATA_HOME/chobits` or `~/.local/share/chobits` | `/var/lib/chobits` |
| `paths.runtime_dir` | `$XDG_RUNTIME_DIR/chobits` or `<state_dir>/run` | `/run/chobits` |
| `paths.workspaces_dir` | `<state_dir>/workspaces` | `<state_dir>/workspaces` |

The SQLite database defaults to `site.db` under the state
directory. Blob storage defaults to `fs` under `<state_dir>/blobs`. Use
`site.blobs.backend = "s3"` with a required `bucket` and runtime credentials,
or `memory` for disposable tests. The request limit is 16 MiB and the blob
limit is 512 MiB. The default log filter is `info`.
The operator supplies the age threshold when running
[manual blob collection](../deployment-and-ci.md#manual-blob-collection).
There is no retention setting in `site.blobs`.

In the multi-service layout ([architecture](../architecture.md#44-site-services)), the shared
configuration defines three service-boundary sections while keeping `site.blobs` and
`paths.workspaces_dir` unchanged:

- `site.babylon`: `internal_listen_addr` (loopback-only), `listen_addr`,
  `peer_listen_addr`, `public_origin` (`babylonOrigin`), and `peer_origin`
  (advertised to peers as `features.babylon_origin`).
- `site.aigis`: set to `null` (or `services.chobits.aigis.enable = false`
  in NixOS) to disable Aigis and report `"aigis": "disabled"`. When
  enabled, configures `internal_listen_addr` (loopback-only),
  `listen_addr` (unified host ingress for workspace APIs and previews),
  `public_origin` (`aigisOrigin`), `max_upload_bytes` (default 512 MiB),
  and `preview` (`domain`, `studio_origin`, `plugins`, replacing the retired
  `CHOBITS_PREVIEW_CONFIG` `listen_addr` and NixOS `services.chobits.preview.port`).
- `site.internal`: `core_listen_addr` (loopback-only internal callback mTLS
  listener) plus optional `ca_cert_file`, `core_cert`, `core_key`, `babylon_cert`,
  `babylon_key`, `aigis_cert`, and `aigis_key` when not using SPIFFE.

On NixOS, `nixosModules.chobits` packages `chobits.service` (`chobits`, `974`),
`babylon.service` (`babylon`, `975`), and optional `aigis.service` (`aigis`, `976`)
as independently supervised units without `Requires=`/`BindsTo=` coupling core to
companion services. `nixosModules.worker` runs `chobits-worker@.service` under the
unified `aigis` account (`0700 aigis:aigis` on `paths.workspaces_dir`), keeping
`site.db`, `blobs/`, and `root`-owned internal mTLS keys isolated from worker
harnesses. Each service binary (`chobits serve`, `babylon`, `aigis`) supports `--check`.
Run each check under its own account. Set `ca_cert_file` and a distinct
certificate and key pair per enabled role when providing explicit internal
TLS files. Keep private keys separate. The single-user development setup
can generate local credentials in `<state_dir>/internal-pki` at startup.

### Manage accounts and peers

Use `chobits config` to edit files. The running site stores accounts and peer
relationships in its database. Both `chobits person` and `chobits peer` use the
local admin socket. Run them as the service user. Choose a socket with
`--admin-socket PATH`, `CHOBITS_ADMIN_SOCKET` or the site's `--config FILE`.
If the socket is unavailable these commands fail without opening the database.

Before first startup, `chobits person bootstrap --issuer URL --subject SUB --name NAME`
can provision the first administrator offline. After startup, use
`person login` to provision other logins and `person admin` to manage grants.
Manage resource approvals in Studio. There is no `local_owners` setting.

### Pair two sites

For [peering](examples/federated.json), configure both a bind address and an
HTTPS origin in `site.federation.advertised_url`. Supply a SPIFFE workload
socket or the full certificate, private key and CA bundle. The identity
trust domain is used by default.

On site A, start a request and leave the command running.

```sh
chobits peer pair https://site-b.example.org:8788
```

On site B, verify the incoming site identity and compare the request ID with
the approval command printed at A. Substitute that inbound ID below.

```sh
chobits peer list --status pending
chobits peer approve 7ed03718-a76e-4c34-9104-1434a691bfd2
```

Use `chobits peer reject <inbound-id>` to decline. A prints progress to stderr
and the final request as JSON to stdout. It exits successfully only on
approval. The request expires five minutes after issuance, even across restarts.
Use `chobits peer list --status expired` to inspect expired requests. Start
a fresh pairing if the deadline passes. Existing pins and inbound rules in
`site.federation.auto_accept_peers` can approve immediately.

### Configuration lookup

Each process checks `--config`, then `CHOBITS_CONFIG_FILE`, then user and system
paths. Environment values override file settings and CLI overrides win.
NixOS services with a generated file set
`CHOBITS_CONFIG_FILE=/etc/chobits/config.json` by default. Restart
affected services after editing. Run `chobits status --json` and check the
Studio upstream from the proxy host as well as the worker API.

## Migrating a previous file

Back up the original file. Remove `site.workers.entries` and per-harness
process settings (`managed`, `adapter_binary`, `adapter_env`
and `label`) before starting the new binaries. Move those launch commands
and environment variables into independent worker services. Preserve site
permission limits and worker CLI settings as shown below. Move inline
credentials to a private token file and remove old `site.features` overrides.

The previous `site.studio` spelling is accepted on read and converted on edit.
For configurations that enabled both Unix and TCP, select one before starting.
Legacy `site.http` files enabled Unix by default even with TCP configured.
Update CLI flags and environment variables together.

| Previous flag | Current flag | Previous environment variable | Current environment variable |
|---|---|---|---|
| `--proxy-socket` | `--auth-gateway-socket` | `CHOBITS_PROXY_SOCKET` | `CHOBITS_AUTH_GATEWAY_SOCKET` |
| `--studio-listen` or `--proxy-listen` | `--auth-gateway-listen` | `CHOBITS_PROXY_LISTEN_ADDR` | `CHOBITS_AUTH_GATEWAY_LISTEN` |
| `--trusted-proxy` | `--trusted-auth-gateway` | `CHOBITS_TRUSTED_PROXIES` | `CHOBITS_TRUSTED_AUTH_GATEWAYS` |

Remove `--no-proxy-socket` and `CHOBITS_ENABLE_PROXY_SOCKET` for TCP.
To disable the entire interface, use `--no-auth-gateway` or
`CHOBITS_NO_AUTH_GATEWAY=true`. The `status --json` output now reports
`auth_gateway` as a socket object, TCP object, or null.

Remove `site.federation.bootstrap_peers`, legacy `spiffe.peers`,
`CHOBITS_SPIFFE_PEERS` and NixOS `services.chobits.spiffe.peers`. Initiate
new pairings explicitly with `chobits peer pair`. Upgrade both sites before
starting new requests because the signature now covers `issued_at`.
Existing pins are retained.

Use one layout per file. For NixOS edit the module settings that generate
the file. Check a shared file under every enabled service account before deployment.

```sh
chobits serve --check --config /path/to/copy.json
codex-chan connect --check --config /path/to/copy.json
```

| Previous key | Current key |
|---|---|
| `site.state_dir`, `site.runtime_dir`, `site.workspaces_dir` | Same leaf names under `paths` |
| `site.http.listen_addr`, `site.http.allow_non_loopback` | Same leaf names under `site.worker_api` |
| `site.studio` | `site.auth_gateway` with `trusted_ips` replacing `trusted_proxies` |
| `site.http.proxy_listen_addr`, `trusted_proxies`, `proxy_socket` | `site.auth_gateway.listen_addr`, `trusted_ips`, `socket_path` |
| `site.http.peer_listen_addr`, `site.http.public_url` | `site.federation.listen_addr`, `advertised_url` |
| `site.database_url`, `site.studio_dist`, `site.storage` | `site.database_path`, `site.studio_assets_dir`, `site.blobs` |
| `site.http.max_body_bytes`, `site.studio.max_agent_hop_depth` | `site.max_request_bytes`, `site.max_agent_hop_depth` |
| `site.default_worker_permission`, entry `permission` | `site.max_worker_permission`, `site.harness_permission_limits.<name>` |
| `worker.<name>.binary`, `worker.mcp.servers` | `worker.harnesses.<name>.cli_binary`, `worker.harnesses.codex.mcp_servers` |
| `worker.server_url`, `worker.max_warm_sessions`, `worker.session_idle_ttl_secs` | `worker.api_url`, `worker.max_idle_sessions`, `worker.idle_session_timeout_secs` |
| `sandbox`, `spiffe.socket`, `logging.filter` | `worker.sandbox`, `spiffe.workload_socket`, `log_filter` |
