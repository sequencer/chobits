# Chobits Worker Specification

Version: 2.0

This document defines the HTTP protocol, execution semantics, server-authoritative metadata contract, process isolation model, warm pooling rules, and language-neutral adapter interface required to implement a Chobits harness worker. For the Site Server protocol and persistence specification, see [`server-spec.md`](server-spec.md).

---

## 1. Scope, Terminology & Process Model

A **Chobits worker** is a supervised OS process that executes queued AI agent turns on behalf of a single local Chobits Site Server using an underlying agent CLI or runtime (**harness**).

### Definitions

| Term | Definition |
|---|---|
| **Site Server** | The local Chobits HTTP daemon (`chobits`) that owns persistent turn queues, leases, blob storage, federated mail routing, Mail Gate enforcement, and authoritative execution metadata derivation. |
| **Worker** | Strictly **1** long-running, pooled worker process per `harness` type on a site (`1 Worker Process : 1 harness`, for example `codex`, `omp`, `agy`). It claims and executes turns concurrently on demand for any Conversation across any Thread using its harness. |
| **Harness** | The underlying model runtime or CLI invoked by the worker to execute reasoning steps, tool calls, and shell commands. |
| **Thread** | A Chobits WebUI multi-party discussion and collaboration container (`studio_thread_id`, numeric `#iid`, shared filesystem workspace) in which humans and multiple agent conversations participate. |
| **Conversation** | A harness-side agent session instance addressed as `<name>@<site>~<id>` (with immutable `(<site>, <id>)` identity and mutable `<name>`), mapped **1:1** to a single native harness session on an immutable `harness`, and tracked via a concrete 4-field `HarnessBinding` record (`session_id`, `harness`, `worker_id`, `permission`). |
| **Turn** | One logical unit of queued work (`turn_id`) admitted to a conversation's execution queue, yielding at most one committed terminal outcome. |
| **Attempt** | One time-leased execution instance of a Turn identified by a unique `attempt_id` (UUID). `attempt_id` acts as a fencing token: `/checkpoint` mutations succeed strictly while `attempt_id` remains the Turn's active `current_attempt_id`. |

### Turn vs. Attempt & Lease Fencing

1. **Claim creates a fresh `attempt_id`:** Claiming a `queued` Turn creates an Attempt in `'claimed'` (`Turn.status = 'claimed'`) with a bounded lease (`lease_expires_at`, default `30s`) and sets `Turn.current_attempt_id = attempt_id`.
2. **Every mutation is fenced to `current_attempt_id`:** Any `/checkpoint` carrying a stale `attempt_id` (after lease expiry + reclaim, force-cancellation, manual `/reconcile`, or completion) rejects with `404`/`409` (`LeaseTerminated`).
3. **`'claimed'` vs. `'running'` non-requeue boundary:**
   - **Unstarted expiry (`Attempt.status == 'claimed'`):** No `'running'` `/checkpoint` was recorded, and NO turn prompt has been delivered to the harness (including via `argv` on one-shot CLIs). Expiry marks the Attempt `'expired_requeued'` and returns the Turn to `'queued'` (or directly to `'cancelled'` if cancellation was already requested).
   - **Running expiry (`Attempt.status == 'running'`):** Because `checkpoint_seq = 0` already succeeded before prompt delivery, the harness may have executed side effects; expiry moves the Attempt to `'expired_reconciling'` and the Turn to `'reconciling'`. Under sole-owner fencing (`1 Worker Process : 1 harness`), while `current_attempt_id` has not been cleared by `/reconcile`, `/cancel` on an expired `'reconciling'` Turn, or Account `Archive`/`DELETE` and no other `worker_instance_id` has acquired the harness lease, BOTH `"state": "running"` checkpoints (`checkpoint_seq >= 1`, including idle heartbeats and duplicate data replays) AND terminal `/checkpoint` commits (`"completed" | "failed" | "cancelled"`) self-heal the Attempt (`200 OK`).

### Canonical Identity Addressing (`<name>@<site>~<id>`)

- Every human and agent account carries a canonical address `<name>@<site>~<id>`, where `<id>` is a 36-character lowercase RFC 9562 UUID.
- Accounts may rename `<name>` while `Active` and idle, so `name` and `<name>@<site>~<id>` are **mutable**, whereas `(<site>, <id>)`, `workspace_id`, and `harness` are **permanently immutable**:

  | Value | Immutable | Worker Impact |
  |---|---|---|
  | `(<site>, <id>)` | **Yes** | Permanent account identity key used for worker-local concurrency fencing and `Warm-Idle` pool keys. |
  | `workspace_id` | **Yes** | Immutable UUID delivered on `ClaimedTurn.workspace_id` (inherited across `"session_lost"` recoveries) used for direct-mail workspaces (`conv-<site>-<workspace_id>`). |
  | `name` | **No** | Human-readable short handle; workers MUST NOT key directories or caches on `name`. |
  | Full canonical address (`<name>@<site>~<id>`) | **No** | Updates on rename while `(<site>, <id>)` stays fixed. |
  | `harness` | **Yes** | Fixed permanently when an Agent Account is spawned. |

- Concealing `~<id>` is **strictly a WebUI frontend presentation rule**. Workers MUST preserve full `<name>@<site>~<id>` strings in all wire payloads, `harness_binding`, logs, `[Wake-up Context]` headers, correspondence blocks, and prompt bodies.

### OS Process Model & Limits

1. **OS Process Roles:**
   - **Site Server Process:** `1` OS process per site.
   - **Worker Process (`<harness>-chan`):** Strictly `1` long-lived OS process per `harness` on the site (`1 Worker Process : 1 harness`).
   - **Harness Child Process *(subprocess adapters: `codex`, `omp`, `agy`)*:** Child OS processes spawned on demand by the Worker Process (inside `bwrap` when configured), executing one Turn at a time over stdio/RPC.
2. **Bounded Live Children:** `live_children <= max_concurrency + max_warm_sessions`.
3. **Conversation Runtime States:** Each Conversation is **`Active`** (executing a leased Attempt), **`Warm-Idle`** (holding an idle pooled child process up to `max_warm_sessions` and `session_idle_ttl_secs`), or **`Sleeping`** (`0` OS processes, `0` bytes harness RAM).

### Architectural Invariants

1. **HTTP-only boundary:** Workers communicate with the Site Server exclusively over HTTP and MUST NOT access Site Server storage files, SPIFFE private keys, or vault credentials directly.
2. **Authoritative server metadata:** Workers MAY treat `ClaimedTurn.harness_binding.harness`, `ClaimedTurn.workspace_id`, and sanitized `input_snapshot.payload.metadata` fields (`permission`, `sandbox_mode`, `studio_thread_id`, `studio_in_reply_to`, `studio_wake_mode`, `studio_thread_path`, `invoked_by`, `sponsored_by`, `wake_link`) as authoritative because the Site Server explicitly derives and authorizes them prior to delivery.
3. **Unattended execution:** Interactive stdin prompts and tool confirmation dialogs MUST be disabled inside the configured execution permission tier.
4. **OS-level secret isolation:** Secrets are kept out of harness child processes via environment scrubbing and `bubblewrap` mount/namespace isolation rather than crippling harness `bash`/HTTP access.

---

## 2. Executable Contract & Configuration

### 2.1 Binary Discovery & Lifecycle

- **Executable name:** `<harness>-chan` (or explicit path configured in `site.workers.entries[].wrapper`). Must be executable and discoverable via `$PATH` or `workers/target/{debug,release}`.
- **Startup mode:** Validate all configuration (failing fast with non-zero exit on invalid `worker.permission` / `CHOBITS_AGENT_PERMISSION` values or invalid paths), then continuously long-poll `POST /fed/v1/worker/claim` until terminated.
- **Signals (`SIGINT` / `SIGTERM`):**
  1. Immediately set `shutting_down = true` so the claim loop stops issuing new `/claim` requests.
  2. For any active Attempt still in unstarted `'claimed'` (`last_checkpoint_seq == 0`, prompt not yet delivered), terminate any pre-flight child process and **do NOT commit `"failed"`** so the Turn returns cleanly to `'queued'` on lease expiry or managed supervisor exit cleanup.
  3. For any active Attempt already in `'running'`, call `adapter.abort_execution()` / terminate its child process group (`-pgid`) and attempt a best-effort bounded terminal `"failed"` checkpoint (`summary = "Worker shutting down"`, bounded timeout `<= 3s`) before exiting.
  4. Terminate all pooled `Warm-Idle` harness child processes.
- **Logging:** Write diagnostics to line-flushed `stderr`; never reserve `stdout` for human log text when stdio adapters share pipes.

