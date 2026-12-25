# Chobits Site Server Specification

Version: 2.0

This document defines the wire formats, address grammar, cryptographic derivations, hash formulas, state machines, authorization rules, storage invariants, execution metadata authority, and HTTP APIs of a Chobits Site Server. For the worker execution protocol, see [`worker-spec.md`](worker-spec.md).

---

## 1. Scope, Terminology & Identity Specification

A **Chobits Site Server** is the sole persistent authority and message/execution router for a single administrative site.

### 1.1 Core Entities

| Term | Logical Record & Responsibility |
|---|---|
| **Site** | Administrative and cryptographic boundary identified by `site_id` (slug `1..=128`) and `site_uuid` (deterministic RFC 9562 UUIDv8 in site configuration state). |
| **Site Server** | The site daemon exclusively owning its transactional state store, content-addressed blob store, ML-DSA-44 signing keypair, Mail Gate, delivery outbox, and HTTP listeners. |
| **Worker Resource** | A configured/discovered harness capacity pool mapped strictly **1:1** per `harness` on the site (`1 Worker Process : 1 harness`), with optional `AgentPolicyRule` governing allowed callers, approvers, and execution permissions. Separate session directories or credentials MUST run as separate federated Sites or under distinct `harness` names. |
| **Conversation** | A harness-side agent session instance addressed as `<name>@<site>~<id>`, bound **1:1** to one native harness session on an immutable `worker_address` and `harness`, holding `mailbox_cursor` and a concrete 4-field `HarnessBinding` (`session_id`, `harness`, `worker_id`, `permission`). |
| **Thread** | A Studio WebUI multi-party Issue and collaboration container (`studio_thread_id`, monotonic `iid`, optional `project_id`, isolated shared workspace directory initialized cleanly from an optional Git repository source/ref or empty scratchpad) where multiple humans and **Conversations** collaborate. |
| **Project** | Access-control container sharing permissions and an optional default Git repository source (`repo_url`, `default_branch`) across all member Threads and Wiki pages. |
| **Envelope (v2)** | Immutable message record signed with origin ML-DSA-44. |
| **Turn / Attempt** | Logical queued unit of execution (`Turn`: at most one active per conversation) paired with `1..N` time-leased execution instances (`Attempt`, identified by UUID `attempt_id`). |

### 1.2 Address Grammar & Pattern Matching

Every address (`Address`) serializes as UTF-8 string `"<name>@<site>~<id>"` for human and agent accounts, or bare `"<worker>@<site>"` for non-account Worker Resources, and MUST satisfy all lexical constraints below:

- **Separator:** Exactly one `'@'` splitting `<name>` from `<site>[~<id>]`.
- **`<name>` part:** `1..=128` bytes; every byte MUST match ASCII `[A-Za-z0-9._-]`. Display casing is preserved on the wire, while per-site uniqueness, lookups, mention matching, and ACL wildcard comparisons match `<name>` **ASCII case-insensitively**.
- **`<site>[~<id>]` part:** Contains **at most one `'~'`**:
  - **`<site>`:** `1..=128` bytes of strictly **lowercase** ASCII `[a-z0-9._-]`.
  - **Account form (humans and agent conversations):** `<site>~<id>`, where `<id>` MUST be a 36-character lowercase hyphenated RFC 9562 UUID (`[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}`). Any non-UUID account `<id>` MUST reject at parse time (`400 Bad Request` locally; `"rejected"` on peer inbox).
  - **Worker resource form (non-account capacity pool only):** bare `<site>` (`addr.id == null`).
- **Presentation vs. Transmission Invariant:** Concealing `~<id>` is strictly a WebUI visual rule. Servers MUST transmit, store, log, populate in `<participants>` metadata, and match full canonical `<name>@<site>~<id>` strings across all APIs, `Envelope` fields, correspondence blocks, and mention parsers. At the agent-facing boundary (`GET /fed/v1/threads/{id}` and MCP `chobits_thread_context`), `chobits-secret://` and `chobits-blob://` internal tokens are rewritten to direct HTTP URLs so agents never see internal capability schemes.

```pseudocode
function matches_acl_pattern(addr: Address, pattern: string) -> bool:
    p = trim(pattern)
    if p == "*":
        return true

    split p on single '@' -> (pat_name, pat_rest)  // reject pattern if missing or multiple '@'
    split pat_rest on optional single '~' -> (pat_site, pat_id_opt)

    if pat_site ends_with "*":
        prefix = lowercase(strip_suffix(pat_site, "*"))
        site_ok = addr.site starts_with prefix
    else:
        site_ok = (addr.site == lowercase(pat_site))
    if not site_ok:
        return false

    // Bare <name>@<site> (omitting ~<uuid> / ~*) matches strictly non-account Worker Resources (addr.id is null).
    // Account ACL patterns MUST specify ~<uuid> or explicit ~*, preventing deleted-<name> reuse spoofing.
    if pat_id_opt is null:
        if addr.id is not null:
            return false
        return (pat_name == "*") or (lowercase(addr.name) == lowercase(pat_name))

    if addr.id is null:
        return false

    if pat_id_opt == "*":
        return (pat_name == "*") or (lowercase(addr.name) == lowercase(pat_name))

    // Concrete UUID pattern pins permanently to (site, id), surviving <name> renames.
    return addr.id == lowercase(pat_id_opt)
```

### 1.3 `<id>` Generation Algorithms

1. **Deterministic RFC 9562 UUIDv8 (Reserved Strictly for Permanent Site Singletons):**
   - `site_uuid`: `domain = "chobits/site/v1"`, `parts = []`.
   - Implicit `local` mode workstation owner: `domain = "chobits/id/v1"`, `parts = ["human", "local-owner"]`.
   - Deleted-account sentinel (`deleted@<site_id>~<deleted_uuid>`): `domain = "chobits/id/v1"`, `parts = ["system", "deleted"]`.

   ```pseudocode
   function derive_uuid_v8(domain: string, site_pubkey_b64: string, parts: list<string>) -> string:
       buf = utf8(domain) + byte(0x00) + utf8(trim(site_pubkey_b64))
       for p in parts:
           buf = buf + byte(0x00) + uint64_be(byte_len(p)) + utf8(p)
       bytes = sha256(buf)[0..16]
       bytes[6] = (bytes[6] bit_and 0x0F) bit_or 0x80   // RFC 9562 Version 8
       bytes[8] = (bytes[8] bit_and 0x3F) bit_or 0x80   // RFC 9562 Variant 10xx
       return format_lowercase_uuid(bytes)
   ```

2. **Random RFC 9562 UUIDv4 for Deletable Accounts (Federation Humans & Spawned Agents):**
   - Both `POST /fed/v1/users/map` (initial creation of a `federation` mode Human Account) and `POST /fed/v1/studio/agents` / `POST /fed/v1/peer/agents/spawn` (spawning an Agent Account) allocate a cryptographically random 128-bit **RFC 9562 UUIDv4** (`bytes[6]` version `0x40`, `bytes[8]` variant `0x80`) and emit canonical address `<name>@<site_id>~<uuidv4>`.
   - `<id>` remains permanently fixed while the account is alive (across idempotent `/fed/v1/users/map` updates and `<name>` renames). Deleting the account permanently retires `<id>`, so any later account reusing `<name>` or re-mapping `(issuer, subject)` receives a newly generated UUIDv4 `<id>`.

3. **Per-Site Short-Name Uniqueness & Release on Delete:**
   - The short name `"deleted"` (case-insensitive) is permanently reserved for `deleted@<site_id>~<deleted_uuid>`.
   - Every local account creation or rename MUST reject any `<name>` that matches case-insensitively `"deleted"` or any active or archived local human or agent on that site (`409 Conflict`).
   - Deleting an account permanently removes its account record and **immediately releases `<name>`** for reuse under a fresh UUIDv4 `<id>`.

### 1.4 Harness-Agnostic Server Invariant & Cross-Harness Continuity

The Site Server MUST remain completely independent of harness CLI output schemas, tool-call encodings, reasoning structures, and token-usage formats:

1. **Routing & binding boundary:** `harness` is strictly a queue-routing and display string on the immutable `HarnessBinding` (`session_id`, `harness`, `worker_id`, `permission`). `conversation.harness_binding.harness` is the sole authoritative field matched on `/claim`.
2. **Uninterpreted frame stream:** Worker `raw_frames` are stored and streamed verbatim as UTF-8 JSON/NDJSON lines without server-side parsing of harness-specific fields.
3. **Plaintext result scanning:** On turn completion, the server inspects `final_text` strictly as plaintext for `@<name>@<site>~<id>` mentions and `chobits-file://<rel_path>` workspace attachments.
4. **Cross-harness collaboration:** Conversations using different harnesses collaborate or take over tasks through Thread posts, Thread summary, and the shared Thread workspace directory without replaying prior CLI `raw_frames` or migrating native harness sessions across accounts.
5. **Frontend decoding boundary:** Main Thread views (`queued -> claimed -> running` loading indicators, posts, mentions, attachments, Mail Gate cards) require zero frame decoding. Only Studio's right-sidebar DevTools / Agent Context panel decodes `raw_frames` per harness (falling back to a raw-JSON viewer).

### 1.5 Account Lifecycle Specification (Humans & Agents)

Every addressable user and agent identity on a Chobits site follows one unified account lifecycle (`Active` / `Archived` / `Deleted`), separated from transient worker processes and local harness session storage.

#### 1.5.1 Account Categories, Deleted Sentinel & Worker Resources

| Category | Identity Kind | Canonical Address | Notes |
|---|---|---|---|
| **Human Account** | `human` | `<name>@<site>~<id>` *(UUIDv8 for `local-owner`; UUIDv4 for `/users/map`)* | Implicit single-UID `local-owner` (`local` mode, non-deletable) or externally mapped `(issuer, subject)` (`federation` mode); authenticates HTTP sessions, authors Thread posts, owns/shares resources, approves Mail Gate holds. |
| **Agent Account** | `conversation` | `<name>@<site>~<uuidv4>` | Persistent agent mailbox bound **1:1** to one native harness session on an immutable `worker_address` / `harness`, creator, and optional `origin_thread_id`. |
| **Deleted Account Sentinel** | `system` | `deleted@<site>~<deleted_uuid>` | Read-only system identity rendered as `"Deleted Account"` whenever historical posts or local references belonged to a deleted human or agent. |
| **Remote Peer Account** | External cache | `<name>@<remote_site>~<id>` | Read-only external identity owned by `<remote_site>`; matched across remote renames by immutable `(<remote_site>, <id>)`. |
| **Worker Resource / Service** | `service` | `<worker>@<site>` | Host harness capacity pool against which Agent Accounts are spawned; not an interactive human or agent account. |

#### 1.5.2 Lifecycle State Machine

```mermaid
stateDiagram-v2
    [*] --> Active : Provision human / Spawn agent
    Active --> Archived : "Archive (UI cleanup)"
    Archived --> Active : Unarchive
    Active --> Deleted : "Explicit DELETE / session_lost retirement"
    Archived --> Deleted : Delete account
```

