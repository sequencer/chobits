# Chobits configuration

The site, directory and worker adapters read the same JSON format. The
executable selects its role. A shared file can describe more than one role.

The canonical schema is defined as typed Rust structs in
`workers/crates/chobits-config`. Inspect supported keys, types, nullability,
and documentation directly from the binary:

```sh
chobits config describe
chobits config describe site.studio
```

## Required settings

| Process | Required in a new file | Required at startup |
|---|---|---|
| Site | `site.id` | Site ID and a nonempty worker token, even with no managed workers |
| Standalone worker | `worker` when using a worker-only file | The same token as the site, a reachable worker API and the selected harness executable |
| Directory | `directory` when using a directory-only file | A writable database location |
| Managed worker | Site settings and `worker.harnesses.<name>.managed = true` | Adapter and CLI available to the site service |

Each file needs at least one of `site`, `worker`, or `directory`. A site ID
is the address suffix in `alice@dev.example.org`. Use 1–128 lowercase ASCII
letters, digits, dots, hyphens or underscores. Keep it stable across restarts.
File and directory paths must be absolute. Omit optional fields to use
defaults. Unknown fields and duplicate keys are errors in the current format.

A [minimal site](examples/site.json) with a systemd worker credential needs only

```json
{ "site": { "id": "dev.example.org" } }
```

For a local installation, create the config and a separate private token file
in the same directory. The generator refuses to overwrite an existing token.

```sh
chobits configure --non-interactive --site-id dev.example.org --generate-worker-token
chobits configure --non-interactive --site-id dev.example.org \
  --set site.worker_api.listen_addr=127.0.0.1:18787 \
  --set paths.state_dir=/var/lib/chobits
chobits serve
```

Use `chobits config` to inspect, update, unset, or validate individual keys:

```sh
chobits config get site.worker_api.listen_addr
chobits config set site.max_agent_hop_depth=32
chobits config set +worker.sandbox.mask_paths=/run/spire
chobits config set -worker.sandbox.mask_paths=/run/spire
chobits config unset site.description
chobits config describe worker.harnesses
chobits config validate
```

The site and workers look for credentials in this order, stopping at the
first configured source.

1. `CHOBITS_WORKER_TOKEN`
2. `CHOBITS_WORKER_TOKEN_FILE`
3. `$CREDENTIALS_DIRECTORY/worker-token`
4. `worker.token_file`

A missing or empty explicit token file stops startup. Keep credentials out
of the Nix store and restrict access to the account running the process.

## Choose a listener

| Purpose | Setting | Default |
|---|---|---|
| Worker and attempt API | `site.worker_api.listen_addr` | `127.0.0.1:8787` |
| Studio behind an authentication proxy | `site.studio` | Unix socket at `<runtime_dir>/proxy/http.sock` |
| Local administrative commands | `site.admin_socket_path` | `<runtime_dir>/admin.sock` |
| Site peering | `site.federation` | Off |
| Directory process | `directory.listen_addr` | `127.0.0.1:8700` |

Point the OAuth2 proxy upstream at the Studio listener. In this
[WUH example](examples/wuh.json), the proxy connects from `10.233.2.1`.

```json
{
  "site": {
    "id": "chobits.wuh.xinpian.tech",
    "studio": {
      "listen_addr": "10.233.2.2:8789",
      "trusted_proxies": ["10.233.2.1"]
    }
  }
}
```

An explicit Studio object enables only the transports it lists. Add
`socket_path` for a simultaneous Unix socket. Set `site.studio` or
`site.admin_socket_path` to `null` to disable that interface. TCP Studio
requires a nonempty list of trusted proxy IP addresses or CIDRs. Trust is
based on the immediate network peer. The gateway must supply
`X-Auth-Issuer` and `X-Auth-Subject` and strip incoming identity headers.

Use an IP and port for listeners. A worker API outside loopback requires
`site.worker_api.allow_non_loopback = true`. A worker uses `worker.api_url`
when specified, otherwise the local worker listener, falling back to
`http://127.0.0.1:8787`. Wildcard binds map to loopback for local clients.

## Workers and permissions

The site starts zero workers by default. For [managed adapters](examples/managed.json),
set `managed` on each harness the site should launch. For a
[standalone adapter](examples/worker.json) or a systemd instance, omit
`managed` or set it to false. Use one supervisor per harness.