### 2.2 Configuration Precedence

Configuration resolves in order: environment variables -> JSON document at `CHOBITS_CONFIG_FILE` (under top-level `"worker"` and `"sandbox"`) -> defaults. Invalid `CHOBITS_AGENT_PERMISSION` / `worker.permission` strings MUST fail startup immediately rather than falling back silently.

| Environment Variable | JSON Config Key | Type | Default | Description |
|---|---|---|---|---|
| `CHOBITS_SERVER_URL` | `worker.server_url` | string | `"http://127.0.0.1:8787"` | Base HTTP URL of the local Site Server (trailing slash trimmed). |
| `CHOBITS_WORKER_ID` | `worker.id` | string | `"chobits-<harness>"` | Stable logical identifier recorded diagnostically on `/claim` and in `harness_binding`. |
| `CHOBITS_WORKER_TOKEN` | `worker.token` | string \| null | `null` | Bearer token sent on all `/fed/v1/worker/*` HTTP requests. |
| `CHOBITS_HARNESS_NAME` | `worker.harness_name` | string | `"<harness>"` | Harness name matched 1:1 against queued turns on `/claim`. |
| `CHOBITS_STATE_DIR` | `worker.state_dir` / `site.state_dir` | string | `"$XDG_DATA_HOME/chobits"` *(or `"/var/lib/chobits"` on system installs)* | Base state directory storing `<state_dir>/accounts/<harness>/<slot_id>/home` and default `<state_dir>/workspaces`; automatically masked inside `bwrap`. |
| `CHOBITS_WORKSPACES_DIR` | `worker.workspaces_dir` / `site.workspaces_dir` | string | `"<state_dir>/workspaces"` | Always-derived absolute root directory under which per-Thread (`<studio_thread_id>`) and per-Conversation (`conv-<site>-<workspace_id>`) subdirectories are created; never falls back to bare process `cwd`. |
| `CHOBITS_AGENT_PERMISSION` | `worker.permission` | string | `"full-access"` | Local fallback permission tier when `ClaimedTurn` permission is omitted; unknown values fail startup. |
| `CHOBITS_HEARTBEAT_INTERVAL_MS` | `worker.heartbeat_interval_ms` | integer | `5000` | Maximum idle interval before sending an idle heartbeat `/checkpoint` (suppressed while a sealed batch awaits retry). |
| `CHOBITS_POLL_INTERVAL_MS` | `worker.poll_interval_ms` | integer | `200` | Pause between `/claim` retries if server returns before `wait_ms`. |
| `CHOBITS_WORKER_MAX_CONCURRENCY` | `worker.max_concurrency` | integer | `4` | Maximum concurrent active Turns per Worker Process. |
| `CHOBITS_MAX_WARM_SESSIONS` | `worker.max_warm_sessions` | integer | `8` | Maximum pooled `Warm-Idle` harness child processes. |
| `CHOBITS_SESSION_IDLE_TTL_SECS` | `worker.session_idle_ttl_secs` | integer | `180` | Idle TTL after which a `Warm-Idle` child process MUST be terminated by the pool reaper. |
| `CHOBITS_BWRAP_BIN` | `sandbox.bwrap_bin` | string \| null | `null` | Path to `bwrap` binary for mount/PID isolation. |
| `CHOBITS_SANDBOX_MASK_PATHS` | `sandbox.mask_paths` | colon list \| string[] | `"/run/spire:/run/openbao"` *(plus `workspaces_root`, `<state_dir>`, `<cwd>/.chobits`)* | Host paths overlaid with empty `--tmpfs` (dirs) or `--ro-bind /dev/null` (regular files) inside child processes. |
| `CHOBITS_HARNESS_STATE_DIRS` | `sandbox.harness_state_dirs` | colon list \| string[] | Harness-specific session state dirs *(e.g. `~/.codex`, `~/.omp`, `~/.gemini/antigravity-cli`)* | Host directories bind-mounted writable inside `bwrap` under `"workspace-write"` and `"read-only"` tiers so harnesses can persist native session state without `EROFS`. |

---

## 3. HTTP Wire Protocol

All requests to `/fed/v1/worker/*` MUST include `Content-Type: application/json` and `Authorization: Bearer <CHOBITS_WORKER_TOKEN>` when `CHOBITS_WORKER_TOKEN` is non-null. Recommended HTTP timeout is `40s` (`> max wait_ms`).

```mermaid
sequenceDiagram
    participant H as Harness Process
    participant W as Worker
    participant S as Site Server

    W->>S: POST /fed/v1/worker/claim (wait_ms: 25000, lease_seconds: 30)
    S-->>W: 200 ClaimedTurn (status: claimed; or 204 No Content)
    W->>H: Pre-flight / acquire session (no prompt; buffer any new session_id or output)
    alt Native session_id missing on pre-flight
        W->>S: POST /fed/v1/worker/attempts/{attempt_id}/checkpoint (state: session_lost)
        S-->>W: 200 CheckpointResponse (retires lost session, inherits state on fresh same-name agent, replicates turn)
    else Harness spawn or setup failed
        W->>S: POST /fed/v1/worker/attempts/{attempt_id}/checkpoint (state: failed)
        S-->>W: 200 CheckpointResponse
    else Pre-flight ready
        W->>S: POST /fed/v1/worker/attempts/{attempt_id}/checkpoint (state: running, seq: 0)
        S-->>W: 200 CheckpointResponse (claimed -> running)
        W->>H: Deliver turn prompt (and flush any buffered pre-flight session_id / raw_frames as seq: 1)
        loop Active execution (batched sealed raw_frames / session_id, or idle heartbeat)
            H-->>W: Emit session_id / raw_frames
            W->>S: POST /fed/v1/worker/attempts/{attempt_id}/checkpoint (state: running)
            S-->>W: 200 CheckpointResponse (last_checkpoint_seq, lease_expires_at, cancel_requested, steers)
        end
        H-->>W: Terminal result & trailing raw_frames
        W->>S: POST /fed/v1/worker/attempts/{attempt_id}/checkpoint (state: completed | failed | cancelled)
        S-->>W: 200 CheckpointResponse
    end
```

### 3.1 `POST /fed/v1/worker/claim`

Claims the oldest eligible `queued` Turn whose Conversation's immutable `harness_binding.harness` matches the worker's `harness`.

**Request (`ClaimTurnRequest`, all 6 fields required):**
```json
{
  "worker_id": "chobits-agy",
  "worker_instance_id": "880e8400-e29b-41d4-a716-446655440003",
  "harness": "agy",
  "supports_steer": false,
  "lease_seconds": 30,
  "wait_ms": 25000
}
```
- `worker_id` (`string`): Stable configured identifier (`CHOBITS_WORKER_ID`, default `"chobits-<harness>"`) preserved across restarts purely for diagnostics (`HarnessBinding.worker_id`). NEVER used for single-process ownership fencing or session-resume checks.
- `worker_instance_id` (`string`): Ephemeral random RFC 9562 UUIDv4 generated once in memory on Worker Process boot (shared by all concurrent pollers inside that single OS process). Persisted on server `HarnessWorkerLease` and `Attempt` rows so the Site Server enforces `1 Worker Process : 1 harness` mutual exclusion (`409 Conflict` to any competing process while a lease or `/claim` waiter is active).
- `lease_seconds`: Clamped server-side to `[1, 3600]` (recommended `30`).
- `wait_ms`: Clamped server-side to `[0, 25000]`.
- `supports_steer`: `true` only if the adapter reliably injects live `TurnSteerDirective` instructions mid-turn.