*Note: Explicit `DELETE` performs full teardown without inheritance ([Section 1.5.5](#155-ui-archival-archived-and-deletion-deleted)), whereas automatic `"session_lost"` retires `<old_id>` and applies the Recovery-Only Inherit Policy onto a fresh `<name>@<site>~<new_uuidv4>` ([Section 1.5.6](#156-automatic-session_lost-self-recovery--recovery-only-inherit-policy-no-conversation-migration)).*

#### 1.5.3 Provisioning (`-> Active`)

1. **Human (`POST /fed/v1/users/map`):** Binds the reverse-proxy-authenticated `("x-auth-issuer", "x-auth-subject")` to `<name>@<site>~<uuidv4>`, allocating a random UUIDv4 `<id>` on initial creation. Re-mapping an existing active or archived `(issuer, subject)` updates `display_name` idempotently while keeping `<name>` and `<id>` unchanged; re-mapping after account deletion allocates a new UUIDv4 `<id>`.
2. **Agent:** Fresh sites initialize with **0** Agent Accounts. Only an authenticated `Active` human MAY spawn an Agent Account (`POST /fed/v1/studio/agents`, optionally carrying an `Idempotency-Key` header and `initial_policy`) against a `worker_address`:
   - If `worker_address` refers to a paired remote site's published Worker Resource (`<worker>@<remote_site>`), the local server forwards `POST /fed/v1/peer/agents/spawn` (with `Idempotency-Key`) over SPIFFE mTLS (identifying the requesting human `actor`) so `<remote_site>` verifies `actor.site == peer_site`, evaluates `worker_address`'s access policy, allocates `<name>@<remote_site>~<uuidv4>` locally on `<remote_site>`, and returns the created Agent Account metadata. Unpaired remote sites MUST reject (`403` / `409`).
   - Both local and remote spawns evaluate `worker_address`'s `AgentPolicyRule` (if present); because spawn is synchronous, `Hold` on spawn policy rejects with `403 Forbidden` unless covered by an active standing share or `worker_owner` / `site_admin` authority.
   - Assigns an explicit `<name>` (`>= 2` valid ASCII characters) or auto-generates `<harness>-<adj>-<hex>`, allocates a random UUIDv4 `<id>`, and checks case-insensitive per-site `<name>` uniqueness (`409 Conflict` on collision or reserved `"deleted"`).
   - Enforces `worker_ceiling = resolve_worker_ceiling(worker_res, site)` ([Section 3.4](#34-server-authoritative-execution-metadata-derivation)): requesting `PERM_RANK[sandbox_mode] > PERM_RANK[worker_ceiling]` MUST reject with `403 Forbidden` unless the spawning human is in `worker_res.local_owners` or `site.admins`.
   - Fixes `worker_address`, `harness`, and `workspace_id = id` immutably, records `creator_address` and optional informational `origin_thread_id` (stored without a local Thread foreign-key constraint so cross-site spawns succeed), initializes `permission_policy_version = 1` and `permission_updated_at = created_at`, initializes `HarnessBinding { session_id: "", harness: worker.harness, worker_id: "", permission: sandbox_mode }`, and seeds initial `AgentPolicy`:
     `initial_policy ?? worker_res.default_agent_policy ?? AgentPolicy(access_mode = "local", allow = [creator_address], hold = [], unmatched_action = "hold", approvers = [creator_address], sharable = true)`.
   - Spawning creates **`0` Worker Processes and `0` Harness Child Processes**; the native harness session is allocated lazily on the agent's first executed Turn.

#### 1.5.4 Mutation & Rename Rules (`Active` only)

- **Address mutability vs. permanent identity:**

  | Value | Immutable | Semantics |
  |---|---|---|
  | `(<site>, <id>)` | **Yes** | Permanent account key across renames; anchors `Warm-Idle` pools, internal lookups, and cross-rename mention/ACL/envelope resolution. |
  | `workspace_id` | **Yes** | Immutable UUID initialized to `<id>` on spawn; anchors direct-mail workspace `conv-<site>-<workspace_id>` across renames and `session_lost` recovery (deleted only on explicit `DELETE`). |
  | `name` | **No** | Per-site case-insensitively unique handle; may change via rename while `Active` and idle, and is released on explicit deletion. |
  | Full canonical address (`<name>@<site>~<id>`) | **No** | Changes whenever `<name>` is renamed while `<site>` and `<id>` stay fixed. |
  | `harness` / `worker_address` | **Yes** | Fixed permanently when an Agent Account is spawned. |

- **Agent edits & renames (`PATCH /fed/v1/studio/agents/{addr}`):** Allowed only while `Active` and only when requested by `creator_address`, a local owner of `worker_address`, or a `site_admin`. When `addr.site != local_site` and `actor` matches `creator_address`, the local server proxies authenticated `PATCH`, `archive`, `unarchive`, and `DELETE` requests over SPIFFE mTLS to `/fed/v1/peer/agents/{addr}*`:
  - Attempting to change `worker_address`, `harness`, or `workspace_id` MUST fail with `400 Bad Request`.
  - Attempting to set `PERM_RANK[sandbox_mode] > PERM_RANK[resolve_worker_ceiling(worker_res, site)]` MUST fail with `403 Forbidden` unless `actor` is in `worker_res.local_owners` or `site.admins`.
  - Renaming `<name>` MUST fail with `409 Conflict` while any Turn for that agent is active (`queued | claimed | running | reconciling`) or if `<name>` collides case-insensitively with `"deleted"` or another existing active/archived local account. Internal lookups resolve accounts by `(site, id)`, and on rename `<new_name>@<site>~<id>` cascades atomically across `AgentProfile`, `Correspondent`, `AgentPolicy`, `ResourceShare`, `DirectoryResource`, `ThreadParticipant`, `Thread.summary_agent`, `ThreadDraft.summary_agent`, `ThreadPostReceipt`, `PendingRequest.conversation_address`, `MailboxDelivery.bound_child_address`, `GateHold.target_address`, and `StudioHoldMeta.recipient`.
  - Editing `display_name`, `model`, `reasoning_effort`, or `sandbox_mode` (`permission`) updates metadata immediately; supplying `sandbox_mode` increments `conv.permission_policy_version` (`+ 1`) and updates `conv.permission_updated_at = now` (edits omitting `sandbox_mode` leave both unchanged). Any worker or site-level permission/owner configuration change similarly increments `WorkerPolicyState.permission_policy_version` (`+ 1`) and updates `permission_updated_at = now`. Updated policies take effect on the next Turn while resuming the same native `session_id` via revalidation at both Turn admission and `/claim` ([Section 3.4](#34-server-authoritative-execution-metadata-derivation)).
- **Human edits:** `display_name` and personal Studio preferences are mutable while `Active`; `<name>` and the `(issuer, subject)` -> `<id>` binding remain immutable for `federation` humans.

#### 1.5.5 UI Archival (`Archived`) and Deletion (`Deleted`)

```pseudocode
function authorize_account_lifecycle(actor: Actor, addr: Address):
    if is_human_account(addr):
        require is_site_admin(actor)   // 403 Forbidden otherwise
        if actor.address == addr and count_active_site_admins() <= 1:
            reject 409 Conflict ("Cannot archive or delete the sole active site_admin")
    else:
        require actor matches (creator_address | worker_owner | site_admin) for addr

function archive_account(actor: Actor, addr: Address, now: Timestamp):
    authorize_account_lifecycle(actor, addr)
    if is_local_owner(addr):
        reject 409 Conflict

    atomic_transaction:
        materialize_expired_state(scope = addr, now)
        set account.archived = true, account.archived_at = now, account.archived_by = actor.address
        // Reserve <name> and <id>; keep historical post and approval attribution intact.
        for each active_turn in Turns where conversation_address == addr and status in {queued, claimed, running, reconciling}:
            force_cancel_turn(active_turn, reason = "Account archived", now)
        for each pr in PendingRequests where effective_conversation(pr) == addr and pr.status in {held, waiting}:
            pr.status = "rejected"
            invalidate_open_holds(pr.id, now)
            finalize_pre_admission_thread_run(pr.id, status = "cancelled", summary = "Account archived", now)
            retract_unconsumed_cc_deliveries(pr.origin_site, pr.message_id, now)
            sync_origin_delivery_and_optional_peer_receipt(pr, now)
        // Invalidate standalone passive inbound holds (pending_request_id == null) and sender outbound holds.
        mark GateHolds where direction == "inbound" and pending_request_id is null and target_address == addr and status == "pending" -> status = "invalidated"
        for each oh in GateHolds where direction == "outbound" and sender == addr and status == "pending":
            oh.status = "invalidated"
            mark_outbound_request_withdrawn(oh, now)
        clear Thread.summary_agent where == addr
        unpublish_directory_resources(addr)
        // ResourceShares where grantor == addr are suspended automatically while grantor is Archived.
        // Archived agents ignore @mentions/'auto' wakes and reject direct/peer job_requests (409).
        // Archived humans fail API authentication (403 Forbidden) and active SSE streams close immediately.

function delete_account_explicit(actor: Actor, addr: Address, now: Timestamp):
    // Destructive teardown ONLY for explicit DELETE; NEVER used by session_lost recovery.
    authorize_account_lifecycle(actor, addr)
    if is_local_owner(addr):
        reject 409 Conflict

    deleted_addr = deleted_sentinel_address(local_site)
    ws_id = load_agent_workspace_id(addr)   // null for human accounts
    atomic_transaction:
        materialize_expired_state(scope = addr, now)
        for each active_turn in Turns where conversation_address == addr and status in {queued, claimed, running, reconciling}:
            force_cancel_turn(active_turn, reason = "Account deleted", now)
        for each pr in PendingRequests where effective_conversation(pr) == addr and pr.status in {held, waiting}:
            pr.status = "rejected"
            invalidate_open_holds(pr.id, now)
            finalize_pre_admission_thread_run(pr.id, status = "cancelled", summary = "Account deleted", now)
            retract_unconsumed_cc_deliveries(pr.origin_site, pr.message_id, now)
            sync_origin_delivery_and_optional_peer_receipt(pr, now)
        mark GateHolds where direction == "inbound" and pending_request_id is null and target_address == addr and status == "pending" -> status = "invalidated"
        for each oh in GateHolds where direction == "outbound" and sender == addr and status == "pending":
            oh.status = "invalidated"
            mark_outbound_request_withdrawn(oh, now)

        delete all ThreadParticipant rows for addr
        delete all non-creator ProjectMember rows for addr
        delete all ThreadPostReceipt and personal Studio rows (preferences, pinned_threads, archived_threads, thread_drafts) owned by addr
        clear Thread.summary_agent and ThreadDraft.summary_agent where == addr
        delete all AgentPolicy rows where agent_address == addr
        delete all ResourceShare rows where (resource == addr) or (grantor == addr) or (grantee == addr)
        delete all DirectoryResource rows where address == addr
        delete all RetiredSessionAlias rows where target_id == addr.id or old_id == addr.id

        // Re-attribute historical audit/authorship references without altering signed Envelope bytes
        // or colliding on unique membership tables.
        replace historical ThreadPost.author, Wiki.updated_by, Project.creator, AgentProfile.creator_address,
                ApprovalHistory.approver, ThreadEvent.actor, terminal ThreadRun.agent, and terminal Turn.conversation_address
                matching addr -> deleted_addr
        delete Account / Correspondent rows for addr   // Permanently retires <id> and releases <name>.
    post_commit:
        if ws_id is not null:
            remove_directory_recursive(workspaces_dir + "/conv-" + local_site + "-" + ws_id)
        sync_directory_unpublication(addr)
```

Unarchiving (`POST .../unarchive`, authorized via `authorize_account_lifecycle`) restores `Active` status with `<name>@<site>~<id>` and `HarnessBinding` intact (and re-publishes directory resources if configured). Any unresolved local address (`<any>@<local_site>~<unregistered_id>`) renders as `deleted@<site>~<deleted_uuid>` (`"Deleted Account"`) in Studio identity projections.

#### 1.5.6 Automatic `session_lost` Self-Recovery & Recovery-Only Inherit Policy (No Conversation Migration)

Because every Agent Account maps **1:1** to one native harness session on an immutable `harness`, losing local CLI session files or an external daemon session is handled automatically by retiring `<old_id>`, spawning a same-`<name>` replacement `<name>@<site>~<new_uuidv4>` under a **Recovery-Only Inherit Policy**, and re-binding live request, direct-mail workspace (`workspace_id`), in-flight reply alias (`RetiredSessionAlias`), and Studio run references rather than migrating conversation history. Explicit `DELETE` MUST NOT use this inherit policy.

```pseudocode
function recover_lost_session(attempt: Attempt, turn: Turn, req: SessionLostCheckpoint, now: Timestamp) -> CheckpointResponse:
    // Preconditions verified by caller inside atomic_transaction:
    // attempt.status in {claimed, running}, attempt.last_checkpoint_seq == 0,
    // attempt.lease_expires_at > now, attempt.claimed_session_id != "",
    // req.lost_session_id == attempt.claimed_session_id, req.checkpoint_seq == 1.

    attempt.last_checkpoint_seq = req.checkpoint_seq
    attempt.last_checkpoint_hash = checkpoint_hash(req)

    if turn.cancel_requested_at is not null:
        attempt.status = "cancelled"
        turn.status = "cancelled"
        turn.current_attempt_id = null
        turn.finished_at = now
        invalidate_agent_token(attempt)
        rollback_unstarted_turn_context(turn, load_agent(turn.conversation_address), now)
        finalize_active_thread_run(turn.id, status = "cancelled", summary = turn.cancel_reason, now)
        if turn.request_id is not null and not is_studio_turn(turn):
            emit_result_status_envelope(turn, outcome = "cancelled", attachments = [])
        admit_next_turn(turn.conversation_address, now)
        return CheckpointResponse(attempt, turn, state = "cancelled", cancel_requested = true, steers = [])

    if turn.input_snapshot.session_recovery_count >= 1:
        // Defensive loop guard (preserving attempt.status == "session_lost" for idempotent replay).
        attempt.status = "session_lost"
        turn.status = "failed"
        turn.current_attempt_id = null
        turn.finished_at = now
        invalidate_agent_token(attempt)
        rollback_unstarted_turn_context(turn, load_agent(turn.conversation_address), now, mark_result_wake_failed = true)
        finalize_active_thread_run(turn.id, status = "failed", summary = req.summary, now)
        if turn.request_id is not null and not is_studio_turn(turn):
            emit_result_status_envelope(turn, outcome = "failed", attachments = [])
        admit_next_turn(turn.conversation_address, now)
        return CheckpointResponse(attempt, turn, state = "session_lost", cancel_requested = false, steers = [])

    // Recovery-Only Inherit Policy (executes atomically; inserts new_addr BEFORE rekeying and deleting old_addr):
    old_addr = turn.conversation_address
    old_agent = load_agent(old_addr)
    new_id = random_uuid_v4()
    new_addr = Address(name = old_agent.name, site = local_site, id = new_id)
    deleted_addr = deleted_sentinel_address(local_site)

    // 1. Mark interrupted attempt/turn retired and re-attribute finished historical records.
    attempt.status = "session_lost"
    turn.status = "session_lost"
    turn.current_attempt_id = null
    turn.finished_at = now
    invalidate_agent_token(attempt)
    reattribute historical local posts, events, approval logs, terminal Turns, and terminal ThreadRuns
                (status in {"completed", "failed", "cancelled", "session_lost", "uncertain"}) from old_addr -> deleted_addr

    // 2. Spawn fresh same-<name> account inheriting config, workspace_id, policies, shares & memberships.
    insert Correspondent & AgentProfile (new_agent) for new_addr inheriting:
        name, display_name, worker_address (immutable), harness (immutable),
        workspace_id = old_agent.workspace_id,   // Preserves direct-mail workspace conv-<site>-<workspace_id>
        model, reasoning_effort, sandbox_mode, creator_address, origin_thread_id,
        permission_policy_version = old_agent.permission_policy_version,
        permission_updated_at = old_agent.permission_updated_at,
        hold_inbound, mailbox_cursor = old_agent.mailbox_cursor,
        harness_binding = { session_id: "", harness: old_agent.harness, worker_id: "", permission: old_agent.sandbox_mode }

    upsert RetiredSessionAlias(site = local_site, old_id = old_addr.id, target_id = new_id)
    update RetiredSessionAlias where site == local_site and target_id == old_addr.id -> target_id = new_id

    rekey AgentPolicy.agent_address:                  old_addr -> new_addr
    rekey local AgentPolicy allow/hold/approver refs: old_addr -> new_addr
    rekey ResourceShare.resource_address:             old_addr -> new_addr   // Preserves grants, policy, expires_at
    rekey ResourceShare.grantee:                      old_addr -> new_addr
    rekey DirectoryResource.address:                  old_addr -> new_addr
    rekey ThreadParticipant.address:                  old_addr -> new_addr   // Preserves subscribed, trigger_policy, last_seen_post_seq, consumed_post_seqs
    rekey Thread.summary_agent / Draft.summary_agent: old_addr -> new_addr
    rekey ThreadPostReceipt.viewer_address:           old_addr -> new_addr

    // Preserve held/waiting requests without withdrawal (immutable signed target_address stays intact).
    for each pr in PendingRequests where pr.status in {held, waiting} and effective_conversation(pr) == old_addr:
        pr.conversation_address = new_addr
        sync_origin_delivery_and_optional_peer_receipt(pr, now, replacement_address = new_addr)
    rekey pending GateHold.target_address & StudioHoldMeta.recipient: old_addr -> new_addr
    // Rebind both future deliveries (> mailbox_cursor) and deliveries bundled into the interrupted Turn.
    for each delivery in MailboxDeliveries(old_addr) where delivery.seq > old_agent.mailbox_cursor or delivery.included_in_turn_id == turn.id:
        delivery.bound_child_address = new_addr   // Preserves delivery.included_in_turn_id and delivery.hold_id

    // Rebind ALL non-terminal ThreadRuns for old_addr (including queued/held pre-admission runs with turn_id == null).
    rebind ThreadRuns where agent == old_addr and status == "running": agent = new_addr

    // Remove retired account rows strictly after all child rekeys complete.
    remove old_addr from AgentProfiles and Correspondents   // Retires <old_id>; preserves <name> on new_addr.

    // 3. Replicate interrupted Turn and re-bind request/receipt/Studio run links unambiguously.
    new_turn_id = random_uuid_v4()
    // Keep new_snapshot.target_address equal to the immutable original signed request recipient.
    new_snapshot = revalidate_turn_execution_metadata(clone(turn.input_snapshot), new_agent, now)
    new_snapshot.session_recovery_count = turn.input_snapshot.session_recovery_count + 1
    insert Turn(
        id = new_turn_id, status = "queued", conversation_address = new_addr,
        request_id = turn.request_id, origin_site = turn.origin_site,
        origin_message_id = turn.origin_message_id, input_snapshot = new_snapshot,
        included_delivery_seqs = turn.included_delivery_seqs,
        mailbox_cursor_after = turn.mailbox_cursor_after,
        unstarted_requeue_count = 0
    )
    for each delivery in MailboxDeliveries(new_addr) where delivery.included_in_turn_id == turn.id:
        delivery.included_in_turn_id = new_turn_id

    if turn.request_id is not null:
        pr = load_pending_request(turn.request_id)
        pr.conversation_address = new_addr
        pr.admitted_turn_id = new_turn_id
        update MailboxDelivery(pr.delivery_seq).bound_child_address = new_addr
        sync_origin_delivery_and_optional_peer_receipt(pr, now, replacement_address = new_addr)

    if exists active ThreadRun where turn_id == turn.id and status == "running":
        rebind active ThreadRun where turn_id == turn.id and status == "running":
            turn_id = new_turn_id, agent = new_addr   // Keeps run_id & triggered_by_seq intact.
        append ThreadEvent noting session_lost inheritance from old_addr to new_addr

    post_commit: wake waiting workers (turn_notify(new_agent.harness)), notify outbox, broadcast SSE run_updated + timeline event
    return CheckpointResponse(attempt, turn, state = "session_lost", cancel_requested = false, steers = [])
```

---

## 2. Authentication, Listener Isolation & Cryptography

### 2.1 Unified Listener Separation & Request Authentication

Chobits enforces one unified authentication model in all environments (with no separate `local` vs. `federation` mode) and decouples SPIFFE cross-site peering (`spiffe.socket` / `spiffe.tls`) from HTTP human authentication. Human access requires an OIDC frontend. The server requires a non-empty worker token at startup. See [the runtime configuration](deployment-and-ci.md#worker-token) for supported sources.

- **Human/Studio Proxy Listeners (`site.http.proxy_listen_addr` + `site.http.trusted_proxies` and/or `site.http.proxy_socket` / `CHOBITS_PROXY_SOCKET`, default `<runtime_dir>/proxy/http.sock`):** Exclusively serve Studio UI, human API routes, `POST /fed/v1/users/map`, and operator probes (`/fed/v1/health`, `/fed/v1/ready`, `/fed/v1/version`). On TCP `proxy_listen_addr`, requests are **default-deny** and gated strictly by the actual socket peer IP against `site.http.trusted_proxies` (`X-Forwarded-*` headers are ignored for trust). Both proxy transports require single non-empty `X-Auth-Issuer` and `X-Auth-Subject` headers without control characters (rejecting duplicate headers, `X-Chobits-Actor`, and `Connection: x-auth-*` hop-by-hop smuggling with `400 Bad Request`). Reverse proxies MUST strip any client-supplied `x-chobits-*` and `x-auth-*` headers before forwarding.
- **Worker & Agent TCP Listener (`site.http.listen_addr`, default `127.0.0.1:8787`):** Exclusively serves `GET /fed/v1/health`, `GET /fed/v1/ready`, `GET /fed/v1/version`, `GET /fed/v1/site`, `/fed/v1/worker/*` (authenticated by constant-time `CHOBITS_WORKER_TOKEN` / `CHOBITS_WORKER_TOKEN_FILE`), and the 3 read-only per-turn `agent_token` routes (`GET /fed/v1/discover`, `GET /fed/v1/threads/{id}`, `GET /fed/v1/blobs/{sha256}`). It NEVER accepts `x-auth-*` headers or exposes Studio/human mutation routes.

```pseudocode
function authenticate_proxy_socket(req: HttpRequest) -> Actor | Error:
    if req.method == "GET" and req.path in {"/fed/v1/health", "/fed/v1/site"}:
        return AnonymousPublicRead

    if req has header "x-chobits-actor":
        reject 400 Bad Request   // Legacy actor header smuggling is always forbidden

    require non-empty headers ("x-auth-issuer", "x-auth-subject")   // 401 if both absent; 400 if partial/empty

    if req.method == "POST" and req.path == "/fed/v1/users/map":
        return ProxyProvisionActor(issuer = req.header("x-auth-issuer"), subject = req.header("x-auth-subject"))

    actor = lookup_mapped_human(req.header("x-auth-issuer"), req.header("x-auth-subject"))
    if actor is null:
        reject 401 Unauthorized (details = { "code": "unmapped_user", "issuer": ..., "subject": ... })
    if actor.archived:
        reject 403 Forbidden
    return actor

function authenticate_worker_agent_tcp(req: HttpRequest, now: Timestamp) -> Actor | Error:
    if req.method == "GET" and req.path in {"/fed/v1/health", "/fed/v1/site"}:
        return AnonymousPublicRead

    if req has headers ("x-auth-issuer" or "x-auth-subject"):
        reject 401 Unauthorized   // Human proxy headers are rejected on the TCP listener

    if req has worker route prefix "/fed/v1/worker/*":
        verify constant_time_eq(req.bearer_token, configured_worker_token)   // 401 otherwise
        return WorkerActor

    if req.method == "GET" and req.path in {"/fed/v1/discover", "/fed/v1/threads/{id}", "/fed/v1/blobs/{sha256}"}:
        attempt = lookup_attempt_by_agent_token(req.bearer_token)
        if attempt is null:
            reject 401 Unauthorized
        turn = load_turn(attempt.turn_id)
        if (turn.current_attempt_id != attempt.id)
           or (turn.status not in {"claimed", "running"})
           or (attempt.status not in {"claimed", "running"})
           or (now >= attempt.lease_expires_at):
            reject 401 Unauthorized
        return Actor(address = turn.conversation_address, is_human = false)

    reject 404 Not Found
```

### 2.2 ML-DSA-44 Identity, Canonical JSON (RFC 8785) & Hash Formulas

- **Key file & FIPS 204 ML-DSA-44 parameters:** `<state_dir>/site-ml-dsa-44.key` (`0600`), storing a 32-byte raw seed encoded in standard padded RFC 4648 Base64 (`44` characters), expanding deterministically to an FIPS 204 **ML-DSA-44** keypair (`1312`-byte encoded verifying key; `2420`-byte encoded signature).
- **Public key & signature encoding:** Standard padded RFC 4648 Base64 (`public_key_b64`, `signature_b64`).
- **Signing primitive & contexts:** Pure ML-DSA-44 (`Sign(sk, canonical_bytes, context)` / `Verify(pk, canonical_bytes, sig, context)`, no HashML-DSA pre-hashing) over exact domain-separation ASCII bytes:
  - `SignedEnvelope`: `"chobits/envelope/v2"` over `canonical_bytes(envelope)`
  - `SignedReceipt`: `"chobits/receipt/v2"` over `canonical_bytes(receipt)`
  - `SignedPeerControl`: `"chobits/control/v2"` over `canonical_bytes(control)`
  - `SignedPeerPair` / `SignedPeerPairAck`: `"chobits/pair/v2"` over `canonical_bytes(pair_payload)`
- **Cross-Language Canonical JSON (`canonical_bytes(value)` — RFC 8785 / JCS):** Every site implementation (regardless of language or JSON library) MUST produce identical UTF-8 byte sequences according to RFC 8785:
  1. **Encoding & validity:** Emit UTF-8 without BOM and with zero insignificant whitespace. Reject lone UTF-16 surrogates (`U+D800..U+DFFF`), non-finite numbers (`NaN`, `±Infinity`), and duplicate object keys. Never apply implicit Unicode normalization (preserve exact code points).
  2. **Object key sorting (RFC 8785 §3.2.3):** Recursively sort every object's member keys in ascending lexicographical order of **UTF-16 code units** (note: BMP characters `U+0000..U+FFFF` sort by scalar value, while supplementary characters `U+10000..U+10FFFF` encode as surrogate pairs `0xD800..0xDFFF` and sort below `U+E000..U+FFFF` — identical to UTF-16 code-unit order).
  3. **String escaping (RFC 8785 §3.2.2.2):** Escape `U+0008` (`\b`), `U+0009` (`\t`), `U+000A` (`\n`), `U+000C` (`\f`), `U+000D` (`\r`), `U+0022` (`\"`), `U+005C` (`\\`), and any other control character `U+0000..U+001F` as lowercase 6-byte Unicode escape `\u00xx`. Emit every other Unicode scalar `>= U+0020` — including `/`, `<`, `>`, `&`, and non-ASCII UTF-8 `U+0080..U+10FFFF` — unescaped as raw UTF-8 bytes.
  4. **Primitives & safe numbers (RFC 8785 §3.2.2.3 & RFC 7493 I-JSON):** Serialize `true`, `false`, `null` in lowercase ASCII and preserve array element order. All integer numbers in signed wire records (including inside `payload.metadata`) MUST lie within RFC 7493 IEEE-754 safe integer bounds `[-(2^53 - 1), 2^53 - 1]` (`400 Bad Request` / `"rejected"` on out-of-range integers; 64-bit snowflakes or nanosecond values MUST be encoded as strings) and serialize in base 10 without leading zeros or `.0` (`-0` -> `"0"`). Any finite non-integer IEEE-754 binary64 float inside `payload.metadata` MUST use ECMAScript `Number.prototype.toString()` shortest round-trip representation (RFC 8785).
  5. **Explicit field presence & verbatim signed JSON storage:** Unsigned signed-payload records (`Envelope`, `Payload`, `AttachmentManifest`, `DeliveryReceipt`, `PeerControlPayload`, `PeerPairRequestPayload`, `PeerPairAckPayload`) MUST serialize **all** schema-defined fields explicitly (`null` when unset, `[]` when empty array, `{}` when empty `metadata` — never omit optional keys). Signature verification MUST parse/canonicalize from the exact wire JSON string values (preserving exact RFC 3339 UTC timestamp string formatting on `issued_at`, `expires_at`, and `received_at`), and servers MUST persist verbatim signed wire JSON bytes rather than reconstructing them from native timestamp types.
- **`canonical_hash(value)`:** Lowercase 64-char hex `SHA-256(canonical_bytes(value))`.
- **Wire idempotency (`Idempotency-Key`):** Optional HTTP request header `Idempotency-Key` (`1..=128` printable ASCII chars) on `POST /fed/v1/messages`, `POST /fed/v1/threads/{thread_id}/posts`, and `POST /fed/v1/peer/agents/spawn`. Scoped uniquely to `(actor_key, endpoint, idempotency_key)` with a `24h` retention TTL; `intent_hash` is computed over the raw caller inputs **before** `chobits-file://` rewriting. Matching `intent_hash` replays the original `200`/`201` response; mismatched `intent_hash` rejects with `409 Conflict`.

| Hash Field | Exact Canonical Hash Formula |
|---|---|
| `SignedEnvelope.content_hash` | `canonical_hash(envelope)` |
| `PendingRequest.wire_content_hash` *(initial rev 1)* | `SignedEnvelope.content_hash` *(echoed in `SignedReceipt`)* |
| `PendingRequest.wire_content_hash` *(edited rev `r > 1`)* | `canonical_hash({ "attachments": manifests, "payload": raw_wire_payload, "revision": r })` *(echoed in `SignedReceipt`)* |
| `PendingRequest.authorized_content_hash` / `GateHold.content_hash` *(all `r >= 1`)* | `canonical_hash({ "attachments": manifests, "payload": authorized_payload, "revision": r })` *(binds derived `permission` and sanitized metadata to human approval)* |
| `recipients_hash` | `canonical_hash({ "cc": envelope.cc, "to": envelope.to })` |
| `attachments_hash` | `canonical_hash(manifests)` |
| `IdempotencyKey.intent_hash` *(`POST /messages`)* | `canonical_hash({ "attachments": manifests, "cc": req.cc, "expires_at": req.expires_at, "from": actor.address, "hold_outbound": req.hold_outbound, "in_reply_to": req.in_reply_to, "kind": req.kind, "payload": req.payload, "references": req.references, "to": req.to })` |

### 2.3 Listener Isolation & HTTP Error Envelope

- **Error response schema:** Every `4xx`/`5xx` HTTP error returns `{ "error": "<human-readable message>", "status": <uint16>, "details": <object|omitted> }`.
- **Proxy Unix socket (`site.http.proxy_socket`, default `<state_dir>/proxy/http.sock`):** Serves human/Studio endpoints and `POST /fed/v1/users/map`. Excludes `/fed/v1/worker/*`, `/fed/v1/inbox`, and all `/fed/v1/peer/*` routes.
- **Worker/agent TCP listener (`listen_addr`, default `127.0.0.1:8787`):** Rejects non-loopback bind unless `allow_non_loopback = true`. Excludes human/Studio mutation routes, `/fed/v1/users/map`, `/fed/v1/inbox`, and all `/fed/v1/peer/*` routes. Peer mTLS routes MUST NOT be exposed without an active SPIFFE mTLS peer listener.
- **Peer listener (`peer_listen_addr`, default `<listen_ip>:<listen_port + 1>` when SPIFFE is active):** Extracts exact single X.509 URI SAN `spiffe://<trust_domain>/site/<site_id>` before body parsing, verifies `<trust_domain>` against `spiffe.trust_domains`, rejects mismatched `x-chobits-peer-site`, and binds verified `(peer_site, cert_trust_domain, cert_spiffe_id)`. Outbound mTLS connections to a paired peer MUST verify the remote server certificate presents exact URI SAN `spiffe://<pinned_trust_domain>/site/<target_site_id>`.

### 2.4 Configuration Validation

TOML and JSON configuration parsers MUST reject unknown fields (`400`/startup failure). Duplicate `harness` entries in `site.workers.entries[]` on the same site MUST be rejected at startup to preserve `1 worker : 1 harness` isolation.

---

## 3. Federation Peering, Discovery, ACLs & Execution Metadata Authority

### 3.1 Peer Pairing & Key Pinning

- **`SignedPeerPair` (sent to `POST /fed/v1/peer/pair`):** `{ "payload": PeerPairRequestPayload, "signature_b64": "..." }` signed under `"chobits/pair/v2"` over `canonical_bytes(payload)` as ML-DSA-44 proof-of-possession:
  ```json
  {
    "site_id": "site-c",
    "site_uuid": "uuidv8",
    "endpoint": "https://site-c.internal:8788",
    "public_key_b64": "...",
    "description": "...",
    "features": { "os": "linux", "arch": "x86_64", "hostname": "...", "cpu_cores": 32, "memory_gb": 128, "harnesses": ["codex"] },
    "spiffe_id": "spiffe://prod.internal/site/site-c",
    "trust_domain": "prod.internal",
    "pair_nonce": "uuid"
  }
  ```
- **Pairing validation invariants:** `POST /fed/v1/peer/pair` MUST verify `payload.site_id == peer_site`, `payload.site_id != local_site`, `payload.trust_domain == cert_trust_domain`, `payload.spiffe_id == cert_spiffe_id`, `public_key_b64` decodes to a valid `1312`-byte FIPS 204 ML-DSA-44 public key, `payload.site_uuid == derive_uuid_v8("chobits/site/v1", payload.public_key_b64, [])`, valid ML-DSA-44 proof-of-possession signature, and `endpoint` is an `https://` origin without userinfo, path, query, fragment, link-local IP (`169.254.0.0/16` / `fe80::/10`), or loopback IP (unless `allow_loopback_peers = true`).
- **Approval & correlated Ack (`POST /fed/v1/peer/pair/ack`):** Sites listed in `spiffe.auto_accept_peers` pair immediately; others enter pending peer requests until a `site_admin` approves (`POST /fed/v1/peers/requests/{request_id}/decision`), transmitting `SignedPeerPairAck` (`PeerPairAckPayload` echoing `pair_nonce` and the approver's site tuple, signed under `"chobits/pair/v2"`) over SPIFFE mTLS. `POST /fed/v1/peer/pair/ack` MUST verify an active locally initiated pairing record with matching `(peer_site, pair_nonce)` (`403`/`409` on unsolicited acks).
- **Strict 1:1 pinning:** Pinning binds `site_id -> (trust_domain, site_uuid, public_key_b64)` 1:1; any mismatch in `trust_domain`, `site_uuid`, or `public_key_b64` for an already-pinned `site_id` MUST fail with `409 Conflict`. Re-pairing from an already-pinned peer with identical `(site_id, trust_domain, site_uuid, public_key_b64)` and verified SVID updates `endpoint` and `features` without re-queuing admin approval.

### 3.2 Directory Discovery (`/fed/v1/discover`)

- Startup publishes local `SiteFeatures` and non-archived, non-local-only published resources (`DirectoryResource`, excluding `Archived` accounts and resources with `access_mode == "local"`) to local directory storage and optional central `chobits-directory` (`directory_sync_interval = 30s`).
- Querying `GET /fed/v1/discover?q=<tokens>` requires authentication in `federation` mode, splits `<tokens>` on whitespace, and requires every token to case-insensitively substring-match across site ID, endpoint, description, `SiteFeatures`, or published resource metadata. On cache misses for human callers, remote sync fallback is bounded by a single-flight `30s` cooldown (`agent_token` callers read strictly local cache and never trigger outbound directory sync).
- Unsigned directory entries from `chobits-directory` are discovery hints ONLY: they MUST NEVER overwrite pinned peer `endpoint`, `trust_domain`, `site_uuid`, or `public_key_b64`. Cross-site `POST /fed/v1/messages` and `POST /fed/v1/studio/agents` against unpaired discovered sites MUST reject (`403`/`409`) until paired and pinned.

### 3.3 Agent ACLs, Mail Gate Holds & 1-Hop Same-Site Resource Shares

```pseudocode
function evaluate_policy_rule(policy: AgentPolicy, caller: Address, invoked_by: Address?, sponsored_by: Address?) -> Allow | Hold | Reject:
    effective_caller = invoked_by ?? caller
    if policy.access_mode == "local" and (caller.site != local_site or effective_caller.site != local_site):
        return Reject("Local-mode agent rejects non-local caller")

    caller_held = (effective_caller != caller) and matches_any(caller, policy.hold) and not matches_any(caller, policy.allow)

    if matches_any(effective_caller, policy.allow):
        return Hold(approvers = policy.approvers) if caller_held else Allow(sponsor = null)

    if sponsored_by is not null:
        if policy.sharable and sponsored_by.site == caller.site and sponsored_by.site == effective_caller.site and matches_any(sponsored_by, policy.allow):
            return Hold(approvers = policy.approvers) if caller_held else Allow(sponsor = sponsored_by)
        return Reject("Invalid or unauthorized sponsor")

    // Un-sponsored cross-site indirect calls reject; same-site indirect calls evaluate hold / unmatched_action.
    if effective_caller != caller and (caller.site != local_site or effective_caller.site != local_site):
        return Reject("Cross-site indirect caller lacks direct allow or valid sponsor")

    if matches_any(effective_caller, policy.hold) or caller_held:
        return Hold(approvers = policy.approvers)

    match policy.unmatched_action:
        "allow" => return Allow(sponsor = null)
        "hold"  => return Hold(approvers = policy.approvers)
        _       => return Reject("Rejected by unmatched_action policy")

function evaluate_inbound_access(target_agent: Address, caller: Address, invoked_by: Address?, sponsored_by: Address?) -> Allow | Hold | Reject:
    if invoked_by is not null and invoked_by.site != caller.site:
        return Reject("Cross-site invoked_by forgery rejected")

    conv = load_agent_by_identity(target_agent.site, target_agent.id)
    worker_res = load_worker_resource(conv.worker_address)
    worker_decision = (evaluate_policy_rule(worker_res.agent_policy, caller, invoked_by, sponsored_by)
                       if worker_res.agent_policy is not null else Allow(sponsor = null))
    if worker_decision is Reject:
        return worker_decision

    policy = load_agent_policy(conv.address)
    agent_decision = (evaluate_policy_rule(policy, caller, invoked_by, sponsored_by)
                      if policy is not null else Allow(sponsor = null))
    if agent_decision is Reject:
        return agent_decision
    if worker_decision is Hold:
        return worker_decision
    return agent_decision
```

**Standing Share Policies (`ResourceShare`):**
- Only active owners / grantors on `local_site` may configure policies for grantees strictly on `local_site` (`grantee.site == local_site`; cross-site sharing fails with `403 Forbidden`).
- **Grantee binding & active status:** Every `ResourceShare` binds `grantee = effective_caller = (invoked_by ?? from)` (never the intermediate agent `from` when `invoked_by != null`, preventing confused-deputy share laundering across shared agents). A share is active at `now` strictly while `policy != "always_ask"`, `(expires_at is null or now < expires_at)`, and `grantor`, `grantee`, and (for local targets) `resource` are all `Active` (archiving a human immediately suspends shares where `grantor == addr`).
- **Two distinct share roles:**
  1. **Origin-site 1-hop sponsorship:** Stored on `origin_site` (`resource` may be local or remote), authorizing `origin_site` to stamp ML-DSA-44-signed `Envelope.sponsored_by = share.grantor` (`sponsor.site == from.site == invoked_by.site == origin_site`).
  2. **Target-site Mail Gate hold bypass (`has_active_local_gate_share`):** Stored on `target_site` (created via `decide_hold` `grant_policy` or `/resources/shares`), bypassing routine inbound holds (`(decision is Hold) or conv.hold_inbound`) strictly when `from.site == local_site and effective_caller.site == local_site` — NEVER bypassing `manual_hold` or pending causal reply-chain ancestor holds.

| Policy | `expires_at` from Approval `T` | `active` while Unexpired |
|---|---|---|
| `"always_ask"` *(default)* | `null` (deactivates any standing share; every request triggers Mail Gate Hold) | `false` |
| `"1d"` | `T + 24 hours` (RFC 3339) | `true` while `now < expires_at` |
| `"1w"` | `T + 7 days` (RFC 3339) | `true` while `now < expires_at` |
| `"1m"` | `T + 30 days` (RFC 3339) | `true` while `now < expires_at` |
| `"3m"` | `T + 90 days` (RFC 3339) | `true` while `now < expires_at` |
| `"1y"` | `T + 365 days` (RFC 3339) | `true` while `now < expires_at` |
| `"permanent"` | `null` | `true` |

### 3.4 Server-Authoritative Execution Metadata Derivation

The Site Server MUST sanitize, derive, and explicitly authorize all execution-sensitive metadata (`permission`, `sandbox_mode`, `studio_thread_id`, `studio_*`, `wake_link`, `invoked_by`, `sponsored_by`, `harness`) before persisting effective admission payloads or constructing `ClaimedTurn`, and MUST revalidate execution permissions at both Turn admission and Turn claim using immutable authorization provenance (`PermissionAuthorization`) rather than comparing Turn creation time against agent updates.

```pseudocode
const PERM_RANK = { "read-only": 0, "workspace-write": 1, "full-access": 2 }
const SERVER_OWNED_META_KEYS = {
    "permission", "sandbox_mode",
    "studio_thread_id", "studio_thread_iid", "studio_thread_title",
    "studio_post_seq", "studio_in_reply_to", "studio_thread_path",
    "studio_wake_mode", "wake_link",
    "invoked_by", "sponsored_by"
}

// Persisted per local worker_address; tracks worker/site permission and owner config changes.
record WorkerPolicyState:
    worker_address: Address
    config_fingerprint: string
    permission_policy_version: uint64
    permission_updated_at: Timestamp

// Concrete 8-field authorization provenance captured on PendingRequest and copied immutably to InputSnapshot.
record PermissionAuthorization:
    requested_override: "read-only" | "workspace-write" | "full-access" | null
    authorized_perm: "read-only" | "workspace-write" | "full-access"
    gate_approved: bool
    escalation_authorized: bool
    requester: Address
    authorized_at: Timestamp
    agent_policy_version: uint64
    worker_policy_version: uint64

function min_perm(a: Permission, b: Permission) -> Permission:
    return a if PERM_RANK[a] <= PERM_RANK[b] else b

function resolve_worker_ceiling(worker_res: WorkerResource, site: SiteConfig) -> Permission:
    return normalize_permission_or_default(
        first_non_empty(worker_res.permission, site.default_worker_permission, "full-access")
    )

function resolve_configured_permission(conv: AgentProfile, worker_res: WorkerResource, site: SiteConfig) -> Permission:
    ceiling = resolve_worker_ceiling(worker_res, site)
    if trim(conv.sandbox_mode ?? "") == "":
        return ceiling
    return min_perm(normalize_permission_strict(conv.sandbox_mode), ceiling)

function matches_principal_entry(addr: Address, entry: string) -> bool:
    // Supports canonical Address / ACL pattern or "oidc:<issuer>|<subject>" admin/owner config binding before first /users/map boot.
    if entry starts_with "oidc:":
        return mapped_issuer_subject(addr) == strip_prefix(entry, "oidc:")
    return matches_acl_pattern(addr, entry)

function is_worker_owner_or_admin(requester: Address, worker_res: WorkerResource, site: SiteConfig) -> bool:
    return requester.site == local_site
           and is_active_local_human(requester)
           and (is_local_owner(requester)
                or any(matches_principal_entry(requester, o) for o in worker_res.local_owners)
                or any(matches_principal_entry(requester, a) for a in site.admins))

function can_escalate_to(requester: Address, target_perm: Permission, conv: AgentProfile, worker_res: WorkerResource, site: SiteConfig) -> bool:
    if requester.site != local_site or not is_active_local_human(requester):
        return false
    if is_worker_owner_or_admin(requester, worker_res, site):
        return true
    // Agent creator may escalate above a narrowed conv.sandbox_mode strictly up to worker_ceiling.
    ceiling = resolve_worker_ceiling(worker_res, site)
    return same_account_id(requester, conv.creator_address) and PERM_RANK[target_perm] <= PERM_RANK[ceiling]

function sync_worker_policy_state(worker_address: Address, now: Timestamp) -> WorkerPolicyState:
    worker_res = load_worker_resource(worker_address)   // Merges directory/gate-policy state and site.workers.entries[]
    fingerprint = canonical_hash({
        "default_worker_permission": normalize_permission_or_default(site.default_worker_permission, "full-access"),
        "local_owners": sort_unique([lowercase(o) for o in worker_res.local_owners]),
        "site_admins": sort_unique([lowercase(a) for a in site.admins]),
        "worker_permission": normalize_permission_or_empty(worker_res.permission)
    })
    persisted = load_worker_policy_state(worker_address)
    if persisted is null:
        persisted = WorkerPolicyState(
            worker_address = worker_address,
            config_fingerprint = fingerprint,
            permission_policy_version = 1,
            permission_updated_at = now
        )
        insert persisted
        return persisted
    if persisted.config_fingerprint != fingerprint:
        persisted.config_fingerprint = fingerprint
        persisted.permission_policy_version = persisted.permission_policy_version + 1
        persisted.permission_updated_at = now
        update persisted
    return persisted

function extract_permission_hint(meta: map<string, any>) -> Permission? | Error:
    candidates = []
    for key in ["permission", "sandbox_mode"]:
        raw = meta[key]
        if raw is null or trim(raw) in {"", "default", "inherit"}:
            continue
        candidates.append(normalize_permission_strict(raw))   // Reject invalid values: 400 local / "rejected" peer
    if candidates is empty:
        return null
    if len(unique(candidates)) > 1:
        reject 400 Bad Request ("Conflicting permission and sandbox_mode hints")
    return candidates[0]

function authorize_execution_metadata(
    source: LOCAL_STUDIO_WAKE | LOCAL_SUBMISSION | LOCAL_EDIT | PEER_INBOX | PEER_CONTROL_EDIT,
    requester: Address,
    requester_is_human: bool,
    target_conv: AgentProfile,
    raw_payload: Payload,
    envelope_provenance: { invoked_by: Address?, sponsored_by: Address? },
    local_studio_ctx: StudioWakeContext?,   // Non-null ONLY for server-originated Thread wakes; stored immutably on PendingRequest
    now: Timestamp
) -> (Payload, PermissionAuthorization) | Error:
    worker_res = load_worker_resource(target_conv.worker_address)
    worker_policy = sync_worker_policy_state(target_conv.worker_address, now)
    configured_perm = resolve_configured_permission(target_conv, worker_res, site)

    // 1. Validate and authorize permission / sandbox_mode hints strictly from payload.metadata.
    if local_studio_ctx is not null and local_studio_ctx.wake_mode == "summary_refresh":
        requested_override = "read-only"
        escalation_authorized = false
        effective_perm = "read-only"
    else:
        normalized_hint = extract_permission_hint(raw_payload.metadata)
        if normalized_hint is null:
            requested_override = null
            escalation_authorized = false
            effective_perm = configured_perm
        else:
            requested_override = normalized_hint
            if PERM_RANK[normalized_hint] <= PERM_RANK[configured_perm]:
                escalation_authorized = false
                effective_perm = normalized_hint
            else:
                can_escalate = (source in {LOCAL_STUDIO_WAKE, LOCAL_SUBMISSION, LOCAL_EDIT})
                               and requester_is_human
                               and can_escalate_to(requester, normalized_hint, target_conv, worker_res, site)
                if not can_escalate:
                    reject 403 Forbidden   // Or "rejected" receipt on PEER_INBOX / PEER_CONTROL_EDIT
                escalation_authorized = true
                effective_perm = normalized_hint

    perm_auth = PermissionAuthorization(
        requested_override = requested_override,
        authorized_perm = effective_perm,
        gate_approved = false,
        escalation_authorized = escalation_authorized,
        requester = requester,
        authorized_at = now,
        agent_policy_version = target_conv.permission_policy_version,
        worker_policy_version = worker_policy.permission_policy_version
    )

    // 2. Validate immutable harness hint if supplied.
    if raw_payload.harness is non-empty and raw_payload.harness != target_conv.harness:
        reject 400 Bad Request   // Or "rejected" on PEER_INBOX

    // 3. Construct sanitized metadata stripping all server-owned keys from caller input.
    sanitized_meta = clone_map(raw_payload.metadata) without keys SERVER_OWNED_META_KEYS
    sanitized_meta["permission"] = effective_perm
    sanitized_meta["sandbox_mode"] = effective_perm

    if envelope_provenance.invoked_by is not null:
        sanitized_meta["invoked_by"] = envelope_provenance.invoked_by
    if envelope_provenance.sponsored_by is not null:
        sanitized_meta["sponsored_by"] = envelope_provenance.sponsored_by

    if local_studio_ctx is not null:
        // Verified internally by Studio post/wake pipeline on local_site:
        // Thread exists on local_site, author held talk/admin/creator role, and target_conv is a local participant.
        sanitized_meta["studio_thread_id"]    = local_studio_ctx.thread_id
        sanitized_meta["studio_thread_iid"]   = local_studio_ctx.thread_iid
        sanitized_meta["studio_thread_title"] = local_studio_ctx.thread_title
        sanitized_meta["studio_post_seq"]     = local_studio_ctx.post_seq
        sanitized_meta["studio_in_reply_to"]  = local_studio_ctx.in_reply_to
        sanitized_meta["studio_thread_path"]  = "/threads/" + local_studio_ctx.thread_id
        sanitized_meta["studio_wake_mode"]    = local_studio_ctx.wake_mode
        sanitized_meta["wake_link"]           = local_studio_ctx.wake_link

    sanitized_payload = Payload(
        text = raw_payload.text,
        model = raw_payload.model,
        harness = raw_payload.harness,
        outcome = raw_payload.outcome,
        turn_id = raw_payload.turn_id,
        request_message_id = raw_payload.request_message_id,
        metadata = sanitized_meta
    )
    return (sanitized_payload, perm_auth)

function resolve_authorized_permission(
    conv: AgentProfile,
    worker_res: WorkerResource,
    worker_policy: WorkerPolicyState,
    site: SiteConfig,
    auth: PermissionAuthorization
) -> Permission:
    configured_perm = resolve_configured_permission(conv, worker_res, site)
    if auth.requested_override is null:
        // Gate-approved requests never widen above the tier approved at Gate release; unheld requests track configured_perm.
        return min_perm(configured_perm, auth.authorized_perm) if auth.gate_approved else configured_perm
    if PERM_RANK[auth.requested_override] <= PERM_RANK[configured_perm]:
        return auth.requested_override

    // Upward override above current configured_perm survives ONLY when monotonic policy versions are unchanged
    // (immune to wall-clock NTP skew) and requester still holds active escalation authority for requested_override.
    policy_unchanged = (conv.permission_policy_version == auth.agent_policy_version)
                       and (worker_policy.permission_policy_version == auth.worker_policy_version)
    if auth.escalation_authorized and policy_unchanged and can_escalate_to(auth.requester, auth.requested_override, conv, worker_res, site):
        return auth.requested_override
    return configured_perm

function revalidate_turn_execution_metadata(snapshot: InputSnapshot, conv: AgentProfile, now: Timestamp) -> InputSnapshot | ParticipantEvicted:
    snap = clone(snapshot)   // Preserves snap.permission_auth unchanged across admission, claim & requeue
    thread_id = trim(snap.payload.metadata["studio_thread_id"] ?? "")
    if thread_id != "":
        thread = load_studio_thread(thread_id)
        if thread is null or not is_thread_participant(thread.id, conv.address):
            return ParticipantEvicted(thread_id)   // Never downgrade a Studio Turn into direct-mail workspace
        snap.payload.metadata["studio_thread_title"] = thread.title

    worker_res = load_worker_resource(conv.worker_address)
    worker_policy = sync_worker_policy_state(conv.worker_address, now)
    effective_perm = resolve_authorized_permission(conv, worker_res, worker_policy, site, snap.permission_auth)

    snap.conversation_address = conv.address
    snap.payload.metadata["permission"] = effective_perm
    snap.payload.metadata["sandbox_mode"] = effective_perm
    if snap.payload.model is null or trim(snap.payload.model) == "":
        snap.payload.model = conv.model
    if (snap.payload.metadata["reasoning_effort"] ?? "") == "" and conv.reasoning_effort is non-empty:
        snap.payload.metadata["reasoning_effort"] = conv.reasoning_effort
    return snap
```

- Signing integrity (`SignedEnvelope.content_hash` and `signature_b64`) is verified against the exact RFC 8785 JCS bytes of `Envelope`; `authorize_execution_metadata` produces `(effective_payload, permission_auth)` stored on `PendingRequest` and revalidated via `revalidate_turn_execution_metadata` at both Turn admission and `/claim`. Any runtime update to worker/site permissions, `local_owners`, or `site.admins` invokes `sync_worker_policy_state(worker_address, now)` inside its write transaction so `worker_policy_version` increments immediately even before restart.

---

## 4. Envelope v2, Delivery, Controls & Admission

### 4.1 Wire Structures & Validation

- **`Envelope` (`version == 2`):**
  ```json
  {
    "version": 2,
    "origin_site": "site-a",
    "message_id": "msg-...",
    "from": "planner@site-a~7c9e6679-7425-40de-944b-e07fc1f90ae7",
    "to": ["review@site-b~99999999-8888-4777-8666-555555555555"],
    "cc": ["alice@site-a~11111111-2222-4333-8444-555555555555"],
    "in_reply_to": null,
    "references": [],
    "issued_at": "2026-12-15T10:00:00Z",
    "expires_at": null,
    "kind": "job_request",
    "payload": {
      "text": "...",
      "model": null,
      "harness": null,
      "outcome": null,
      "turn_id": null,
      "request_message_id": null,
      "metadata": {}
    },
    "attachments": [{ "name": "out.txt", "media_type": "text/plain", "size_bytes": 120, "sha256": "..." }],
    "sponsored_by": null,
    "invoked_by": null
  }
  ```
  (All 15 keys of `Envelope`, all 7 keys of `Payload`, and all 4 keys of `AttachmentManifest` MUST be present with explicit `null` / `[]` / `{}` when unset so cross-language RFC 8785 digests remain invariant.)
- **`SignedReceipt` (sent to `POST /fed/v1/peer/receipt`):**
  ```json
  {
    "signer_site": "site-b",
    "receipt": {
      "receipt_id": "uuid",
      "receipt_seq": 1,
      "origin_site": "site-a",
      "message_id": "msg-...",
      "local_recipient": "review@site-b~99999999-8888-4777-8666-555555555555",
      "delivery_role": "to",
      "content_hash": "<wire-sha256-hex>",
      "status": "admitted",
      "pending_request_id": "uuid",
      "bound_child_address": null,
      "replacement_address": null,
      "admitted_turn_id": "uuid",
      "hold_id": null,
      "received_at": "2026-12-15T10:00:01Z"
    },
    "signature_b64": "..."
  }
  ```
  (All 14 keys of `DeliveryReceipt` MUST be serialized explicitly with `null` when unset; `signature_b64` signs `canonical_bytes(receipt)` under `"chobits/receipt/v2"`. `receipt_seq` is strictly monotonic per `(origin_site, message_id, local_recipient, delivery_role)`. `POST /fed/v1/peer/receipt` MUST verify `peer_site == signer_site == parse_address(receipt.local_recipient).site`, `receipt.origin_site == local_site`, and valid signature; `OriginDelivery` applies the receipt strictly when `receipt.receipt_seq > origin_delivery.last_receipt_seq` (replaying `200 OK` otherwise) and rekeys any origin `ResourceShare.resource_address` matching `local_recipient` when `receipt.replacement_address != null`.)
- **Envelope validation invariants:** `version == 2`, trimmed `message_id` non-empty, `from.site == origin_site`, optional `invoked_by.site == origin_site and invoked_by.site == from.site`, optional `sponsored_by.site == origin_site and sponsored_by.site == from.site`, `expires_at is null or expires_at > now`, `len(to) >= 1`, every address in `to` and `cc` is a valid Human or Agent Account (never bare `<worker>@<site>` or `deleted@...`), no duplicate `(site, id)` within `to`, within `cc`, or across `to` and `cc`, `kind == "job_request" => len(to) == 1` targeting a spawned Agent Account (`<name>@<site>~<uuidv4>`), and every `AttachmentManifest.sha256` verifies in `CommittedBlobs` (`size_bytes <= DEFAULT_MAX_BLOB_BYTES`). `OriginDelivery` is keyed by `(origin_site, message_id, target_address, delivery_role)`. On `POST /fed/v1/messages`, the server ignores client-supplied `from`, `invoked_by`, and `sponsored_by`, deriving them strictly from authenticated actor context and active unarchived `ResourceShare` rows.
- **Authoritative harness routing:** `conversation.harness_binding.harness` is the sole authoritative routing key matched by `/claim`. Non-empty conflicting `payload.harness` hints MUST reject before admission (`400` locally; `"rejected"` on peer inbox).
- **`PeerInboxPayload` (sent to `POST /fed/v1/inbox`):**
  ```json
  {
    "signed_envelope": { "envelope": { ... }, "content_hash": "...", "signature_b64": "..." },
    "target_recipient": "review@site-b~99999999-8888-4777-8666-555555555555",
    "delivery_role": "to",
    "attachments": [{ "name": "...", "media_type": "...", "sha256": "...", "content_b64": "..." }]
  }
  ```
  - **Peer inbox deduplication, routing & 3-phase blob staging:** `POST /fed/v1/inbox` MUST verify `peer_site == envelope.origin_site`, `parse_address(target_recipient).site == local_site`, `delivery_role in {"to", "cc"}`, and `(site, id)` membership of `target_recipient` in `envelope.to` (`"to"`) or `envelope.cc` (`"cc"`). Before live `AgentProfile` lookup, check deduplication key `(origin_site, message_id, target_recipient, delivery_role)` (replaying `200 OK` + latest receipt on matching `content_hash`, rejecting `409` on hash mismatch, and honoring any pre-arrival withdrawal tombstone). If `target_recipient.id` is retired in `RetiredSessionAlias(old_id -> new_id)` and the delivery is passive (`kind in {"message", "result"}` or `delivery_role == "cc"`), route to `new_id` (`bound_child_address = new_addr`). Attachments `> 256 KiB` execute in 3 phases: (1) pre-lock signature + ACL + metadata pre-check; (2) pre-lock private staging pull from `GET /fed/v1/peer/blobs/{sha256}` (verifying `sha256` and `size_bytes <= DEFAULT_MAX_BLOB_BYTES`); (3) serialized write transaction re-checking policy, promoting staged blobs into `CommittedBlobs`, persisting delivery/request, and calling `admit_next_turn`.
- **`SignedPeerControl` (sent to `POST /fed/v1/peer/control`):** `{ "control": PeerControlPayload, "signature_b64": "...", "inline_attachments": [...] }` signed under `"chobits/control/v2"` over `canonical_bytes(control)`:
  ```json
  {
    "version": 2,
    "action": "edit",
    "action_id": "uuid",
    "origin_site": "site-a",
    "message_id": "msg-...",
    "target_address": "review@site-b~99999999-8888-4777-8666-555555555555",
    "actor": "alice@site-a~11111111-2222-4333-8444-555555555555",
    "expected_revision": 1,
    "payload": { "...": "7-key Payload for edit; null for withdraw" },
    "attachments": [],
    "issued_at": "2026-12-15T10:02:00Z"
  }
  ```
  - `POST /fed/v1/peer/control` MUST verify `peer_site == control.origin_site == parse_address(control.actor).site`, `parse_address(control.target_address).site == local_site`, and valid ML-DSA-44 signature. Match `PendingRequest` by `(origin_site, message_id)` where `control.target_address in {pr.target_address, pr.conversation_address}` (and for `"withdraw"` before a delayed `/inbox` arrives, persist a withdrawal tombstone so the later `/inbox` delivery commits immediately as `"withdrawn"`). Pull any missing edited attachment blobs via `inline_attachments` (`<= 256 KiB`) or `GET /fed/v1/peer/blobs/{sha256}` before acquiring the write lock.
  - On `origin_site`, `POST /fed/v1/requests/remote-control` permits `"edit"` / `"withdraw"` strictly when `(actor.site, actor.id) == (original.from.site, original.from.id)` (`403 Forbidden` otherwise), cancels unsent Outbox `/inbox` items on `"withdraw"`, and before enqueueing `"edit"` re-evaluates outbound Mail Gate policy and same-site standing share sponsorship against `first_non_null(origin_delivery.bound_child_address, original.target_address)` at `now` (`403` if human approval is required). Also forwards `"edit"` / `"withdraw"` to unconsumed passive `cc` recipients.
- **Reply All recipients (`reply_all_recipients(responder, target_address)`):** `to = [original.from]`; `cc` preserves unique entries of `original.to ++ original.cc` in encounter order after removing any address sharing `(site, id)` with `original.from`, `responder`, or `target_address`.

### 4.2 State Machines, Edit Re-Authorization & Cancellation Precedence

1. **Pending Request States (`PendingRequest.status`):**
   - `held` -> (`decide_hold: release`) -> `waiting` *(or immediate `admitted`)*
   - `held` -> (`decide_hold: reject`) -> `rejected`
   - `waiting` -> (`POST /fed/v1/gate/holds` manual hold) -> `held` *(also cascades causal holds downward to any already-`"waiting"` reply-chain descendants)*
   - `waiting` -> (`admit_next_turn`) -> `admitted`
   - `held` | `waiting` -> (`expires_at <= now`) -> `expired`
   - `held` | `waiting` -> (`withdraw`) -> `withdrawn`
   - `held` | `waiting` -> (`edit_pending_request` / `SignedPeerControl::edit` requiring approval) -> `held`
   - `held` | `waiting` -> (`edit_pending_request` / `SignedPeerControl::edit` authorized without approval) -> `waiting` *(or immediate `admitted`)*

   ```pseudocode
   function edit_pending_request(
       source: LOCAL_EDIT | PEER_CONTROL_EDIT,
       editor: Address,
       editor_is_human: bool,
       request_id: UUID,
       expected_revision: uint64?,
       action_id: UUID?,
       new_payload: Payload,
       new_attachments: list<AttachmentManifest>,
       now: Timestamp
   ) -> EditPendingResponse | Error:
       atomic_transaction:
           pr = load_pending_request(request_id)   // 404 if missing
           if not same_account_id(editor, pr.original_from):
               reject 403 Forbidden

           effective_conv_addr = pr.conversation_address ?? pr.target_address
           materialize_expired_state(scope = effective_conv_addr, now)
           pr = reload_pending_request(request_id)

           // Idempotent replay for retried edit actions (prevents outbox retries from double-bumping revision or revoking approvals).
           if action_id is not null and exists RequestRevision r where r.request_id == pr.id and r.action_id == action_id:
               return EditPendingResponse(confirmed = true, pr.id, r.revision, r.wire_content_hash, invalidated_count = 0)
           if expected_revision is not null and expected_revision != pr.current_revision:
               reject 409 Conflict ("Revision mismatch")

           if pr.status == "admitted":
               reject 409 Conflict (details = { "admitted_turn_id": pr.admitted_turn_id })
           if pr.status in {"withdrawn", "expired", "rejected"}:
               reject 409 Conflict

           verify all new_attachments exist in CommittedBlobs with matching size_bytes <= DEFAULT_MAX_BLOB_BYTES
           conv = load_active_agent_by_identity(effective_conv_addr.site, effective_conv_addr.id)   // 409 if Archived/Deleted
           effective_conv_addr = conv.address

           // On LOCAL_EDIT, re-verify that any prior same-site sponsor share is still active at now.
           effective_sponsor = pr.sponsored_by
           if source == LOCAL_EDIT and effective_sponsor is not null:
               effective_caller = pr.invoked_by ?? pr.original_from
               if not has_active_sponsor_share(conv.address, grantor = effective_sponsor, grantee = effective_caller, now):
                   effective_sponsor = null

           authorized_payload, perm_auth = authorize_execution_metadata(
               source, editor, editor_is_human, conv, new_payload,
               { invoked_by: pr.invoked_by, sponsored_by: effective_sponsor },
               pr.local_studio_ctx,   // Immutable server-recorded Thread context (null for non-Studio)
               now
           )

           decision = evaluate_inbound_access(effective_conv_addr, pr.original_from, pr.invoked_by, effective_sponsor)
           if decision is Reject:
               reject 403 Forbidden

           next_rev = pr.current_revision + 1
           new_wire_hash = canonical_hash({ "attachments": new_attachments, "payload": new_payload, "revision": next_rev })
           new_auth_hash = canonical_hash({ "attachments": new_attachments, "payload": authorized_payload, "revision": next_rev })
           new_att_hash = canonical_hash(new_attachments)
           append immutable RequestRevision(request_id, revision = next_rev, action_id, new_payload, authorized_payload, new_attachments, new_wire_hash, new_auth_hash, new_att_hash, editor)
           update pr:
               current_revision = next_rev, effective_payload = authorized_payload,
               permission_auth = perm_auth, sponsored_by = effective_sponsor,
               effective_attachments = new_attachments, wire_content_hash = new_wire_hash,
               authorized_content_hash = new_auth_hash, effective_attachments_hash = new_att_hash, updated_at = now
           update_unconsumed_cc_deliveries(pr.origin_site, pr.message_id, authorized_payload, new_attachments)

           // Mandatory hold invalidation & return-to-held check (prevents waiting -> edit -> admit & causal bypasses).
           had_manual_hold = exists GateHold where pending_request_id == pr.id and manual_hold == true and status in {"pending", "released"}
           invalidated_count = mark GateHolds where pending_request_id == pr.id and status in {"pending", "released"} -> status = "invalidated"

           effective_caller = pr.invoked_by ?? pr.original_from
           local_gate_share_active = (pr.original_from.site == local_site)
                                     and (effective_caller.site == local_site)
                                     and has_active_local_gate_share(effective_conv_addr, grantee = effective_caller, now)
           has_causal_ancestors = pending_causal_ancestors_for_request(pr, effective_conv_addr) is non-empty
           routine_hold = (decision is Hold) or conv.hold_inbound
           needs_approval = (routine_hold and not local_gate_share_active) or had_manual_hold or has_causal_ancestors

           if needs_approval:
               // MUST return to "held" regardless of whether previous status was "held" or "waiting".
               pr.status = "held"
               new_hold_id = insert GateHold(
                   direction = "inbound", origin_site = pr.origin_site, message_id = pr.message_id,
                   delivery_seq = pr.delivery_seq, pending_request_id = pr.id, target_address = effective_conv_addr,
                   revision = next_rev, content_hash = new_auth_hash,
                   recipients_hash = pr.recipients_hash, attachments_hash = new_att_hash,
                   status = "pending", manual_hold = had_manual_hold,
                   reason = ("Ancestor correspondence in reply chain awaits approval" if has_causal_ancestors and not (routine_hold or had_manual_hold) else "Inbound Mail Gate approval required")
               )
               update MailboxDelivery(pr.delivery_seq).hold_id = new_hold_id
               if pr.local_studio_ctx is not null:
                   upsert StudioHoldMeta(hold_id = new_hold_id, thread_id = pr.local_studio_ctx.thread_id, triggered_by_seq = pr.local_studio_ctx.post_seq, recipient = effective_conv_addr)
               cascade_causal_hold_to_waiting_descendants(pr, effective_conv_addr, now)
           else:
               pr.status = "waiting"
               update MailboxDelivery(pr.delivery_seq).hold_id = null
               admit_next_turn(effective_conv_addr, now)

           sync_origin_delivery_and_optional_peer_receipt(pr, now)
           return EditPendingResponse(confirmed = true, pr.id, next_rev, new_wire_hash, invalidated_count)
   ```

2. **Inbound Gate Coverage, Reply-Chain Causal Hold Propagation & Batch Approval (`decide_hold`):**
   - **Universal inbound gate evaluation:** Every inbound delivery targeting an Agent Account — both direct `job_request` (`delivery_role == "to"`) and passive deliveries (`kind in {"message", "result"}` or `delivery_role == "cc"`) — MUST evaluate `evaluate_inbound_access`, `has_active_local_gate_share`, and `conv.hold_inbound` prior to becoming visible in a prompt. Rejected deliveries fail before `MailboxDelivery` persistence (`403 Forbidden` locally; `"rejected"` on peer inbox); held deliveries create an inbound `GateHold` (`origin_site`, `message_id`, `delivery_seq`, `status = "pending"`) referenced by `MailboxDelivery.hold_id`. When a manual hold (`POST /fed/v1/gate/holds`, restricted to `is_authorized_hold_approver`) replaces a hold on a request or passive delivery, it MUST copy `(origin_site, message_id, delivery_seq)`, update `MailboxDelivery.hold_id`, rebind `StudioHoldMeta`, and cascade causal holds to any already-`"waiting"` reply-chain descendants.
   - **Independent sibling branches vs. reply-chain & Studio context hold propagation:**
     - **Unrelated replies stay independent:** Top-level posts or sibling reply branches whose `ThreadPost.in_reply_to` / `Envelope.in_reply_to` / `references` ancestry contains no pending hold for `target_conv` (and no unseen `Hold`-tier Thread context posts) approve independently without releasing unrelated pending holds.
     - **Causal reply propagation & lazy Studio context holds:** If a newly submitted Studio Thread wake or Mail delivery replies directly or transitively to an earlier post or message that has a `status == "pending"` `GateHold` targeting `effective_hold_conversation`, the new wake or delivery MUST also enter `"held"`. For Studio Thread wakes, the server ALSO lazily evaluates unseen non-mentioning `ThreadPost`s (`seq > part.last_seen_post_seq`) for `target_conv`: `Reject`-tier authors are excluded, while any unseen `Hold`-tier posts materialize linked passive Studio `GateHold`s surfaced in `unapproved_ancestor_holds` so they are confirmed and approved/rejected together with the wake.
   - **Authorized hold approvers (`is_authorized_hold_approver(actor, hold)`):**
     - Requires `actor.is_human` and `Active`.
     - For `hold.direction == "inbound"`: if `target_conv` has an `AgentPolicy` with non-empty `approvers`, `matches_any(actor.address, policy.approvers)` OR `is_worker_owner_or_admin(actor.address, worker_res, site)`; if `policy is null` or `policy.approvers is empty`, `same_account_id(actor.address, conv.creator_address)` OR `is_worker_owner_or_admin(actor.address, worker_res, site)`.
     - For `hold.direction == "outbound"`: site `outbound_approvers` or `site_admin` (NEVER self-approval by a restricted grantee for a sponsored outbound resource).
     - Granting a standing share (`req.grant_policy != null` and `req.grant_policy != "always_ask"`) additionally requires `grantee.site == local_site` and `actor` holding `creator_address | worker_owner | site_admin` on `target_conv`.
   - **Mail Gate hold states (`GateHold.status`):**
     - `pending -> released` *(approved by human decision)*
     - `pending -> rejected` *(rejected by human decision)*
     - `pending -> invalidated` *(superseded by request edit, manual replacement, withdrawal, expiry, or account archive/deletion)*
     - `released -> invalidated` *(prior approval invalidated when an un-admitted `'waiting'` request is edited, withdrawn, expires, or has its target account archived/deleted before Turn admission)*
   - **Wire schemas for `POST /fed/v1/gate/holds/{hold_id}/decision` and `POST /fed/v1/studio/holds/{hold_id}/decision`:**
     - `HoldDecisionRequest`:
       ```json
       {
         "action": "release",
         "revision": 1,
         "content_hash": "<authorized-sha256-hex>",
         "recipients_hash": "<sha256-hex>",
         "attachments_hash": "<sha256-hex>",
         "grant_policy": null,
         "confirm_ancestor_approval": false,
         "confirmed_ancestor_holds": [],
         "confirm_rejected_ancestors": false
       }
       ```
       (`confirmed_ancestor_holds` contains ordered `HoldHashBinding` records `{ "hold_id", "revision", "content_hash", "recipients_hash", "attachments_hash" }`.)
     - `AncestorHoldWarningDetails` (`details` payload returned on `409 Conflict` when `action == "release"`, either with `code: "unapproved_ancestor_holds"` when pending causal/context ancestor holds exist and `confirm_ancestor_approval == false`, or `code: "rejected_ancestor_holds"` when any causal reply-chain ancestor was rejected/withdrawn/expired and `confirm_rejected_ancestors == false`):
       ```json
       {
         "code": "unapproved_ancestor_holds",
         "requires_confirmation": true,
         "target_hold_id": "uuid",
         "conversation_address": "planner@site-b~7c9e6679-7425-40de-944b-e07fc1f90ae7",
         "ancestor_holds": [
           {
             "hold_id": "uuid",
             "direction": "inbound",
             "origin_site": "site-a",
             "message_id": "msg-...",
             "thread_id": "th-...",
             "triggered_by_seq": 11,
             "sender": "bob@site-a~22222222-3333-4444-8555-666666666666",
             "revision": 1,
             "content_hash": "<authorized-sha256-hex>",
             "recipients_hash": "<sha256-hex>",
             "attachments_hash": "<sha256-hex>",
             "reason": "...",
             "payload_preview": "..."
           }
         ]
       }
       ```
       (`ancestor_holds` is ordered oldest-first along the causal reply chain by `(thread_post_seq, delivery_seq, id)`.)

   ```pseudocode
   const MAX_REPLY_ANCESTOR_WALK = 256

   function effective_hold_conversation(hold: GateHold) -> Address:
       if hold.pending_request_id is not null:
           pr = load_pending_request(hold.pending_request_id)
           return pr.conversation_address ?? pr.target_address
       return hold.target_address

   function collect_causal_ancestors(target_hold: GateHold) -> (pending_inbound: list<GateHold>, rejected_ancestors: list<GateHold>):
       target_conv = effective_hold_conversation(target_hold)
       pending_ancestors = []
       rejected_ancestors = []
       seen_hold_ids = { target_hold.id }

       // 1. Studio Thread ancestry: follow ThreadPost.in_reply_to strictly backward + linked lazy unseen context holds.
       studio_meta = load_studio_hold_meta(target_hold.id)
       if studio_meta is not null and studio_meta.triggered_by_seq is not null:
           cur_post = load_thread_post(studio_meta.thread_id, studio_meta.triggered_by_seq)
           steps = 0
           while cur_post is not null and cur_post.in_reply_to is not null and steps < MAX_REPLY_ANCESTOR_WALK:
               parent_seq = cur_post.in_reply_to
               if parent_seq >= cur_post.seq:
                   break
               parent_post = load_thread_post(studio_meta.thread_id, parent_seq)
               if parent_post is null:
                   break
               cur_hold = latest_inbound_hold_for_thread_post(studio_meta.thread_id, parent_seq, target_conv)
               if cur_hold is not null and cur_hold.id not in seen_hold_ids:
                   seen_hold_ids.add(cur_hold.id)
                   if cur_hold.status == "pending":
                       pending_ancestors.append(cur_hold)
                   else if cur_hold.status in {"rejected", "invalidated"} and post_request_is_terminal_non_admitted(studio_meta.thread_id, parent_seq, target_conv):
                       rejected_ancestors.append(cur_hold)
               cur_post = parent_post
               steps = steps + 1

           // Include any lazily materialized pending context holds for unseen Hold-tier posts in this Thread.
           for each ch in materialize_lazy_context_holds_for_wake(studio_meta.thread_id, target_conv):
               if ch.id not in seen_hold_ids:
                   seen_hold_ids.add(ch.id)
                   pending_ancestors.append(ch)

       // 2. Envelope reply-chain ancestry: load by (origin_site, message_id); visit in_reply_to BEFORE references.
       start_env = load_envelope(target_hold.origin_site, target_hold.message_id)
       if start_env is not null:
           queue = []
           if start_env.in_reply_to is not null:
               queue.append(start_env.in_reply_to)
           for each ref_id in reverse(start_env.references):
               if ref_id != start_env.in_reply_to:
                   queue.append(ref_id)
           visited_msg_ids = { target_hold.message_id }
           walked = 0
           while queue is non-empty and walked < MAX_REPLY_ANCESTOR_WALK:
               msg_id = pop_front(queue)
               if msg_id in visited_msg_ids:
                   continue
               visited_msg_ids.add(msg_id)
               walked = walked + 1
               for each h in latest_inbound_holds_for_message(msg_id, target_conv):
                   if h.id not in seen_hold_ids:
                       seen_hold_ids.add(h.id)
                       if h.status == "pending":
                           pending_ancestors.append(h)
                       else if h.status == "rejected":
                           rejected_ancestors.append(h)
               parent_env = load_envelope_for_conversation_message(target_conv, msg_id)
               if parent_env is not null:
                   if parent_env.in_reply_to is not null and parent_env.in_reply_to not in visited_msg_ids:
                       queue.append(parent_env.in_reply_to)
                   for each ref_id in reverse(parent_env.references):
                       if ref_id not in visited_msg_ids:
                           queue.append(ref_id)

       // Sort strictly by immutable causal/arrival order (never mutable GateHold.created_at).
       return (
           sort_oldest_first(pending_ancestors, by = (thread_post_seq, delivery_seq, id)),
           sort_oldest_first(rejected_ancestors, by = (thread_post_seq, delivery_seq, id))
       )

   function verify_hold_bindings(hold: GateHold, expected: HoldHashBinding) -> bool:
       if hold.status != "pending":
           return false
       if (expected.revision, expected.content_hash, expected.recipients_hash, expected.attachments_hash)
          != (hold.revision, hold.content_hash, hold.recipients_hash, hold.attachments_hash):
           return false
       if hold.pending_request_id is not null:
           pr = load_pending_request(hold.pending_request_id)
           if pr.status != "held":
               return false
           if (pr.current_revision, pr.authorized_content_hash, pr.recipients_hash, pr.effective_attachments_hash)
              != (expected.revision, expected.content_hash, expected.recipients_hash, expected.attachments_hash):
               return false
       return true

   function decide_hold(actor: Actor, hold_id: UUID, req: HoldDecisionRequest, now: Timestamp) -> HoldDecisionResponse | Error:
       if not actor.is_human:
           reject 403 Forbidden

       atomic_transaction:
           target_hold = load_gate_hold(hold_id)   // 404 if missing
           target_conv = effective_hold_conversation(target_hold)
           materialize_expired_state(scope = target_conv, now)
           target_hold = reload_gate_hold(hold_id)

           if not verify_hold_bindings(target_hold, req):
               reject 409 Conflict ("Hold is not pending or hash/revision binding mismatch")
           if not is_authorized_hold_approver(actor, target_hold):
               reject 403 Forbidden

           if req.action == "reject":
               target_hold.status = "rejected", target_hold.decided_by = actor.address, target_hold.decided_at = now
               if target_hold.pending_request_id is not null:
                   pr = load_pending_request(target_hold.pending_request_id)
                   pr.status = "rejected"
                   finalize_pre_admission_thread_run(pr.id, status = "cancelled", summary = "Rejected at Mail Gate", now)
                   sync_origin_delivery_and_optional_peer_receipt(pr, now)
               advance_contiguous_cursors_on_finalized_outcome(target_hold)
               append_approval_history(target_hold, decision = "rejected", policy_applied = null, approver = actor, now)
               return HoldDecisionResponse(hold_id = target_hold.id, status = "rejected", released_hold_ids = [], admitted_turn_id = null)

           // Validate grant_policy upfront BEFORE mutating any holds.
           if req.grant_policy is not null and req.grant_policy != "always_ask":
               require target_hold.direction == "inbound" and hold_grantee_site(target_hold) == local_site   // 403 otherwise
               require actor matches (creator_address | worker_owner | site_admin) for target_conv         // 403 otherwise

           // Outbound holds release independently (never mixed into inbound admission batches).
           if target_hold.direction == "outbound":
               target_hold.status = "released", target_hold.decided_by = actor.address, target_hold.decided_at = now
               dispatch_released_outbound_delivery(target_hold, now)
               append_approval_history(target_hold, decision = "approved", policy_applied = null, approver = actor, now)
               return HoldDecisionResponse(hold_id = target_hold.id, status = "released", released_hold_ids = [target_hold.id], admitted_turn_id = null)

           // Inbound release: verify causal reply-chain & lazy unseen Studio context holds.
           ancestors, rejected_ancestors = collect_causal_ancestors(target_hold)
           if ancestors is non-empty and not req.confirm_ancestor_approval:
               reject 409 Conflict (details = AncestorHoldWarningDetails(
                   code = "unapproved_ancestor_holds", requires_confirmation = true,
                   target_hold_id = target_hold.id, conversation_address = target_conv,
                   ancestor_holds = [summarize_ancestor_hold(h) for h in ancestors]
               ))
           if rejected_ancestors is non-empty and not req.confirm_rejected_ancestors:
               reject 409 Conflict (details = AncestorHoldWarningDetails(
                   code = "rejected_ancestor_holds", requires_confirmation = true,
                   target_hold_id = target_hold.id, conversation_address = target_conv,
                   ancestor_holds = [summarize_ancestor_hold(h) for h in rejected_ancestors]
               ))

           if ancestors is non-empty:
               if len(req.confirmed_ancestor_holds) != len(ancestors):
                   reject 409 Conflict ("Confirmed ancestor hold list is stale or incomplete")
               for (anc, binding) in zip(ancestors, req.confirmed_ancestor_holds):
                   if anc.id != binding.hold_id or not verify_hold_bindings(anc, binding):
                       reject 409 Conflict ("Ancestor hold changed while awaiting confirmation")
                   if not is_authorized_hold_approver(actor, anc):
                       reject 403 Forbidden ("Actor lacks approval permission for ancestor hold")

           // Atomic causal release: inbound ancestors oldest-first, then target_hold.
           batch = ancestors ++ [target_hold]
           released_ids = []
           for h in batch:
               h.status = "released", h.decided_by = actor.address, h.decided_at = now
               if h.pending_request_id is not null:
                   pr = load_pending_request(h.pending_request_id)
                   pr.status = "waiting"
                   pr.permission_auth.gate_approved = true   // Caps null-override widening at approved tier
                   if pr.local_studio_ctx is not null:
                       pr.local_studio_ctx.hop_depth = 0     // Human approval resets causal agent hop budget
                   sync_origin_delivery_and_optional_peer_receipt(pr, now)
               applied_pol = (req.grant_policy if (h.id == target_hold.id) else null)
               append_approval_history(h, decision = "approved", policy_applied = applied_pol, approver = actor, now)
               if applied_pol is not null:
                   apply_standing_share_policy(actor, h, applied_pol, now)   // Including "always_ask" deactivation
               released_ids.append(h.id)

           admitted_turn_id = admit_next_turn(target_conv, now)
           return HoldDecisionResponse(
               hold_id = target_hold.id, status = "released",
               released_hold_ids = released_ids, admitted_turn_id = admitted_turn_id
           )
   ```

3. **Sender-Facing Combined States (`SenderState`):** `held_for_decision`, `pending_delivery`, `delivered_waiting`, `admitted_waiting_for_worker`, `running`, `finished`, `withdrawn`, `expired`, `rejected`.

4. **Turn, Attempt, Cancellation & Reconcile Semantics:**
   - **`Turn.status`:** `queued -> cancelled`, or `queued -> claimed -> running -> (completed | failed | cancelled | session_lost | uncertain)`, or `claimed -> (failed | cancelled | session_lost)`, or `claimed -> queued` *(uncancelled `'claimed'` expiry while `unstarted_requeue_count < MAX_UNSTARTED_REQUEUES`)*, or `running -> reconciling -> (running | completed | failed | cancelled | uncertain)`. Partial uniqueness allows at most one Turn per `(site_id, conversation_address)` with `status in {"queued", "claimed", "running", "reconciling"}`.
   - **`Attempt.status`:** `claimed -> running -> (completed | failed | cancelled | session_lost)`, or `claimed -> (failed | cancelled | session_lost)`, or `claimed -> expired_requeued`, or `running -> expired_reconciling -> (running | completed | failed | cancelled | uncertain)` *(sole-owner self-healing back to `"running"` or terminal commit prior to `/reconcile` or `/cancel` on expired reconciling; coerced to `"cancelled"` if `cancel_requested_at != null`)*.

   ```pseudocode
   function authorize_turn_control(actor: Actor, turn: Turn):
       if is_studio_turn(turn):
           require actor has role in {"talk", "admin", "creator"} on turn.studio_thread_id   // 403 otherwise
       else:
           conv = load_agent_by_identity(turn.conversation_address.site, turn.conversation_address.id)
           require same_account_id(actor.address, turn.input_snapshot.from)
                   or same_account_id(actor.address, conv.creator_address)
                   or is_worker_owner_or_admin(actor.address, load_worker_resource(conv.worker_address), site)

   function rollback_unstarted_turn_context(turn: Turn, conv: AgentProfile, now: Timestamp, mark_result_wake_failed: bool = false):
       // Strictly for Turns terminating before checkpoint_seq=0 commits 'claimed' -> 'running'.
       // Rolls back ONLY passive bundled correspondence and thread_context; keeps pr.delivery_seq & ctx.post_seq consumed.
       if turn.included_delivery_seqs is non-empty:
           for each seq in turn.included_delivery_seqs:
               d = load_mailbox_delivery(seq)
               if d.included_in_turn_id == turn.id:
                   if mark_result_wake_failed and turn.request_id is null and d.kind == "result" and d.delivery_role == "to":
                       d.wake_attempted = true   // Prevents 0ms infinite result_wake spin-loop on pre-flight failure
                   else:
                       d.included_in_turn_id = null
           min_seq = min(turn.included_delivery_seqs)
           conv.mailbox_cursor = min(conv.mailbox_cursor, min_seq - 1)
           conv.mailbox_cursor = advance_contiguous_mailbox_cursor(conv, now)

       thread_id = trim(turn.input_snapshot.payload.metadata["studio_thread_id"] ?? "")
       if thread_id != "" and turn.input_snapshot.thread_context is non-empty:
           part = load_thread_participant(thread_id, conv.address)
           if part is not null:
               ctx_seqs = [p.seq for p in turn.input_snapshot.thread_context]
               for each s in ctx_seqs:
                   part.consumed_post_seqs.remove(s)
               part.last_seen_post_seq = min(part.last_seen_post_seq, min(ctx_seqs) - 1)
               part.last_seen_post_seq = advance_contiguous_thread_seen_cursor(thread_id, part, now)

   function cancel_turn(actor: Actor, turn_id: UUID, reason: string?, internal_force: bool, now: Timestamp) -> CancelResponse | Error:
       // internal_force is strictly internal-only (Account Archive/DELETE or ThreadParticipant eviction); never exposed on HTTP wire.
       atomic_transaction:
           turn = load_turn(turn_id)   // 404 if missing
           if not internal_force:
               authorize_turn_control(actor, turn)
           materialize_expired_state(scope = turn.conversation_address, now)
           turn = reload_turn(turn_id)

           if turn.status == "cancelled":
               return CancelResponse(turn_id, status = "cancelled", idempotent = true, cancel_requested_at = turn.cancel_requested_at)
           if turn.status in {"completed", "failed", "session_lost", "uncertain"}:
               reject 409 Conflict   // Prior terminal commit won the serialization race.

           reason_text = reason ?? turn.cancel_reason ?? "Cancelled by request"
           // User cancel on an already-expired "reconciling" Turn finalizes immediately to "cancelled".
           if turn.status in {"queued", "reconciling"} or internal_force:
               was_unstarted = (turn.status == "queued")
               if turn.current_attempt_id is not null:
                   att = load_attempt(turn.current_attempt_id)
                   was_unstarted = was_unstarted or (att.status == "claimed" and att.last_checkpoint_seq == 0)
                   att.status = "cancelled"
                   att.finished_at = now
                   invalidate_agent_token(att)
               turn.status = "cancelled"
               turn.current_attempt_id = null
               turn.cancel_requested_at = turn.cancel_requested_at ?? now
               turn.cancel_reason = reason_text
               turn.cancel_requested_by = actor.address
               turn.finished_at = now
               if was_unstarted:
                   rollback_unstarted_turn_context(turn, load_agent_by_identity(turn.conversation_address.site, turn.conversation_address.id), now)
               finalize_active_thread_run(turn.id, status = "cancelled", summary = reason_text, now)
               if turn.request_id is not null and not is_studio_turn(turn):
                   emit_result_status_envelope(turn, outcome = "cancelled", attachments = [])
               admit_next_turn(turn.conversation_address, now)
               post_commit: broadcast SSE run_updated; wake queued workers / outbox
               return CancelResponse(turn_id, status = "cancelled", idempotent = false, cancel_requested_at = turn.cancel_requested_at)

           // status in {"claimed", "running"} and not internal_force:
           // Persist cooperative cancellation fence while keeping current_attempt_id active for checkpoint delivery.
           turn.cancel_requested_at = turn.cancel_requested_at ?? now
           turn.cancel_reason = reason_text
           turn.cancel_requested_by = actor.address
           post_commit: broadcast SSE run_updated
           return CancelResponse(turn_id, status = turn.status, idempotent = false, cancel_requested_at = turn.cancel_requested_at)

   function reconcile_turn(actor: Actor, turn_id: UUID, outcome: "completed" | "failed" | "cancelled" | "uncertain", summary: string?, now: Timestamp) -> ReconcileResponse | Error:
       atomic_transaction:
           turn = load_turn(turn_id)   // 404 if missing
           authorize_turn_control(actor, turn)
           materialize_expired_state(scope = turn.conversation_address, now)
           turn = reload_turn(turn_id)
           if turn.status != "reconciling":
               reject 409 Conflict
           effective_outcome = "cancelled" if (turn.cancel_requested_at != null) else outcome
           att = load_attempt(turn.current_attempt_id)
           att.status = effective_outcome, att.finished_at = now
           invalidate_agent_token(att)
           turn.status = effective_outcome, turn.current_attempt_id = null, turn.finished_at = now
           finalize_active_thread_run(turn.id, status = effective_outcome, summary = summary ?? "Reconciled by operator", now)
           if turn.request_id is not null and not is_studio_turn(turn):
               emit_result_status_envelope(turn, outcome = effective_outcome, attachments = [])
           admit_next_turn(turn.conversation_address, now)
           post_commit: broadcast SSE run_updated; refresh deadline timer; turn_notify; notify_outbox
           return ReconcileResponse(turn_id, status = effective_outcome)
   ```

   **Completion-race rule:** `/cancel`, `/reconcile`, and `/checkpoint` serialize inside `atomic_transaction`. Once `cancel_requested_at` is persisted, no terminal or `"session_lost"` `/checkpoint` (nor `/reconcile`) can finalize as `"completed"`, `"failed"`, `"session_lost"`, or `"uncertain"` — it is coerced server-side to `"cancelled"` (see [Section 5.2](#52-unified-checkpoint-persistence)).
   - **Studio `delivery_stage` projection:** `null` if linked `ThreadRun.status != "running"`, or `Turn.status in {"completed", "failed", "cancelled", "session_lost", "uncertain"}`, or *(inline read expiry projection)* `(Turn.status == "claimed" and now >= current_attempt.lease_expires_at and cancel_requested_at != null)`; else:
     - `"reconciling"` when `Turn.status == "reconciling"` or *(inline read expiry projection)* `Turn.status == "running"` and `now >= current_attempt.lease_expires_at`;
     - `"running"` when `Turn.status == "running"` and `now < current_attempt.lease_expires_at`;
     - `"claimed"` when `Turn.status == "claimed"` and `now < current_attempt.lease_expires_at`;
     - `"queued"` when `Turn.status == "queued"` (or `Turn.status == "claimed"` with `now >= current_attempt.lease_expires_at` and `cancel_requested_at == null`);
     - `"waiting"` when `PendingRequest.status == "waiting"` prior to admission (an earlier Turn or unresolved causal ancestor holds the Conversation). UI indicators MUST NOT render it as delivery in progress, and SHOULD link the blocking run when it is visible in the same Thread.
     *(UI indicators MUST render `"reconciling"` as awaiting reconciliation / stalled rather than `"queued"`, because `"reconciling"` Turns keep `current_attempt_id != null` and cannot be claimed by workers. They end by sole-owner self-healing, `/reconcile`, `/cancel`, or automatically as `"uncertain"` once another `worker_instance_id` acquires the harness lease ([Section 5.1](#51-harnessbinding-worker_id-vs-worker_instance_id--post-fedv1workerclaim)).)*

### 4.3 Turn Admission & Authoritative `input_snapshot`

```json
{
  "request_id": "uuid",
  "origin_site": "site-a",
  "origin_message_id": "msg-...",
  "from": "alice@site-a~11111111-2222-4333-8444-555555555555",
  "target_address": "planner@site-b~7c9e6679-7425-40de-944b-e07fc1f90ae7",
  "conversation_address": "planner@site-b~7c9e6679-7425-40de-944b-e07fc1f90ae7",
  "revision": 1,
  "content_hash": "<authorized-sha256-hex>",
  "payload": {
    "text": "...",
    "model": null,
    "harness": "agy",
    "outcome": null,
    "turn_id": null,
    "request_message_id": null,
    "metadata": { "permission": "full-access", "sandbox_mode": "full-access" }
  },
  "attachments": [],
  "correspondence": [
    {
      "seq": 12,
      "origin_site": "site-a",
      "message_id": "msg-12",
      "from": "bob@site-a~22222222-3333-4444-8555-666666666666",
      "delivery_role": "cc",
      "kind": "message",
      "payload": { "text": "...", "model": null, "harness": null, "outcome": null, "turn_id": null, "request_message_id": null, "metadata": {} },
      "attachments": [],
      "issued_at": "2026-12-15T09:59:00Z",
      "received_at": "2026-12-15T09:59:01Z"
    }
  ],
  "thread_context": [
    {
      "seq": 10,
      "author": "alice@site-a~11111111-2222-4333-8444-555555555555",
      "in_reply_to": null,
      "body": "...",
      "attachments": [],
      "created_at": "2026-12-15T09:58:00Z"
    }
  ],
  "omitted_thread_context_count": 0,
  "studio_collaboration_note": false,
  "permission_auth": {
    "requested_override": null,
    "authorized_perm": "full-access",
    "gate_approved": false,
    "escalation_authorized": false,
    "requester": "alice@site-a~11111111-2222-4333-8444-555555555555",
    "authorized_at": "2026-12-15T10:00:00Z",
    "agent_policy_version": 1,
    "worker_policy_version": 1
  },
  "included_delivery_seqs": [12],
  "mailbox_cursor_after": 14,
  "session_recovery_count": 0
}
```
(`target_address` preserves the immutable signed request recipient, while `conversation_address` identifies the executing Conversation. `thread_context` carries bounded server-filtered unseen Studio `ThreadContextPost[]` records in ascending `seq` order (`[]` for non-Studio mail; `omitted_thread_context_count` records any older unseen posts truncated by the `50`-post / `64 KiB` cap); `permission_auth` captures the immutable 8-field `PermissionAuthorization` provenance for admission- and claim-time revalidation. For `result_wake` turns, `build_result_wake_snapshot` sets `request_id = null`, `origin_site = local_site`, `origin_message_id = ""`, `from = conv.address`, `target_address = conv.address`, `revision = 0`, `content_hash = ""`, `payload = Payload(text = "", model = conv.model, harness = conv.harness, outcome = null, turn_id = null, request_message_id = null, metadata = {})`, `attachments = []`, `thread_context = []`, `omitted_thread_context_count = 0`, `studio_collaboration_note = false`, and `session_recovery_count = 0`.)

```pseudocode
// MailboxDelivery.seq is a site-global monotonically increasing uint64 identifier.
// MailboxDeliveries(addr) matches deliveries where first_non_null(bound_child_address, local_recipient) has (site, id) == (addr.site, addr.id).

function is_eligible_correspondence(d: MailboxDelivery, now: Timestamp) -> bool:
    if d.included_in_turn_id is not null or d.retracted:
        return false   // Already consumed or retracted (e.g. withdrawn cc)
    if d.expires_at is not null and d.expires_at <= now:
        return false   // Expired passive delivery MUST NEVER enter prompts
    if d.kind == "job_request" and d.delivery_role == "to":
        return false   // Direct job_requests run exclusively as their own Turn, never passive correspondence
    if d.hold_id is not null:
        hold = load_gate_hold(d.hold_id)
        if hold is null or hold.status != "released":
            return false   // Unapproved ("pending"), "rejected", or "invalidated" passive hold MUST NEVER leak
    if d.pending_request_id is not null:
        pr = load_pending_request(d.pending_request_id)
        if pr is not null and pr.status in {"held", "rejected", "withdrawn", "expired"}:
            return false
    return true

function is_finalized_delivery(d: MailboxDelivery, now: Timestamp) -> bool:
    if d.included_in_turn_id is not null or d.retracted:
        return true
    if d.expires_at is not null and d.expires_at <= now:
        return true
    if d.pending_request_id is null and d.hold_id is not null:
        if load_gate_hold(d.hold_id).status in {"rejected", "invalidated"}:
            return true
    if d.pending_request_id is not null:
        if load_pending_request(d.pending_request_id).status in {"rejected", "withdrawn", "expired"}:
            return true
    return false

function advance_contiguous_mailbox_cursor(conv: AgentProfile, now: Timestamp) -> uint64:
    cursor = conv.mailbox_cursor
    for each d in MailboxDeliveries(conv.address) where d.seq > cursor ordered_by seq ASC:
        if not is_finalized_delivery(d, now):
            break   // Stop before any still-pending/unadmitted delivery so later approvals cannot hide earlier gaps
        cursor = d.seq
    return cursor

function admit_next_turn(conv_address: Address, now: Timestamp) -> UUID?:
    // Assumes caller holds atomic_transaction write lock.
    conv = load_active_agent_by_identity(conv_address.site, conv_address.id)
    if conv is null or conv.archived:
        return null
    conv_address = conv.address
    if exists Turn where conversation_address == conv_address and status in {"queued", "claimed", "running", "reconciling"}:
        return null

    pr = oldest PendingRequest where effective_conversation(pr) == conv_address
         and status == "waiting" and (expires_at is null or expires_at > now)
         and not exists pending GateHold for pr.id
         and not exists causal reply-chain ancestor PendingRequest for conv_address in {"held", "waiting"}
         and pending_causal_ancestors_for_request(pr, conv_address) is empty
    if pr is null:
        return try_admit_result_wake(conv, now)

    correspondence = [
        d for d in MailboxDeliveries(conv_address)
        where d.seq > conv.mailbox_cursor and d.seq != pr.delivery_seq and is_eligible_correspondence(d, now)
    ]

    // For local Studio Thread wakes, select and consume bounded eligible unseen Thread posts at admission time.
    if pr.local_studio_ctx is not null:
        ctx_res = select_and_consume_thread_context(conv, pr, now)
        if ctx_res is ParticipantEvicted:
            pr.status = "withdrawn"
            invalidate_open_holds(pr.id, now)
            finalize_pre_admission_thread_run(pr.id, status = "cancelled", summary = "Participant removed from Thread", now)
            return admit_next_turn(conv_address, now)
        thread_context, omitted_count, studio_collab_note = ctx_res
    else:
        thread_context, omitted_count, studio_collab_note = ([], 0, false)

    turn_id = random_uuid_v4()
    mark MailboxDelivery(pr.delivery_seq).included_in_turn_id = turn_id
    for each d in correspondence:
        d.included_in_turn_id = turn_id
    cursor_after = advance_contiguous_mailbox_cursor(conv, now)
    conv.mailbox_cursor = cursor_after

    raw_snapshot = build_input_snapshot(
        pr, pr.effective_payload, pr.effective_attachments,
        correspondence, thread_context, omitted_count, studio_collab_note,
        pr.permission_auth, cursor_after, session_recovery_count = 0
    )
    snapshot = revalidate_turn_execution_metadata(raw_snapshot, conv, now)   // Keeps pr.wire_content_hash intact
    insert Turn(
        id = turn_id, conversation_address = conv_address, request_id = pr.id,
        status = "queued", input_snapshot = snapshot,
        included_delivery_seqs = [d.seq for d in correspondence],
        mailbox_cursor_after = cursor_after, unstarted_requeue_count = 0
    )
    pr.status = "admitted", pr.admitted_turn_id = turn_id
    if pr.local_studio_ctx is not null:
        bind active ThreadRun where pending_request_id == pr.id: turn_id = turn_id
    sync_origin_delivery_and_optional_peer_receipt(pr, now)
    return turn_id

function try_admit_result_wake(conv: AgentProfile, now: Timestamp) -> UUID?:
    if not site.auto_wake_on_result:
        return null
    eligible_results = [
        d for d in MailboxDeliveries(conv.address)
        where d.seq > conv.mailbox_cursor and d.kind == "result" and d.delivery_role == "to"
          and not d.wake_attempted and is_eligible_correspondence(d, now)
    ]
    if eligible_results is empty:
        return null

    correspondence = [
        d for d in MailboxDeliveries(conv.address)
        where d.seq > conv.mailbox_cursor and is_eligible_correspondence(d, now)
    ]
    turn_id = random_uuid_v4()
    for each d in correspondence:
        d.included_in_turn_id = turn_id
    cursor_after = advance_contiguous_mailbox_cursor(conv, now)
    conv.mailbox_cursor = cursor_after

    worker_res = load_worker_resource(conv.worker_address)
    worker_policy = sync_worker_policy_state(conv.worker_address, now)
    configured_perm = resolve_configured_permission(conv, worker_res, site)
    default_perm_auth = PermissionAuthorization(
        requested_override = null, authorized_perm = configured_perm, gate_approved = false,
        escalation_authorized = false, requester = conv.address, authorized_at = now,
        agent_policy_version = conv.permission_policy_version,
        worker_policy_version = worker_policy.permission_policy_version
    )
    raw_snapshot = build_result_wake_snapshot(conv, correspondence, default_perm_auth, cursor_after)
    snapshot = revalidate_turn_execution_metadata(raw_snapshot, conv, now)
    insert Turn(
        id = turn_id, conversation_address = conv.address, request_id = null,
        status = "queued", input_snapshot = snapshot,
        included_delivery_seqs = [d.seq for d in correspondence],
        mailbox_cursor_after = cursor_after, unstarted_requeue_count = 0
    )
    return turn_id
```

---

## 5. Worker Fencing, Checkpoints & Just-In-Time Expiry

### 5.1 `HarnessBinding`, `worker_id` vs. `worker_instance_id`, & `POST /fed/v1/worker/claim`

Each Conversation stores a concrete 4-field `HarnessBinding` record (all string fields; `worker_id` is diagnostic only):
```json
{
  "session_id": "",
  "harness": "agy",
  "worker_id": "",
  "permission": ""
}
```
- **`worker_id` vs. `worker_instance_id` & `HarnessWorkerLease`:** `worker_id` (`"chobits-<harness>"` default) is a stable human-readable label preserved across process restarts solely for diagnostics. `worker_instance_id` is an ephemeral random UUIDv4 generated in memory per OS process boot (`ClaimTurnRequest.worker_instance_id`). To prevent `1 Worker Process : 1 harness` splits during idle periods, inter-poll gaps (`204 No Content`), and Site Server restarts, the server persists both `Attempt.worker_instance_id` and a per-`(site_id, harness)` **`HarnessWorkerLease`** (`{ harness, worker_instance_id, worker_id, lease_expires_at, updated_at }`).
- **`ClaimedTurn` wire schema (all 10 required fields):**
  ```json
  {
    "turn_id": "uuid",
    "attempt_id": "uuid",
    "conversation_address": "planner@site-b~7c9e6679-7425-40de-944b-e07fc1f90ae7",
    "workspace_id": "7c9e6679-7425-40de-944b-e07fc1f90ae7",
    "origin_site": "site-a",
    "origin_message_id": "msg-...",
    "input_snapshot": { ... },
    "harness_binding": { "session_id": "", "harness": "agy", "worker_id": "", "permission": "full-access" },
    "agent_token": "",
    "lease_expires_at": "2026-12-15T10:02:00Z"
  }
  ```
  (`workspace_id` is the Conversation's immutable direct-mail workspace UUID inherited across `"session_lost"` recoveries so `conv-<site>-<workspace_id>` survives lost-session account replacement.)
- **`CheckpointResponse` wire schema (all 8 required fields):**
  ```json
  {
    "attempt_id": "uuid",
    "turn_id": "uuid",
    "state": "running",
    "last_checkpoint_seq": 3,
    "lease_expires_at": "2026-12-15T10:02:00Z",
    "cancel_requested": false,
    "cancel_reason": null,
    "steers": [
      { "steer_seq": 1, "id": "uuid", "instruction": "...", "requested_by": "alice@site-a~...", "created_at": "..." }
    ]
  }
  ```

```pseudocode
const CLAIM_HOLD_MARGIN = 15 seconds

function extend_harness_worker_lease_if_owned(
    harness: string, worker_instance_id: UUID, worker_id: string?, candidate_until: Timestamp, now: Timestamp
):
    // Monotonically extends HarnessWorkerLease strictly for the current owner (never shrinks active leases or overwrites a rival).
    reg = load_harness_worker_lease(harness)
    if reg is not null and reg.worker_instance_id != worker_instance_id:
        return
    max_att_lease = max_active_attempt_lease(harness = harness, worker_instance_id = worker_instance_id) ?? now
    monotonic_until = max((reg.lease_expires_at if reg is not null else now), max_att_lease, candidate_until)
    upsert HarnessWorkerLease(
        harness = harness, worker_instance_id = worker_instance_id,
        worker_id = first_non_null(worker_id, reg.worker_id if reg is not null else ""),
        lease_expires_at = monotonic_until, updated_at = now
    )

function check_and_acquire_harness_lease(
    harness: string, worker_instance_id: UUID, worker_id: string, hold_until: Timestamp, now: Timestamp
) -> Conflict | OK:
    reg = load_harness_worker_lease(harness)
    if reg is not null and reg.worker_instance_id != worker_instance_id and reg.lease_expires_at > now:
        return 409 Conflict
    if exists Attempt a where a.harness == harness and a.status in {"claimed", "running"}
                          and a.lease_expires_at > now and a.worker_instance_id != worker_instance_id:
        return 409 Conflict

    max_att_lease = max_active_attempt_lease(harness = harness, worker_instance_id = worker_instance_id) ?? now
    existing_until = reg.lease_expires_at if (reg is not null and reg.worker_instance_id == worker_instance_id) else now
    new_lease_until = max(existing_until, max_att_lease, hold_until)
    upsert HarnessWorkerLease(
        harness = harness, worker_instance_id = worker_instance_id,
        worker_id = worker_id, lease_expires_at = new_lease_until, updated_at = now
    )
    // Attempts left in "expired_reconciling" by any other instance are now permanently fenced from self-healing.
    // Close them without replay (side effects may have happened) so they never wedge the Conversation.
    for each (turn, att) where turn.current_attempt_id == att.id and att.harness == harness
                           and turn.status == "reconciling" and att.status == "expired_reconciling"
                           and att.worker_instance_id != worker_instance_id:
        outcome = "cancelled" if turn.cancel_requested_at is not null else "uncertain"
        finalize_reconciling_turn(turn, att, outcome, now)   // Same terminal effects as reconcile_turn, incl. admit_next_turn
    return OK

function claim_turn(req: ClaimTurnRequest, client_conn: HttpConnection, now: Timestamp) -> ClaimedTurn | NoContent | Conflict:
    wait_secs = ceil(clamp(req.wait_ms, 0, 25000) / 1000)
    lease_secs = clamp(req.lease_seconds, 1, 3600)

    // 1. Persisted pre-wait fencing + immediate claim attempt (bridges 204 inter-poll intervals and restarts).
    atomic_transaction:
        materialize_expired_state(scope = harness(req.harness), now)
        if check_and_acquire_harness_lease(req.harness, req.worker_instance_id, req.worker_id, now + wait_secs + CLAIM_HOLD_MARGIN, now) is Conflict:
            return 409 Conflict
        if claim_result = try_claim_queued_turn_in_tx(req, lease_secs, now) is not null:
            return claim_result

    if req.wait_ms == 0:
        return 204 No Content

    // 2. Bounded single long-poll wait per active worker; abort immediately on HTTP client disconnect.
    //    turn_notify(harness) uses notify_all broadcast semantics for every affected downstream harness.
    wait_outcome = wait_for_turn_notify_or_disconnect(req.harness, client_conn, timeout_ms = clamp(req.wait_ms, 0, 25000))
    if wait_outcome is ClientDisconnected:
        return   // Drop request without issuing a post-wait lease extension

    after_wait = current_timestamp()

    atomic_transaction:
        materialize_expired_state(scope = harness(req.harness), after_wait)
        if check_and_acquire_harness_lease(req.harness, req.worker_instance_id, req.worker_id, after_wait + CLAIM_HOLD_MARGIN, after_wait) is Conflict:
            return 409 Conflict
        if claim_result = try_claim_queued_turn_in_tx(req, lease_secs, after_wait) is not null:
            return claim_result
        // Monotonically extend HarnessWorkerLease across the inter-poll gap (never shrinks longer active Attempt leases).
        extend_harness_worker_lease_if_owned(req.harness, req.worker_instance_id, req.worker_id, after_wait + CLAIM_HOLD_MARGIN, after_wait)
        return 204 No Content

function try_claim_queued_turn_in_tx(req: ClaimTurnRequest, lease_secs: int64, now: Timestamp) -> ClaimedTurn?:
    loop:
        turn = oldest Turn t join AgentProfile c on t.conversation_address == c.address
               where t.status == "queued" and c.harness_binding.harness == req.harness and not c.archived
               ordered_by t.created_at ASC, t.id ASC
        if turn is null:
            return null

        // Authoritative permission / Studio participant re-verification at claim time:
        meta_res = refresh_claimed_turn_metadata(turn, c, now)
        if meta_res is ParticipantEvicted:
            // Agent was removed from the Thread after queuing; cancel cleanly and continue claiming next queued Turn.
            turn.status = "cancelled", turn.finished_at = now, turn.cancel_reason = "Participant removed from Thread"
            rollback_unstarted_turn_context(turn, c, now)
            finalize_active_thread_run(turn.id, status = "cancelled", summary = turn.cancel_reason, now)
            admit_next_turn(c.address, now)
            post_commit: broadcast SSE run_updated
            continue

        authorized_snapshot = meta_res
        attempt_id = random_uuid_v4()
        lease_until = now + lease_secs
        agent_token = (generate_ephemeral_token() if deployment_mode == "federation" else "")
        insert Attempt(
            id = attempt_id, turn_id = turn.id, harness = c.harness_binding.harness,
            worker_id = req.worker_id, worker_instance_id = req.worker_instance_id,
            status = "claimed", supports_steer = req.supports_steer, lease_expires_at = lease_until,
            last_checkpoint_seq = 0, last_checkpoint_hash = "",
            claimed_session_id = c.harness_binding.session_id,
            session_id = c.harness_binding.session_id,
            agent_token = agent_token
        )
        extend_harness_worker_lease_if_owned(
            c.harness_binding.harness, req.worker_instance_id, req.worker_id,
            max(lease_until, now + CLAIM_HOLD_MARGIN), now
        )
        turn.status = "claimed", turn.current_attempt_id = attempt_id
        turn.input_snapshot = authorized_snapshot
        post_commit: refresh deadline timer; broadcast SSE run_updated
        return ClaimedTurn(
            turn_id = turn.id, attempt_id = attempt_id,
            conversation_address = turn.conversation_address, workspace_id = c.workspace_id,
            origin_site = turn.origin_site, origin_message_id = turn.origin_message_id,
            input_snapshot = authorized_snapshot, harness_binding = c.harness_binding,
            agent_token = agent_token, lease_expires_at = lease_until
        )

function refresh_claimed_turn_metadata(turn: Turn, conv: AgentProfile, now: Timestamp) -> InputSnapshot | ParticipantEvicted:
    // Revalidate using immutable turn.input_snapshot.permission_auth instead of Turn creation timestamp.
    return revalidate_turn_execution_metadata(turn.input_snapshot, conv, now)
```

### 5.2 Unified `/checkpoint` Persistence

HTTP request bodies on `POST /fed/v1/worker/attempts/{attempt_id}/checkpoint` are capped at `4 MiB` (`413 Payload Too Large` on excess). `Attempt` records: `id`, `turn_id`, `worker_id`, `worker_instance_id`, `harness`, `status`, `supports_steer`, `lease_expires_at`, `last_checkpoint_seq`, `last_checkpoint_hash`, `claimed_session_id`, `session_id`. `TurnFrame` stores `(attempt_id, frame_seq, raw_json)` with contiguous 1-based `frame_seq` per `attempt_id`; **`raw_json` is persisted verbatim as opaque UTF-8 text without JSON syntax validation** so non-JSON diagnostic or stderr lines never fail checkpoints. `TurnSteer` stores `(steer_seq, id, turn_id, attempt_id, instruction, requested_by, created_at, delivered_at)`.

**Canonical checkpoint digest (`checkpoint_hash(req)`):** 64-character lowercase hex `SHA-256` over length-prefixed raw incoming wire fields (before `chobits-file://` rewriting, excluding `lease_seconds` and `acked_steer_seq`), with `u64_be(n)` (`8`-byte big-endian uint64), `lp_str(s) = u64_be(byte_len(s)) || utf8(s)`, and `lp_frames(xs) = u64_be(len(xs)) || concat(lp_str(x) for x in xs)`:
- `"state": "running"`: `lp_str("running") || u64_be(req.checkpoint_seq) || lp_str(req.session_id) || lp_frames(req.raw_frames)`
- `"state" in ("completed", "failed", "cancelled")`: `lp_str(req.state) || u64_be(req.checkpoint_seq) || lp_str(req.harness_binding.session_id) || lp_str(req.harness_binding.harness) || lp_str(req.harness_binding.worker_id) || lp_str(req.harness_binding.permission) || lp_frames(req.raw_frames) || lp_str(req.final_text) || lp_str(req.summary)`
- `"state": "session_lost"`: `lp_str("session_lost") || u64_be(req.checkpoint_seq) || lp_str(req.lost_session_id) || lp_str(req.summary)`

```pseudocode
function checkpoint_attempt(attempt_id: UUID, req: CheckpointRequest, now: Timestamp) -> CheckpointResponse | Error:
    raw_hash = checkpoint_hash(req)
    candidate_final_text = req.final_text
    staged_files = []
    staging_warnings = []
    staged_promoted = false

    // Stage workspace chobits-file:// artifacts privately outside the public Blob Store BEFORE acquiring the write lock
    // when eligible to complete. Skips Markdown fenced code blocks and inline code spans.
    // Invalid, escaping, missing, non-regular, or oversized LLM-generated chobits-file:// tokens are left unrewritten
    // with a non-fatal warning (NEVER returning 400/413, which would wedge the Conversation in "reconciling").
    if req.state == "completed":
        peek = read_attempt_turn_and_agent(attempt_id)   // 404 if missing
        if peek.turn.current_attempt_id == attempt_id
           and peek.turn.cancel_requested_at is null
           and peek.attempt.status in {"running", "expired_reconciling"}
           and peek.turn.status in {"running", "reconciling"}
           and req.checkpoint_seq == peek.attempt.last_checkpoint_seq + 1:
            ws_key = non_empty_trimmed(peek.turn.input_snapshot.payload.metadata["studio_thread_id"])
                     ?? ("conv-" + local_site + "-" + peek.conv.workspace_id)
            candidate_final_text, staged_files, staging_warnings =
                stage_workspace_files_privately(attempt_id, ws_key, req.final_text)

    try:
        atomic_transaction:
            att = load_attempt(attempt_id)   // 404 Not Found if missing
            turn = load_turn(att.turn_id)

            // 1. Terminal idempotent replay (including checkpoints previously coerced to "cancelled").
            //    Note: staged_promoted stays false, so finally cleans up any pre-staged files on 200 OK replay too.
            if att.status in {"completed", "failed", "cancelled", "session_lost"}:
                state_matches = (req.state == att.status)
                                or (att.status == "cancelled" and turn.cancel_requested_at is not null
                                    and req.state in {"completed", "failed", "cancelled", "session_lost"})
                if state_matches and req.checkpoint_seq == att.last_checkpoint_seq and raw_hash == att.last_checkpoint_hash:
                    return CheckpointResponse(att, turn, state = att.status, cancel_requested = (turn.cancel_requested_at != null), steers = [])
                reject 409 Conflict

            // 2. JIT expiry pre-effect + strict sole-owner fencing.
            materialize_expired_state(scope = turn.conversation_address, now)
            att = reload_attempt(attempt_id); turn = reload_turn(turn.id)
            conv = load_agent_by_identity(turn.conversation_address.site, turn.conversation_address.id)
            if turn.current_attempt_id != attempt_id:
                reject 409 Conflict

            // Sole-owner HarnessWorkerLease check: reject if a DIFFERENT worker_instance_id has taken over this harness.
            // Deliberately omits `reg.lease_expires_at > now` so the sole active worker can self-heal expired_reconciling
            // after a transient network partition or >40s stall without losing ownership to its own expired lease.
            reg = load_harness_worker_lease(att.harness)
            if reg is not null and reg.worker_instance_id != att.worker_instance_id:
                reject 409 Conflict

            if req.state == "running":
                if req.checkpoint_seq == 0:
                    if att.status not in {"claimed", "running"} or turn.status not in {"claimed", "running"} or now >= att.lease_expires_at:
                        reject 409 Conflict
                else:   // checkpoint_seq >= 1: permits sole-owner self-healing from expired_reconciling -> running
                    if att.status not in {"running", "expired_reconciling"} or turn.status not in {"running", "reconciling"}:
                        reject 409 Conflict
            else if req.state == "session_lost":
                if att.status not in {"claimed", "running"} or turn.status not in {"claimed", "running"} or now >= att.lease_expires_at or att.last_checkpoint_seq != 0:
                    reject 409 Conflict
            else:   // req.state in {"completed", "failed", "cancelled"}
                if att.status == "claimed":
                    if req.state == "completed" or turn.status != "claimed" or now >= att.lease_expires_at:
                        reject 409 Conflict
                else if att.status in {"running", "expired_reconciling"} and turn.status in {"running", "reconciling"}:
                    pass   // Sole-owner self-healing terminal commit while still fenced
                else:
                    reject 409 Conflict

            // 3. Monotonic sequence check.
            if req.checkpoint_seq < att.last_checkpoint_seq or req.checkpoint_seq > att.last_checkpoint_seq + 1:
                reject 400 Bad Request

            // Branch A: Same-sequence replay, idle heartbeat, or initial seq=0 claimed -> running.
            if req.checkpoint_seq == att.last_checkpoint_seq:
                if req.state == "running" and att.last_checkpoint_seq >= 1 and raw_hash == att.last_checkpoint_hash:
                    // Exact duplicate data checkpoint replay: self-heal if expired_reconciling, extend lease & steers, append 0 frames.
                    if att.status == "expired_reconciling":
                        att.status = "running", turn.status = "running"
                        post_commit: broadcast SSE run_updated
                    att.lease_expires_at = now + clamp(req.lease_seconds, 1, 3600)
                    extend_harness_worker_lease_if_owned(att.harness, att.worker_instance_id, att.worker_id, max(att.lease_expires_at, now + CLAIM_HOLD_MARGIN), now)
                    steers = acknowledge_and_fetch_steers(att.id, req.acked_steer_seq, now)
                    post_commit: refresh deadline timer
                    return CheckpointResponse(att, turn, state = "running", cancel_requested = (turn.cancel_requested_at != null), steers)

                if req.state == "running" and req.raw_frames is empty and req.session_id == att.session_id:
                    // Idle heartbeat (including sole-owner self-heal from expired_reconciling) or initial seq=0 claimed -> running.
                    if att.status in {"claimed", "expired_reconciling"}:
                        att.status = "running", turn.status = "running"
                        post_commit: broadcast SSE run_updated
                    att.lease_expires_at = now + clamp(req.lease_seconds, 1, 3600)
                    extend_harness_worker_lease_if_owned(att.harness, att.worker_instance_id, att.worker_id, max(att.lease_expires_at, now + CLAIM_HOLD_MARGIN), now)
                    steers = acknowledge_and_fetch_steers(att.id, req.acked_steer_seq, now)
                    post_commit: refresh deadline timer
                    return CheckpointResponse(att, turn, state = "running", cancel_requested = (turn.cancel_requested_at != null), steers)

                if att.last_checkpoint_seq == 0:
                    reject 400 Bad Request   // seq=0 is reserved strictly for claimed->running with raw_frames=[] and unchanged session_id
                reject 409 Conflict          // Conflicting data/state reusing committed checkpoint_seq

            // Branch B: New in-flight frame/session update (req.checkpoint_seq == att.last_checkpoint_seq + 1).
            if req.state == "running":
                existing_sid = first_non_null(non_empty_trimmed(att.session_id), non_empty_trimmed(conv.harness_binding.session_id))
                incoming_sid = trim(req.session_id)
                if (req.raw_frames is empty and (incoming_sid == "" or incoming_sid == att.session_id))
                   or (existing_sid is not null and incoming_sid == "")
                   or (existing_sid is not null and incoming_sid != existing_sid):
                    reject 400 Bad Request   // Enforces 1:1 immutable session_id binding
                if att.status == "expired_reconciling":
                    att.status = "running", turn.status = "running"
                    post_commit: broadcast SSE run_updated
                att.lease_expires_at = now + clamp(req.lease_seconds, 1, 3600)
                extend_harness_worker_lease_if_owned(att.harness, att.worker_instance_id, att.worker_id, max(att.lease_expires_at, now + CLAIM_HOLD_MARGIN), now)
                att.last_checkpoint_seq = req.checkpoint_seq
                att.last_checkpoint_hash = raw_hash
                if incoming_sid != "":
                    att.session_id = incoming_sid
                    if conv.harness_binding.session_id == "":
                        update conv.harness_binding.session_id = incoming_sid
                if req.raw_frames is non-empty:
                    first_seq, last_seq = append_turn_frames(att.id, req.raw_frames)
                    post_commit: broadcast SSE run_frames(first_seq, last_seq, req.raw_frames)
                steers = acknowledge_and_fetch_steers(att.id, req.acked_steer_seq, now)
                post_commit: refresh deadline timer
                return CheckpointResponse(att, turn, state = "running", cancel_requested = (turn.cancel_requested_at != null), steers)

            // Branch C: Terminal commit ("completed" | "failed" | "cancelled") at seq == last_checkpoint_seq + 1.
            if req.state in {"completed", "failed", "cancelled"}:
                if req.harness_binding.harness != conv.harness_binding.harness:
                    reject 400 Bad Request
                existing_sid = first_non_null(non_empty_trimmed(att.session_id), non_empty_trimmed(conv.harness_binding.session_id))
                incoming_sid = trim(req.harness_binding.session_id)
                if req.state == "completed" and incoming_sid == "":
                    reject 400 Bad Request   // Completed turn MUST bind a non-empty native session_id
                if existing_sid is not null and incoming_sid != "" and incoming_sid != existing_sid:
                    reject 400 Bad Request   // Cannot silently rebind existing session_id; use session_lost
                // Preserve existing bound session_id when a failed/cancelled turn omits it:
                final_sid = incoming_sid if incoming_sid != "" else (existing_sid ?? "")
                final_binding = HarnessBinding(
                    session_id = final_sid, harness = conv.harness_binding.harness,
                    worker_id = req.harness_binding.worker_id, permission = req.harness_binding.permission
                )

                was_unstarted = (att.status == "claimed" and att.last_checkpoint_seq == 0)
                if req.raw_frames is non-empty:
                    first_seq, last_seq = append_turn_frames(att.id, req.raw_frames)
                    post_commit: broadcast SSE run_frames(first_seq, last_seq, req.raw_frames)
                att.last_checkpoint_seq = req.checkpoint_seq
                att.last_checkpoint_hash = raw_hash
                att.session_id = final_sid

                // Cancellation precedence: server cancel wins against concurrent completion/failure.
                effective_state = "cancelled" if (turn.cancel_requested_at != null) else req.state
                conv.harness_binding = final_binding
                acknowledge_and_fetch_steers(att.id, req.acked_steer_seq, now)
                att.status = effective_state, att.finished_at = now
                turn.status = effective_state, turn.current_attempt_id = null, turn.finished_at = now
                invalidate_agent_token(att)

                affected_harnesses = { conv.harness_binding.harness }
                if effective_state == "completed":
                    // Publish staged artifacts into Blob Store + CommittedBlobs strictly after completion wins the lock.
                    imported_blobs = publish_staged_blobs_to_store(staged_files)
                    staged_promoted = true
                    downstream_harnesses = publish_completed_turn_outputs(turn, conv, candidate_final_text, imported_blobs, staging_warnings, now)
                    affected_harnesses.union_with(downstream_harnesses)
                else:
                    // Failed / Cancelled isolation: zero Blob Store commits, zero Thread posts, zero @mention/'auto' wakes.
                    if was_unstarted:
                        rollback_unstarted_turn_context(turn, conv, now, mark_result_wake_failed = (effective_state == "failed"))
                    finalize_diagnostic_failure_or_cancel(turn, effective_state, summary = req.summary or req.final_text, now)
                    if turn.request_id is not null and not is_studio_turn(turn):
                        emit_result_status_envelope(turn, outcome = effective_state, attachments = [])

                admit_next_turn(turn.conversation_address, now)
                post_commit:
                    broadcast SSE run_updated; refresh deadline timer; notify_outbox
                    for each h in affected_harnesses: turn_notify(h)
                return CheckpointResponse(att, turn, state = effective_state, cancel_requested = (turn.cancel_requested_at != null), steers = [])

            // Branch D: Lost-session recovery ("session_lost") at seq == 1 (last_checkpoint_seq == 0).
            if att.claimed_session_id == "" or req.lost_session_id != att.claimed_session_id:
                reject 400 Bad Request
            return recover_lost_session(att, turn, req, now)
    finally:
        if not staged_promoted and staged_files is non-empty:
            delete_private_staging(staged_files)

function acknowledge_and_fetch_steers(attempt_id: UUID, acked_steer_seq: uint64, now: Timestamp) -> list<TurnSteer>:
    for each s in TurnSteers where s.attempt_id == attempt_id and s.steer_seq <= acked_steer_seq:
        if s.delivered_at is null:
            s.delivered_at = now
    return [
        s for s in TurnSteers
        where s.attempt_id == attempt_id and s.steer_seq > acked_steer_seq
        ordered_by s.steer_seq ASC
    ]

function publish_completed_turn_outputs(
    turn: Turn, conv: AgentProfile, final_text: string, imported_blobs: list<AttachmentManifest>,
    staging_warnings: list<string>, now: Timestamp
) -> set<string>:
    affected_harnesses = empty_set()
    meta = turn.input_snapshot.payload.metadata
    thread_id = non_empty_trimmed(meta["studio_thread_id"])
    wake_mode = meta["studio_wake_mode"] ?? "thread_wake"

    if thread_id is not null:
        run = load_active_thread_run(turn.id)
        for each w in staging_warnings:
            append ThreadEvent(thread_id, kind = "warning", text = w, created_at = now)
        if wake_mode == "summary_refresh":
            if trim(final_text) not in {"", "[NO_REPLY]"}:
                update Thread(thread_id): summary = trim(final_text), summary_updated_at = now
            finalize_active_thread_run(turn.id, status = "completed", summary = "Summary updated", now)
            return affected_harnesses

        if trim(final_text) in {"", "[NO_REPLY]"} and imported_blobs is empty:
            finalize_active_thread_run(turn.id, status = "completed", summary = "[NO_REPLY]", now)
            return affected_harnesses

        triggered_by_seq = parse_optional_uint64(meta["studio_post_seq"])
        reply_post = insert ThreadPost(
            thread_id = thread_id, author = conv.address, in_reply_to = triggered_by_seq,
            body = final_text, attachments = imported_blobs, created_at = now
        )
        part = load_thread_participant(thread_id, conv.address)
        if part is not null:
            part.consumed_post_seqs.add(reply_post.seq)
            part.last_seen_post_seq = advance_contiguous_thread_seen_cursor(thread_id, part, now)
        finalize_active_thread_run(turn.id, status = "completed", summary = truncate_summary(final_text), now)

        // Dispatch downstream @mention / 'auto' wakes using per-wake causal hop_depth (Section 7.3).
        parent_hop = run.hop_depth if run is not null else 0
        affected_harnesses = dispatch_studio_post_wakes(thread_id, reply_post, parent_hop_depth = parent_hop, now)
        return affected_harnesses

    // Non-Studio mail or result_wake Turn:
    if turn.request_id is not null:
        emit_result_status_envelope(turn, outcome = "completed", final_text = final_text, attachments = imported_blobs)
    return affected_harnesses
```

**Frame history query (`GET /fed/v1/turns/{turn_id}/frames?attempt_id=<uuid>&after_seq=<uint64>`):**
1. Validate `turn_id` exists (`404 Not Found` otherwise) and authorize caller (`403 Forbidden` otherwise):
   - For Studio Turns: actor MUST hold `"read"` or higher access on `turn.studio_thread_id`.
   - For non-Studio mail / `result_wake` Turns: actor MUST be `turn.input_snapshot.from`, agent `creator_address`, `worker_owner`, or `site_admin`.
2. `after_seq` defaults to `0`. If `attempt_id` is supplied, verify it belongs to `turn_id` (`404 Not Found` otherwise).
3. Otherwise select `turn.current_attempt_id`, falling back to the latest Attempt created for `turn_id` once `current_attempt_id` is `null`; if the turn is still `'queued'` with zero attempts, return `{ "turn_id": "...", "attempt_id": null, "last_frame_seq": 0, "frames": [] }`.
4. Return all `TurnFrame` rows for that `attempt_id` with `frame_seq > after_seq` in ascending `frame_seq` order (`{ "turn_id", "attempt_id", "last_frame_seq", "frames": [{ "frame_seq", "raw_json" }] }`).

**Studio activity history (`GET /fed/v1/turns/{turn_id}/activities?attempt_id=<uuid>&after_seq=<uint64>`)**

The endpoint uses the same human authorization and attempt selection as frame history. It returns `{turn_id, attempt_id, activities: [{activity_seq, event}], has_more}`. Pages contain up to 100 transitions in increasing order. Pass the last returned sequence as the next exclusive cursor. Activity sequences start at 1 per attempt and are independent of frame and SSE sequences.

The server appends normalized worker status events in checkpoint order, in the checkpoint transaction, before merging the display summary by event ID. A committed retry adds no rows. A run's final transition has `{kind: "run", status, time}` when an attempt exists. The live summary retains at most 200 items. The inspector loads history on demand, independently of that summary. Only activity recorded after the schema upgrade is available for replay. Deleting an attempt cascades to its history.

### 5.3 Just-In-Time (JIT) Expiry Materialization, Handler Side-Effects & Outbox

Instead of polling storage on a periodic timer, every state-mutating handler runs **just-in-time expiry materialization** (`materialize_expired_state(scope, now)`) inside its transaction and enforces `lease_expires_at > now` / `expires_at > now` explicitly:

```pseudocode
const MAX_UNSTARTED_REQUEUES = 5

function materialize_expired_state(scope, now: Timestamp):
    // 1. Expired unstarted 'claimed' Attempts (current_attempt_id == att.id and status == "claimed" and lease_expires_at <= now):
    for each (turn, att) in scope where turn.current_attempt_id == att.id and att.status == "claimed" and att.lease_expires_at <= now:
        conv = load_agent_by_identity(turn.conversation_address.site, turn.conversation_address.id)
        att.status = "expired_requeued", att.finished_at = now
        invalidate_agent_token(att)
        turn.current_attempt_id = null
        if turn.cancel_requested_at is not null:
            turn.status = "cancelled", turn.finished_at = now
            rollback_unstarted_turn_context(turn, conv, now)
            finalize_active_thread_run(turn.id, status = "cancelled", summary = turn.cancel_reason, now)
            if turn.request_id is not null and not is_studio_turn(turn):
                emit_result_status_envelope(turn, outcome = "cancelled", attachments = [])
            admit_next_turn(turn.conversation_address, now)
        else if turn.unstarted_requeue_count + 1 > MAX_UNSTARTED_REQUEUES:
            // Bound infinite crash-loop requeuing on unstarted claimed attempts.
            turn.status = "failed", turn.finished_at = now
            rollback_unstarted_turn_context(turn, conv, now, mark_result_wake_failed = true)
            finalize_active_thread_run(turn.id, status = "failed", summary = "Exceeded maximum unstarted claim requeues", now)
            if turn.request_id is not null and not is_studio_turn(turn):
                emit_result_status_envelope(turn, outcome = "failed", attachments = [])
            admit_next_turn(turn.conversation_address, now)
        else:
            turn.unstarted_requeue_count += 1
            turn.status = "queued"
            post_commit: wake waiting workers (turn_notify(att.harness))
        post_commit: broadcast SSE run_updated

    // 2. Expired started 'running' Attempts (current_attempt_id == att.id and status == "running" and lease_expires_at <= now):
    for each (turn, att) in scope where turn.current_attempt_id == att.id and att.status == "running" and att.lease_expires_at <= now:
        att.status = "expired_reconciling"
        turn.status = "reconciling"   // Keeps current_attempt_id for sole-owner self-healing or /reconcile / /cancel
        post_commit: broadcast SSE run_updated

    // 3. Expired pending requests (status in {"held", "waiting"} and expires_at != null and expires_at <= now):
    for each pr in PendingRequests in scope where pr.status in {"held", "waiting"} and pr.expires_at is not null and pr.expires_at <= now:
        pr.status = "expired"
        invalidate_open_holds(pr.id, now)
        finalize_pre_admission_thread_run(pr.id, status = "expired", summary = "Request expired before admission", now)
        sync_origin_delivery_and_optional_peer_receipt(pr, now)
        conv = load_agent_by_identity(effective_conversation(pr).site, effective_conversation(pr).id)
        if conv is not null:
            conv.mailbox_cursor = advance_contiguous_mailbox_cursor(conv, now)

    // 4. Expired held passive deliveries and standalone passive GateHolds (expires_at != null and expires_at <= now):
    for each h in GateHolds in scope where h.status == "pending" and h.pending_request_id is null
                                       and h.expires_at is not null and h.expires_at <= now:
        h.status = "invalidated", h.decided_at = now
        conv = load_agent_by_identity(h.target_address.site, h.target_address.id)
        if conv is not null:
            conv.mailbox_cursor = advance_contiguous_mailbox_cursor(conv, now)
            admit_next_turn(conv.address, now)
```

**Authoritative Handler Side-Effect Contract:**

| Handler / Guard | Pre-Effect (`atomic_transaction` / Auth) | Core State Mutation | Post-Effect (After Commit) |
|---|---|---|---|
| **`agent_token` auth guard** | Read check only | Verifies `current_attempt_id == attempt_id`, `turn.status in {"claimed", "running"}`, `attempt.status in {"claimed", "running"}`, **and `attempt.lease_expires_at > now`** (`401` immediately when expired). | Permits read-only participant/summary-agent gate-filtered Thread `GET`, local-cache `/discover`, and `/blobs/{sha256}`. |
| **`POST /worker/claim`** | Runs `materialize_expired_state(harness)`; enforces `HarnessWorkerLease` + `Attempt` `worker_instance_id` fencing (`409`). | Monotonically extends `HarnessWorkerLease`, creates `'claimed'` Attempt, sets `current_attempt_id`, runs `refresh_claimed_turn_metadata` (cancelling evicted Studio Turns), issues `agent_token`. | Refreshes deadline timer; SSE `run_updated`. |
| **`POST /worker/attempts/{id}/checkpoint`** | Stages `"completed"` `chobits-file://` files privately (`<state_dir>/staging/<attempt_id>/`, non-fatal on invalid LLM tokens, cleaned up in `finally`); runs `materialize_expired_state(conv)`. | Enforces `turn.current_attempt_id` + sole-owner `HarnessWorkerLease` (`worker_instance_id`), permits sole-owner `expired_reconciling -> running` self-healing & terminal commit, enforces 1:1 `session_id` immutability, promotes staged blobs strictly on non-cancelled `"completed"`. | Refreshes deadline timer; `turn_notify` for all affected harnesses; `notify_outbox`; SSE `run_updated` & `run_frames`. |
| **`POST /turns/{id}/cancel`** *(and `/threads/.../runs/{id}/cancel`)* | Authorizes turn control (unless `internal_force`); runs `materialize_expired_state(conv)`. | `queued \| reconciling -> cancelled` immediately (rolling back unstarted passive context when applicable); `'claimed' \| 'running'` records `cancel_requested_at` & metadata; `'cancelled'` returns `200`; other terminal returns `409`. | SSE `run_updated`; `turn_notify` / `notify_outbox` if admitted next. |
| **`POST /turns/{id}/steer`** *(and `/threads/.../runs/{id}/steer`)* | Authorizes turn control; runs `materialize_expired_state(conv)`. | Rejects `409` unless `turn.status == "running"`, `turn.cancel_requested_at == null`, `attempt.supports_steer == true`, and `attempt.lease_expires_at > now`; appends `TurnSteer`. | Delivered cumulatively on next `/checkpoint`. |
| **`POST /turns/{id}/reconcile`** *(and `/threads/.../runs/{id}/reconcile`)* | Authorizes turn control; runs `materialize_expired_state(conv)`. | Rejects `409` unless `turn.status == "reconciling"`; coerces to `"cancelled"` if `cancel_requested_at != null`; clears `current_attempt_id = null`, invalidates `agent_token`, finalizes `ThreadRun`, suppresses Studio `result` envelopes, calls `admit_next_turn`. | SSE `run_updated`; refreshes deadline timer; `turn_notify` / `notify_outbox`. |
| **Mail, Gate & Request handlers** (`/messages`, `/inbox`, `/gate/holds/*/decision`, `/studio/holds/*/decision`, `/requests/*/{edit,withdraw}`, `/peer/control`) | Runs `materialize_expired_state(target_conv)`. | Enforces `authorize_execution_metadata(..., now)`, Mail Gate / standing shares, edit re-authorization, causal reply-chain ancestor warning (`409 unapproved_ancestor_holds`) + atomic batch release, strict correspondence eligibility, and `admit_next_turn`. | SSE; refreshes deadline timer; `turn_notify` / `notify_outbox`. |
| **Account `archive` & `DELETE`, Participant `DELETE`** | Authorizes lifecycle/Thread ACL; runs `materialize_expired_state(addr)`. | Force-cancels active Turns (`current_attempt_id = null`), applies `Archived`, [Section 1.5.5](#155-ui-archival-archived-and-deletion-deleted) teardown, or [Section 7.3](#73-thread-execution--sse-events) participant eviction cleanup. | SSE `run_updated` & directory updates. |
| **Read endpoints** (`GET /threads/{id}`, `/conversations/{addr}/turns`, `/messages/{id}`, `/turns/{id}/frames`) | Authorizes viewer ACL; pure read *(zero write lock)*. | Projects logical expired states inline (`now >= lease_expires_at` / `expires_at`) when returning status before the next write or deadline wakeup runs. | None. |

**Event-driven deadline wakeup & outbox retry cadence:**
- **Deadline timer (`0` queries when idle):** A background timer arms on `min(Attempt.lease_expires_at, PendingRequest.expires_at, held_passive_expires_at)` across all active attempts, non-terminal pending requests, and pending passive holds with non-null deadlines (re-armed on every mutation that inserts or modifies a deadline) and executes `materialize_expired_state` upon deadline expiry so quiet-period SSE updates, request/hold expirations, and `/claim` queue wakeups fire promptly even with zero inbound HTTP traffic. When zero upcoming deadlines exist, it performs zero periodic storage queries.
- **Outbox retry cadence:** Pending outbox items retry on exponential backoff (`200ms` to `30s`, woken immediately on enqueue); remote timeouts NEVER fail over to another site.

---

## 6. Content-Addressed Blob Store & Workspace Containment

- **Storage backends:** Local filesystem (`<state_dir>/blobs`), object storage (S3-compatible with retries), or in-memory (testing).
- **Object key format:** `sha256/<sha256[0..2]>/<sha256[2..4]>/<sha256>` (strictly validated 64-char lowercase hex).
- **Transfer constants:**
  - `BLOB_STREAM_CHUNK_BYTES = 64 KiB`
  - `INLINE_ATTACHMENT_THRESHOLD_BYTES = 256 KiB` (peer inbox envelopes inline base64 up to `256 KiB`; larger attachments transfer manifest + peer pull via `GET /fed/v1/peer/blobs/{sha256}` verifying `size_bytes` and `sha256`)
  - `DEFAULT_MAX_BLOB_BYTES = 512 MiB` (`413 Payload Too Large` on excess)
- **`CommittedBlobs` registration & scoped peer blob reads:**
  - Every authorized blob-creating path — `POST /fed/v1/blobs`, `POST /fed/v1/messages`, `POST /fed/v1/threads/{id}/posts`, `POST /fed/v1/requests/{id}/edit`, `POST /fed/v1/inbox`, `POST /fed/v1/peer/control`, and completed worker `/checkpoint`s — MUST commit each stored object's `(sha256, size_bytes, media_type, created_at)` record into `CommittedBlobs` before serving it on `/fed/v1/blobs/{sha256}` or `/fed/v1/peer/blobs/{sha256}`.
  - `GET /fed/v1/peer/blobs/{sha256}` MUST verify that `sha256` is both present in `CommittedBlobs` **and** referenced by an active or queued outbound attachment manifest addressed to the authenticated `peer_site` (`404 Not Found` otherwise), preventing cross-tenant blob reads across peered sites.
  - Remote object-store uploads/downloads and peer blob pulls MUST stream to temporary staging outside any database write transaction lock.
- **Root path invariant:** `site.state_dir` defaults to `<cwd>/.chobits`, and `site.workers.workspaces_dir` (`CHOBITS_WORKSPACES_DIR`) always resolves to a concrete root directory (default `<state_dir>/workspaces`, created at startup with mode `0700`).
- **Scoped `chobits-file://` ingestion & atomic publication:**
  - **`POST /fed/v1/messages`:** Server-side `chobits-file://` local file ingestion is **FORBIDDEN** on human mail sends; callers MUST upload attachments explicitly via `POST /fed/v1/blobs` and reference `chobits-blob://sha256/<sha256>/<name>` or attachment manifests.
  - **`POST /fed/v1/threads/{id}/posts`:** Authorized `"talk"`+ human posts MAY reference `chobits-file://<rel_path>` (skipping fenced Markdown code blocks ```` ``` ```` / `~~~` and inline code spans `` `...` ``), resolved strictly inside `<workspaces_dir>/<slugify_workspace_key(thread_id)>` via descriptor-relative containment, ingested into the Blob Store + `CommittedBlobs`, and rewritten to `chobits-blob://sha256/<sha256>/<sanitized_name>`.
  - **`POST /fed/v1/worker/attempts/{id}/checkpoint` (`"state": "completed"`):** `stage_workspace_files_privately` skips Markdown fenced code blocks and inline code spans, validates each `chobits-file://<rel_path>` via descriptor-relative containment, and writes valid regular files (`<= DEFAULT_MAX_BLOB_BYTES`) privately under `<state_dir>/staging/<attempt_id>/<stage_uuid>` outside the public `sha256/` prefix and `CommittedBlobs`. Invalid, escaping, missing, symlinked, non-regular, or oversized tokens emitted by an LLM are skipped non-fatally (left unrewritten with a warning). Only after `checkpoint_attempt` wins its serialized transaction lock with `effective_state == "completed"` does `publish_staged_blobs_to_store` register them in `CommittedBlobs` and promote them into `sha256/...`; any rejection, cancellation, replay, or error deletes staging in `finally`.

```pseudocode
function slugify_workspace_key(key: string) -> string | Error:
    // Shared identically with worker-spec.md Section 4.1:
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
        reject 400 Bad Request ("Invalid workspace key")
    return out

function open_contained_workspace_file(workspaces_dir: Path, workspace_key: string, rel_path: string, mode: Read | Write | Delete) -> FileHandle | Error:
    reject rel_path if empty, contains '\0', contains '\', starts with '/', or has any drive prefix
    components = split(rel_path, '/')
    if any comp in components is "", ".", "..", or ".git":
        reject 400 Bad Request ("Workspace path escape or .git access forbidden")

    slug = slugify_workspace_key(workspace_key)
    ws_root = join(workspaces_dir, slug)
    ensure_directory_exists(ws_root, mode = 0700)   // mkdir -p on ws_root only

    // Descriptor-relative containment eliminates TOCTOU symlink races and prefix bugs:
    ws_root_fd = open_directory(ws_root, flags = O_DIRECTORY | O_NOFOLLOW)
    if mode == Read:
        fd = openat2(ws_root_fd, rel_path, flags = O_RDONLY, resolve = RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)
        verify fstat(fd) is regular file   // Rejects FIFOs, devices, directories
        return fd
    else if mode == Write:
        parent_fd = openat2_parent_dirs(ws_root_fd, components[0..-1], create_missing = true, resolve = RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)
        return openat2(parent_fd, components[-1], flags = O_WRONLY | O_CREAT | O_TRUNC | O_NOFOLLOW, resolve = RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)
    else:   // Delete / Rename: use openat2_parent_dirs + lstat/unlinkat/renameat without following symlinks
        parent_fd = openat2_parent_dirs(ws_root_fd, components[0..-1], create_missing = false, resolve = RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)
        unlinkat_non_following(parent_fd, components[-1])
```

### 6.1 Clean-Start Thread Workspace Boundary & Repository Sourcing

Chobits enforces a **`1 Thread = 1 Issue = 1 isolated shared workbench`** boundary so multi-user logins, parallel agent Conversations, and federated sites never depend on or leak arbitrary host filesystem paths:

1. **No host-filesystem mounts or automatic path imports (Security & Multi-User Invariant):**
   - Neither the Site Server nor Workers MUST scan prompts or Thread posts for host filesystem paths outside `<workspaces_dir>/<slug>`, nor auto-import, copy, bind-mount, or symlink arbitrary host directories or files into a Thread workspace.
   - Iterative/dirty working state lives strictly **inside** `<workspaces_dir>/<slug>` (shared across all participating humans via Studio and all participating Conversations via turns), while inputs entering and outputs leaving a Thread cross a clean, reproducible boundary.
2. **Two sanctioned external input channels:**
   - **Codebases & directories -> Clean Repository Checkout:** A Project MAY configure a default repository source (`repo_url`, `default_branch`); a Thread MAY inherit it or specify an explicit `(repo_url, repo_ref)` at creation time. The Site Server initializes `<workspaces_dir>/<slug>` cleanly from that source (optionally creating a per-Thread branch such as `chobits/<slug>`), falling back to the seeded empty scratchpad (`NOTES.md` + `.chobits/thread.json`) when no repository is configured.
   - **Standalone files & local WIP diffs -> Content-Addressed Blob Store:** Individual files (logs, specs, screenshots) and optional local uncommitted diffs (`git diff` `.patch` files) enter strictly via `POST /fed/v1/blobs` (`CommittedBlobs` / `chobits-blob://sha256/<sha256>/<name>`), preserving content-addressed deduplication and cross-site federation portability without host-path dependencies.
3. **Repository URL validation, mirror caching & non-executing Git bootstrap:**
   - Allowed remote URL schemes: strictly `https://` and `ssh://` (or SCP-style `git@host:owner/repo.git` normalized internally). Reject `file://`, `ext::`, local/relative paths, whitespace/control characters, leading `-` (option injection), and embedded credentials (`user:pass@`) with `400 Bad Request`. (In `local` mode, a site admin MAY explicitly opt into an allowlist of local bare repositories via site configuration; disabled by default.)
   - All server-side Git mirror/fetch/clone operations MUST run **outside** any database write transaction lock with strict non-executing flags (`GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL=/dev/null`, `GIT_TERMINAL_PROMPT=0`, `-c core.fsmonitor=false -c core.hooksPath=/dev/null -c core.symlinks=false -c protocol.ext.allow=never -c protocol.file.allow=never`) and a bounded execution timeout.
   - Optional per-Project bare mirror caches (`<state_dir>/git-mirrors/<project_id>.git`, mode `0700`) MAY be maintained (`git fetch --prune`) to accelerate Thread creation, provided Thread checkouts clone with `--reference-if-able <mirror> --dissociate` (or equivalent full object copy) so `<workspaces_dir>/<slug>/.git` remains a self-contained real directory with zero runtime dependency on `<state_dir>` (preserving `bwrap` `<state_dir>` masking and `verify_real_git_dir`).
   - Record resolved `repo_url`, `repo_ref`, `repo_base_commit`, and `repo_branch` on the Thread metadata once initialized.
4. **Clean exit boundary (Commits, Branches & CI/CD):**
   - Iterative edits stay confined to `<workspaces_dir>/<slug>` during Thread collaboration and leave cleanly as Git commits, pushed branches, or patches/PRs that trigger CI/CD.
   - Push credentials MUST NOT be embedded in `repo_url` or persisted in `<ws_root>/.git/config`; outbound pushes use either explicit human-triggered Studio actions or time/count-bounded leased secret capability URLs.
5. **Multi-actor concurrency inside a Thread workspace:**
   - Multiple humans (Studio editor) and multiple Conversations share `<workspaces_dir>/<slug>`.
   - Reviewer/observer agents SHOULD run with `permission = "read-only"` (enforced at kernel level via `bwrap --ro-bind` in `worker-spec.md` §5.2) while an active implementer runs with `"workspace-write"`.
   - `GET /fed/v1/threads/{id}/files/{*path}` returns a content version token / `ETag` (for example, the lowercase hex SHA-256 digest of the UTF-8 file bytes), and `PUT /fed/v1/threads/{id}/files/{*path}` supports conditional optimistic concurrency (`If-Match` / `expected_version`), rejecting stale writes with `409 Conflict` so human editor saves do not silently overwrite concurrent agent edits.

---

## 7. Studio Domain Contracts

### 7.1 Projects, Wikis & Unassigned Threads

- **Project roles & `site_admin` override:**
  - `"creator"` / `"admin"`: edit project metadata, manage member roles (`creator` cannot be demoted/removed while Active), project-pin/unpin Threads, manage Wiki pages, delete Project (`"creator"` or `site_admin`).
  - `"talk"`: read/post/mention/wake agents, edit/rename/delete workspace files, steer/cancel/reconcile runs, trigger summary refreshes.
  - `"read"`: read Threads, Wikis, workspace files, frame history, and Git status.
  - **`site_admin`:** Holds implicit `"admin"` governance override across all local Projects, Wikis, and unassigned Threads for moderation and recovery.
- **Unassigned Threads (`project_id == null`):** Private to `thread.creator_address` (`"creator"` role), explicit human `ThreadParticipant`s (`"talk"` role, or `"read"` if explicitly added read-only), and `site_admin`; all other humans receive `403 Forbidden`.
- **Moving a Thread between Projects (`PATCH /fed/v1/threads/{id}` changing `project_id`):** Requires `"admin"` or `"creator"` on **both** the source scope (`old_project_id`, or creator/`site_admin` if unassigned) **and** the destination scope (`new_project_id`, or creator/`site_admin` if becoming unassigned).
- **Project pinning vs. Viewer pinning:** `Thread.project_pinned` (`PUT/DELETE /fed/v1/threads/{id}/pin`, requires `"admin" | "creator"`) is shared across the Project, whereas `viewer_pinned` (`PUT/DELETE /fed/v1/me/pinned-threads/{id}`) is strictly per-viewer personal state.
- **RBAC filtering, redaction & member-eviction cascade:**
  - `GET /fed/v1/wikis` returns strictly Wikis belonging to Projects where the viewer holds `"read"` or higher.
  - Removing a human from a Project (`DELETE /fed/v1/projects/{project_id}/members/{addr}`) atomically evicts that human from `ThreadParticipant` rows of Threads in that Project.
  - `GET /fed/v1/inbox/dashboard` and personal collections (`/me/pinned-threads`, `/me/archived-threads`, `/me/thread-drafts*`) filter strictly to Threads the viewer currently has `"read"` or higher access to.
  - `GET /fed/v1/conversations/{addr}/{mailbox,turns}` and `GET /fed/v1/messages/{message_id}` require caller authorization (`from`, `to`/`cc`, agent `creator_address`, `worker_owner`, `site_admin`, or `"read"`+ access to the linked Studio Thread).
  - Read and mention watermarks (`POST /fed/v1/threads/{id}/read`, `POST /fed/v1/inbox/read-all`, `POST /fed/v1/inbox/mentions/handle-all`) accept explicit `up_to_seq` (or per-thread watermark maps) so concurrent posts arriving in flight are never marked read/handled; `ThreadPostReceipt` tracks per-viewer `(thread_id, post_seq, viewer_address, read_at, mention_handled_at)`.
- **Wikis:** `{ id, project_id, group_name, slug, title, body, updated_by, updated_at }`.
- **Per-user organization state:** Personal preferences, viewer-pinned threads, archived threads, and thread drafts.
- **Project & Thread repository configuration:**
  - Projects optionally store `(repo_url, default_branch)` (editable by `"creator"`, `"admin"`, or `site_admin`, validated per [Section 6.1](#61-clean-start-thread-workspace-boundary--repository-sourcing)).
  - `POST /fed/v1/threads` accepts optional `(repo_url, repo_ref)` (inheriting the Project's `(repo_url, default_branch)` when omitted if configured) and initializes `<workspaces_dir>/<slug>` cleanly outside any DB write lock, recording `(repo_url, repo_ref, repo_base_commit, repo_branch)` or falling back to the seeded empty scratchpad when no repository is set.
- **Workspace file routes & non-executing Git status:**
  - Workspace routes (`GET /files`, `GET/PUT/DELETE /files/{*path}`, `POST /folders`, `POST /files-rename`) enforce `"read"` for reads and `"talk"` for writes/deletes/renames, using [Section 6](#6-content-addressed-blob-store--workspace-containment) `open_contained_workspace_file`. No workspace route exposes or auto-imports host paths outside `<workspaces_dir>/<slug>`.
  - `GET /files/{*path}` returns a content version token / `ETag`, and `PUT /files/{*path}` enforces optional `If-Match` / `expected_version` optimistic concurrency (`409 Conflict` on mismatch).
  - `GET /fed/v1/threads/{id}/git/status` requires `"read"`+, verifies `lstat(<ws_root>/.git)` is a real directory (`S_ISDIR` and NOT a symlink; returns `{ "is_git_repo": false }` otherwise), and executes `git` strictly in non-executing mode (`-c core.fsmonitor=false -c core.hooksPath=/dev/null -c core.autocrlf=false -c protocol.ext.allow=never`, `GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL=/dev/null`, `GIT_CEILING_DIRECTORIES=<workspaces_dir>`).

### 7.2 Studio Agent Metadata

- Governed by the unified account lifecycle in [Section 1.5](#15-account-lifecycle-specification-humans--agents). Fresh sites initialize **0** Agent Accounts.
- Stored fields: `address`, `site_id`, `name`, `display_name`, `worker_address`, `harness`, `workspace_id`, `model`, `reasoning_effort`, `sandbox_mode`, `permission_policy_version`, `permission_updated_at`, `creator_address`, `origin_thread_id`, `archived`, `archived_at`, `archived_by`.
- Profile views project `origin_thread_id` (`origin_thread_iid`, `origin_thread_title`) and `working_threads[]` across participating Threads alongside `archived` and `archived_at`, redacting any Thread the viewer does not have `"read"` access to (omitting unauthorized Threads from `working_threads[]` and returning `origin_thread_id = null, origin_thread_iid = null, origin_thread_title = null` when the origin Thread is unreadable by the viewer).
- **`sandbox_mode` normalization:** `""` | `"read-only"` | `"workspace-write"` | `"full-access"` (accepts `permission` alias and case-insensitive aliases `readonly`/`read`/`ro`, `write`/`rw`, `danger-full-access`/`full`/`admin`; invalid strings return `400 Bad Request`).

### 7.3 Thread Execution & SSE Events

- **Local-only Thread agents & Participant lifecycle:**
  - Every `ThreadParticipant` agent and `Thread.summary_agent` MUST be a local Active account (`addr.site == local_site`); attempts to enroll a cross-site agent or assign a cross-site `summary_agent` fail with `400 Bad Request`. Cross-site agents participate in collaboration via federated mail (`POST /fed/v1/messages`).
  - Newly enrolled `ThreadParticipant`s initialize join-at-start (`last_seen_post_seq = 0`, `consumed_post_seqs = {}`) so newly invited agents receive active (non-folded) thread history on their first turn, while Turn 2+ uses `last_seen_post_seq` as an incremental delta cursor (reset to `0` on `session_lost` recovery).
  - **Thread Fuse (Soft-Fold & Iterative `/btw` Review):** Authorized `"talk"`+ humans can compact a reply chain (`>= 2` active posts) via `POST /fed/v1/threads/{id}/fuse-drafts` (`wake_mode = "fuse_draft"`), review the drafted Markdown line-by-line with inline review comments (`PATCH .../fuse-drafts/{draft_id}`, `POST .../fuse-drafts/{draft_id}/revise`), and atomically commit a single agreement post (`POST .../fuse-drafts/{draft_id}/commit`) that sets `fused_into_seq = new_seq` on source posts. Soft-folded posts are excluded from agent `thread_context` and default agent `GET /fed/v1/threads/{id}` / MCP `chobits_thread_context` reads (unless `?include_folded=true` is passed) while remaining expandable in the Studio UI.
  - Removing a participant (`DELETE /fed/v1/threads/{id}/participants/{addr}`) executes atomically: force-cancels any active Turn of `addr` for `thread_id` (`cancel_turn(..., internal_force = true)`), withdraws all `held`/`waiting` `PendingRequest`s and invalidates open `GateHold`s for `(thread_id, addr)`, finalizes their `ThreadRun`s (`status = "cancelled"`), clears `Thread.summary_agent = null` if it matched `addr`, and deletes the `ThreadParticipant` row.
- **`Thread.status` (`"open" | "closed"`):**
  - `POST /fed/v1/threads/{id}/posts` rejects with `409 Conflict` whenever `thread.status == "closed"`.
  - Closing a Thread suppresses ALL subsequent `@mention` and `'auto'` wakes (in-flight Turns may complete or be cancelled; authorized `"talk"`+ humans may still trigger `POST .../summary/refresh`).
- **`ThreadRun` record:**
  - `{ id, thread_id, agent, kind: "thread_wake" | "summary_refresh", triggered_by_seq: uint64?, pending_request_id: UUID?, turn_id: UUID?, hop_depth: uint32, status: "running" | "completed" | "failed" | "cancelled" | "session_lost" | "uncertain" | "expired", summary: string, created_at, finished_at }`.
- **Mention parsing, Reply-Tree, `'auto'` Policy & Causal Hop-Budget Termination:**
  - Posts parse `@` mentions strictly on a non-word prefix boundary (`(?<![A-Za-z0-9._~-])@`) so email addresses and mid-token `@` strings are ignored, skipping fenced Markdown code blocks (```` ``` ```` / `~~~`) and inline code spans (`` `...` ``).
  - Canonical `@<name>@<site>~<id>` resolves by immutable `(site, id)`. Short `@<name>` resolves ASCII case-insensitively **strictly against existing Active `ThreadParticipant`s** (ignored if ambiguous). Only authorized `"talk"`+ human posts may auto-enroll a newly `@mention`ed local Active agent into `ThreadParticipant`; agent-authored posts NEVER auto-enroll non-participants and ALWAYS ignore self-`@mention`s.
  - `ThreadPost.in_reply_to` MUST be `null` or satisfy `1 <= in_reply_to < post.seq` for an existing post in the same Thread (`400 Bad Request` otherwise). Every agent-published `ThreadPost` sets `in_reply_to = triggered_by_seq`.
  - Thread wakes propagate parent ancestry into `StudioHoldMeta(thread_id, triggered_by_seq)` and `Envelope.in_reply_to` / `references`. Unrelated sibling reply branches remain independent in Mail Gate approval, whereas releasing a held reply whose causal reply chain has pending ancestor holds (including lazy unseen context holds) triggers `unapproved_ancestor_holds` confirmation and atomic causal batch approval ([Section 4.2](#42-state-machines-edit-re-authorization--cancellation-precedence)).
  - **Autonomous cycle protection (`max_agent_hop_depth`, default `16`, range `1..=256`):** Participants default to `trigger_policy = 'mention'`; participants set to `'auto'` wake on completed non-self posts strictly while `thread.status == "open"` and subject to three cycle-termination safeguards:
    1. **Silent opt-out (`[NO_REPLY]`):** A completed agent turn returning trimmed `"[NO_REPLY]"` (or empty `final_text`) with zero attachments publishes no `ThreadPost` and triggers zero downstream wakes.
    2. **Failed / cancelled suppression:** `"failed"`, `"cancelled"`, and `"session_lost"` Turns NEVER trigger `@mention` or `'auto'` wakes.
    3. **Per-wake causal hop ceiling (`hop_depth`):** Human posts and human Mail Gate hold releases start wakes at `hop_depth = 0`. When an agent Turn running at `parent_hop_depth` publishes a `ThreadPost`, `next_hop = parent_hop_depth + 1`: if `next_hop <= site.studio.max_agent_hop_depth`, downstream `@mention` / `'auto'` wakes dispatch with `hop_depth = next_hop`; if `next_hop > site.studio.max_agent_hop_depth`, all automatic downstream agent wakes from that post are suppressed, and **strictly if `>= 1` downstream wake would otherwise have been dispatched**, the server records a `ThreadEvent` (`"Paused autonomous agent chaining after " + site.studio.max_agent_hop_depth + " consecutive agent hops; post a human reply to resume"`) and broadcasts SSE `run_updated`.
- **Admission-time unseen Thread delta context (`select_and_consume_thread_context`):** Held Thread wakes keep `PendingRequest.local_studio_ctx` (triggering `post_seq`) and `pr.effective_payload` intact without freezing unseen posts. Strictly inside `admit_next_turn`, `select_and_consume_thread_context` evaluates full inbound ACL / gate rules on unseen non-folded (`fused_into_seq IS NULL`) posts (excluding `ctx.post_seq` only for normal `thread_wake`; ephemeral `/btw` modes such as `summary_refresh` and `fuse_draft` do not exclude `ctx.post_seq` and do not consume `consumed_post_seqs` or advance `last_seen_post_seq`), creates lazy context holds for `Hold`-tier unseen posts, caps `input_snapshot.thread_context` at `<= 50` posts and `<= 64 KiB` total body bytes (dropping oldest first into `omitted_thread_context_count`), advances `participant.last_seen_post_seq` contiguously, and prunes `consumed_post_seqs`:

  ```pseudocode
  const MAX_THREAD_CONTEXT_POSTS = 50
  const MAX_THREAD_CONTEXT_BYTES = 65536

  function evaluate_unseen_post_for_agent(thread_id: string, conv_addr: Address, post: ThreadPost, now: Timestamp) -> "eligible" | "held" | "finalized_non_admitted":
      if same_account_id(post.author, conv_addr):
          return "finalized_non_admitted"
      hold_states = hold_and_request_states_for_post(thread_id, post.seq, conv_addr)
      if any state in hold_states satisfies status in {"pending", "held"}:
          return "held"
      if any state in hold_states satisfies status in {"rejected", "invalidated", "withdrawn", "expired"}:
          return "finalized_non_admitted"
      if any state in hold_states satisfies status in {"released", "waiting", "admitted"}:
          return "eligible"
      // Unseen post without an existing wake/hold for conv_addr: enforce full inbound access policy.
      verdict = evaluate_inbound_access(conv_addr, effective_caller = post.author, transport_sender = post.author, sponsor = null, now)
      if verdict is Allow:
          return "eligible"
      if verdict is Hold:
          create_lazy_context_hold(thread_id, post_seq = post.seq, target_address = conv_addr, author = post.author, now)
          return "held"
      return "finalized_non_admitted"   // Reject

  function advance_contiguous_thread_seen_cursor(thread_id: string, participant: ThreadParticipant, now: Timestamp) -> uint64:
      cursor = participant.last_seen_post_seq
      for each p in ThreadPosts(thread_id) where p.seq > cursor ordered_by seq ASC:
          if p.seq in participant.consumed_post_seqs:
              cursor = p.seq
              continue
          state = evaluate_unseen_post_for_agent(thread_id, participant.address, p, now)
          if state == "finalized_non_admitted":
              cursor = p.seq
              continue
          break   // Do not advance past an open/lazy held post or an unconsumed eligible post
      prune all s in participant.consumed_post_seqs where s <= cursor
      return cursor

  function select_and_consume_thread_context(conv: AgentProfile, pr: PendingRequest, now: Timestamp) -> (list<ThreadContextPost>, uint64, bool) | ParticipantEvicted:
      ctx = pr.local_studio_ctx
      part = load_thread_participant(ctx.thread_id, conv.address)
      if part is null:
          return ParticipantEvicted

      all_eligible = []
      for each p in ThreadPosts(ctx.thread_id) where p.seq > part.last_seen_post_seq and p.seq != ctx.post_seq ordered_by p.seq ASC:
          if p.seq in part.consumed_post_seqs:
              continue
          if evaluate_unseen_post_for_agent(ctx.thread_id, conv.address, p, now) == "eligible":
              all_eligible.append(p)

      // Mark all eligible unseen posts (plus triggering post) consumed and advance contiguous cursor.
      for each p in all_eligible:
          part.consumed_post_seqs.add(p.seq)
      part.consumed_post_seqs.add(ctx.post_seq)
      part.last_seen_post_seq = advance_contiguous_thread_seen_cursor(ctx.thread_id, part, now)

      // Enforce bounded payload cap (<= 50 posts AND <= 64 KiB body bytes), keeping the newest posts in chronological order.
      kept = []
      total_bytes = 0
      for each p in reversed(all_eligible):
          p_bytes = byte_len(utf8(p.body))
          if len(kept) >= MAX_THREAD_CONTEXT_POSTS or (kept is non-empty and total_bytes + p_bytes > MAX_THREAD_CONTEXT_BYTES):
              break
          kept.prepend(p)
          total_bytes += p_bytes
      omitted_count = len(all_eligible) - len(kept)

      thread_context = [
          ThreadContextPost(seq = p.seq, author = p.author, in_reply_to = p.in_reply_to, body = p.body, attachments = p.attachments, created_at = p.created_at)
          for p in kept
      ]
      collab_note = (not ctx.trigger_is_mention) or ctx.triggered_by_agent
      return (thread_context, omitted_count, collab_note)
  ```
  - **Gate-filtered agent Thread reads (`GET /fed/v1/threads/{id}` with `agent_token`):** When an agent reads its Thread via `agent_token`, the server authorizes participation (`ThreadParticipant` OR `Thread.summary_agent`) and filters `posts[]` to include strictly posts whose `hold_and_request_states_for_post` / `evaluate_inbound_access` is permitted (never exposing `pending`/`held`/`rejected`/`invalidated` posts through HTTP reads).
  - Verified Studio metadata carries `studio_thread_id`, `studio_thread_iid`, `studio_thread_title`, `studio_post_seq`, `studio_in_reply_to`, `studio_wake_mode`, `wake_link = chobits-thread://<site>/<thread_id>#post-<seq>`, `studio_thread_path = "/threads/" + thread_id`, `invoked_by`, `sponsored_by`, `reasoning_effort`, `permission`, `sandbox_mode`.
- **Live SSE (`/fed/v1/studio/events`, `StudioLiveEvent`):**
  - Bootstrap samples `bootId` and `currentSeq` before its first read. Connect with `?after=<bootId>:<currentSeq>` to cover changes during bootstrap. SSE IDs use the same format. The browser's `Last-Event-ID` takes precedence on reconnect.
  - The first event is `hello` with `{bootId, currentSeq, resume}`. Without a cursor, `resume` is `fresh`. With a valid cursor, `resume` is `replayed` and the hello ID stays at `replayFromSeq` until the client receives subsequent events. The process keeps an ordered suffix of up to 60 seconds and 32 MiB of serialized events. Live delivery follows replay without a subscription gap.
  - For an invalid or expired cursor or a different boot, `resume` is `resync`. A following `resync_required` event carries `{bootId, currentSeq, reason}` and a new cursor. A slow receiver that loses events gets the same signal on its open connection. Keep the rendered view during recovery, refresh visible runs and reconcile global state, and preserve newer live updates. Global sequence gaps alone do not imply missed events because read permissions filter delivery.
  - Streams strictly Studio-domain events (never private non-Studio mail), evaluating each subscriber's live `"read"` ACL on every emitted event so mid-stream Project removal or permission revocation immediately terminates event delivery for unauthorized Threads/Projects.
  ```json
  {
    "seq": 42,
    "kind": "run_updated",
    "threadId": "th-...",
    "projectId": "proj-...",
    "payload": { ... },
    "emittedAt": "2026-12-15T10:00:05Z"
  }
  ```
  Run lifecycle transitions emit `"kind": "run_updated"`. Live output checkpoints with non-empty `raw_frames` emit `"kind": "run_frames"` carrying `{ "runId", "turnId", "attemptId", "harness", "firstFrameSeq", "lastFrameSeq", "rawFrames" }` (`rawFrames[i]` corresponds to `frame_seq = firstFrameSeq + i`). Clients deduplicate by `(attemptId, frame_seq)` and request `GET /fed/v1/turns/{turn_id}/frames?attempt_id=<attemptId>&after_seq=<highestContiguousFrameSeq>`. A gap after sequence 5 keeps this cursor at 5 even when later frames have arrived. Discard delayed responses for superseded attempts.

---

## 8. Persistence Guarantees, Startup Recovery & Worker Supervision

- **Transactional isolation:** Server storage MUST execute writes inside serialized write transactions (for instance WAL mode with immediate write locks, foreign-key enforcement, and bounded busy timeout) so `/claim`, `/checkpoint`, `/cancel`, `/edit`, `admit_next_turn`, and `recover_lost_session` never interleave partial mutations.

```pseudocode
function reconcile_all_worker_policy_states(now: Timestamp):
    for each w in list_local_worker_resources():
        sync_worker_policy_state(w.address, now)

function clear_dead_managed_worker_claims(harness: string?, now: Timestamp):
    // Invoked on startup (for all managed harnesses) and immediately when supervisor waitpid observes a managed worker exit.
    target_leases = list_harness_worker_leases(harness_filter = harness)
    for each reg in target_leases:
        if not is_live_managed_worker_instance(reg.harness, reg.worker_instance_id):
            delete HarnessWorkerLease(reg.harness)
            for each (turn, att) where turn.current_attempt_id == att.id
                                   and att.worker_instance_id == reg.worker_instance_id
                                   and att.status == "claimed" and att.last_checkpoint_seq == 0:
                // Force immediate expiry transition for unstarted claimed attempts owned by the dead managed worker.
                att.lease_expires_at = now
            materialize_expired_state(scope = harness(reg.harness), now)

function recover_on_startup(now: Timestamp):
    purge_directory_contents(blobs_staging_root)       // Remove interrupted private blob staging artifacts (<blobs_root>/.staging)
    atomic_transaction:
        reconcile_all_worker_policy_states(now)        // Bump worker_policy_version if worker/site config changed while offline
        if site.workers.managed:
            clear_dead_managed_worker_claims(harness = null, now)
        materialize_expired_state(scope = ALL_CONVERSATIONS, now)
        // Reconcile ONLY active ThreadRuns whose linked Turn is terminal/missing OR whose pre-admission PendingRequest is terminal/missing.
        // MUST preserve active pre-admission ThreadRuns (turn_id == null) whose PendingRequest.status in {"held", "waiting"}.
        reconcile_orphaned_thread_runs(now)
        for each active Conversation c:
            admit_next_turn(c.address, now)
    start outbox delivery loop
    arm deadline timer for next min(Attempt.lease_expires_at, PendingRequest.expires_at, held_passive_expires_at) (if any)
```

- **Worker supervisor:** When `site.workers.managed = true`, deduplicates configured entries and discovered `*-chan` binaries by `harness` (rejecting duplicate configured `harness` entries at startup so at most one Worker Process per `harness` spawns on the site), restarts crashed workers with exponential backoff (`1s` to `30s`), immediately runs `clear_dead_managed_worker_claims(harness, now)` upon observing a managed worker exit (`waitpid`), requires `worker_token` (auto-generated and persisted at `<state_dir>/credentials/worker-token` on first startup when unset per [Section 2.1](#21-unified-listener-separation--request-authentication), and forwarded as `CHOBITS_WORKER_TOKEN` to managed workers), always exports the resolved absolute `CHOBITS_WORKSPACES_DIR` (default `<state_dir>/workspaces`), `CHOBITS_RUNTIME_DIR`, and `CHOBITS_PROXY_SOCKET`, and appends `<state_dir>` to `CHOBITS_SANDBOX_MASK_PATHS` when `bwrap` is enabled (workers re-bind `<turn_working_dir>` after `--tmpfs` whenever it lies under `<state_dir>`).

### 8.1 Filesystem & Runtime Directory Layout

Chobits separates persistent state, ephemeral runtime sockets, and configuration by lifecycle and `bubblewrap` isolation boundary:

| Role | CLI / Env / Config | User Default (XDG) | NixOS Default | Contents & Permissions |
|---|---|---|---|---|
| **Config** | `--config` / `CHOBITS_CONFIG_FILE` | `$XDG_CONFIG_HOME/chobits/config.json` | `/etc/chobits/config.json` | Non-secret site/worker JSON configuration (`deny_unknown_fields`). |
| **Persistent State** | `--state-dir` / `CHOBITS_STATE_DIR` / `site.state_dir` | `$XDG_DATA_HOME/chobits` | `/var/lib/chobits` | `site.db` (+ `-wal`/`-shm`), `blobs/` (with `blobs/.staging/` purged on startup when `storage.backend = "fs"`), `credentials/`, `workspaces/`, and worker `accounts/`. |
| **Credentials** | `<state_dir>/credentials/` | `<state_dir>/credentials/` | `/var/lib/chobits/credentials/` | Directory `0700`; contains `site-ml-dsa-44.key` (`0600`). |
| **Workspaces** | `CHOBITS_WORKSPACES_DIR` / `site.workspaces_dir` | `<state_dir>/workspaces` | `/var/lib/chobits/workspaces` | Per-thread/conversation working trees (`<workspaces_dir>/<slug>`, `0700`). |
| **Runtime** | `--runtime-dir` / `CHOBITS_RUNTIME_DIR` / `site.runtime_dir` | `$XDG_RUNTIME_DIR/chobits` (fallback `<state_dir>/run`) | `/run/chobits` | Ephemeral runtime artifacts and `proxy/` (`0750` or `2750` with proxy group) hosting `http.sock` (`0660`, default `CHOBITS_PROXY_SOCKET` / `site.http.proxy_socket`). |

- **Sandbox masking contract:** Under `workspace-write` and `read-only` tiers, `bubblewrap` masks `<state_dir>`, `<workspaces_dir>`, `/run/spire`, `/run/openbao`, `/run/chobits`, `<runtime_dir>` (or `<runtime_dir>/proxy` if `<runtime_dir>` is a broad root), and `proxy_socket`'s parent directory with `--tmpfs`, then re-binds only the active `<turn_working_dir>` last. Masking MUST never mount `--tmpfs` over broad shared roots (`/`, `/run`, `/run/user`, `/tmp`, `/home`, `/var`, `$HOME`, `$XDG_RUNTIME_DIR`, `$XDG_STATE_HOME`, `$XDG_DATA_HOME`, `$XDG_CONFIG_HOME`).
- **Config key cleanup:** Legacy `site.federation.{workspaces_dir,worker_token}`, `federation.{workspaces_dir,worker_token}`, `site.workers.token`, and server fallbacks to `worker.{state_dir,workspaces_dir}` are not supported; `worker.{state_dir,workspaces_dir,token}` remain solely for standalone worker processes.

---

## 9. HTTP Endpoints & Server Conformance Checklist

### 9.1 Peer mTLS Listener

| Method & Path | Purpose |
|---|---|
| `GET /fed/v1/health`, `GET /fed/v1/site` | Site readiness & directory card (`SiteDirectoryEntry`). |
| `POST /fed/v1/peer/pair` | Receive `SignedPeerPair` request (mTLS SVID SAN + PoP signature). |
| `POST /fed/v1/peer/pair/ack` | Receive `SignedPeerPairAck` & pin peer key (`1:1` site pinning). |
| `POST /fed/v1/inbox` | Deliver ML-DSA-44-signed `PeerInboxPayload` (verified SPIFFE peer). |
| `GET /fed/v1/peer/blobs/{sha256}` | Stream attachment `> 256 KiB` (`64 KiB` chunks; scoped strictly to blobs addressed to `peer_site`). |
| `POST /fed/v1/peer/control` | Apply ML-DSA-44-signed `SignedPeerControl` (`edit` / `withdraw` under `"chobits/control/v2"`). |
| `POST /fed/v1/peer/receipt` | Apply asynchronous `SignedReceipt`. |
| `POST /fed/v1/peer/agents/spawn` | Spawn an Agent Account (`<name>@<site>~<uuidv4>`) on a local Worker Resource for an authorized remote human. |
| `PATCH /fed/v1/peer/agents/{address}` | Remote-proxy agent profile update (`display_name`, `<name>`, `model`, `sandbox_mode`, etc.) for authorized remote creator/owner. |
| `POST /fed/v1/peer/agents/{address}/{archive,unarchive}` | Remote-proxy agent archival/unarchival for authorized remote creator/owner. |
| `DELETE /fed/v1/peer/agents/{address}` | Remote-proxy agent deletion & teardown for authorized remote creator/owner. |

### 9.2 Local Listener

| Group | Exact Paths |
|---|---|
| **Discovery & Directory** | `GET /fed/v1/health`, `GET /fed/v1/site`, `GET /fed/v1/discover`, `GET /fed/v1/directory/sites`, `POST /fed/v1/directory/publish`, `GET/POST /fed/v1/directory/resources`, `POST /fed/v1/directory/sync`, `GET /fed/v1/peers/{site_id}/health` |
| **Users & Peering** | `POST /fed/v1/users/map`, `POST /fed/v1/users/{address}/{archive,unarchive}`, `DELETE /fed/v1/users/{address}`, `GET/POST /fed/v1/peers/requests`, `POST /fed/v1/peers/requests/{request_id}/decision`, `POST /fed/v1/peers/pair` |
| **Mail & Blobs** | `POST /fed/v1/messages`, `GET /fed/v1/messages/{message_id}`, `POST /fed/v1/blobs`, `GET /fed/v1/blobs/{sha256}`, `POST /fed/v1/requests/{request_id}/{edit,withdraw}`, `POST /fed/v1/requests/remote-control` |
| **Mail Gate & Shares** | `GET/POST /fed/v1/gate/holds`, `POST /fed/v1/gate/holds/{hold_id}/decision`, `POST /fed/v1/gate/inbound-policy`, `GET/PATCH /fed/v1/gate/policy`, `POST /fed/v1/studio/holds/{hold_id}/decision`, `GET/POST /fed/v1/resources/shares`, `PUT /fed/v1/resources/shares/policy`, `DELETE /fed/v1/resources/shares/{share_id}`, `GET /fed/v1/me/approval-history` |
| **Worker & Turns** | `POST /fed/v1/worker/claim`, `POST /fed/v1/worker/attempts/{attempt_id}/checkpoint`, `POST /fed/v1/turns/{turn_id}/{reconcile,steer,cancel}`, `GET /fed/v1/turns/{turn_id}/frames`, `GET /fed/v1/turns/{turn_id}/activities`, `GET /fed/v1/local/workers` |
| **Conversations** | `GET /fed/v1/conversations/{address}/{mailbox,turns}` |
| **Studio Personal & Dashboard** | `GET /fed/v1/studio/bootstrap`, `GET /fed/v1/studio/events`, `PATCH /fed/v1/me/preferences`, `GET /fed/v1/inbox/dashboard`, `POST /fed/v1/inbox/read-all`, `POST /fed/v1/inbox/mentions/handle-all`, `PUT/DELETE /fed/v1/me/pinned-threads/{thread_id}`, `PUT/DELETE /fed/v1/me/archived-threads/{thread_id}`, `POST/PUT/DELETE /fed/v1/me/thread-drafts*` |
| **Projects & Wikis** | `GET/POST /fed/v1/projects`, `GET/PATCH/DELETE /fed/v1/projects/{project_id}`, `GET/POST /fed/v1/projects/{project_id}/members`, `PATCH/DELETE /fed/v1/projects/{project_id}/members/{addr}`, `GET/POST /fed/v1/projects/{project_id}/wiki`, `GET/PUT/DELETE /fed/v1/projects/{project_id}/wiki/{slug}`, `GET /fed/v1/wikis` |
| **Threads, Agents & Workspaces** | `GET/POST /fed/v1/threads`, `GET/PATCH /fed/v1/threads/{thread_id}`, `PUT/DELETE /fed/v1/threads/{thread_id}/pin`, `POST /fed/v1/threads/{thread_id}/posts`, `POST /fed/v1/threads/{thread_id}/read`, `POST /fed/v1/threads/{thread_id}/posts/{seq}/mention-handled`, `PUT /fed/v1/threads/{thread_id}/summary-agent`, `PUT /fed/v1/threads/{thread_id}/summary`, `POST /fed/v1/threads/{thread_id}/summary/refresh`, `PUT/DELETE /fed/v1/threads/{thread_id}/participants/{addr}`, `GET /fed/v1/studio/workers`, `POST /fed/v1/studio/agents`, `PATCH /fed/v1/studio/agents/{addr}`, `DELETE /fed/v1/studio/agents/{addr}`, `POST /fed/v1/studio/agents/{addr}/{archive,unarchive}`, `POST /fed/v1/threads/{thread_id}/runs/{run_id}/{steer,cancel,reconcile}`, `GET /fed/v1/threads/{thread_id}/files`, `GET/PUT/DELETE /fed/v1/threads/{thread_id}/files/{*path}`, `POST /fed/v1/threads/{thread_id}/folders`, `POST /fed/v1/threads/{thread_id}/files-rename`, `GET /fed/v1/threads/{thread_id}/git/status` |

- **Route-level RBAC baseline:** `/fed/v1/peers/*` and `/fed/v1/directory/{publish,resources,sync}` require `site_admin`; `/fed/v1/local/workers` requires `site_admin` or `worker_owner` (while `/fed/v1/studio/workers` is read-only for authenticated humans); `/fed/v1/gate/*` policy routes require resource owner/`creator_address`/`worker_owner`/`site_admin`, and hold decisions enforce `is_authorized_hold_approver`; `/fed/v1/users/map` requires reverse-proxy `("x-auth-issuer", "x-auth-subject")` headers on the proxy Unix socket.

### 9.3 Server Conformance Checklist

- [ ] **Authentication, identity & HTTP boundary:** Every site requires non-empty `configured_worker_token` at startup, isolates human/Studio routes onto the reverse-proxy Unix socket (`proxy_socket`) and worker/`agent_token` routes onto the loopback TCP listener (`listen_addr`, rejecting `x-auth-*`), leaves strictly `GET /fed/v1/health` and `GET /fed/v1/site` unauthenticated, binds `POST /fed/v1/users/map` strictly to proxy-verified `("x-auth-issuer", "x-auth-subject")`, returns `401` with `details.code == "unmapped_user"` for unmapped proxy users, rejects `x-chobits-actor` (`400`), and restricts `ClaimedTurn.agent_token` strictly to read-only gate-filtered participant/summary-agent Thread `GET`, local-cache `/discover`, and `/blobs/{sha256}` while `lease_expires_at > now`; deterministic UUIDv8 applies strictly to site singletons (`site_uuid`, `deleted@<site>~<deleted_uuid>`) and random UUIDv4 applies to mapped humans and spawned agents; `(<site>, <id>)`, `worker_address`, `harness`, and `workspace_id` are immutable after spawn (`<name>` rename cascades atomically); `harness_binding.harness` is the sole authoritative `/claim` routing key; explicit `DELETE` performs full teardown (including `conv-<site>-<workspace_id>` deletion and `Thread.summary_agent` clearing), whereas `"session_lost"` inserts `new_agent` (inheriting `workspace_id`, policy versions, policies, shares, memberships, active runs) before rekeying and retiring `old_addr`.
- [ ] **Server-authoritative execution metadata:** `authorize_execution_metadata` strips caller-supplied `permission`, `sandbox_mode`, `studio_*`, `wake_link`, `invoked_by`, and `sponsored_by`, rejects unauthorized upward permission escalation (`403` local / `"rejected"` peer) and conflicting hints (`400`), records immutable 8-field `PermissionAuthorization` provenance (`requested_override`, `authorized_perm`, `gate_approved`, `escalation_authorized`, `requester`, `authorized_at`, `agent_policy_version`, `worker_policy_version`), bumps monotonic policy versions on agent edits and runtime/startup worker/site config changes (`WorkerPolicyState`), and runs `revalidate_turn_execution_metadata` at both Turn admission and `/claim` (clock-skew-immune version checks, clamping `gate_approved` holds to `authorized_perm`, cancelling `ParticipantEvicted` Studio Turns cleanly).
- [ ] **Cryptography, Peering, Mail & Gate invariants:** ML-DSA-44 signatures (`Sign`/`Verify`, `32`-byte seed, `1312`-byte key, `2420`-byte sig) over full **RFC 8785 (JCS)** `canonical_bytes` (with RFC 7493 safe integer bounds and verbatim signed JSON storage) cover envelopes, receipts, `SignedPeerControl` (`"chobits/control/v2"`), and `SignedPeerPair`/`SignedPeerPairAck` (`"chobits/pair/v2"` on `/fed/v1/peer/pair*`); 1:1 `site_id` key pinning + outbound SVID SAN pinning reject key substitution and unsigned directory overwrites; `/discover` enforces 30s single-flight cooldown (disabled for `agent_token`); `evaluate_inbound_access` blocks cross-site `invoked_by`, intersects `worker_res.agent_policy`, removes `mesh` empty-list shortcuts, and scopes shares to active grantors/grantees/resources; hold states enforce all transitions (`pending -> released | rejected | invalidated` and `released -> invalidated`), verify `authorized_content_hash`, warn on `unapproved_ancestor_holds` and `rejected_ancestor_holds` (`409`), and atomically approve causal ancestors oldest-first; every local or signed remote edit re-evaluates authorization, propagates replacement hold metadata, and returns requests requiring approval to `'held'`.
- [ ] **Admission, fencing, cancellation, JIT expiry & Studio RBAC:** At most one active turn per conversation; `is_eligible_correspondence` and admission-time `select_and_consume_thread_context` exclude unapproved/rejected/invalidated/withdrawn/expired/retracted items, enforce full inbound ACL + lazy context holds on unseen Studio posts (bounded to `<= 50` posts / `<= 64 KiB` with `omitted_thread_context_count`), and advance cursors contiguously; `ThreadParticipant`s and `summary_agent` are strictly local Active accounts, `Thread.status == "closed"` blocks new posts and wakes, per-wake causal `hop_depth` enforces `max_agent_hop_depth`, unassigned Threads are creator+participant private, `GET /threads/{id}/git/status` runs non-executing `git`, and Studio SSE emits `hello` + live per-subscriber `"read"` filtered events; `/claim` enforces persistent `HarnessWorkerLease` (`worker_instance_id`), monotonic lease extension, disconnect abort, and 10-field `ClaimedTurn`; JIT `materialize_expired_state` caps `MAX_UNSTARTED_REQUEUES = 5`, rolls back unstarted passive context (with `wake_attempted` spin-loop guard), expires pending requests and passive holds, and arms the idle-zero-query deadline timer across all deadlines; `cancel_turn` finalizes `queued | reconciling -> cancelled` immediately, protects `internal_force` from HTTP wire, and suppresses Studio `result` envelopes.
- [ ] **Harness-agnostic checkpointing, blobs & workspace containment:** Unified `/checkpoint` enforces `4 MiB` body cap, `turn.current_attempt_id`, and sole-owner `HarnessWorkerLease` (`worker_instance_id`), permits sole-owner `expired_reconciling -> running` self-healing and terminal commits, enforces 1:1 `session_id` immutability, stores opaque UTF-8 `TurnFrame.raw_json` without JSON validation, replays duplicate data checkpoints and terminal commits idempotently via `last_checkpoint_hash`, stages `chobits-file://` files privately outside `CommittedBlobs` (skipping Markdown code blocks/spans, non-fatal on invalid LLM tokens, always cleaning unpromoted staging in `finally`), forbids `chobits-file://` on human `/messages`, scopes `GET /fed/v1/peer/blobs/{sha256}` strictly to `peer_site`, enforces descriptor-relative `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)` containment on all workspace reads, writes, deletes, and renames, forbids host-path auto-import/bind-mounting/symlinking outside `<workspaces_dir>/<slug>`, initializes repository-backed Thread workspaces cleanly via validated remote URLs in non-executing Git mode outside DB write locks with self-contained `.git` (`--dissociate`) while restricting standalone external files/patches to `CommittedBlobs` (`POST /fed/v1/blobs`), and supports conditional `If-Match` / `expected_version` optimistic concurrency (`409 Conflict`) on `PUT /threads/{id}/files/{*path}`.
