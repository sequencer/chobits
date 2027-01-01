# Chobits worker specification

Version 3.0 · Target specification

The [architecture](architecture.md) defines what participants share. The
[site server](server-spec.md) authorizes and schedules work. This specification
defines how a worker claims a turn, runs a harness, and reports its outcome.
The examples describe the v3 contract, including commands and fields that
the current implementation still needs to adopt.

## 1. Execution model

A worker runs at the agent's issuing site and communicates over HTTP with
that site's server. The same contract applies whether the thread is hosted
locally or remotely. A worker never contacts a peer, reads the server database,
or decides which participants receive a post.

| Term | Worker responsibility |
|---|---|
| Agent | Use the immutable `(site, account_id)` as the concurrency key. An agent belongs to exactly one ThreadRef. |
| Native session | Resume only the session bound to this agent and harness. Keep the transcript local. |
| Workspace | Use the local server's mapping of ThreadRef to a directory. Agents at this site may share it. |
| Turn | Execute a server-authorized input snapshot for one wake. |
| Attempt | Operate under a fresh lease. Stop on cancellation, loss of ownership, or protocol rejection. |

The project board is a human planning view. Stage, priority and ownership
do not enter the worker claim or affect scheduling. The worker receives
instructions through the thread and publishes results there.

A claim establishes the current attempt. Until the server acknowledges the
running checkpoint at sequence zero, the worker must withhold the prompt.
The server may requeue an expired unstarted attempt. Once running, the
harness may have caused side effects. The worker must never restart it on
its own after a timeout. Retry the sealed checkpoint under the same attempt
and follow the server's reconciliation decision.

Use full `<name>@<site>~<uuid>` addresses in the wire protocol. Display names
can change. Neither a display name nor a home-local thread number identifies
a session, working directory, or participant.

Run one worker process per harness with at most `max_concurrency` active
children and `max_warm_sessions` idle children. Disable interactive prompts
within the authorized execution tier. Isolate worker credentials from harness
processes and activate the agent bridge only for a live attempt.

## 2. Worker process and configuration

### 2.1 Lifecycle

Start one independent foreground process for each offered harness.
The operator or service manager owns the process lifecycle.

```sh
codex-chan connect http://127.0.0.1:8787 --token-file /run/secrets/worker-token
claude-chan connect --config /etc/chobits/config.json --fs-isolate
```

Use `connect --check` to run local startup checks and exit without polling.
Check the harness executable, paths, credentials and permission settings
before polling. Exit with a diagnostic on invalid
configuration. Log to line-flushed stderr. Reserve stdout for the adapter
when it uses a pipe protocol.

On SIGINT or SIGTERM stop claiming work. Terminate preflight children and
allow unstarted attempts to expire without reporting failure. Interrupt
running children and spend at most three seconds reporting terminal failure
with summary `Worker shutting down`. Terminate all idle children before exit.

### 2.2 Configuration

The [shared configuration](configuration/README.md) groups adapter settings
under `worker.harnesses.<name>`. The executable selects the harness by default.
If `worker.api_url` is absent, derive it from `site.worker_api.listen_addr`
when available. Workers connect to core (`chobits`). The workspace
service (`aigis`) and worker must share the executing site's working
trees. A URL alone provides no access to files on another host.

Explicit `connect [SERVER_URL] [--token-file PATH] [--config PATH] [--fs-isolate]` arguments
take precedence over the environment. Environment values take precedence
over the selected JSON document, followed by defaults. An explicit token
file overrides all other token sources. A malformed value fails startup.