**Response (`200 ClaimedTurn` — all 10 top-level fields required — or `204 No Content`, or `409 Conflict` with `2s–5s` retry backoff):**
```json
{
  "turn_id": "550e8400-e29b-41d4-a716-446655440000",
  "attempt_id": "660e8400-e29b-41d4-a716-446655440001",
  "conversation_address": "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
  "workspace_id": "7c9e6679-7425-40de-944b-e07fc1f90ae7",
  "origin_site": "laptop",
  "origin_message_id": "msg-...",
  "input_snapshot": {
    "request_id": "...",
    "origin_site": "laptop",
    "origin_message_id": "msg-...",
    "from": "alice@laptop~11111111-2222-4333-8444-555555555555",
    "target_address": "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
    "conversation_address": "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
    "revision": 1,
    "content_hash": "<authorized-sha256-hex>",
    "payload": {
      "text": "Investigate failing cache timing",
      "model": "gemini-2.5-pro",
      "harness": "agy",
      "outcome": null,
      "turn_id": null,
      "request_message_id": null,
      "metadata": {
        "studio_thread_id": "th-...",
        "studio_thread_iid": 42,
        "studio_thread_title": "Cache timing",
        "studio_post_seq": 3,
        "studio_in_reply_to": null,
        "studio_wake_mode": "thread_wake",
        "studio_thread_path": "/threads/th-...",
        "wake_link": "chobits-thread://laptop/th-...#post-3",
        "invoked_by": "alice@laptop~11111111-2222-4333-8444-555555555555",
        "sponsored_by": null,
        "reasoning_effort": "high",
        "permission": "full-access",
        "sandbox_mode": "full-access"
      }
    },
    "attachments": [
      { "name": "trace.log", "media_type": "text/plain", "size_bytes": 1024, "sha256": "..." }
    ],
    "correspondence": [
      {
        "seq": 12,
        "origin_site": "laptop",
        "message_id": "msg-12",
        "from": "bob@laptop~22222222-3333-4444-8555-666666666666",
        "delivery_role": "cc",
        "kind": "message",
        "payload": { "text": "...", "model": null, "harness": null, "outcome": null, "turn_id": null, "request_message_id": null, "metadata": {} },
        "attachments": [],
        "issued_at": "2026-12-15T07:14:50Z",
        "received_at": "2026-12-15T07:14:51Z"
      }
    ],
    "thread_context": [
      {
        "seq": 2,
        "author": "alice@laptop~11111111-2222-4333-8444-555555555555",
        "in_reply_to": null,
        "body": "Earlier context...",
        "attachments": [],
        "created_at": "2026-12-15T07:14:40Z"
      }
    ],
    "omitted_thread_context_count": 0,
    "studio_collaboration_note": false,
    "permission_auth": {
      "requested_override": null,
      "authorized_perm": "full-access",
      "gate_approved": false,
      "escalation_authorized": false,
      "requester": "alice@laptop~11111111-2222-4333-8444-555555555555",
      "authorized_at": "2026-12-15T07:14:55Z",
      "agent_policy_version": 1,
      "worker_policy_version": 1
    },
    "included_delivery_seqs": [12],
    "mailbox_cursor_after": 14,
    "session_recovery_count": 0
  },
  "harness_binding": {
    "session_id": "",
    "harness": "agy",
    "worker_id": "",
    "permission": ""
  },
  "agent_token": "",
  "lease_expires_at": "2026-12-15T07:15:30Z"
}
```
(`ClaimedTurn.agent_token` is `""` in `local` mode or an attempt-scoped read-only bearer token in `federation` mode. `thread_context[]` carries bounded server-filtered unseen `ThreadContextPost` records in chronological ascending `seq` order, including approved unseen posts before or after `studio_post_seq`, capped at `<= 50` posts / `<= 64 KiB` with `omitted_thread_context_count` recording any truncated older posts.)

```pseudocode
function worker_claim_loop(config: WorkerConfig, adapter: HarnessAdapter):
    worker_instance_id = random_uuid_v4()   // Process lifetime; shared across concurrent attempts
    slots = Semaphore(config.max_concurrency)
    active_attempts_by_identity = map<(site, id), AttemptHandle>()   // Worker-local per-(site, id) fence

    while not shutting_down:
        slots.acquire()
        if shutting_down:
            slots.release()
            break
        req = ClaimTurnRequest(
            worker_id = config.worker_id, worker_instance_id = worker_instance_id,
            harness = config.harness_name, supports_steer = adapter.supports_steer,
            lease_seconds = 30, wait_ms = 25000
        )
        try:
            status, body = http_post("/fed/v1/worker/claim", req)
        catch network_error:
            slots.release()
            sleep_jittered(1000ms .. 3000ms)
            continue

        if status == 200:
            claimed = body as ClaimedTurn
            addr = parse_address(claimed.conversation_address)
            identity = (addr.site, addr.id)
            if identity in active_attempts_by_identity:
                // Defensive local fence: never execute two attempts for the same (site, id) concurrently.
                active_attempts_by_identity[identity].wait_until_finished()
            handle = register_active_attempt(active_attempts_by_identity, identity, claimed.attempt_id)
            spawn async task:
                try:
                    execute_claimed_attempt(config, claimed, adapter)
                finally:
                    unregister_active_attempt(active_attempts_by_identity, identity, handle)
                    slots.release()
            continue

        slots.release()   // Always release slot on every non-200 response
        if status == 204:
            sleep(config.poll_interval_ms)
        else if status == 409:
            log_warn("Another live worker owns harness " + config.harness_name)
            sleep_jittered(2000ms .. 5000ms)
        else if status in {401, 403}:
            abort_fatal("Worker authentication failed")
        else:   // 5xx or unexpected status
            sleep_jittered(1000ms .. 3000ms)
```

### 3.2 `POST /fed/v1/worker/attempts/{attempt_id}/checkpoint`

Sole per-attempt lifecycle endpoint handling `'claimed' -> 'running'`, lease extension, sole-owner `'expired_reconciling' -> 'running'` self-healing, early `session_id` crash-recovery persistence, batched opaque UTF-8 CLI frame streaming, `cancel_requested`/`steers` delivery, `"session_lost"` reporting, and terminal completion.

- **Request (`CheckpointRequest`, tagged union on `"state"`, all fields in each variant required; full serialized UTF-8 JSON body MUST be `<= 4 MiB` = `4194304` bytes):**
  1. **In-flight variant (`"state": "running"`):**
     `{ "state": "running", "checkpoint_seq": uint64, "lease_seconds": int64, "acked_steer_seq": uint64, "session_id": string, "raw_frames": string[] }`
  2. **Terminal variant (`"state": "completed" | "failed" | "cancelled"`):**
     `{ "state": ..., "checkpoint_seq": uint64, "acked_steer_seq": uint64, "harness_binding": HarnessBinding, "raw_frames": string[], "final_text": string, "summary": string }`
  3. **Lost-session variant (`"state": "session_lost"`):**
     `{ "state": "session_lost", "checkpoint_seq": uint64, "acked_steer_seq": uint64, "lost_session_id": string, "summary": string }`
- **Response (`200 CheckpointResponse`, all 8 fields required; `cancel_reason: string | null`):**
  `{ "attempt_id", "turn_id", "state", "last_checkpoint_seq", "lease_expires_at", "cancel_requested", "cancel_reason", "steers": [{ "steer_seq", "id", "instruction", "requested_by", "created_at" }] }`
- **Response & Idempotency Contract:**
  - `200 OK`: Request committed or replayed idempotently (`last_checkpoint_seq == req.checkpoint_seq`). If the server coerced a terminal or `"session_lost"` commit due to prior cancellation, `resp.state == "cancelled"` and `resp.cancel_requested == true`.
  - `401 Unauthorized` / `403 Forbidden`: Worker credential failure; abort the Worker Process immediately (`abort_fatal`).
  - `404 Not Found` or `409 Conflict` (`LeaseTerminated`): Lease expired (on `'claimed'`), attempt superseded, force-cancelled (`Archive`/`DELETE`/eviction), rival worker took ownership, or conflicting payload sent for an already-committed `checkpoint_seq`. Stop checkpointing and call `adapter.abort_execution()` immediately.
  - `400 Bad Request` / `413 Payload Too Large` / `422 Unprocessable Entity` (`ProtocolError`): Non-retryable client/framing error. Do NOT retry; mark `"terminated"` and abort execution immediately.
  - Network error / `5xx` (`TransientError`): Keep the **exact sealed request payload** (`checkpoint_seq` and all data fields byte-for-byte unchanged) and retry while buffering subsequent harness events for `checkpoint_seq + 1`.