```json
{
  "site": {
    "id": "dev.example.org",
    "harness_permission_limits": { "codex": "read-only" }
  },
  "worker": {
    "harnesses": {
      "codex": { "managed": true, "cli_binary": "/opt/bin/codex" }
    }
  }
}
```

The map key selects the harness. `adapter_binary` runs the worker bridge
(e.g. `codex-chan`). `cli_binary` runs its underlying tool (e.g. `codex`).
Adapter environment overrides belong in `adapter_env`. Codex supports
`mcp_servers`, a list of objects containing `name`, `url` and optional
`tool_timeout_secs`.

The site caps execution at `workspace-write` by default. A harness limit can
only lower `site.max_worker_permission`. The supported tiers are `read-only`,
`workspace-write` and `full-access`. Review existing installations that relied
on implicit full access. Ensure workers can use bubblewrap for restricted
turns. Changing a CLI default cannot grant an agent a higher tier.
Manage human identities with `chobits person` and resource approvals in Studio.
There is no `local_owners` setting.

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

The SQLite files default to `site.db` and `directory.db` under the state
directory. Blob storage defaults to `fs` under `<state_dir>/blobs`. Use
`site.blobs.backend = "s3"` with a required `bucket` and runtime credentials,
or `memory` for disposable tests. The request limit is 16 MiB and the blob
limit is 512 MiB. The default log filter is `info`.

For [peering](examples/federated.json), configure both a bind address and an
HTTPS origin in `site.federation.advertised_url`. Supply a SPIFFE workload
socket or the full certificate, private key and CA bundle. The identity
trust domain is used by default. Directory discovery alone requires only
`site.federation.directory_url`. See the [directory example](examples/directory.json).

The server checks `--config`, then `CHOBITS_CONFIG_FILE`, then user and system
paths. Environment values override file settings and CLI overrides win.
Managed workers inherit the selected file. NixOS services with a generated
file set `CHOBITS_CONFIG_FILE=/etc/chobits/config.json` by default. Restart
affected services after editing. Run `chobits status --json` and check the
Studio upstream from the proxy host as well as the worker API.

## Migrating a previous file

The reader recognizes the previous layout. Use one layout per file. Back up
the original first. Update the binary before switching to the new keys.
`chobits configure --config /path/to/copy.json --non-interactive` rewrites a
representable site configuration in the current format. Move inline credentials
out first. Review and remove any old `site.features` overrides because the site now detects these details. For NixOS edit the module settings that generate the file.

| Previous key | Current key |
|---|---|
| `site.state_dir`, `site.runtime_dir`, `site.workspaces_dir` | Same leaf names under `paths` |
| `site.http.listen_addr`, `site.http.allow_non_loopback` | Same leaf names under `site.worker_api` |
| `site.http.proxy_listen_addr`, `trusted_proxies`, `proxy_socket` | `site.studio.listen_addr`, `trusted_proxies`, `socket_path` |
| `site.http.peer_listen_addr`, `site.http.public_url`, `site.directory_url` | `site.federation.listen_addr`, `advertised_url`, `directory_url` |
| `site.database_url`, `site.studio_dist`, `site.storage` | `site.database_path`, `site.studio_assets_dir`, `site.blobs` |
| `site.http.max_body_bytes`, `site.studio.max_agent_hop_depth` | `site.max_request_bytes`, `site.max_agent_hop_depth` |
| `site.default_worker_permission`, entry `permission` | `site.max_worker_permission`, `site.harness_permission_limits.<name>` |
| `site.workers.entries[]` | `worker.harnesses.<name>` with explicit `managed` |
| `worker.<name>.binary`, `worker.mcp.servers` | `worker.harnesses.<name>.cli_binary`, `worker.harnesses.codex.mcp_servers` |
| `worker.server_url`, `worker.max_warm_sessions`, `worker.session_idle_ttl_secs` | `worker.api_url`, `worker.max_idle_sessions`, `worker.idle_session_timeout_secs` |
| `sandbox`, `spiffe.socket`, `logging.filter` | `worker.sandbox`, `spiffe.workload_socket`, `log_filter` |