| Environment Variable | JSON Config Key | Type | Default | Description |
|---|---|---|---|---|
| `CHOBITS_SERVER_URL` | `worker.api_url` | string | `"http://127.0.0.1:8787"` | Base HTTP URL of the local Site Server (trailing slash trimmed). |
| `CHOBITS_WORKER_ID` | Environment only | string | `"chobits-<harness>"` | Stable logical identifier recorded diagnostically on `/claim` and in `harness_binding`. |
| `CHOBITS_WORKER_TOKEN` | `worker.token_file` (path) | string | required | Resolve a nonempty credential as described in [deployment](deployment-and-ci.md#worker-token). |
| `CHOBITS_HARNESS_NAME` | Environment only | string | `"<harness>"` | Harness name matched 1:1 against queued turns on `/claim`. |
| `CHOBITS_STATE_DIR` | `paths.state_dir` | string | `"$XDG_DATA_HOME/chobits"` *(or `"/var/lib/chobits"` on system installs)* | Base state directory storing `<state_dir>/accounts/<harness>/<slot_id>/home` and default `<state_dir>/workspaces`; automatically masked inside `bwrap`. |
| `CHOBITS_WORKSPACES_DIR` | `paths.workspaces_dir` | string | `<state_dir>/workspaces` | Absolute root shared by this worker and the workspace service. |
| `CHOBITS_AGENT_PERMISSION` | `site.max_worker_permission` | string | `workspace-write` | Local configuration default. It cannot override the authorized tier in a claim. |
| `CHOBITS_HEARTBEAT_INTERVAL_MS` | `worker.heartbeat_interval_ms` | integer | `5000` | Maximum idle interval before sending an idle heartbeat `/checkpoint` (suppressed while a sealed batch awaits retry). |
| `CHOBITS_POLL_INTERVAL_MS` | `worker.poll_interval_ms` | integer | `200` | Pause between `/claim` retries if server returns before `wait_ms`. |
| `CHOBITS_WORKER_MAX_CONCURRENCY` | `worker.max_concurrency` | integer | `4` | Maximum concurrent active Turns per Worker Process. |
| `CHOBITS_MAX_WARM_SESSIONS` | `worker.max_idle_sessions` | integer | `8` | Maximum pooled `Warm-Idle` harness child processes. |
| `CHOBITS_SESSION_IDLE_TTL_SECS` | `worker.idle_session_timeout_secs` | integer | `180` | Idle TTL after which a `Warm-Idle` child process MUST be terminated by the pool reaper. |
| `CHOBITS_BWRAP_BIN` | `worker.sandbox.bubblewrap_binary` | string | `"bwrap"` | Executable name or path used only with `--fs-isolate`. The worker also accepts `auto` and `auto:/path/to/bwrap`. |
| `CHOBITS_SANDBOX_MASK_PATHS` | `worker.sandbox.mask_paths` | colon list \| string[] | `"/run/spire:/run/openbao"` *(plus `workspaces_root`, `<state_dir>`, `<cwd>/.chobits`)* | Host paths overlaid with empty `--tmpfs` (dirs) or `--ro-bind /dev/null` (regular files) inside child processes. |
| `CHOBITS_HARNESS_STATE_DIRS` | `worker.sandbox.writable_state_dirs` | colon list \| string[] | Harness-specific session state dirs *(e.g. `~/.codex`, `~/.omp`, `~/.gemini/antigravity-cli`)* | Host directories bind-mounted writable inside `bwrap` with `--fs-isolate` so harnesses can persist native session state without `EROFS`. |

---

## 3. HTTP Wire Protocol

Every worker request must include `Content-Type: application/json` and
`Authorization: Bearer <CHOBITS_WORKER_TOKEN>`. Use an HTTP timeout longer
than the maximum claim wait, normally 40 seconds. An attempt token cannot
authenticate a worker request.

```mermaid
sequenceDiagram
    participant H as Harness Process
    participant W as Worker
    participant S as Site Server

    W->>S: POST /worker/v1/claim (wait_ms: 25000, lease_seconds: 30)
    S-->>W: 200 ClaimedTurn
    W->>H: Preflight and buffer new session ID or output without sending the prompt
    alt Native session_id missing on pre-flight
        W->>S: POST /worker/v1/attempts/{attempt_id}/checkpoint (state: session_lost)
        S-->>W: 200 CheckpointResponse (server coordinates replacement)
    else Harness spawn or setup failed
        W->>S: POST /worker/v1/attempts/{attempt_id}/checkpoint (state: failed)
        S-->>W: 200 CheckpointResponse
    else Pre-flight ready
        W->>S: POST /worker/v1/attempts/{attempt_id}/checkpoint (state: running, seq: 0)
        S-->>W: 200 CheckpointResponse (claimed -> running)
        opt Buffered session ID or frames
            W->>S: Flush preflight data starting at sequence 1
            S-->>W: Acknowledge each checkpoint
        end
        W->>H: Deliver prompt if still authorized
        loop Active execution (batched sealed raw_frames / session_id, or idle heartbeat)
            H-->>W: Emit session_id / raw_frames
            W->>S: POST /worker/v1/attempts/{attempt_id}/checkpoint (state: running)
            S-->>W: 200 CheckpointResponse (last_checkpoint_seq, lease_expires_at, cancel_requested, steers)
        end
        H-->>W: Terminal result & trailing raw_frames
        W->>S: POST /worker/v1/attempts/{attempt_id}/checkpoint (state: completed | failed | cancelled)
        S-->>W: 200 CheckpointResponse
    end
```

### 3.1 `POST /worker/v1/claim`

Claim the oldest eligible queued turn whose immutable harness matches the
worker. All six request fields are required.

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
- `worker_id` is the stable diagnostic label. It has no effect on ownership or resume.
- Generate a random UUIDv4 `worker_instance_id` once per process. Share it
  across all pollers. The server persists it on the harness lease and each attempt.
  Retain the same instance ID when reconnecting after a site restart. Retry
  unacknowledged sealed checkpoints without replaying the harness prompt.
- The server clamps `lease_seconds` to 1–3600 and `wait_ms` to 0–25000.
- Set `supports_steer` only when the adapter can deliver live corrections.

The core skips turns waiting for workspace preparation. When workspace is
enabled but unreachable, an initialized tree can still be claimed. Disabling
workspace blocks all new claims requiring trees, including initialized ones.
For example, with the first turn waiting for a clone and the second ready on
disk, a poll during an outage may return the second. The next poll with
only blocked work returns 204 at timeout. Keep polling normally. The worker
never initializes a tree or probes service availability to decide eligibility.

A successful claim returns 200 with all fields illustrated below. A timeout
with no work returns 204. A competing process receives 409 and retries after
2–5 seconds of jitter. Treat 401 and 403 as fatal credential failures.

```json
{
  "turn_id": "550e8400-e29b-41d4-a716-446655440000",
  "attempt_id": "660e8400-e29b-41d4-a716-446655440001",
  "conversation_address": "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7",
  "workspace_id": "b243f03a-79a2-482b-8f88-93a5ecbfec81",
  "thread": {"home_site": "workstation", "thread_id": "th-42"},
  "wake_id": "42140c51-9d1a-4bb7-b834-71240f670259",
  "input_snapshot": {
    "revision": 9,
    "from": "alice@workstation~11111111-2222-4333-8444-555555555555",
    "participants": [
      "alice@workstation~11111111-2222-4333-8444-555555555555",
      "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7"
    ],
    "payload": {
      "text": "@planner Verify the agreed timeout under load.",
      "model": "gemini-2.5-pro",
      "harness": "agy",
      "metadata": {
        "thread_iid": 42,
        "thread_title": "SQLite contention",
        "post_seq": 5,
        "in_reply_to": 4,
        "wake_mode": "thread_wake",
        "git_repos": [
          {
            "dir": "app",
            "repoUrl": "https://git.example.org/team/app.git",
            "baseRef": "main",
            "resolvedRef": "main",
            "headCommit": "82de1410123456789abcdef0123456789abcdef0",
            "cloneStatus": "cloned",
            "accessMode": "push",
            "allowForcePush": false,
            "shallow": true
          }
        ],
        "reasoning_effort": "high",
        "permission": "workspace-write"
      }
    },
    "attachments": [],
    "thread_context": [
      {
        "seq": 4,
        "author": "alice@workstation~11111111-2222-4333-8444-555555555555",
        "in_reply_to": 1,
        "body": "Use a 5000 ms busy timeout.",
        "fused_source_seqs": [2, 3],
        "attachments": [],
        "created_at": "2026-12-25T07:14:40Z"
      }
    ],
    "omitted_thread_context_count": 0,
    "unseen_agreement_seqs": [4],
    "permission_auth": {
      "requested_override": null,
      "authorized_perm": "workspace-write",
      "gate_approved": false,
      "escalation_authorized": false,
      "requester": "alice@workstation~11111111-2222-4333-8444-555555555555",
      "authorized_at": "2026-12-25T07:14:55Z",
      "agent_policy_version": 1,
      "worker_policy_version": 1
    },
    "session_recovery_count": 0
  },
  "harness_binding": {
    "session_id": "",
    "harness": "agy",
    "worker_id": "",
    "permission": ""
  },
  "agent_token": "<opaque-attempt-credential>",
  "lease_expires_at": "2026-12-25T07:15:30Z"
}
```

- `conversation_address` names the executing agent. `thread` is the canonical
  ThreadRef. `workspace_id` is an independent UUID allocated by this site.
- `revision` is the thread revision used for the snapshot. For `thread_wake`,
  `from`, `text`, `post_seq`, `in_reply_to`, and `attachments` describe the
  triggering post. The final reply targets `post_seq`. For a side query,
  `from` identifies the requester and `post_seq` may be null.
- `participants` holds active canonical addresses. Preserve historical authors
  even when they have left. `thread_context` contains at most 50 active posts
  and 64 KiB of body text in chronological order. Each ordinary post has
  `fused_source_seqs: []`. See [admission](server-spec.md#62-admission-and-context)
  for agreement handling. Attachment arrays contain server artifact manifests.
- `permission_auth` records the requested override, granted ceiling, gate and
  escalation decisions, requester, UTC decision time, and both monotonic policy
  versions. `permission` is the authorized tier for this attempt. Model and
  reasoning hints may be null. `session_recovery_count` is zero or one.
- `agent_token` is an opaque, nonempty capability for the local bridge.
  Never forward it to a harness, include it in a prompt, or log it.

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
            status, body = http_post("/worker/v1/claim", req)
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

### 3.2 `POST /worker/v1/attempts/{attempt_id}/checkpoint`

Use this endpoint for start, progress, heartbeat, controls, lost sessions,
and completion. Serialize one request at a time per attempt. Limit the
complete UTF-8 JSON request to 4 MiB (4,194,304 bytes).

Every request contains `state`, `checkpoint_seq`, and `acked_steer_seq`.
Both sequences are unsigned integers. Supply all fields for the chosen state.

| State | Additional required fields |
|---|---|
| `running` | `lease_seconds` (integer), `session_id` (string), `raw_frames` (array of strings) |
| `completed`, `failed`, `cancelled` | `harness_binding`, `raw_frames`, `final_text` (string), `summary` (string) |
| `session_lost` | `lost_session_id` (string), `summary` (string) |

Checkpoints carrying frames may also include `status_events` and `usage`.
For example, a tool can report `running` and then `done` with the same
event ID. The server retains both entries in attempt order and Studio
shows one tool with its latest state. Each reported usage counter replaces
its prior value. Omitting a counter preserves its previous measurement.
`usage` may also carry an optional `toolUsage` array of
`{ name, calls, callBytes, resultBytes }` objects representing the cumulative
per-tool call and result byte totals observed by the worker during the turn;
sending `toolUsage` replaces the stored snapshot while omitting it preserves
the previous snapshot.
Retrying an acknowledged batch must not append duplicate activities or frames.

Every 200 response includes `attempt_id`, `turn_id`, `state`,
`last_checkpoint_seq`, `lease_expires_at`, `cancel_requested` (boolean),
`cancel_reason` (nullable string), and `steers` (array). A steer contains
`steer_seq`, `id`, `post_seq`, `instruction`, `requested_by`, `created_at`,
and optional `input_snapshot` (present on automatic mention steers).

| Response | Required worker behavior |
|---|---|
| 200 | Verify the acknowledged sequence. Accept the returned state, including cancellation that won a terminal race. |
| 401 or 403 | Abort the worker process because its credential failed. |
| 404 or 409 | Stop checkpointing. Abort this execution immediately on loss of the lease or a conflicting replay. |
| 400, 413, or 422 | Stop this execution and report the protocol error. |
| Network failure or 5xx | Retry the exact sealed payload. Buffer later events for the next sequence. |

A 503 uses the same 5xx rule. For example, if the response to a completed
checkpoint at sequence 7 is lost, keep the exact sequence 7 body sealed.
Never send a heartbeat past it or rerun the harness. If the original commit
succeeded, replay returns its acknowledgment even during an outage. A remote
acknowledgment confirms local persistence only. An edit report containing
a workspace link can commit while both services are down.

The following algorithm specifies ordering, backpressure, and retry behavior.
A regular tick attempts one request. Start, drain, and terminal barriers use
bounded retries. On exhaustion abort the local execution and leave the server
to reconcile the last accepted checkpoint. Never start a second execution to
resolve an ambiguous response.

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
        // Oversized JSON lines (> MAX_FRAME_LINE_BYTES) are compacted in streaming bounded memory so JSON-RPC
        // parsing and persisted raw_frames previews remain valid JSON without polluting them with synthetic keys.
        for raw_line in lines:
            line = compact_json_or_truncate_valid_utf8(decode_utf8_lossy(raw_line), MAX_FRAME_LINE_BYTES)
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
                    summary = "Turn final_text exceeded 4 MiB. Summarize the result and link local edits. Attach a file only when a copy is needed."
                )
            sealed_inflight = req

        post_checkpoint_with_bounded_retry(req)
        with lock(state_mu):
            sealed_inflight = null; phase = "terminated"
```

For one-shot adapters in pipe mode, validate the executable and workspace
before starting. After `enter_running()` succeeds, launch the CLI and send
the prompt through stdin followed by EOF. Keep prompts out of argv. Buffer
initial output until session resume is confirmed so a missing native session
can still be reported at sequence one.

## 4. Running a thread turn

### 4.1 Workspace

Resolve `CHOBITS_WORKSPACES_DIR` or the configured root, defaulting to
`<state_dir>/workspaces`. Use the same absolute root as the workspace service.
Validate the server-assigned `workspace_id` as a canonical UUIDv4. Open only
`<workspaces_dir>/<workspace_id>` beneath that root without following symlinks.
Workspace initializes it before the core issues a claim. Use the
[worktree permissions or mount](server-spec.md#73-site-service-boundaries)
independently of the workspace process. Fail preflight if the mapping is
missing, ambiguous, or unsafe. Never use a directory supplied by a peer, post,
agent name, or process working directory.

Each thread workspace starts as a clean scratchpad directory
`<workspaces_dir>/<workspace_id>`. When the thread has managed Git repositories
registered on this site, the server adds `payload.metadata.git_repos` (an array
of `{dir, repoUrl, baseRef, resolvedRef, headCommit, cloneStatus, accessMode,
allowForcePush, shallow}` entries with zero credentials) to the claim. Render
the entries as escaped data in `<context>` so the agent knows which top-level
subdirectories (`<dir>/`) are cloned or available for `erza git clone` and
whether `erza git push` is permitted. Scratchpad threads with no registered
repositories omit this field. A connection supplies no Git credentials to a
worker. Leave the triggering post unchanged and do not repeat initialization.

A writable harness and its tools edit the assigned tree directly (see
[local files](server-spec.md#71-local-files)). No editor save, upload or
workspace RPC is required for an agent edit.

A local path is meaningful only at this site. A file uploaded through
[Studio Files](server-spec.md#studio-workspace-uploads) is already in the
working tree, whereas a file attached in the Studio composer is an immutable
thread artifact listed in `<attachments>` for `erza blob download`. A
same-site `file:///inputs/cases.csv` denotes the relative path
`inputs/cases.csv` within the claim. Apply the exact tokenization and
[workspace link checks](server-spec.md#workspace-links) before resolving it.
Never pass it to an OS URL opener. Read it in place when the task requires it.
Never fetch a same-named artifact or substitute a local file for another site's
link. Do not prefetch or unpack attachments. Keep native session data outside
the shared working tree and private to the issuing site.

### 4.2 Session binding

Bind each agent to one native session on its issuing site. A replacement
starts from the current thread view and has no right to another agent's
native transcript.

A binding always contains four strings. `harness` is immutable. `session_id`
is empty until first binding. `worker_id` records the last worker for
diagnostics. `permission` records the last execution tier. Unset strings
are empty.

- For a new binding, start a fresh session. Buffer its ID until the running
  checkpoint succeeds, then persist the ID at the next sequence.
- For a bound session, resume that exact ID. If the permission changes,
  replace the warm child with one using the authorized tier.
- Report `session_lost` only for explicit session-not-found on the exact
  nonempty bound ID, before task work or an acknowledged positive sequence.
  Send sequence one and stop. A changed worker ID, timeout, or adapter crash
  cannot justify replacement. The server owns recovery.

### 4.3 Prompt and publication

Render a delimited prompt in this order. Escape user text and attributes so
that post content cannot change the prompt structure.

1. `<context>` identifies the home, thread, executing site, agent, participant
   addresses, local workspace scope, and available commands. Include a short
   hint to mention existing participants or run `erza agent harnesses` to
   request a new agent. Load detailed capabilities only on demand. Short handles
   must resolve uniquely. Include the [file guidance](#reporting-an-edit)
   for both new and resumed sessions.
2. `<thread_history>` renders the supplied posts in order, with parent links,
   authors, timestamps, and omitted count. Unseen posts carry their latest
   edited content (`edited="k"` when edited). For resumed agents, edits
   committed after `context_cursor_revision` to already-consumed posts are
   appended as `<post_edit seq="N" edit="k">` entries from
   `InputSnapshot.post_edits`. Show each agreement as superseding
   its listed sources. For any unseen agreement omitted by the cap, include
   its number and the command to inspect it. Warn a resumed agent to consult
   these updates before relying on remembered conclusions.
3. `<message>` renders the trigger once, separately from history. When
   triggered by a post edit (`metadata.edit_seq > 0`, whether as a mid-turn
   steer or a fresh turn), `<message seq="N" edit="k">` notes the edit version
   and presents the updated body and attachments. A Fuse draft
   uses the selected source and review comments as its input. Preserve
   `payload.model` and `metadata.reasoning_effort` as execution hints.
4. `<attachments>` lists available names, digests, sizes, and media types.
   Deduplicate by digest and disambiguate duplicate names. Show a usable
   download command for each attachment. Use the full digest for ambiguous
   or shell-unsafe names. Keep workspace links in post text alongside the
   author site. Advertise local thread grants in `<secrets>` using only
   the keys of the claim’s `secret_leases` discovery map qualified by the
   executing site, for example `erza secret REPO_TOKEN@laptop`. Never render
   secret values, bearer tokens, internal capability URIs or authenticated URLs.

A normal completed turn returns plain `final_text`. The local server submits
it as a reply to the trigger. A silent turn returns exactly `[NO_REPLY]` or
empty text. Never repeat a pending or committed bridge reply in the final
answer. Failed and cancelled turns publish no final text. Only the home
confirms a published post.

#### Reporting an edit

Give the harness this guidance in the ordinary turn context, limited to
commands permitted by the claim.

> Summarize what changed and what you checked. Link a live edit with
> file:///src/client.rs so a local reader can inspect it in read-only Monaco. Read files
> already in this workspace in place. To deliver a copy, run
> `erza blob upload <path>`, then `erza thread reply --to N --attach REF TEXT`.
> Retrieve an attachment with `erza blob download REF`.

For example, the entire final reply can be the following text.

```text
Fixed the timeout in file:///src/client.rs and both retry tests pass.
```

Use the [workspace link syntax](server-spec.md#workspace-links) in either
`final_text` or an explicit reply. Do not wrap a clickable link in backticks.
Never upload changed files automatically or require an upload to finish.
A remote participant's presence alone does not request a snapshot. If an
explicitly requested transfer fails, report the failure. A local link
cannot fulfill a request for a downloadable copy.

### 4.4 Agent commands

The worker provides `erza` through an attempt-scoped bridge. Derive
identity and thread from the claim, never from arguments. Authorize each call
locally and on the server. Clear the bridge context between turns, including
when reusing a warm child. A stale caller cannot use a later attempt's authority.

| Command | Contract |
|---|---|
| `thread log [--before N] [--limit N] [--include-folded]` | Read the compact timeline and summary. Page older history, up to 50 posts per page. |
| `thread show N [--chain] [--replies] [--include-folded] [--history]` | Read a post (latest edited content) and optionally inspect its ancestry, replies, folded evidence, or append-only edit history. |
| `thread status [--json]` | Read active and recent runs and agent reservations in this thread (non-blocking snapshot). |
| `thread reply --to N [--silent] [--attach REF] TEXT` | Submit an explicit reply to a post in this thread. Repeat `--attach` for multiple artifacts. |
| `agent harnesses [--site SITE] [--json]` | List requestable worker resources and their model-specific options. |
| `agent spawn --harness TARGET [OPTIONS]` | Reserve a thread-local agent identity. Return its mentionable handle and canonical address immediately. |
| `blob upload PATH` | Stage one file or a compressed directory for attachment. |
| `blob download REF [--extract DIR]` | Retrieve an authorized artifact. Extraction is explicit. |
| `blob cat REF` | Read a referenced blob without modifying the workspace. |
| `git list [--json]` | List managed repositories registered in this thread's local workspace (available on read-only and writable turns). |
| `git clone DIR_OR_URL [DIR] [--branch REF] [--shallow\|--full] [--json]` | Clone a registered repository using its bound server-side credential, or clone a public `https://` repository anonymously into `<workspace>/<dir>`. |
| `git fetch [DIR] [--unshallow] [--json]` | Fetch from the Core-pinned remote into `<workspace>/<dir>` without touching plaintext credentials (infers `<dir>` from `cwd` or unique repo when omitted). |
| `git push [DIR] [--branch REF] [--ref LOCAL] [--force] [--json]` | Push a local commit from `<workspace>/<dir>` to the Core-pinned remote when `accessMode == "push"` (`--force` requires `allowForcePush: true`; infers `<dir>` from `cwd` or unique repo when omitted). |
| `secret NAME` | Read a local thread grant during an ordinary execution. Never publish the value. |
| `secret NAME@SITE` | Select the local issuer or an explicitly approved thread home. |

The bridge must ask `GET /agent/v1/secrets/{name}` with the active attempt
token on every read, including a name absent at claim time. Forward access
errors to the CLI. A post, a copied placeholder, a claim entry and a steer
cannot authorize access by themselves. Do not discover grants by parsing
post history. A new grant can become available during a turn, including
after a steer. A revoked grant stops working immediately for subsequent
reads. Side queries, summaries and Fuse drafts cannot use grants.

For example, an agent at site B reads a B-local grant with
`erza secret REPO_TOKEN@b`. If site A hosts the thread and the owner at A
has approved B, the agent can request `erza secret REPO_TOKEN@a` instead.
Follow the exact site on a qualified reference. Never drop its suffix
or substitute a same-named credential. A replica-local read fails while
the home is unreachable. An unqualified miss must never cause cross-site
probing.

The CLI writes plaintext to stdout. Route it directly to the consuming tool. Keep it out
of prompts, posts, files, traces and attachments. The worker masks exact
values it retrieved in the current attempt's replies, frames, status text
and final output as a best effort. Transformed or split output, files,
native transcripts and later attempts can escape this protection.

The bridge assigns a stable operation ID per collaboration write and
reuses it for transport retries. Return committed post sequence or pending operation ID
for a reply. Show failures explicitly. The bridge offers no direct send,
recipient list, or mailbox. An ordinary read-only turn may still return its
final answer. Disable mid-turn publication, uploads, spawning, and filesystem
writes on read-only turns. Side queries cannot publish or request execution.

#### Waking another agent

The command `erza thread log` includes the current roster with human or
agent kind, canonical address, and unambiguous mention handle for each member.
Use that handle in ordinary text. For example, a writable agent can delegate
before finishing its turn.

```sh
erza thread reply --to 12 '@deepseek Please implement this plan and post the patch.'
```

If DeepSeek wrote #12, `erza thread reply --to 12 'Please implement this plan.'`
already mentions DeepSeek through the reply link. The textual mention above
works when someone else wrote #12. If the author is another active agent, both receive a wake
request. A final answer replies to the triggering post. If that post was
itself a final answer, explicitly reply or type a mention to request another
turn under the mention policy. Use one path per request.
Posting both creates two distinct requests. The home resolves
mentions at commit, including qualified addresses for ambiguous names.
The home records the wake. The executing site decides whether to admit it.
Use `erza thread reply --to 12 --silent 'Recorded.'` to publish a visible
note without notifications or wakes. The bridge forwards `silent: true`.
Finish with `[NO_REPLY]` to avoid publishing an additional final answer.
Studio can publish a note with attention suppressed for selected identities or
for everyone. For an agent whose attention is suppressed the home issues no
wake, even under its automatic trigger policy. The note remains part of
ordinary thread context and can appear when a later wake is admitted.

### 4.5 Discovering and requesting agents

Use this sequence when no current participant fits the task. The catalog
and model IDs below are illustrative. Query the catalog for each decision.
The example uses an agent at A requesting a reviewer at B.

#### Discover

```sh
erza agent harnesses
erza agent harnesses --site site-b --json
```

The default output is compact XML. `--json` returns the same information as
the [server catalog](server-spec.md#52-agent-creation). A site filter matches
the executing site of the proposed agent. An empty response means there are
no visible options in that scope. Do not guess model IDs from a provider name.

The Linux SDK samples every ten seconds independently of claims and turn
checkpoints. CPU usage excludes idle and I/O wait over the interval. Memory
uses MemAvailable and disk uses blocks available to unprivileged users on
the workspace root filesystem. Percentages are rounded to whole numbers.
Treat missing `resources` as unknown. Compare available bytes when choosing
between eligible workers. Reporting failures never prevent execution.

```json
[
  {
    "address": "codex@site-b",
    "site": "site-b",
    "harness": "codex",
    "status": "online",
    "resources": {
      "cpuUsagePct": 42,
      "memoryUsagePct": 68,
      "memoryAvailableBytes": 17179869184,
      "diskUsagePct": 73,
      "diskAvailableBytes": 107374182400,
      "sampledAt": "2026-12-31T10:00:00Z"
    },
    "modelsLoading": false,
    "permission": "workspace-write",
    "allowedPermissions": ["read-only", "workspace-write"],
    "defaultModel": "reviewer-v1",
    "models": [
      {
        "id": "reviewer-v1",
        "displayName": "Reviewer",
        "isDefault": true,
        "reasoningEfforts": ["low", "medium", "high"],
        "defaultReasoningEffort": "medium"
      },
      {
        "id": "fast-v1",
        "displayName": "Fast",
        "isDefault": false,
        "reasoningEfforts": [],
        "defaultReasoningEffort": null
      }
    ]
  }
]
```

Choose an online worker with a complete catalog. Select a model by `id`.
Efforts belong to that model on that worker. For this response, omitting
both flags selects `reviewer-v1` at `medium`. Choosing `fast-v1` requires
omitting `--effort`. If the catalog is loading, query again later. If no
worker fits, explain the missing capability in the thread.

#### Reserve

```sh
erza agent spawn --harness codex@site-b --model reviewer-v1 --effort high \
  --permission read-only --name reviewer --reason 'Independent review of the timeout' \
  --idempotency-key review-post-14 --json
```

`spawn` reserves a thread-local namespace entry and immediately returns HTTP
201 with its canonical address and mention handle. It does not contact the
worker, create a harness session, grant membership, or disclose thread history
to another site.

```json
{
  "id": "res-7",
  "status": "reserved",
  "address": "reviewer@site-b~b4a50aba-f266-4397-8cb5-1ff366366405",
  "handle": "@reviewer@site-b~b4a50aba-f266-4397-8cb5-1ff366366405",
  "name": "reviewer",
  "workerAddress": "codex@site-b",
  "site": "site-b",
  "harness": "codex",
  "model": "reviewer-v1",
  "reasoningEffort": "high",
  "sandboxMode": "read-only"
}
```

| Option | Selection rule |
|---|---|
| `--harness TARGET` or `--worker TARGET` | Required. Prefer the exact catalog address. A bare harness selects a local match first. If there is no local match, require a unique remote match. |
| `--model ID` | Use the selected worker's `defaultModel` if omitted. If none exists, specify an advertised ID. |
| `--effort VALUE` | Select a value from this model's `reasoningEfforts`. Omission uses its `defaultReasoningEffort`. Null leaves the setting unset. |
| `--permission TIER` | Request a member of `allowedPermissions`. Omission uses `permission`, the advertised default. |
| `--name NAME` | Propose a short account name. The executing site assigns one if omitted. |
| `--reason TEXT` | Explain the reservation to a reviewing human. This field never becomes a task instruction. |
| `--idempotency-key KEY` | Reuse for retries of the same logical reservation. Supply a fresh key for a changed reservation. |
| `--json` | Emit structured output instead of XML. |

The bridge maps a qualified target to `workerAddress` and a bare target to
`harness`. Map the other options to `model`, `reasoningEffort`, `sandboxMode`,
`name`, `reason`, and the `Idempotency-Key` header. Never accept a
caller-selected thread or requester. Only writable ordinary turns may reserve
an agent.

#### Mention

Mention the returned handle in an ordinary reply or final answer:

```sh
erza thread reply --to 14 '@reviewer Inspect the patch attached to #14 against #12. Mention ChatGPT when you post your findings.'
```

On post commit, Chobits either materializes the account lazily (if authorized)
or places the wake in a single Execution Gate hold (`resource_kind = 'spawn'`).
The worker creates the harness session lazily with the approved `model` and
`reasoningEffort` when it claims the first wake.

#### Inspect status

Do not keep the harness running to poll for approval or completion. In a later
turn (or after delegating), inspect active and recent runs and reservations in
the current thread:

```sh
erza thread status
erza thread status --json
```

All commands support `--help` and `--json`. Exit zero for a successful query
or accepted reservation. On command failure, return nonzero and write the
diagnostic to stderr. JSON errors include `code`, `message`, and any allowed
alternatives. On an ambiguous worker, use one of the returned addresses. On
stale options, refresh the catalog before changing the request.

### 4.6 Portable work products

Use [Babylon](server-spec.md#when-to-use-the-share-server) for
explicit artifact transfers. The bridge obtains [object grants](server-spec.md#direct-artifact-transfers)
(`service: "babylon"`, returning `babylonOrigin`) from core with the live attempt
token. Stream directly between the bridge and Babylon, surfacing
`503 babylon_unavailable` when Babylon is offline. On an interrupted or uncertain
upload, report the failure. An explicit retry uses a fresh grant and starts at
byte zero under [object storage rules](server-spec.md#75-object-storage-and-garbage-collection).
Keep the original operation ID when retrying a submitted reply. Keep
grants inside the bridge and backend credentials on Babylon.
Commands that read thread text or list attachment metadata never fetch bytes.
After [local cache eviction](server-spec.md#manual-garbage-collection),
obtain a fresh grant and use the ordinary download flow. The site retrieves
the bytes from the home when needed. If the home is unavailable, report the
temporary failure. Leave the workspace unchanged and keep the manifest
available for a later explicit retry.

The [cross-site review](architecture.md#example-of-a-cross-site-code-review)
uses an explicit upload and reply. At B, DeepSeek runs the following commands
after preparing the patch.

```sh
erza blob upload timeout.patch
erza thread reply --to 13 --attach timeout.patch 'Both tests passed on B. Base commit 82de141.'
```

Upload returns the verified manifest. Use the unique name or full digest as
`REF` for `--attach`, `blob download` and `blob cat`. Resolve only authorized stages
and attachments for the current actor and thread. An upload alone publishes
nothing. If an unused stage expires, request a fresh upload before sending.
Send the conclusion with the explicit reply and finish silently
with `[NO_REPLY]` when there is nothing to add. Pasting a path, digest or
download URL into `final_text` never attaches anything.

At A the agent sees the post and an entry like this in `<attachments>`.

```text
timeout.patch (text/x-diff, 812 bytes)
sha256 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef
erza blob download timeout.patch
```

At A, after Alice requests review, ChatGPT can fetch and apply the patch
in its own workspace. Check the stated base and inspect local changes first.
Stop if the patch conflicts.

```sh
erza blob download timeout.patch
git apply --check timeout.patch && git apply timeout.patch
```

For a directory snapshot, B runs `erza blob upload .` and attaches
`workspace.tar.zst`. At A extract into a separate directory.
This writes files under `review` and preserves the existing checkout.

```sh
erza blob download workspace.tar.zst --extract ./review
```

Without `--extract`, `blob download` saves to a new regular file in the workspace using
the validated display basename. Refuse to overwrite an existing path.

The [Share Server HTTP contract](server-spec.md#share-server-access)
defines the equivalent authenticated requests. CLI users need no custom
file or artifact protocol.

- **Files.** Resolve the path beneath the active workspace. Accept regular
  files and preserve the exact bytes. Reject absolute paths, traversal,
  symbolic links, special files, and internal Git or Chobits state.
- **Directories.** Accept `.` for the workspace root. Produce a relative-path
  tar stream compressed with Zstandard. Name a root snapshot `workspace.tar.zst`
  and other directories `<basename>.tar.zst`. Include current bytes of tracked
  files still present and untracked files allowed by nested Git ignore rules.
  Honor nested `.gitignore` patterns in scratch directories as well. Omit
  `.git` and internal `.chobits` directories at every depth. Never follow links
  or include devices or sockets. Report skipped links and fail on unreadable
  selected files. Ignore patterns are no guarantee that secrets are absent.
- **Transfer.** Stream data under server size limits. Verify digest and length.
  Resolve a name only if unique. Require the full digest on ambiguity.
  Never infer access from knowledge of a hash.
- **Extraction.** Require a new or empty destination inside the local workspace.
  Validate each archive entry before writing. Reject absolute paths, parent
  traversal, links, duplicate targets, special files, and internal state.
  Enforce configured unpacked byte and entry limits. Stage privately, clean up
  partial output on failure, and never overwrite an existing working tree.

### 4.7 Control directives

A steer carries the text of a committed post and its `post_seq`. When
`input_snapshot` is present (automatic mention steering), render it with the
same prompt builder used for ordinary turns (`<context>`, `<thread_history>`,
`<message>` and `<attachments>`). Omit stale claim-time secret discovery
when rendering a steer. When `input_snapshot` is absent (explicit
manual steer), forward `instruction` verbatim after rewriting secret URIs.
Resolve it within the claimed thread, deduplicate by steer sequence, and never
turn a diagnostic or cancellation reason into an instruction.

When cancellation is requested, interrupt the active execution and commit
`cancelled`. A 409 after forced cancellation requires immediate termination.
Thread closure follows this cancellation path. Reopening a thread never
resumes the cancelled turn. A new wake is required for new work.
When steering is supported, forward instructions in ascending `steer_seq`
order and advance `acked_steer_seq` cumulatively after delivery.

## 5. Permissions and process isolation

### 5.1 Environment Variable Scrubbing

```pseudocode
function is_sensitive_sandbox_env(key: string) -> bool:
    u = uppercase(key)
    return ("SPIFFE" in u) or ("SPIRE" in u)
        or (u starts_with any of {"BAO_", "VAULT_", "CHOBITS_BAO", "CHOBITS_MCP", "CHOBITS_TLS_", "CHOBITS_DATABASE_"})
        or (u in {"CHOBITS_CONFIG_FILE", "CHOBITS_WORKER_TOKEN", "CHOBITS_WORKER_TOKEN_FILE",
                  "CHOBITS_AGENT_TOKEN", "CHOBITS_AUTH_PROXY_TOKEN", "DATABASE_URL"})

function scrub_child_environment(parent_env: map<string, string>) -> map<string, string>:
    return { k: v for (k, v) in parent_env if not is_sensitive_sandbox_env(k) }
```
Preserve only provider authentication required by the selected harness.
Scrub worker credentials including token file paths and proxy credentials.
The worker retains the attempt token outside the child. Scope access to the
local bridge to this attempt.

For a bound account, use the slot home and its private XDG directories
(including a mode 0700 runtime directory) for login, quota, model discovery,
turns and side queries. Exclude inherited provider keys and the desktop
keyring. Leave the default environment available to unbound turns only.
AGY checks the identity reported by the CLI against the slot binding saved
at successful login. Missing or mismatched bindings require a fresh login.

Stage each login separately until the site accepts the intended slot.
Discard rejected logins without changing the active home. On replacement,
invalidate the slot's live children and pending balance probes. Only preserve
session files for the same verified identity.

### 5.2 Filesystem masking and child cleanup

By default, run the harness directly as the worker account in the selected
workspace. No Bubblewrap installation or probe is required. Environment
scrubbing, claim checks and process cleanup apply in both modes.

Only `connect --fs-isolate` enables filesystem protection. This option applies
to the worker for its lifetime. A configured executable alone has no effect.
Resolve the executable once and probe the mount setup before polling, including
during `--check`. A missing executable or failed probe fails preflight. Never
retry a failed mount by running the command directly.

Apply the same filesystem policy to ordinary turns, side queries, logins and
harness utility commands. The worker stays on the host. Bubblewrap gives the
child a private mount namespace and may need a user namespace for unprivileged
mounts. Keep the host PID, IPC and network namespaces, existing procfs and
devices. This protects against accidental writes. It does not provide tenant
isolation, prevent reading home files, or prevent access via host processes.

1. Start with `--ro-bind / / --tmpfs /tmp --dev-bind /dev /dev`.
2. Without an account slot, bind existing harness state directories writable.
   Skip broad roots and directories inside a masked path.
3. Hide sibling workspaces, worker and account state, configuration, credentials
   (`/var/lib/chobits/credentials`), Aigis private state (`/var/lib/aigis`),
   configured masks, and [site runtime paths](server-spec.md#82-startup-and-recovery).
   Use temporary mounts for directories and bind `/dev/null` read-only over files.
   Use a dedicated subdirectory for runtime paths that name a shared root.
4. Restore the active account or login home writable and the session bridge
   directory read-only when present. Bind only the active workspace writable
   and set the working directory there. Utility commands have no workspace.
5. Use `--die-with-parent` and pass the harness command after `--`.

On Linux, spawn children from a dedicated OS thread that lives as long as
the worker. In the child set `PR_SET_PDEATHSIG` to SIGTERM and immediately
verify the expected parent with `getppid()`. Exit if the parent died. Give
each child its own process group. On abort send the group SIGTERM, then
SIGKILL after a bounded grace period. These rules also apply without bwrap.

### 5.3 Permissions and harness flags

Require a server-authorized permission on every claim. Normalize the value,
reject missing or unknown permissions and any tier above the recorded ceiling,
and force side queries to `read-only`.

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

function resolve_effective_permission(claimed: ClaimedTurn) -> Permission:
    tier = normalize_permission(claimed.input_snapshot.payload.metadata.permission)
    ceiling = normalize_permission(claimed.input_snapshot.permission_auth.authorized_perm)
    require tier != null and ceiling != null and tier <= ceiling
    return "read-only" if is_side_query(claimed) else tier
```

The order is `read-only`, `workspace-write`, `full-access`. These tiers control
claim and agent API authorization. They do not select a harness sandbox,
approval mode, tool list or mount policy. Apply the same unattended defaults
to every turn, including side queries.

| Harness | Launch defaults |
|---|---|
| Codex | `sandbox="danger-full-access"`, `approvalPolicy="never"` |
| Oh My Pi | `--mode rpc` with no tool filter |
| Antigravity | `--mode auto --dangerously-skip-permissions` |
| Claude Code | `--permission-mode bypassPermissions --dangerously-skip-permissions` |

The `agy-chan` and `claude-chan` adapters default to pooled interactive PTYs
with loopback hooks and JSONL output. Claude uses inline settings for session
and tool events. Antigravity uses its bridge plugin with `transcript.jsonl` as
the primary cursor and lazy indexed lookups into `transcript_full.jsonl` when
fields are truncated. Set `CHOBITS_AGY_TRANSPORT=pipe` or
`CHOBITS_CLAUDE_TRANSPORT=pipe` for one-shot text input and streaming JSON. In
Antigravity pipe mode resume with `--conversation <session_id>` and omit bare
`--print`.

#### Account balance reports

Send the UTC RFC 3339 `probe_started_at` of each slot observation, including
failures. A shared quota uses `remaining_pct` in [0, 100]. Independent quotas
use `quota_groups` instead. Each group carries `name`, `window`,
`remaining_pct`, optional `reset_at` and the applicable `model_prefixes`.
An empty prefix list applies to every model. Only the server ranks slots.
A credential check without a measurement reports `unavailable` with a
diagnostic in `quota_hint`. No client parses that text as a balance.
Report a provider authentication failure (HTTP 401) as `auth_expired` for
the bound slot and omit the balance. Preserve the turn failure for the user.

For example, Antigravity reports the limiting window of each group.
A rate-limited turn fails and triggers a fresh usage probe.

```json
{"slot_id":"slot-example","health":"ready","measured":true,
 "probe_started_at":"2026-12-31T09:00:00Z","quota_groups":[
   {"name":"Gemini Models","model_prefixes":["gemini-"],"window":"weekly","remaining_pct":0},
   {"name":"Claude and GPT models","model_prefixes":["claude-","gpt-"],"window":"5h","remaining_pct":90}
 ]}
```

### 5.4 Ephemeral side queries

Use the server-issued `metadata.wake_mode`. Ordinary turns use `thread_wake`.
Side queries use `summary_refresh`, `fuse_draft`, `next_prompt`, or `quote_ask`.
Text from a participant cannot change the mode.

Summary and next-prompt requests minimize effort when supported choices
are known. AGY selects the lowest reported variant of a model family.
Omit the effort override when there is no reported choice.
When the request asks for a title, begin the Markdown summary with a single
`# <title>` line of at most 80 characters followed by the summary body.
For example, `# SQLite writer contention` can precede a paragraph describing
the agreed timeout. Return `NO_SUMMARY` alone for empty context. The server
ignores that sentinel and keeps the previous summary.

Run a dedicated child. Request read-only behavior in the prompt and enforce
read-only agent commands. The harness still has local write access.
Preserve the claimed binding in every checkpoint, suppress new session IDs,
and leave the warm pool untouched.
Report failure if the query cannot run. Never initiate session replacement.

| Harness | Side query |
|---|---|
| Codex | Fork an ephemeral thread. Fall back to a fresh ephemeral thread. |
| Oh My Pi | Use native `btw`. Fall back to a temporary fork or stateless prompt and clean up. |
| Antigravity | Start without resuming the bound session. Clean up the temporary session. |
| Claude | Disable session persistence. Fork the bound session if available, otherwise use a stateless prompt. |

## 6. Concurrency and the warm session pool

Keep at most `max_warm_sessions` idle children in a least-recently-used pool.
Run a periodic reaper whenever the pool is nonempty, including when there is
no incoming work. Only a clean completion is eligible for reuse.

```pseudocode
struct WarmSessionPool:
    max_warm_sessions: int
    session_idle_ttl_secs: int
    slots: LRU_Map<key = ((site, id), account_slot_id, session_id, effective_permission, working_dir, model_hint, reasoning_effort_hint), child = WarmChild>

    function acquire(conv_addr: Address, account_slot_id: string?, session_id: string, perm: Permission, working_dir: Path, model_hint: string?, effort_hint: string?) -> ChildProcess:
        identity = (conv_addr.site, conv_addr.id)   // Excludes mutable <name>
        key = (identity, account_slot_id, session_id, perm, working_dir, model_hint ?? "", effort_hint ?? "")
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

## 7. Adapter interface and conformance

### 7.1 Adapter Interface Contract

All harness adapters implement this interface.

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
    working_dir: Path               // Always-derived <workspaces_dir>/<workspace_id>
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

### 7.2 Conformance scenarios

- Claim a turn before a grant exists. Grant access in a later post and
  verify that the running agent can redeem by name without another turn.
  Revoke mid-turn and verify the next read fails. Check that an ungranted
  name in history cannot populate the prompt's grant list. Verify literal
  retrieved values are masked in replies and checkpoints.

- Run the two-turn example in [§3.1](#31-post-fedv1workerclaim). Disable
  workspace while the second turn runs. Finish with a text-only checkpoint,
  verify no new tree claim, then enable workspace and claim the first turn
  once. Repeat with a missing tree and verify preflight fails safely.
- Check new and resumed prompts for the [edit example](#reporting-an-edit).
  Complete it at sequence 7 with both services unavailable. Lose the response
  and retry the same body. Verify one unchanged reply, no attachment, file
  read, grant request or upload, and no second prompt. Repeat with an explicit
  reply and a silent final answer.
- Run the [Studio CSV examples](architecture.md#reporting-edits-and-sharing-copies).
  For a file uploaded via Studio **Files** and linked as `file:///inputs/cases.csv`,
  check that the worker reads the saved bytes directly without a download
  command, artifact grant or extra wake, and verify a remote agent cannot
  resolve that link against its own tree. For a file attached in the Studio
  composer, verify `<attachments>` exposes `erza blob download cases.csv`
  and retrieves exact immutable bytes even after workspace edits.
- Ask an agent to edit one file with a remote reviewer in the thread.
  Verify that the bridge never calls the Share Server. Then request a
  portable patch. Confirm one explicit upload, a verified manifest and
  direct transfer. Verify a name collision requires the full digest.
  Fail the upload and verify the agent cannot claim delivery or silently
  substitute a workspace link. Lose an upload acknowledgment and repeat
  with a fresh grant. Lose the reply acknowledgment and retry the original
  operation. Verify one post and one retained copy of the bytes.
- Collect the cached copy of a remote attachment. Verify listing the post
  makes no transfer. With the home offline, request a download and verify
  the worker reports an outage without leaving a partial file. Restore the
  home and retry explicitly. Verify the original bytes, no new post and
  no wake.
- Open a file in Studio, edit it directly in a writable turn and reload
  Studio. Verify the current version in read-only Monaco with no save
  request. Repeat the edit while workspace is offline and reload after
  recovery. Check that no Share Server call was made for either edit.
- Give sites A and B different values for the same name. Verify B's local
  discovery renders `NAME@b` and that `NAME@a` never falls back to B.
- Claim turns in two threads whose posts both mention `🔒$REPO_TOKEN@a`.
  Grant a lease only in the first. Verify that the second claim omits
  the name and that redemption from that attempt fails.
- Load the [shared example](configuration/examples/shared.json) with a
  non-default local API port. Verify the derived URL, explicit URL and token
  file precedence, and rejection of missing credentials before polling.
  Verify `--check` exits without claiming work.
- Start each adapter with an unavailable Bubblewrap path. Verify that ordinary
  startup ignores the path and `--fs-isolate --check` fails before polling.
  Verify the same unattended flags on all claim tiers and side queries.
- With Bubblewrap available, compare a direct run to `--fs-isolate`. Both
  can write the workspace. Only the direct run can overwrite a regular file
  in the user's home outside harness state. Check that the isolated child
  shares the worker's PID, IPC and network namespaces.
- Move a thread into review and change its human owner while a worker runs.
  Verify the same attempt continues, no extra wake appears and the final
  reply leaves the board stage unchanged.
- Restart the site while the worker stays alive. Verify idle discovery resumes,
  live attempts keep their instance ID, and a retried checkpoint commits once.
  Repeat with logging disabled.
- List the same harness on two sites. Check site filtering, defaults, and
  per-model effort choices in both output formats. Verify invalid options
  report actionable errors. Read-only turns can inspect but cannot spawn.
- Mention an existing agent from a different harness with both policies set
  to request approval. Verify a single agent hold, then approve for one week.
  Claim the turn and repeat the mention. Verify a second claim without a
  prompt or worker grant. A worker denial must still prevent the claim.
  Repeat after grant expiry and verify the agent prompt returns.
- Have a Studio speaker reserve a local agent with a borrowed slot. Verify a
  reader cannot reserve it and another speaker can trigger it by mention.
  Expire the creator's grant after admission. The worker must receive no
  claim for that turn. A later mention must also fail admission until the
  creator regains access.
- Reserve an agent with `erza agent spawn`, verify zero worker claims occur
  before a post mentions it, then mention its returned handle in a reply and
  verify `erza thread status` shows the held run and `pending_approval`
  reservation. Release the single `spawn` hold with optional overrides and
  verify the worker claims the turn immediately with no second hold and creates
  the harness session lazily with the approved model and effort.
- Exercise a mention in an explicit reply and in a separate final answer.
  Verify a direct reply wakes the active agent author with or without a
  textual mention, once per post. A different mentioned agent also receives a wake.
- Publish a Silent Note from Studio and via `erza thread reply --silent` mentioning an idle automatic agent. Verify a worker
  cannot claim a turn for that post. Publish an ordinary task mentioning the
  agent and verify the new wake can include the note in its thread context.
- Start multiple pollers on one process and a competing process on the same
  harness. Verify ownership fencing, slot release on every response, and
  shutdown before and after the running checkpoint.
- Drop checkpoint responses, replay sealed data, expire a running lease,
  and transfer harness ownership. Verify ordered frames, bounded memory,
  the 4 MiB request limit, and rejection of stale writers.
- Claim a thread with registered repositories in `<workspace_id>/<dir>`.
  Verify `payload.metadata.git_repos` renders escaped entries in `<context>`,
  zero Git credentials appear in the claim or `.git/config`, local edits inside
  `<dir>` survive across turns, and `erza git list|clone|fetch|push` execute
  through the bridge (with `git list` allowed and `clone|fetch|push` blocked on
  read-only turns, and automatic `<dir>` inference from `cwd`).
- Run a remote and a local thread with the same display number. Verify the
  correct workspace and participant map. Reuse a warm child and verify the
  old bridge capability can no longer execute commands.
- Resume an agent that previously saw a folded discussion. Verify that the
  new agreement supersedes it in the prompt. Repeat with a fresh agent and
  with an agreement outside the context cap.
- Close a thread during a turn, then reopen it. Verify that the worker stops
  the attempt and publishes no late reply, even after reopening.
- Verify a failed or cancelled turn cannot publish a final reply. Retry an
  explicit reply without duplicating it. Check that a side query changes no
  binding, cursor, workspace, or shared post.
- Package a directory with a tracked file matching an ignore rule, ignored
  build output, untracked source, nested exclusions, and an escaping symlink.
  Verify the manifest, digest, contents, and safe extraction into a new tree.
- Simulate a missing native session before first work. Verify bounded recovery,
  preserved workspace identity, and a fresh history view. A transport timeout
  must never trigger a replacement.
- Publish an intermediate post and a follow-up mention while an agent runs on a
  steering-capable worker (`supports_steer: true`). Verify the mention arrives
  in `steers` with a full `input_snapshot` containing the intermediate post in
  `thread_context`, renders identically to a normal turn prompt, and settles as
  `completed`/`silent` only after `acked_steer_seq` acknowledges it. Repeat
  with an attempt ending before acknowledgment and verify the wake falls back
  to a normal queued turn without losing the post.