```pseudocode
const MAX_CHECKPOINT_BODY_BYTES = 4 * 1024 * 1024   // 4 MiB serialized UTF-8 JSON body cap
const MAX_FRAME_LINE_BYTES      = 256 * 1024        // 256 KiB per raw_frame line
const MAX_PENDING_FRAME_BYTES   = 16 * 1024 * 1024  // 16 MiB backpressure ceiling on buffered stdout/stderr

// Strict pre-flight ordering, dual-mutex serialization, sealed-batch retries & 4 MiB drain:
struct AttemptCheckpointer:
    state_mu: Mutex                         // Protects buffers, phase, counters
    http_inflight_mu: Mutex                 // Serializes strictly <= 1 HTTP /checkpoint in flight
    attempt_id: UUID
    phase: "claimed" | "starting" | "running" | "committing" | "terminated" = "claimed"
    acked_seq: uint64 = 0
    acked_steer_seq: uint64 = 0
    max_enqueued_steer_seq: uint64 = 0
    session_id: string = claimed_turn.harness_binding.session_id   // "" on brand-new agent
    pending_session_id: string? = null
    pending_frames: list<string> = []
    pending_frame_bytes: uint64 = 0
    last_ack_at: Timestamp = current_timestamp()
    last_cancel_reason: string? = null
    sealed_inflight: CheckpointRequest? = null

    function bind_session(new_sid: string):
        s = trim(new_sid)
        with lock(state_mu):
            if s == "" or s == session_id or s == pending_session_id:
                return   // Ignore empty or redundant session_id updates
            pending_session_id = s

    // `chobits-core` batches ordinary progress on its 100 ms default tick.
    // Wake early on session binding, 64 frames, 2 MiB of buffered frame bytes,
    // or 64 status updates. Terminal checkpoints drain trailing data immediately.
    // Adjacent running updates for the same step ID and kind may coalesce.
    // Preserve start and finish transitions even within a single checkpoint.
    function emit_frames(lines: list<string>):
        // Child stdout and stderr MUST be read on separate concurrent non-blocking tasks using lossy UTF-8 decoding.
        for raw_line in lines:
            line = truncate_valid_utf8(decode_utf8_lossy(raw_line), MAX_FRAME_LINE_BYTES)
            line_bytes = byte_len(utf8(line))
            // Apply bounded 16 MiB backpressure before appending so runaway child output cannot OOM the worker.
            wait_while(with lock(state_mu): phase not in {"committing", "terminated"} and pending_frame_bytes + line_bytes > MAX_PENDING_FRAME_BYTES)
            with lock(state_mu):
                if phase == "terminated":
                    return
                pending_frames.append(line)
                pending_frame_bytes += line_bytes

    function apply_ack_steers_locked(resp: CheckpointResponse):
        for s in resp.steers:
            if s.steer_seq > max_enqueued_steer_seq:
                max_enqueued_steer_seq = s.steer_seq
                enqueue_control_steer(s)

    function enter_running() -> bool:
        // Mandatory seq=0 barrier BEFORE delivering any prompt (stdio write or one-shot stdin/launch).
        with lock(state_mu):
            if phase != "claimed":
                return false
            phase = "starting"
            req = RunningCheckpoint(
                state = "running", checkpoint_seq = 0, lease_seconds = 30,
                acked_steer_seq = acked_steer_seq,
                session_id = claimed_turn.harness_binding.session_id,
                raw_frames = []
            )

        resp = post_checkpoint_with_bounded_retry(req)   // Bounded retry on 5xx/network; stops on 4xx
        if resp is AuthFatal:
            abort_fatal("Worker authentication failed")
        if resp is LeaseTerminated or resp is ProtocolError or resp is RetryExhausted:
            with lock(state_mu):
                phase = "terminated"; pending_session_id = null; clear(pending_frames)
            adapter.abort_execution()
            return false

        with lock(state_mu):
            last_ack_at = current_timestamp()
            apply_ack_steers_locked(resp)   // Dedup steers even if delivered on seq=0
            if resp.cancel_requested:
                last_cancel_reason = resp.cancel_reason
                pending_session_id = null; clear(pending_frames)
                phase = "running"
        if resp.cancel_requested:
            commit_terminal(
                outcome = "cancelled", binding = claimed_turn.harness_binding,
                final_text = "", summary = last_cancel_reason ?? "Cancelled before execution"
            )
            return false

        with lock(state_mu):
            phase = "running"

        // Flush ALL buffered pre-flight session_id and frames (seq=1..N) and propagate any cancellation/abort.
        while has_pending_data():
            flush_res = flush_sealed_data_checkpoint(retry_barrier = true)
            if flush_res == "aborted":
                with lock(state_mu):
                    pending_session_id = null; clear(pending_frames)
                return false
            if flush_res == "cancelled":
                with lock(state_mu):
                    clear(pending_frames)
                    cur_binding = HarnessBinding(
                        session_id = session_id, harness = claimed_turn.harness_binding.harness,
                        worker_id = config.worker_id, permission = effective_permission
                    )
                commit_terminal(
                    outcome = "cancelled", binding = cur_binding,
                    final_text = "", summary = last_cancel_reason ?? "Cancelled during startup"
                )
                return false
        return true

    function checkpoint_loop_tick():
        // Periodic tick performs strictly 1 HTTP attempt per tick (never blocks heartbeat cadence in an inner loop).
        with lock(state_mu):
            if phase != "running":
                return
            has_sealed = (sealed_inflight is not null)
            has_data = (pending_session_id is not null or pending_frames is not empty)
            idle_due = (current_timestamp() - last_ack_at >= CHOBITS_HEARTBEAT_INTERVAL_MS)

        if has_sealed:
            res = attempt_sealed_once()           // Retries exact sealed_inflight; pauses idle heartbeats
            handle_tick_outcome(res)
        else if has_data:
            res = flush_sealed_data_checkpoint(retry_barrier = false)   // Seals checkpoint_seq = acked_seq + 1
            handle_tick_outcome(res)
        else if idle_due:
            res = send_idle_heartbeat()           // checkpoint_seq = acked_seq, current session_id, raw_frames = []
            handle_tick_outcome(res)

    function send_idle_heartbeat() -> "ok" | "cancelled" | "transient" | "aborted":
        with lock(state_mu):
            if phase != "running" or sealed_inflight is not null:
                return "ok"
            req = RunningCheckpoint(
                state = "running", checkpoint_seq = acked_seq, lease_seconds = 30,
                acked_steer_seq = acked_steer_seq, session_id = session_id, raw_frames = []
            )
        resp = post_checkpoint_once(req)
        return process_running_response(req, resp, is_sealed = false)

    function handle_tick_outcome(res: "ok" | "cancelled" | "transient" | "aborted"):
        if res == "aborted":
            adapter.abort_execution()
        else if res == "cancelled":
            enqueue_control_cancel(last_cancel_reason ?? "Cancelled by server")
        // "transient" leaves sealed_inflight intact for the next tick (or commit_terminal barrier).

    function flush_sealed_data_checkpoint(retry_barrier: bool) -> "ok" | "cancelled" | "transient" | "aborted":
        with lock(state_mu):
            next_sid = pending_session_id ?? session_id
            batch = take_up_to_64_lines_fitting_json_4MiB(pending_frames, next_sid, acked_seq + 1, acked_steer_seq)
            pending_frame_bytes -= sum(byte_len(utf8(x)) for x in batch)
            sealed_inflight = RunningCheckpoint(
                state = "running", checkpoint_seq = acked_seq + 1,
                lease_seconds = 30, acked_steer_seq = acked_steer_seq,
                session_id = next_sid, raw_frames = batch
            )
            pending_session_id = null
        return attempt_sealed_with_retry() if retry_barrier else attempt_sealed_once()

    function process_running_response(req: RunningCheckpoint, resp, is_sealed: bool) -> "ok" | "cancelled" | "transient" | "aborted":
        if resp is AuthFatal:
            abort_fatal("Worker authentication failed")
        if resp is TransientError:
            return "transient"
        if resp is LeaseTerminated or resp is ProtocolError:
            with lock(state_mu):
                phase = "terminated"; sealed_inflight = null
            adapter.abort_execution()
            return "aborted"
        with lock(state_mu):
            last_ack_at = current_timestamp()
            acked_seq = resp.last_checkpoint_seq
            if is_sealed:
                session_id = req.session_id   // Derived directly from sealed RunningCheckpoint.session_id
                sealed_inflight = null
            apply_ack_steers_locked(resp)
            if resp.cancel_requested:
                last_cancel_reason = resp.cancel_reason
                return "cancelled"
        return "ok"

    function commit_session_lost(lost_session_id: string, summary: string):
        // Valid strictly when claimed.harness_binding.session_id != "" and acked_seq == 0.
        with lock(state_mu):
            if phase in {"committing", "terminated"} or acked_seq != 0 or claimed_turn.harness_binding.session_id == "":
                return
            phase = "committing"
            req = SessionLostCheckpoint(
                state = "session_lost", checkpoint_seq = 1, acked_steer_seq = acked_steer_seq,
                lost_session_id = lost_session_id, summary = truncate_valid_utf8(summary, 16 * 1024)
            )
            sealed_inflight = req
        post_checkpoint_with_bounded_retry(req)
        with lock(state_mu):
            sealed_inflight = null; phase = "terminated"

    function commit_terminal(outcome: "completed" | "failed" | "cancelled", binding: HarnessBinding, final_text: string, summary: string):
        // Never send "completed" directly from "claimed" (only "failed" or "cancelled" allowed before enter_running()).
        with lock(state_mu):
            if phase in {"committing", "terminated"}:
                return
            was_running = (phase == "running")
            phase = "committing"

        if sealed_inflight is not null:
            prev_res = attempt_sealed_with_retry()
            if prev_res == "aborted":
                return
            if prev_res == "cancelled" and outcome != "cancelled":
                outcome = "cancelled", final_text = "", summary = last_cancel_reason ?? "Cancelled"
                with lock(state_mu): clear(pending_frames)

        // Drain excess frames via intermediate RunningCheckpoint batches when running (and non-cancelled) so zero frames truncate.
        while was_running and outcome != "cancelled":
            with lock(state_mu):
                needs_drain = (pending_session_id is not null)
                              or (len(pending_frames) > 64)
                              or (pending_frames is non-empty and serialized_utf8_json_bytes(
                                  TerminalCheckpoint(outcome, acked_seq + 1, acked_steer_seq, binding, pending_frames, final_text, summary)
                              ) > MAX_CHECKPOINT_BODY_BYTES)
            if not needs_drain:
                break
            flush_res = flush_sealed_data_checkpoint(retry_barrier = true)
            if flush_res == "aborted":
                return
            if flush_res == "cancelled":
                outcome = "cancelled", final_text = "", summary = last_cancel_reason ?? "Cancelled"
                with lock(state_mu): clear(pending_frames)
                break

        with lock(state_mu):
            // If committing directly from "claimed" ("failed" | "cancelled") or post-cancellation, drop frames if body > 4 MiB.
            if (not was_running or outcome == "cancelled") and pending_frames is non-empty:
                if serialized_utf8_json_bytes(TerminalCheckpoint(outcome, acked_seq + 1, acked_steer_seq, binding, pending_frames, final_text, summary)) > MAX_CHECKPOINT_BODY_BYTES:
                    clear(pending_frames)
            trailing = take_all(pending_frames)
            pending_frame_bytes = 0
            safe_summary = truncate_valid_utf8(summary, 16 * 1024)
            req = TerminalCheckpoint(
                state = outcome, checkpoint_seq = acked_seq + 1, acked_steer_seq = acked_steer_seq,
                harness_binding = binding, raw_frames = trailing,
                final_text = final_text, summary = safe_summary
            )
            if serialized_utf8_json_bytes(req) > MAX_CHECKPOINT_BODY_BYTES:
                // Even with raw_frames = [], final_text exceeds 4 MiB; fail cleanly with actionable diagnostic summary.
                req = TerminalCheckpoint(
                    state = ("cancelled" if outcome == "cancelled" else "failed"),
                    checkpoint_seq = acked_seq + 1, acked_steer_seq = acked_steer_seq,
                    harness_binding = binding, raw_frames = [], final_text = "",
                    summary = "Turn final_text exceeded 4 MiB wire limit; write large outputs to workspace files and reference chobits-file://<rel_path>"
                )
            sealed_inflight = req

        post_checkpoint_with_bounded_retry(req)
        with lock(state_mu):
            sealed_inflight = null; phase = "terminated"
```

