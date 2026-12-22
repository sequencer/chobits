# Misakas Federation Agent Framework — Code-Verified Architecture

---

## 1. High-Level System Overview & Binary Entrypoints

Misakas is a federated agent messaging, execution, and zero-trust secret-mediation framework backed by per-site SQLite state, Apache OpenDAL content-addressed blob storage, ML-DSA-44 signed envelopes, SPIFFE X.509-SVID mTLS peering, and fenced per-attempt MCP endpoints.

### Compiled & Wrapped Executables

| Binary / Entrypoint | Source | Role |
|---|---|---|
| `misakas` | `Cargo.toml`, `src/main.rs`, `src/cli.rs` | Site daemon (`serve` default, `configure` wizard, `--help`, `--version`). Binds local HTTP and optional peer SPIFFE mTLS listener, initializes `FederationEngine`, spawns background tasks (outbox, lease sweeper, directory sync), optionally supervises local workers via `WorkerSupervisor`, and serves the WebUI/Studio. |
| `misaka-directory` | `Cargo.toml`, `src/bin/misaka-directory.rs`, `src/federation/mod.rs` | Standalone shared federation directory (`SharedDirectoryService`) persisting `dir_sites` and `dir_resources` in SQLite. Enforces SPIFFE X.509-SVID mTLS on writes (`/site/<site_id>`) and optionally on reads (`require_spiffe_read`). |
| `misaka-bao-mcp` | `Cargo.toml`, `src/bin/misaka-bao-mcp.rs`, `src/openbao.rs` | Standalone Streamable HTTP MCP daemon (`BaoMcpService`) bridging sandboxed coding harnesses to OpenBao via `bao_list` and `bao_exec` without exposing raw tokens or SPIRE sockets. |
| `misaka-bao-gate` | `Cargo.toml`, `src/bin/misaka-bao-gate.rs`, `src/openbao.rs` | Human approval bridge (`BaoGateService`) receiving OpenBao HTTP audit logs (`/bao/audit`), querying OpenBao `/v1/sys/control-group/request`, notifying an IM webhook (`MISAKAS_IM_WEBHOOK_URL`), and submitting `/v1/sys/control-group/authorize` or `/v1/auth/token/revoke-accessor` decisions. |
| `misaka-worker-codex` | `workers/misaka-worker-codex`, `workers/misaka_worker.py`, `flake.nix` | Python stdlib worker adapter speaking `/fed/v1/worker/*` HTTP and driving `codex app-server --listen stdio://` over line-delimited JSON-RPC (with `bubblewrap` isolation and `supports_steer = True`). |
| `misaka-worker-meka` | `workers/misaka-worker-meka`, `workers/misaka_worker.py`, `flake.nix` | Python stdlib worker adapter speaking `/fed/v1/worker/*` HTTP and driving a Meka HTTP server (`/v1/sessions`, `/v1/sessions/{id}/turns`, `/v1/sessions/{id}/compact`, `/v1/sessions/{id}/cancel`, `supports_steer = False`). |
| `webui` | `src/webui.rs`, `webui/index.html`, `src/main.rs` | Embedded single-page console (`EMBEDDED_INDEX_HTML` via `include_str!("../webui/index.html")`) mounted at `/` and `/index.html` alongside `GET /fed/v1/local/workers` (`WorkerSupervisorView`) unless `site.studio_dist` / `MISAKAS_STUDIO_DIST` provides a `studio/dist/index.html` build (served via `ServeDir`/`ServeFile`). |

### Process & Supervision Modes
- **Single-node / local CLI (`misakas serve`)**: `WorkerSupervisor::spawn` (`src/supervisor.rs`) discovers `misaka-worker-codex` / `misaka-worker-meka` from `site.workers.entries` and `PATH` (when `auto_discover = true` and `managed = true` unless `--no-workers`), exports `MISAKAS_SERVER_URL`, `MISAKAS_WORKER_ID`, `MISAKAS_HARNESS_NAME`, `MISAKAS_WORKSPACES_DIR`, `MISAKAS_WORKER_TOKEN`, `MISAKAS_CODEX_BIN`, `MISAKAS_MEKA_URL`, `PYTHONPATH`, strips `MISAKAS_CONFIG_FILE` unless explicitly configured, and restarts exited workers with exponential backoff (`1s` to `30s`).
- **NixOS systemd topology (`nix/module.nix`, `nix/bao-module.nix`)**: Runs `misakas.service` with `MISAKAS_MANAGED_WORKERS=0` and runs `misaka-directory.service`, `misaka-codex-<name>.service`, `misaka-meka.service`, `misaka-bao-mcp.service`, and `misaka-bao-gate.service` as independent systemd units with `LoadCredential` / `EnvironmentFile` secret injection.

---

## 2. Process Topology & Security / Trust Boundaries