- **One-shot CLI adapters (`agy`):** Perform only non-prompt pre-flight checks (binary lookup, workspace creation) before `enter_running()`, launch the CLI subprocess strictly after `enter_running()` returns `true`, and deliver the prompt via **`stdin` + EOF** (never via `argv`, preventing `ARG_MAX` limits and `ps` exposure). When resuming a stored `claimed.harness_binding.session_id != ""`, hold initial frames locally until the CLI confirms session resume or exits with explicit session-not-found (so `acked_seq` remains `0` and `commit_session_lost()` remains valid on the server).

---

## 4. Turn Execution Semantics

### 4.1 Server-Authoritative Workspace Resolution & Attachment URLs

Workers derive the Turn's working directory directly from server-authorized metadata and always create an isolated subdirectory under `<workspaces_dir>`:

```pseudocode
function resolve_workspaces_root(config: WorkerConfig) -> Path:
    raw = config.workspaces_dir                           // From CHOBITS_WORKSPACES_DIR or config.json
          ?? (config.state_dir + "/workspaces")
    return canonical_absolute_path(raw)

function slugify_workspace_key(key: string) -> string | Error:
    // Identical to server-spec.md Section 6:
    // Keeps ASCII [A-Za-z0-9._-], maps '@' -> "_at_", maps all other characters -> '_'.
    out = ""
    for each ch in key:
        if ch in ['A'..'Z', 'a'..'z', '0'..'9', '.', '_', '-']:
            out += ch
        else if ch == '@':
            out += "_at_"
        else:
            out += '_'
    if out in {"", ".", ".."}:
        fail("Invalid workspace key: " + key)
    return out

function resolve_turn_workspace(config: WorkerConfig, claimed: ClaimedTurn) -> Path:
    thread_id = trim(claimed.input_snapshot.payload.metadata["studio_thread_id"] ?? "")
    if thread_id != "":
        // Authoritative Thread workspace shared by all participating Conversations.
        workspace_key = thread_id
    else:
        // Direct mail: key on immutable (<site>, claimed.workspace_id) so both <name> renames AND
        // "session_lost" account replacements preserve direct-mail workspace directory continuity.
        addr = parse_address(claimed.conversation_address)
        workspace_key = "conv-" + addr.site + "-" + claimed.workspace_id

    slug = slugify_workspace_key(workspace_key)
    dir_path = resolve_workspaces_root(config) + "/" + slug
    ensure_directory_exists(dir_path, mode = 0700)   // mkdir -p; NEVER run turns in bare worker process cwd
    return dir_path
```

**Workspace-independent harness session storage:** Because a single Agent Conversation may participate across multiple Threads (each with a distinct `<turn_working_dir>`), harness adapters MUST store and resume native sessions by `session_id` independently of the current working directory (configured under `sandbox.harness_state_dirs` rather than keying native session files exclusively to `cwd`).

**Attachment URL exposure:** Workers MUST NOT pre-download attachments onto disk. `unique_attachments(snap)` deduplicates `AttachmentManifest` items by lowercase 64-hex `sha256` across `input_snapshot.attachments`, `input_snapshot.correspondence[].attachments`, and `input_snapshot.thread_context[].attachments`, exposing plain `{server_url}/fed/v1/blobs/{sha256}` URLs in the prompt so agents fetch needed files directly via shell tools (`curl`, scripts, etc.).

### 4.2 1:1 Session Binding & Lost-Session Self-Recovery

Each Agent Account (`<name>@<site>~<id>`) maps **1:1** to one native harness session on an immutable `harness`. Shared memory across Conversations lives in the Thread (`[Wake-up Context]`, Thread summary, and workspace files) rather than cross-harness session migration.

Concrete 4-field `HarnessBinding` record (all string fields; `""` when unset):
- `session_id`: Native harness session ID (`""` until bound)
- `harness`: Immutable `harness` name for this Conversation
- `worker_id`: Diagnostic `worker_id` that last ran the session (`""` until bound; never used to reject session resume)
- `permission`: Active normalized permission tier (`"full-access"`, `"workspace-write"`, `"read-only"`, or `""`)

**Execution rules:**
1. **`harness_binding.session_id == ""` (initial turn):** Start a fresh native harness session using current `model`, `reasoning_effort`, and authoritative `effective_permission`, buffer pre-flight `session_id`, and persist after `enter_running()`.
2. **`harness_binding.session_id != ""` (resume turn):** Resume `harness_binding.session_id` on the same immutable `harness`. If `effective_permission != harness_binding.permission`, discard/relaunch any incompatible `Warm-Idle` child with the updated permission flags while resuming the same `session_id`.
3. **Missing native session (`"state": "session_lost"`):** Strictly when `claimed.harness_binding.session_id != ""` and resuming that exact ID fails with explicit session-not-found (`thread/resume` unknown session, `--conversation` rejected, or daemon `404 /v1/sessions/{id}`) **before** any turn work or frame/session checkpoint has committed (`last_checkpoint_seq == 0`), call `commit_session_lost(claimed.harness_binding.session_id, summary)` (`checkpoint_seq = 1`) and stop cleanly. Workers MUST NOT report `"session_lost"` merely because `worker_id` changed.

### 4.3 Prompt Construction

```pseudocode
function build_turn_prompt(server_url: string, claimed: ClaimedTurn) -> string:
    sections = []
    snap = claimed.input_snapshot
    meta = snap.payload.metadata
    all_attachments = unique_attachments(snap)
    allowed_hashes = { lowercase(att.sha256) for att in all_attachments }

    // Server guarantees snap.correspondence and snap.thread_context contain strictly
    // approved/eligible items (never held, rejected, invalidated, withdrawn, expired, or queued job_requests).
    if snap.correspondence is non-empty:
        lines = ["New mailbox correspondence since last turn:"]
        for c in snap.correspondence:
            c_text = rewrite_blobs_to_http(c.payload.text, server_url, allowed_hashes)
            if c.kind == "result":
                outcome_tag = " outcome=" + (c.payload.outcome ?? "unknown")
                req_tag = (" request_message_id=" + c.payload.request_message_id if c.payload.request_message_id is not null else "")
                lines.append("- [result" + outcome_tag + req_tag + "] from " + c.from + ": " + c_text)
            else:
                lines.append("- [" + c.kind + "] from " + c.from + ": " + c_text)
        sections.append(join(lines, "\n"))

    if trim(meta["studio_thread_id"] ?? "") != "":
        // Server-derived Thread context header [Wake-up Context]:
        // Includes HTTP API URL {server_url}/fed/v1/threads/{thread_id}#post-{post_seq},
        // canonical URI chobits-thread://{origin_site}/{thread_id}#post-{post_seq},
        // #iid, title, studio_in_reply_to (when non-null), full canonical invoked_by (<name>@<site>~<id>),
        // discover URL {server_url}/fed/v1/discover, and whenever claimed.agent_token != "" (federation mode):
        // "Authorization: Bearer <agent_token>" for read-only Thread, discover, and blob GETs.
        sections.append(format_thread_wake_context(server_url, snap, claimed.agent_token))
    else if snap.origin_message_id != "" or claimed.agent_token != "":
        // Direct-mail / result_wake header [Wake-up Context]:
        // Includes origin_message_id, full canonical from/invoked_by, discover URL {server_url}/fed/v1/discover,
        // and whenever claimed.agent_token != "" (federation mode): "Authorization: Bearer <agent_token>"
        // for read-only /fed/v1/blobs/{sha256} and /fed/v1/discover GETs.
        sections.append(format_mail_wake_context(server_url, snap, claimed.agent_token))

    if snap.thread_context is non-empty or snap.omitted_thread_context_count > 0:
        tc_lines = ["Thread #" + meta["studio_thread_iid"] + " (" + meta["studio_thread_title"] + ") — unseen thread context since your last turn (chronological):"]
        if snap.omitted_thread_context_count > 0:
            tc_lines.append("[" + snap.omitted_thread_context_count + " older unseen post(s) omitted due to context cap; GET {server_url}/fed/v1/threads/" + meta["studio_thread_id"] + " for full history]")
        for p in snap.thread_context:
            // Includes approved unseen posts both before and after studio_post_seq in ascending seq order.
            reply_tag = (" (reply to #" + p.in_reply_to + ")" if p.in_reply_to is not null else "")
            p_text = rewrite_blobs_to_http(p.body, server_url, allowed_hashes)
            tc_lines.append("[#" + p.seq + reply_tag + " @" + p.author + "]: " + trim(p_text))
        tc_lines.append("---")
        sections.append(join(tc_lines, "\n"))

    body_text = rewrite_blobs_to_http(snap.payload.text, server_url, allowed_hashes)
    sections.append(body_text)

    if snap.studio_collaboration_note:
        sections.append("[Studio Collaboration Note: You share this thread workspace and context with other participants. If you have nothing substantive or new to add to this turn, respond with exact `[NO_REPLY]` and nothing else.]")

    // Always list full attachment metadata (name, size_bytes, media_type, sha256, url) even when also referenced inline.
    if all_attachments is non-empty:
        att_lines = ["Attachments (download via curl from url if needed):"]
        for att in all_attachments:
            att_lines.append("- " + att.name + " (size=" + att.size_bytes + " bytes, type=" + att.media_type + ", sha256=" + att.sha256 + ", url=" + server_url + "/fed/v1/blobs/" + att.sha256 + ")")
        sections.append(join(att_lines, "\n"))

    return join(non_empty(sections), "\n\n")
```
(Every sender identity in prompts MUST preserve full `<name>@<site>~<id>`. `rewrite_blobs_to_http` rewrites strictly `chobits-blob://sha256/<64-lower-hex>/<path>` tokens whose lowercase 64-hex `sha256` appears in `allowed_hashes` to `{server_url}/fed/v1/blobs/<64-lower-hex>`, preserving trailing sentence punctuation and leaving unattached/arbitrary `chobits-blob://` tokens untouched. Both `ClaimedTurn.input_snapshot.correspondence` and `ClaimedTurn.input_snapshot.thread_context` are pre-filtered by the Site Server at Turn admission; workers MUST construct prompt correspondence exclusively from `ClaimedTurn.input_snapshot` and MUST NOT read unfiltered `/conversations/{address}/mailbox` or unfiltered Thread post entries into prompts.)

### 4.4 Hints & Print-and-Forget Outbound Conventions

- **Model hint:** trimmed non-empty `input_snapshot.payload.model`.
- **Reasoning effort hint:** trimmed non-empty `metadata.reasoning_effort` -> `metadata.effort` -> `payload.reasoning_effort`.
- **Print-and-forget outbound communication:** Agents emit canonical `@<name>@<site>~<id>` mentions and `chobits-file://<rel_path>` workspace references in plaintext `final_text`. Strictly when `"state": "completed"` commits without cancellation coercion, the Site Server ingests referenced files, creates Thread posts, applies Mail Gate holds, and dispatches downstream turns. `"failed"` and `"cancelled"` never publish Thread posts or scan mentions.

### 4.5 Control Directives (`cancel` & `steer`)

- **Cancel:** Whenever `CheckpointResponse.cancel_requested` is `true`, forward cancel/interrupt to the active harness execution (`turn/interrupt`, `POST /v1/sessions/{id}/cancel`, or `SIGTERM`) and commit terminal `state = "cancelled"`. If a concurrent terminal or `"session_lost"` commit lost a server-side race against `/cancel`, the server coerces the commit to `"cancelled"` (`200 OK`, `cancel_requested = true`) and suppresses post publication and wakes; if Account `Archive` or `DELETE` force-cancelled the Turn (`current_attempt_id = null`), `/checkpoint` returns `409 Conflict` (`LeaseTerminated`) and the worker terminates its active child process immediately.
- **Steer:** When `CheckpointResponse.steers` is non-empty and `supports_steer == true`, forward directives in ascending `steer_seq` order and advance `acked_steer_seq` cumulatively.

---

## 5. Permissions & OS Process Sandbox

### 5.1 Environment Variable Scrubbing

```pseudocode
function is_sensitive_sandbox_env(key: string) -> bool:
    u = uppercase(key)
    return ("SPIFFE" in u) or ("SPIRE" in u)
        or (u starts_with any of {"BAO_", "VAULT_", "CHOBITS_BAO", "CHOBITS_MCP", "CHOBITS_TLS_", "CHOBITS_DATABASE_"})
        or (u in {"CHOBITS_CONFIG_FILE", "CHOBITS_WORKER_TOKEN", "CHOBITS_AUTH_PROXY_TOKEN", "DATABASE_URL"})

function scrub_child_environment(parent_env: map<string, string>) -> map<string, string>:
    return { k: v for (k, v) in parent_env if not is_sensitive_sandbox_env(k) }
```
Provider authentication variables required by the harness itself MUST remain intact. In `local` mode (`agent_token == ""`), loopback HTTP requests intentionally share `local-owner` authority; deployments requiring privilege separation between human approvers and harness subprocesses MUST run in `federation` mode (`CHOBITS_AUTH_PROXY_TOKEN` scrubbed; child receives only attempt-scoped read-only `agent_token`).

### 5.2 Filesystem Masking (`bubblewrap`) & Parent-Death Cleanup