```mermaid
flowchart TB
    subgraph host["Host / Node Boundary"]
        spire["SPIRE Agent (/run/spire/agent/public/api.sock)"]

        subgraph site["misakas Site Daemon"]
            local_http["Local Listener (:8787) - /fed/v1/site, /health, /messages, /blobs, /worker/*, /mcp/{attempt}, WebUI"]
            peer_mtls["Peer Listener (:8788 SPIFFE mTLS) - verify_peer_spiffe_layer (/fed/v1/inbox, /fed/v1/peer/*)"]
        end

        subgraph bao_plane["OpenBao Zero-Trust Secret & Approval Plane"]
            bao_mcp["misaka-bao-mcp (127.0.0.1:8792 /mcp) - bao_list & bao_exec"]
            bao_exec_proc["bwrap Ephemeral Secret Subprocess (0400 files, redacted output)"]
            bao_gate["misaka-bao-gate (:8790 mTLS/HTTP, :8791 /bao/audit)"]
            openbao["OpenBao Server (KV + control_group wrapping)"]
        end

        subgraph workers["Worker & Sandbox Boundary"]
            worker["Worker Adapter (misaka-worker-codex / misaka-worker-meka) - Workspaces & <=64 MiB .misakas/inbox"]
            agent["Sandboxed Agent Subprocess (codex app-server / meka) - NO SPIFFE socket, OpenBao token, or worker token"]
        end
    end

    im["Human IM Webhook (MISAKAS_IM_WEBHOOK_URL)"]
    remote["Remote Peer Sites & misaka-directory (:8700 SPIFFE mTLS)"]

    spire -->|"X.509-SVID in-RAM rotation"| site
    spire -->|"X.509-SVID"| bao_mcp
    spire -->|"X.509-SVID"| bao_gate

    local_http <-->|"HTTP + Bearer MISAKAS_WORKER_TOKEN (/fed/v1/worker/*, /fed/v1/blobs/*)"| worker
    worker -->|"scrub_sensitive_env + bwrap --tmpfs /run/spire --tmpfs /run/openbao"| agent
    agent -->|"POST /fed/v1/mcp/{attempt_id} (fenced Actor)"| local_http
    agent -->|"POST /mcp (bao_list / bao_exec)"| bao_mcp

    bao_mcp --> bao_exec_proc
    bao_mcp -->|"CheckoutContextPayload (/gate/v1/context)"| bao_gate
    bao_mcp -->|"wrapping / unwrap"| openbao
    openbao -->|"Audit HTTP (/bao/audit)"| bao_gate
    bao_gate <-->|"control-group query & authorize"| openbao
    bao_gate -->|"Approval notification"| im

    peer_mtls <-->|"SPIFFE mTLS (/site/<site_id>)"| remote
```

### Trust-Boundary Mechanisms

1. **Split Local HTTP vs. Peer SPIFFE mTLS Listeners (`src/main.rs`, `src/federation/http.rs`, `src/spiffe.rs`)**:
   - Local listener (`site.http.listen_addr` / `MISAKAS_LISTEN_ADDR`, default `127.0.0.1:8787`) requires loopback unless `site.http.allow_non_loopback` / `MISAKAS_FEDERATION_ALLOW_NON_LOOPBACK=1` is set (`src/config/site.rs`). When a peer listener is active (`site.http.peer_listen_addr` / `MISAKAS_PEER_LISTEN_ADDR`, or `listen_addr.port() + 1` when SPIFFE is enabled), the local listener mounts `local_routes` + `webui::local_console_routes`, strictly **excluding** `/fed/v1/inbox` and `/fed/v1/peer/*`.
   - Peer listener mounts `peer_routes` (`/fed/v1/health`, `/fed/v1/site`, and `peer_only_routes` wrapped by `verify_peer_spiffe_layer`).
   - `SpiffeTransport::initialize` (`src/spiffe.rs`) connects to `MISAKAS_SPIFFE_SOCKET` / `SPIFFE_ENDPOINT_SOCKET` via `spiffe::X509Source` (keys remain in RAM, auto-rotated) or loads `spiffe.tls.{cert,key,bundle}` PEM files. `SpiffeClientCertVerifier` / `SpiffeServerCertVerifier` validate the exact single X.509 URI SAN (`extract_spiffe_id_from_der`) against `spiffe.trust_domains`.
   - `verify_peer_spiffe_layer` (`src/federation/http.rs`) runs as Axum middleware **before body extraction** when `require_spiffe_peers` is true: requires `PeerSpiffeId`, extracts `<site_id>` from `spiffe://<td >/site/<site_id>`, rejects mismatched `x-misakas-peer-site`, and attaches `VerifiedPeerSite`.
   - `/fed/v1/worker/*` and `/fed/v1/turns/{turn_id}/reconcile` enforce `Authorization: Bearer <MISAKAS_WORKER_TOKEN>` via `check_worker_auth` when configured.

2. **Bubblewrap & Environment-Scrubbed Agent Subprocesses (`src/sandbox.rs`, `workers/misaka_worker.py`, `workers/misaka-worker-codex`)**:
   - Both Rust (`is_sensitive_sandbox_env` / `scrub_sensitive_child_env`) and Python (`is_sensitive_sandbox_env` / `scrub_sensitive_env`) strip variables containing `SPIFFE` or `SPIRE`, prefixed with `BAO_`, `VAULT_`, `MISAKAS_BAO`, `MISAKAS_MCP`, `MISAKAS_TLS_`, `MISAKAS_DATABASE_`, or matching `MISAKAS_CONFIG_FILE`, `MISAKAS_WORKER_TOKEN`, `MISAKAS_MEKA_TOKEN`, `DATABASE_URL`.
   - `wrap_bwrap` (`workers/misaka_worker.py`) wraps `codex app-server --listen stdio://` in `bwrap --bind / / --dev /dev --proc /proc [--tmpfs <mask>...] --die-with-parent -- <cmd>`, overmounting `/run/spire` and `/run/openbao` (default `sandbox.mask_paths` when `bwrap_bin` is set) with empty tmpfs mounts.

3. **OpenBao Zero-Trust Secret & Approval Plane (`src/openbao.rs`, `src/config/bao.rs`)**:
   - `misaka-bao-mcp` (`BaoMcpService`, default `127.0.0.1:8792`; non-loopback requires `allow_non_loopback=1` + `MISAKAS_BAO_MCP_TOKEN`) exposes only `bao_list` (KV metadata) and `bao_exec` (subprocess injection); legacy `/v1/checkout` is absent.
   - `bao_exec` checks `allowed_prefixes` (default `["secret/data/"]`), blocks protected/loader/shell env keys (`validate_exec_env_key`: `is_sensitive_sandbox_env`, `LD_*`, `DYLD_*`, `PATH`, `HOME`, `IFS`, `ENV`, `BASH_ENV`, `CDPATH`, `GLOBIGNORE`), writes `file_secrets` into an `EphemeralSecretDir` (`0700` dir, `0400` files, `--ro-bind` in `bwrap`, zeroized & unlinked on drop), runs with `command_timeout` (`120s` default), and scrubs raw/trimmed/base64/url-base64 secret values from `stdout`/`stderr` (`redact_secret_output`, truncated at `256 * 1024` bytes).
   - If OpenBao returns `wrap_info { token, accessor }` under a `control_group` policy, `OpenBaoClient::checkout_secret` keeps `wrapping_token` in `Zeroizing<String>` RAM, posts `CheckoutContextPayload` to `misaka-bao-gate` (`/gate/v1/context`, SPIFFE-restricted to `/bao-mcp`, `/bao-mcp/*`, `/worker/*`), polls `/v1/sys/control-group/request` (`poll_interval` `250ms`, `approval_timeout` `180s` default), and calls `/v1/sys/wrapping/unwrap` once approved.
   - `misaka-bao-gate` separates its loopback HTTP audit sink (`audit_listen_addr`, e.g. `127.0.0.1:8791`, optional `x-bao-audit-token`) from its main listener (`listen_addr`, default `127.0.0.1:8790`, SPIFFE mTLS unless `plaintext = true`). `handle_bao_audit` immediately spawns `inspect_and_notify` and returns `204 No Content` so OpenBao's synchronous HTTP audit backend never deadlocks. Authoritative `(request_entity, request_path, request_operation)` are fetched directly from OpenBao before posting to `MISAKAS_IM_WEBHOOK_URL`.

4. **Fenced Per-Attempt MCP Endpoint (`src/federation/mcp.rs`)**:
   - Workers inject `{"name": "misakas", "url": "<server_url>/fed/v1/mcp/<attempt_id>", "tool_timeout_secs": 30}` into the harness unless `MISAKAS_DISABLE_BUILTIN_MCP` is truthy (`TurnContext::mcp_servers` in `workers/misaka_worker.py`).
   - `authorize_attempt` (`src/federation/mcp.rs`) queries `fed_turn_attempts` joined with `fed_turns` and requires: `attempt_status IN ('claimed', 'dispatched')`, `turn_status IN ('claimed', 'running')`, `t.current_attempt_id == attempt_id`, and `a.lease_expires_at > now_ms`.
   - `Actor` is derived strictly from `t.conversation_address` (`resolve_local_actor`), preventing sandboxed agents from spoofing `from` or accessing peer credentials. Exposed tools: `misaka_discover`, `misaka_send`, `misaka_fetch_attachment`, `misaka_message_status`, `misaka_mailbox`.

---

## 3. Persistence & Storage Architecture

```mermaid
flowchart LR
    engine["FederationEngine (src/federation/mod.rs)"]

    subgraph sqlite["SQLite State (FedDb - WAL + BEGIN IMMEDIATE)"]
        mail_tbl["Mail & Routing: fed_envelopes, fed_idempotency_keys, fed_origin_deliveries, fed_outbox, fed_mailbox_deliveries, fed_pending_requests, fed_request_revisions, fed_holds"]
        exec_tbl["Execution & History: fed_turns, fed_turn_attempts, fed_turn_events, fed_turn_steers, fed_canonical_history, fed_compactions, fed_pending_correlations"]
        dir_tbl["Directory & Users: fed_site_config, fed_users, fed_correspondents, fed_directory_resources, fed_directory_sites, fed_sender_pauses"]
        att_meta["fed_attachments (Metadata ONLY: site_id, sha256, media_type, size_bytes)"]
    end

    subgraph opendal["Apache OpenDAL BlobStore (src/federation/blobs.rs)"]
        cas["Key Layout: sha256/<aa>/<bb>/<sha256> (64 KiB streaming, 512 MiB default cap)"]
        fs_b["services::Fs (<state_dir>/blobs)"]
        s3_b["services::S3 + RetryLayer (MISAKAS_STORAGE_BACKEND=s3)"]
        mem_b["services::Memory (:memory:)"]
        cas --> fs_b
        cas --> s3_b
        cas --> mem_b
    end

    dir_db["Shared Directory SQLite (dir_sites, dir_resources)"]

    engine --> sqlite
    att_meta <-->|"SHA-256 content-addressed reference"| cas
    engine -.->|"30s sync / miss lookup"| dir_db
```