```pseudocode
function build_sandboxed_command(
    cmd: list<string>,
    effective_permission: "read-only" | "workspace-write" | "full-access",
    turn_working_dir: Path,
    workspaces_root: Path,
    state_dir: Path?,
    bwrap_bin: Path?,
    configured_mask_paths: list<Path>,
    harness_state_dirs: list<Path>
) -> list<string>:
    if bwrap_bin is null:
        return cmd   // Process launch still configures PR_SET_PDEATHSIG(SIGTERM) & isolated process group.

    canon_turn_dir = canonicalize_realpath(turn_working_dir)
    raw_masks = configured_mask_paths ++ {"/run/spire", "/run/openbao", workspaces_root, process_cwd + "/.chobits"}
                ++ ([state_dir] if state_dir is not null else [])
    masks = unique(canonicalize_realpath(m) for m in raw_masks if path_exists_on_host(m))

    // 1. Permission-tiered root filesystem mount:
    if effective_permission == "full-access":
        wrapped = [bwrap_bin, "--bind", "/", "/"]
    else:
        // "workspace-write" and "read-only" mount host filesystem read-only + private /tmp
        wrapped = [bwrap_bin, "--ro-bind", "/", "/", "--tmpfs", "/tmp"]

    // 2. PID & device isolation (--unshare-pid MUST precede --proc /proc):
    wrapped.extend(["--unshare-pid", "--dev", "/dev", "--proc", "/proc"])

    // 3. Under "workspace-write" / "read-only", bind-mount harness native session state dirs writable
    //    so harnesses (codex, agy) can persist session storage without EROFS (never overriding masked secrets).
    if effective_permission in {"workspace-write", "read-only"}:
        for d in unique(canonicalize_realpath(p) for p in harness_state_dirs if path_exists_on_host(p)):
            if not (d is_inside any m in masks):
                wrapped.extend(["--bind", d, d])

    // 4. Mask secrets, site state, and sibling workspaces (directories via --tmpfs, regular files via /dev/null):
    for m in masks:
        if is_directory(m):
            wrapped.extend(["--tmpfs", m])
        else if is_regular_file(m):
            wrapped.extend(["--ro-bind", "/dev/null", m])

    // 5. Mount ONLY the active turn's workspace LAST (after masks), keeping secrets and sibling workspaces hidden:
    if effective_permission == "read-only":
        wrapped.extend(["--ro-bind", canon_turn_dir, canon_turn_dir])
    else:
        wrapped.extend(["--bind", canon_turn_dir, canon_turn_dir])

    wrapped.extend(["--chdir", canon_turn_dir, "--die-with-parent", "--"])
    return wrapped ++ cmd
```

- **Parent-death & process-group cleanup (Linux):** Even without `bwrap`, subprocess workers MUST spawn harness children from a **dedicated process-lifetime spawner OS thread** (never an ephemeral thread-pool worker whose thread exit would prematurely trigger `PDEATHSIG`), call `prctl(PR_SET_PDEATHSIG, SIGTERM)` in the child followed immediately by verifying `getppid() == expected_parent_pid` (exiting if the parent already died), isolate every child in its own process group (`setpgid(0, 0)`), and terminate cancelled/aborted children via `kill(-pgid, SIGTERM)` followed by `kill(-pgid, SIGKILL)` after a bounded grace timeout.

### 5.3 Server-Authoritative Permission Normalization & Harness Flags

Workers treat server-derived `ClaimedTurn.input_snapshot.payload.metadata.permission` (and `sandbox_mode`) as authoritative when present:

```pseudocode
function normalize_permission(raw: string?) -> "read-only" | "workspace-write" | "full-access" | null:
    if raw is null: return null
    norm = replace(lowercase(trim(raw)), "_", "-")
    match norm:
        "" | "default" | "inherit"               => return null
        "read-only" | "readonly" | "read" | "ro" => return "read-only"
        "workspace-write" | "write" | "rw"       => return "workspace-write"
        "full-access" | "danger-full-access" | "full" | "admin" => return "full-access"
        _ => fail / reject invalid permission

function resolve_effective_permission(config: WorkerConfig, claimed: ClaimedTurn) -> "read-only" | "workspace-write" | "full-access":
    meta = claimed.input_snapshot.payload.metadata
    server_auth = normalize_permission(meta["permission"]) ?? normalize_permission(meta["sandbox_mode"])
    if server_auth is not null:
        return server_auth   // Authoritative tier authorized and stamped by the Site Server

    // Fallback strictly when server metadata omits permission (validated at startup):
    return normalize_permission(config.harness_permission)
        ?? normalize_permission(config.default_permission)
        ?? "full-access"
```

| Canonical Tier | Codex (`app-server`) | Oh My Pi (`omp --mode rpc`) | Antigravity CLI (`agy`) *(PTY default)* | Claude Code (`claude`) *(PTY default)* |
|---|---|---|---|---|
| `full-access` *(default)* | `sandbox="danger-full-access"`, `approvalPolicy="never"` | `--mode rpc` | `--mode auto --dangerously-skip-permissions` | `--permission-mode bypassPermissions --dangerously-skip-permissions` |
| `workspace-write` | `sandbox="workspace-write"`, `approvalPolicy="never"` | `--mode rpc` | `--mode accept-edits --dangerously-skip-permissions` | `--permission-mode acceptEdits --dangerously-skip-permissions` |
| `read-only` | `sandbox="read-only"`, `approvalPolicy="never"` | `--mode rpc --tools read,grep,find,ls` | `--mode plan` | `--permission-mode plan` |

*(Both `agy-chan` and `claude-chan` default to **interactive PTY input + loopback plugin/hooks + JSONL transcript output** pooled in `WarmSessionPool` with `supports_steer = true`. `claude-chan` passes inline `--settings <json>` using hybrid hooks (`type: "command"` via `--hook-relay` for `SessionStart`/`SessionEnd`, `type: "http"` for turn/tool events and `Stop.last_assistant_message`). `agy-chan` stages `chobits-bridge` under `$HOME/.gemini/config/plugins/chobits-bridge/` using `--hook-relay` and tails `transcript_full.jsonl`. Set `CHOBITS_AGY_TRANSPORT=pipe` / `CHOBITS_CLAUDE_TRANSPORT=pipe` — or `worker.{agy,claude}.transport = "pipe"` — to opt back into the legacy one-shot `--input-format text --output-format stream-json` flags. `/btw` retains its one-shot read-only mode.)*

### 5.4 `/btw` Ephemeral Side-Query Wrapper

All workers wrap execution with `BtwWorkerWrapper` (`workers/crates/chobits-core/src/runtime.rs`) to handle Studio UI ephemeral side queries without mutating the Conversation's bound native session or warm pool:

- **Detection:** Triggered when `metadata.studio_wake_mode` is one of `summary_refresh`, `btw`, `next_prompt`, `suggest_next_prompt`, `prompt_guess`, `quote_ask`, `btw_quote`; when `metadata.btw == true`, `metadata.turn_mode == "btw"`, or `metadata.ephemeral == true`; or when the prompt text starts with `/btw` (optionally preceded by `@mention` tokens).
- **Invariants:** Forces `effective_permission = "read-only"`, sets `AttemptCheckpointer(preserve_session=True)` (suppressing `bind_session()` updates and pinning terminal `harness_binding.session_id` / `permission` to `ClaimedTurn.harness_binding`), never acquires or releases `WarmSessionPool` entries, and never commits `"session_lost"` (converting unavailable sessions to `"failed"`).
- **Per-harness execution:**
  - **`codex`:** Calls `thread/fork` with `ephemeral: true` and `sandbox: "read-only"` on a dedicated short-lived child (falling back to ephemeral `thread/start` if `thread/fork` is unavailable or the thread is missing).
  - **`omp`:** Loads `bound_session_id` via `switch_session` with `--tools read,grep,find,ls` and sends native `{"type": "btw", "question": ...}` (falling back to `fork` + temp `.jsonl` cleanup, or `--no-session` `prompt` if unsupported or missing).
  - **`agy`:** Runs `--mode plan` without `--conversation <bound_sid>` and best-effort cleans up the ephemeral conversation via `agy conversations clean --yes <ephemeral_sid>`.
  - **`claude`:** Runs `--permission-mode plan --permission-prompts none --no-session-persistence` with `--resume <bound_sid> --fork-session` when bound (falling back to stateless `--no-session-persistence` if the transcript is unavailable).

*(For `agy`, resume turns append `--conversation <session_id>`, and the rendered prompt is always written to `stdin` followed by EOF. Bare `--print` is omitted because `agy` 1.5.29 parses `--print` as `--print="<prompt>"`, which consumes `--output-format` and rejects stdin when empty; `--input-format text --output-format stream-json` enters headless print mode cleanly. Harnesses MUST NOT pass internal network-blocking flags such as `agy --sandbox` by default, because agent `bash` tools require HTTP access to the local Site Server and external tooling inside the outer worker `bwrap` sandbox.)*

---

## 6. Concurrency & Warm Session Pool

Subprocess-mode Worker Processes MAY retain a bounded LRU pool of **`Warm-Idle`** Harness Child Processes (`active_processes <= max_concurrency`, `warm_idle_processes <= max_warm_sessions`, `live_children <= max_concurrency + max_warm_sessions`). A dedicated periodic reaper timer MUST invoke `reap_expired_idle(now)` while `slots` is non-empty so idle children are terminated promptly after `session_idle_ttl_secs` even when no new turns arrive.