### 3.1 SQLite State (`src/federation/db.rs`, `sql/002_federation_harness.sql`)

- **Connection & Locking (`open_sqlite_pool`, `FedDb`)**:
  - File-backed SQLite opens with `create_if_missing(true)`, `journal_mode(Wal)`, `synchronous(Normal)`, `foreign_keys(true)`, `busy_timeout(10s)`, `max_connections(8)` (`1` for `:memory:`).
  - All mutating transactions call `FedDb::begin_write()`, executing `BEGIN IMMEDIATE` to serialize writers deterministically and prevent `SQLITE_BUSY` read-to-write upgrade deadlocks.
  - Legacy `misakas_prompt_submissions` is never read or imported.

- **Site Tables (`sql/002_federation_harness.sql`)**:

| Table | Purpose & Key Invariants |
|---|---|
| `fed_site_config` | Local `site_id`, `public_key_b64`, `endpoint`. |
| `fed_users` | Maps verified external `(site_id, issuer, subject)` to local human `id` and `address`. |
| `fed_correspondents` | Local `human`, `conversation`, `service` addresses; stores `parent_service_address`, `next_child_seq`, `published`, `mailbox_cursor`, `harness_binding`, `last_harness`, `hold_inbound`. |
| `fed_directory_resources` | Cached local/remote published addresses (`site_id, address`), endpoints, ML-DSA-44 public keys, `blocked` flag. |
| `fed_directory_sites` | Cached site profiles (`site_id, remote_site_id`), `endpoint`, `public_key_b64`, `description`, `features` JSON, `blocked`. |
| `fed_envelopes` | Immutable signed V2 envelopes `(site_id, origin_site, message_id)` with `content_hash`, `envelope_json`, `signature_b64`, `from_address`, `kind`, `in_reply_to`, `issued_at`, `expires_at`. |
| `fed_attachments` | **Metadata-only** content-addressed index `(site_id, sha256) -> (media_type, size_bytes, created_at)`. Raw blob bytes live strictly in OpenDAL `BlobStore`. |
| `fed_idempotency_keys` | `(site_id, sender_address, idempotency_key) -> (intent_hash, message_id)`. |
| `fed_origin_deliveries` | Per-recipient origin tracking (`role` in `'to'|'cc'`, `status`, `remote_receipt_id`, `bound_child_address`, `admitted_turn_id`, `pending_request_id`, `result_message_id`, `result_verified`). |
| `fed_outbox` | Durable remote delivery queue (`kind` in `'envelope'|'control'|'receipt'`, `status` in `'pending'|'delivered'|'failed_permanent'`, `attempts`, `next_attempt_at`). |
| `fed_mailbox_deliveries` | Destination receipt ledger (`seq` autoincrement, `receipt_id`, unique `(site_id, origin_site, message_id, local_recipient)`). Misakas never marks mail read. |
| `fed_pending_requests` | Direct `job_request` admission queue (`status` in `'held'|'waiting'|'admitted'|'withdrawn'|'expired'|'rejected'`, `current_revision`, `effective_*` fields/hashes). `Cc` receipts never enter. |
| `fed_request_revisions` | Immutable edit revisions `(request_id, revision)` preserving original signed mail in `fed_envelopes`. |
| `fed_sender_pauses` | Home-site sender pause records `(site_id, sender_address, paused, reason)`. |
| `fed_holds` | Human outbound/inbound holds bound to exact `(revision, content_hash, recipients_hash, attachments_hash)` (`status`: `'pending'|'released'|'rejected'|'invalidated'`). |
| `fed_turns` | Execution queue of admitted local turns (`turn_kind` `'normal'|'compact'`, `status` `'queued'|'claimed'|'running'|'reconciling'|'completed'|'failed'|'cancelled'|'uncertain'`). Partial unique index `fed_turns_one_active_per_conv` enforces <= 1 active turn per `(site_id, conversation_address)`. |
| `fed_turn_attempts` | Fenced execution attempts (`lease_expires_at`, `dispatched_at`, `supports_steer`, `binding_snapshot`, `status` `'claimed'|'dispatched'|'completed'|'failed'|'cancelled'|'uncertain'|'expired_requeued'|'expired_reconciling'`). |
| `fed_turn_events` | Append-only durable turn checkpoints/events with monotonic `seq` watermark. |
| `fed_turn_steers` | Turn-bound steering directives bound to exact `(turn_id, attempt_id)` with `delivered_at`. |
| `fed_canonical_history` | Portable conversation transcript (`role` in `'user'|'assistant'|'system'|'correspondence'`, `harness`, `content`, `artifacts`). |
| `fed_compactions` | Append-only compaction checkpoints `(through_seq, summary, trigger, created_by_harness, created_by_worker_id, turn_id)` leaving `fed_canonical_history` intact. |
| `fed_pending_correlations` | Out-of-order `Result` store reconciled once receipt confirms `bound_child_address`. |

- **Shared Directory Tables (`SharedDirectoryService::open`, `src/federation/mod.rs`)**: `dir_resources` and `dir_sites` in `directory.db` (`MISAKAS_DIRECTORY_DB_PATH`).

### 3.2 Content-Addressed Object Storage via Apache OpenDAL (`src/federation/blobs.rs`)

- **Backends (`BlobStorageConfig`)**:
  - `Fs { root }`: `services::Fs` (default `<state_dir>/blobs`, or `<db_parent>/<site_id>.blobs`).
  - `S3 { bucket, root, region, endpoint, access_key_id, secret_access_key, disable_config_load }`: `services::S3` layered with `RetryLayer::new()`, configured via `site.storage.*` or `MISAKAS_STORAGE_BACKEND=s3`, `MISAKAS_S3_*`.
  - `Memory`: `services::Memory` (default for `:memory:` / `sqlite::memory:`).
- **Addressing (`BlobStore::blob_key`)**: Validates lowercase 64-char hex SHA-256 and maps to `sha256/<aa>/<bb>/<sha256>`.
- **Streaming & Limits**:
  - `INLINE_ATTACHMENT_THRESHOLD_BYTES = 256 * 1024` (256 KiB).
  - `DEFAULT_MAX_BLOB_BYTES = 512 * 1024 * 1024` (512 MiB; overridable via `site.storage.max_blob_bytes` / `MISAKAS_MAX_BLOB_BYTES`).
  - `BLOB_STREAM_CHUNK_BYTES = 64 * 1024` (64 KiB).
  - `put_file_streaming`: streams 64 KiB chunks to compute SHA-256 and enforce `max_bytes` (`413 PayloadTooLarge`), verifies optional expected hash, deduplicates via `exists()`, and streams to `op.writer(&key)` (aborting writer on error).
  - `read_to_file_streaming`: `stat_size` -> `op.reader` in 64 KiB ranges -> incremental SHA-256 -> `NamedTempFile` in target parent -> atomic `persist`.
  - `open_chunk_stream`: spawns async reader pushing 64 KiB chunks to `mpsc::channel(4)` (`ReceiverStream`) and verifies full SHA-256 at EOF.
  - `POST /fed/v1/blobs` disables Axum's `DefaultBodyLimit`, streams request `Body` to a temp file capped at `max_blob_bytes`, then calls `put_file_streaming` (`FederationEngine::put_blob_from_body`).

---

## 4. Mail & Federation Engine Lifecycle

### 4.1 Site Discovery & Shared Directory (`src/federation/directory.rs`, `src/federation/mod.rs`)
- `misaka-directory` exposes `GET /fed/v1/health`, `GET/POST /fed/v1/directory/sites`, `GET/POST /fed/v1/directory/resources`, and `DELETE /fed/v1/directory/resources/{address}`.
- Sites automatically register `site.publish` (`AutoPublishSpec`) entries on startup, publish their `SiteDirectoryEntry` (host `SiteFeatures`: `os`, `arch`, `hostname`, `cpu_cores`, `memory_gb`, `harnesses` + `description` + `endpoint` + `public_key_b64`) and published `DirectoryResource`s to `shared_directory_url`, and resync every `directory_sync_interval` (`30s` default).
- Local site endpoints: `GET /fed/v1/health`, `GET /fed/v1/site`, `GET /fed/v1/discover?q=...` (`discover_all`), `GET /fed/v1/directory/sites`, `POST /fed/v1/directory/publish`, `GET/POST /fed/v1/directory/resources`, `POST /fed/v1/directory/sync`, `GET /fed/v1/peers/{site_id}/health`.
- Dynamic 101st-site onboarding: `resolve_peer_site` and `discover_all` check local `fed_directory_resources` / `fed_directory_sites` first and sync from `shared_directory_url` on miss.

### 4.2 Envelopes, Submission, Delivery, Outbox, Control & Compaction

```mermaid
sequenceDiagram
    participant S as "Sender (Human / misaka_send)"
    participant O as "Origin Site (SQLite + BlobStore)"
    participant Out as "fed_outbox Worker (250ms)"
    participant D as "Destination Site (/fed/v1/inbox)"

    S->>O: POST /fed/v1/messages or misaka_send
    O->>O: prepare_attachments -> OpenDAL BlobStore
    O->>O: BEGIN IMMEDIATE: idempotency check, sign Envelope v2 (ML-DSA-44)
    alt Sender paused or hold_outbound
        O-->>S: fed_holds + status held_for_decision
    else Local recipient
        O->>O: record_delivery_tx() -> fed_mailbox_deliveries + try_admit_next_tx()
        O-->>S: Immediate DeliveryReceipt
    else Remote recipient
        O->>O: Enqueue fed_outbox (kind = envelope)
        O-->>S: Accepted (pending delivery)
        Out->>D: POST /fed/v1/inbox (SPIFFE mTLS, retry 200ms..30s)
        D->>D: verify_peer_spiffe_layer + verify_signed_envelope
        opt Missing attachments > 256 KiB or attachment_refs
            D->>O: GET /fed/v1/peer/blobs/{sha256} (SPIFFE mTLS stream)
            O-->>D: Verify size & SHA-256 -> BlobStore B
        end
        D->>D: BEGIN IMMEDIATE: record_delivery_tx() -> mailbox, admission or result_wake
        D-->>Out: DeliveryReceipt (or deferred SignedReceipt at /fed/v1/peer/receipt)
        Out->>O: apply_receipt_to_origin_delivery_tx() & reconcile fed_pending_correlations
    end
```