```pseudocode
struct WarmSessionPool:
    max_warm_sessions: int
    session_idle_ttl_secs: int
    slots: LRU_Map<key = ((site, id), session_id, effective_permission, working_dir, model_hint, reasoning_effort_hint), child = WarmChild>

    function acquire(conv_addr: Address, session_id: string, perm: Permission, working_dir: Path, model_hint: string?, effort_hint: string?) -> ChildProcess:
        identity = (conv_addr.site, conv_addr.id)   // Excludes mutable <name>
        key = (identity, session_id, perm, working_dir, model_hint ?? "", effort_hint ?? "")
        if key in slots and slots[key].is_alive():
            return pop slots[key]   // Warm-Idle -> Active

        // Incompatible session_id, permission, working_dir, model, or effort for same (site, id): close stale warm child.
        terminate_any_warm_entries_for(identity)
        return spawn_harness_child(session_id, perm, working_dir, model_hint, effort_hint)

    function release(key, child: ChildProcess, outcome: "completed" | "failed" | "cancelled" | "session_lost", cancelled_or_aborted: bool):
        // Pool STRICTLY on clean non-cancelled "completed" turns; terminate on failure, cancellation, session_lost, or abort.
        if outcome == "completed" and not cancelled_or_aborted and max_warm_sessions > 0 and child.is_alive():
            while len(slots) >= max_warm_sessions:
                terminate_process_group(pop_lru(slots))   // Warm-Idle -> Sleeping
            put slots[key] = child (last_used_at = now)
        else:
            terminate_process_group(child)                // Active -> Sleeping (0 OS processes)

    function reap_expired_idle(now: Timestamp):
        for (key, child) in slots where (now - child.last_used_at) > session_idle_ttl_secs:
            remove slots[key]; terminate_process_group(child)
```

---

## 7. Language-Neutral Worker Adapter Interface & Acceptance Criteria

### 7.1 Adapter Interface Contract

Any language implementation of a Chobits harness adapter implements the following contract:

```pseudocode
interface HarnessAdapter:
    harness_name: string
    supports_steer: bool
    function execute_turn(ctx: TurnContext) -> TurnResult
    function abort_execution()                      // Interrupts/kills active child (-pgid) or cancels remote daemon session

record TurnResult:
    state: "completed" | "failed" | "cancelled" | "session_lost"
    final_text: string
    summary: string
    harness_binding: HarnessBinding   // { session_id, harness, worker_id, permission }

interface TurnContext:
    working_dir: Path               // Always-derived <workspaces_dir>/<slug>
    effective_permission: "read-only" | "workspace-write" | "full-access"
    function bound_session_id() -> string
    function build_prompt() -> string
    function model_hint() -> string?
    function reasoning_effort_hint() -> string?
    function poll_control() -> ControlEvent?        // { kind: "steer" | "cancel", steer_seq, instruction }
    function enter_running() -> bool                // Commits mandatory seq=0 before prompt delivery; flushes pre-flight buffers as seq=1
    function bind_session(session_id: string)       // Buffers pre-flight or triggers sealed checkpoint once running (ignores empty/no-op)
    function emit_frames(lines: list<string>)       // Lossy UTF-8, 256 KiB line cap, 16 MiB backpressure; buffers pre-flight or feeds checkpoint stream
```

### 7.2 Acceptance Checklist

Every worker implementation MUST pass verification for all items below:

- [ ] **Startup, slot safety, fencing & shutdown:** Fails fast on invalid `worker.permission` / `CHOBITS_AGENT_PERMISSION`; releases acquired concurrency slots on every `204`, `409`, `5xx`, or network-error `/claim` response (`finally`-guarded on `200` execution); enforces worker-local `(site, id)` concurrency fencing; sends a process-lifetime UUIDv4 `worker_instance_id` on `/claim` (`409 Conflict` retries with `2s–5s` backoff under `1 worker : 1 harness`, `401`/`403` aborts fatally); on `SIGINT`/`SIGTERM`, sets `shutting_down = true`, never fails unstarted `'claimed'` attempts, aborts `'running'` attempts with best-effort bounded `"failed"` commit, and terminates all `Warm-Idle` children; delivers one-shot CLI prompts via `stdin` + EOF strictly after `enter_running()` commits `seq=0` and flushes pre-flight buffers (propagating every failure/cancellation), holding pre-resume frames until stored `session_id` resume succeeds or triggers `commit_session_lost()`.
- [ ] **Unified checkpoint, sole-owner self-healing, 4 MiB drain & backpressure:** Serializes `/checkpoint` calls (`state_mu` + `http_inflight_mu`, `<= 1` HTTP request in flight); executes single-attempt ticks vs bounded-retry barriers; reads child `stdout`/`stderr` concurrently with lossy UTF-8 decoding, `256 KiB` valid-UTF-8 line truncation, and `16 MiB` `pending_frames` backpressure; retains byte-for-byte unchanged sealed payloads (`checkpoint_seq >= 1`) across `5xx`/network retries while pausing idle heartbeats and queueing subsequent events for `checkpoint_seq + 1`; supports sole-owner `'expired_reconciling' -> 'running'` self-healing and late terminal commits; enforces full serialized UTF-8 JSON body `<= 4 MiB` across running, terminal, cancelled, and pre-running failures (draining via `RunningCheckpoint` when running, failing diagnostically if `final_text > 4 MiB`); deduplicates `steers` by `max_enqueued_steer_seq` (including `seq=0`); aborts immediately via `adapter.abort_execution()` on `400`/`404`/`409`/`413`/`422` and aborts fatally on `401`/`403`.
- [ ] **Authoritative metadata, prompt filtering & permissions:** Treats server-stamped `ClaimedTurn.workspace_id`, `harness_binding.harness`, and `metadata.*` (`studio_thread_id`, `studio_in_reply_to`, `studio_wake_mode`, `permission`, `sandbox_mode`, `invoked_by`, `sponsored_by`) as authoritative; injects `Authorization: Bearer <agent_token>` across ALL `federation`-mode prompts (Thread, direct-mail, and `result_wake`); constructs correspondence and chronological `thread_context` (including `omitted_thread_context_count` and `result` `outcome`/`request_message_id`) exclusively from server-filtered `ClaimedTurn.input_snapshot`; rewrites strictly lowercase `sha256` tokens present in `unique_attachments(snap)` while always listing full attachment metadata (`name`, `size_bytes`, `media_type`, `sha256`, `url`).
- [ ] **Isolation, `bwrap` tiers & deterministic workspaces:** Scrubs all sensitive env vars (including `CHOBITS_AUTH_PROXY_TOKEN`); always derives `<workspaces_dir>` (`CHOBITS_WORKSPACES_DIR` -> `<state_dir>/workspaces` -> `<cwd>/.chobits/workspaces`), validates `slugify_workspace_key` identically to `server-spec.md` (rejecting `""`, `"."`, `".."`), creates `<workspaces_dir>/<slug>` (`studio_thread_id` or `conv-<site>-<workspace_id>` with `0700`), and stores harness sessions independently of `cwd`; when `bwrap` is enabled, mounts `--ro-bind / /` + `--tmpfs /tmp` + writable `harness_state_dirs` for `"workspace-write"`/`"read-only"`, puts `--unshare-pid` before `--proc /proc`, canonicalizes & masks secret/sibling paths (`--tmpfs` for dirs, `--ro-bind /dev/null` for regular files, always masking `workspaces_root`, `<state_dir>`, `<cwd>/.chobits`, `/run/spire`, `/run/openbao`), and mounts `<turn_working_dir>` LAST (`--bind` or `--ro-bind`); spawns children from a dedicated process-lifetime spawner OS thread with `PR_SET_PDEATHSIG(SIGTERM)`, post-`prctl` `getppid()` check, and `-pgid` process-group termination.
- [ ] **1:1 session continuity, pooling & control directives:** Preserves full `<name>@<site>~<id>` in prompts; treats `HarnessBinding.worker_id` as diagnostic only; reports `"session_lost"` (`checkpoint_seq = 1`) strictly when stored `session_id` is confirmed missing before `acked_seq > 0`; interrupts execution cleanly via `adapter.abort_execution()` on `cancel_requested`; forwards `steer` directives in ascending `steer_seq` order when `supports_steer == true`; keys `Warm-Idle` pool on `((site, id), session_id, effective_permission, working_dir, model_hint, reasoning_effort_hint)`, pools strictly on clean non-cancelled `"completed"` turns, and runs a periodic `reap_expired_idle` timer.