- **Envelope v2 & ML-DSA-44 (`src/federation/types.rs`, `src/federation/crypto.rs`)**:
  - `SiteIdentity` loads or atomically creates a 32-byte seed at `<state_dir>/site-ml-dsa-44.key`.
  - Signs `canonical_bytes(&envelope)` with domain context `b"misakas/envelope/v2"` (`b"misakas/receipt/v2"` for `SignedReceipt`), storing `content_hash = sha256_hex(&canonical)`.
  - `Envelope::validate` enforces `version == 2`, `from.site == origin_site`, `!to.is_empty()`, and `to.len() == 1` for `MessageKind::JobRequest`.
- **Admission (`try_admit_next_tx` in `src/federation/mail.rs`)**:
  - Invoked on: (1) direct `job_request` delivery, (2) inbound hold release (`decide_hold`), (3) turn completion (`commit_terminal_outcome_tx`), and (4) startup recovery (`recover_on_startup`).
  - Expires overdue `waiting` requests, enforces <= 1 active turn per conversation, spawns child conversation `<service>-<seq>@<site>` when target is `service`, snapshots unincluded mailbox correspondence strictly after `mailbox_cursor` (excluding the admitted `delivery_seq`), advances `mailbox_cursor`, inserts `fed_turns` (`queued`) and `fed_canonical_history` (`user`), and pushes a deferred `SignedReceipt` (`kind='receipt'`) via `fed_outbox` if `push_deferred_receipt` is true for a remote origin.
- **Edit / Withdraw (`src/federation/mail.rs`)**:
  - Local (`/fed/v1/requests/{id}/edit`, `/withdraw`) and remote (`/fed/v1/requests/remote-control` -> outbox `kind='control'` -> `POST /fed/v1/peer/control`) serialize against `try_admit_next_tx` under `BEGIN IMMEDIATE`.
  - Edit creates a new `fed_request_revisions` row without mutating `fed_envelopes`, invalidates prior `fed_holds` (`status = 'invalidated'`), and creates a new pending hold if currently `held`. Withdraw sets `status = 'withdrawn'` permanently. Once `admitted`, both return `409 Conflict` with `admitted_turn_id`.
- **Compaction & `auto_wake_on_result` (`src/federation/worker_api.rs`, `src/federation/mail.rs`)**:
  - Triggered manually via `POST /fed/v1/conversations/{addr}/compact` or `/compact` prompt, or automatically after a completed normal turn when `auto_compact_max_turns` / `auto_compact_max_chars` is reached. Appends `fed_compactions (through_seq, summary)` without deleting `fed_canonical_history`.
  - When `auto_wake_on_result` (`true` by default) is enabled and a direct `Result` (`delivery_role='to'`, `kind='result'`) arrives at an idle `conversation` (or on turn finish/startup recovery with unread results after `mailbox_cursor`), `try_admit_result_wake_tx` queues a `result_wake` turn with `request_id = NULL` (preventing a `Result` reply ping-pong loop).

---

## 5. Worker Execution & Lease Fencing (`src/federation/worker_api.rs`, `src/worker/mod.rs`, `workers/misaka_worker.py`)

```mermaid
sequenceDiagram
    participant W as "Worker Process"
    participant S as "Misakas Site Server (SQLite)"
    participant H as "Sandboxed Harness (Codex / Meka)"

    W->>S: POST /fed/v1/worker/claim (wait_ms <= 25000)
    S->>S: sweep_expired_leases_tx() + pick oldest queued matching harness
    S-->>W: 200 ClaimedTurn (attempt_id, lease_expires_at, input_snapshot)

    Note over W,S: Pre-invocation dispatch marker MUST precede harness launch
    W->>S: POST /fed/v1/worker/attempts/{id}/dispatch
    S-->>W: 200 DispatchAck (dispatched_at set, turn status = running)

    W->>W: resolve_conversation_workdir & materialize_turn_attachments (<= 64 MiB)
    W->>H: Launch or resume harness (needs_portable_handoff? + inject fenced MCP)

    loop Background renew_loop every 5s
        W->>S: POST /fed/v1/worker/attempts/{id}/renew
        alt Active lease
            S-->>W: steers + cancel_requested
            opt steer or cancel received
                W->>H: turn/steer or turn/interrupt (or Meka cancel)
            end
        else Lease fenced / superseded (404 or 409)
            S-->>W: LeaseTerminated
        end
    end

    H-->>W: Final output & harness_binding
    W->>S: POST /fed/v1/worker/attempts/{id}/checkpoint (adapter_finalizing)
    W->>S: POST /fed/v1/worker/attempts/{id}/finish (fenced to current_attempt_id)
    S->>S: Commit fed_canonical_history + 1 Result envelope + auto-compact / try_admit_next
    S-->>W: 200 FinishTurnResponse
```

- **Lease Fencing & Sweeper (`sweep_expired_leases_tx`, every `2s` + on claim + on startup)**:
  - Expired **before** `dispatched_at` (`status='claimed'`, `dispatched_at IS NULL`): marked `expired_requeued`; turn resets to `queued` with `current_attempt_id = NULL`.
  - After the first running checkpoint, expiry moves the attempt to `expired_reconciling` and the turn to `reconciling`. The original worker may still submit results while it owns the harness. An operator can resolve the turn using `POST /fed/v1/turns/{turn_id}/reconcile`.
  - In local managed Studio, a different instance acquiring the same worker ID and harness closes the previous instance's interrupted runs as `uncertain` or, if cancellation was requested, `cancelled`. The server preserves recorded events, rejects late checkpoints and admits the next request in the same transaction. It never replays interrupted work. A missed heartbeat alone leaves the original worker's recovery path open.
- **Steer & Cancel Control Flow**:
  - `POST /fed/v1/turns/{turn_id}/steer` validates `status == 'running'` and `supports_steer == true`, binding the directive to `(turn_id, attempt_id)` in `fed_turn_steers`. Ended/non-running turns or non-steering adapters return `409 Conflict` (never steers a subsequent turn).
  - `misaka-worker-codex` (`supports_steer = True`) forwards steers via `turn/steer` JSON-RPC and cancels via `turn/interrupt`. `misaka-worker-meka` (`supports_steer = False`) forwards cancels via `POST /v1/sessions/{id}/cancel`.
- **Workspace Isolation & Portable Handoff**:
  - `resolve_conversation_workdir` (`workers/misaka_worker.py`) and `conversation_workspace_dir` (`src/federation/mail.rs`) isolate each conversation under `<workspaces_dir>/<slug>` (`conversation_workspace_slug`: `@` -> `_at_`, chars outside alphanumeric/`-`/`_`/`.` -> `_`).
  - `needs_portable_handoff` forces a fresh native thread/session seeded from `[latest_compaction.summary] + [fed_canonical_history where seq > through_seq]` (excluding replayed tool calls) whenever `last_harness != current_harness`, `bound_harness != current_harness`, `bound_worker_id != worker_id`, or `synced_compaction_id != latest_compaction.id`.

---

## 6. End-to-End Attachment & Auto-Materialization Pipeline

### 6.1 Authoring & Workspace Containment (`src/federation/blobs.rs`, `src/federation/mail.rs`, `src/federation/mcp.rs`, `src/federation/worker_api.rs`)
- **Authoring Paths**:
  1. **Inline text URIs**: `misaka-file://<rel_path>` inside `misaka_send` (`text`) or `finish_turn` (`final_text` when `outcome == Completed` and `turn_kind == "normal"`).
  2. **Explicit `attachments` argument in `misaka_send`**: relative path string, `{path, name?, media_type?}`, or previously received `{sha256, name?, media_type?}` (verified with `conversation_can_access_blob`).
- **Workspace Containment (`validate_relative_workspace_components`, `resolve_workspace_file`, `resolve_workspace_dest`)**:
  - Rejects empty paths, `\0`, `\`, leading `/`, `..`, root/prefix components.
  - `resolve_workspace_file` canonicalizes both `workspace_root` and candidate path, requiring `canon_file.starts_with(&canon_root)` and `meta.is_file()` — blocking path traversal and escaping symlinks.
  - `resolve_workspace_dest` walks parent directories checking `symlink_metadata`, rejects escaping/dangling symlinks and non-directory parents, and refuses to overwrite an existing symlink or directory at destination.
- **Ingestion**: `import_workspace_file` calls `BlobStore::put_file_streaming` (`64 KiB` chunks, capped at `max_blob_bytes` = `512 MiB` default), writes `fed_attachments` metadata, and `rewrite_outbound_file_refs` replaces `misaka-file://<rel_path>` with `misaka-blob://sha256/<hash>/<safe_name>` (`sanitize_attachment_name`).

### 6.2 Wire Representation & Transport Threshold
- Signed `Envelope` carries `attachments: Vec<AttachmentManifest>` (`name`, `media_type`, `size_bytes`, `sha256`), protected by the ML-DSA-44 signature; body text carries `misaka-blob://sha256/<hash>/<safe_name>`.
- `INLINE_ATTACHMENT_THRESHOLD_BYTES = 256 * 1024` (256 KiB):
  - When `PeerInboxPayload` is built from `AttachmentUpload`s (`submit_message`, `commit_terminal_outcome_tx`) or outbound hold release (`decide_hold`), only blobs `<= 256 KiB` are inlined as base64 `AttachmentUpload`s; blobs `> 256 KiB` (and `attachment_refs` ingested directly into OpenDAL) are omitted from the JSON inbox payload.
  - On `receive_peer_envelope` (`src/federation/mail.rs`), the destination verifies inline `AttachmentUpload`s, checks `self.blobs.stat_size` locally, and pulls any remaining manifest blobs out-of-band via `GET {peer.endpoint}/fed/v1/peer/blobs/{sha256}` over SPIFFE mTLS, streaming to a `NamedTempFile`, checking exact `size_bytes` and `max_blob_bytes`, and ingesting via `put_file_streaming(..., Some(&exp.sha256), ...)` before `record_delivery_tx`.

### 6.3 Receiver Auto-Materialization & Large-Blob Fallback (`workers/misaka_worker.py`)
- Before calling `adapter.execute_turn`, `run_once` calls `materialize_turn_attachments(client, turn, conv_workdir, cfg.auto_materialize_max_bytes)` (default `DEFAULT_AUTO_MATERIALIZE_MAX_BYTES = 64 * 1024 * 1024` = 64 MiB; env `MISAKAS_AUTO_MATERIALIZE_MAX_BYTES`; skipped for `turn_kind == "compact"`).
- Deduplicates manifests across `input_snapshot.attachments` and `input_snapshot.correspondence[*].attachments`.
- **Within cap (`<= 64 MiB`)**: `WorkerClient.download_blob` checks if `<conv_workdir>/.misakas/inbox/<sha8>-<safe_name>` already has matching SHA-256; otherwise streams `GET /fed/v1/blobs/{sha256}` in `64 KiB` chunks to a temp file, verifies SHA-256 & `expected_size`, and atomically `os.replace`s it.
- **Prompt rewriting (`TurnContext.build_portable_prompt`)**:
  - Rewrites `misaka-blob://sha256/<hash>/<name>` to `.misakas/inbox/<sha8>-<safe_name>`.
  - Appends unreferenced materialized blobs under `"Attachments available in workspace:"`.
  - Appends oversized blobs (`> max_bytes`) under `"Large attachments not auto-downloaded (call misaka_fetch_attachment with sha256 and dest_path to download):"` with `suggested_dest_path`.
- **Large-blob fallback (`misaka_fetch_attachment`)**: Agent invokes `misaka_fetch_attachment(sha256, dest_path)` on `/fed/v1/mcp/{attempt_id}` -> `fetch_conversation_attachment` verifies `conversation_can_access_blob` (against `fed_canonical_history.artifacts` and `fed_envelopes`/`fed_mailbox_deliveries`) -> `resolve_workspace_dest` -> `blobs.read_to_file_streaming`.

### 6.4 Cross-Site Federated Pipeline vs. Local-to-Local Path

```mermaid
sequenceDiagram
    participant SA as "Sender Agent (Site A)"
    participant SiteA as "Site A Server (SQLite + BlobStore A)"
    participant SiteB as "Site B Server (SQLite + BlobStore B)"
    participant WB as "Site B Worker"
    participant RA as "Receiver Agent (Site B)"

    SA->>SiteA: misaka_send or finish_turn with misaka-file://out/design.txt
    SiteA->>SiteA: resolve_workspace_file + put_file_streaming (<= 512 MiB) -> BlobStore A
    SiteA->>SiteA: Rewrite to misaka-blob://sha256/<hash>/design.txt + sign AttachmentManifest
    SiteA->>SiteB: POST /fed/v1/inbox (SPIFFE mTLS, inline if <= 256 KiB upload else manifest only)
    opt Manifest blob missing on Site B
        SiteB->>SiteA: GET /fed/v1/peer/blobs/{sha256} (SPIFFE mTLS)
        SiteA-->>SiteB: 64 KiB chunk stream (open_chunk_stream)
        SiteB->>SiteB: Verify size & SHA-256 -> BlobStore B (put_file_streaming)
    end
    SiteB->>SiteB: record_delivery_tx() -> fed_attachments + fed_turns

    WB->>SiteB: claim & mark_dispatched
    alt Size <= 64 MiB (MISAKAS_AUTO_MATERIALIZE_MAX_BYTES)
        WB->>SiteB: GET /fed/v1/blobs/{sha256} (64 KiB stream, SHA-256 verify)
        WB->>WB: os.replace -> .misakas/inbox/<sha8>-design.txt
        WB->>RA: Prompt with rewritten .misakas/inbox/ paths & non-inline listing
    else Size > 64 MiB
        WB->>RA: Prompt keeps misaka-blob:// URI + suggests misaka_fetch_attachment
        RA->>SiteB: POST /fed/v1/mcp/{attempt_id} (misaka_fetch_attachment)
        SiteB->>SiteB: conversation_can_access_blob + resolve_workspace_dest -> read_to_file_streaming
    end
```

```mermaid
flowchart LR
    sender_ws["Sender Workspace (<workspaces_dir>/<sender_slug>)"]
    mcp["POST /fed/v1/mcp/{attempt_id} (misaka_send)"]
    server["Site Server (Single SQLite + Shared OpenDAL BlobStore) - NO fed_outbox row"]
    worker["Receiver Worker (Same Site) - GET /fed/v1/blobs/{sha256} (<= 64 MiB)"]
    recv_ws["Receiver Workspace (<workspaces_dir>/<receiver_slug>/.misakas/inbox/)"]
    fetch["MCP misaka_fetch_attachment (> 64 MiB)"]

    sender_ws -->|"misaka-file://rel_path"| mcp
    mcp -->|"resolve_workspace_file & put_file_streaming -> misaka-blob://sha256/<h>/..."| server
    server -->|"Same-tx record_delivery_tx()"| worker
    worker -->|"Atomic write & prompt rewrite"| recv_ws
    server -.->|"conversation_can_access_blob + resolve_workspace_dest"| fetch
    fetch -.-> recv_ws
```
