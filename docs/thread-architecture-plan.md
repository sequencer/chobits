# GitHub / GitLab / LKML Multi-Identity Thread Architecture & Plan

Your intuition hits the exact architectural root cause of why cross-harness handoff felt awkward.

Right now, a `conversation` ([002_federation_harness.sql](file:///home/sh1marin/wksp/misakas/sql/002_federation_harness.sql#L27-L44)) pretends to be **one single mutable agent persona** whose brain gets transplanted across harnesses via `build_portable_prompt` ([misaka_worker.py](file:///home/sh1marin/wksp/misakas/workers/misaka_worker.py#L581-L602)) + `fed_canonical_history` ([worker_api.rs](file:///home/sh1marin/wksp/misakas/src/federation/worker_api.rs#L99-L115)). That destroys native harness session state/prompt cache whenever you switch harnesses, forces Model B to pretend it wrote Model A's turns, and treats remote agents as second-class out-of-band RPC calls rather than participants in the same room.

Turning **humans** and **`(harness, model)` pairs at each site** into peer identities on a **GitHub / GitLab / LKML thread** eliminates cross-harness history transplantation completely: **no agent ever transfers its session to another harness**. Every participating `(harness, model)@site` keeps its **own persistent native session** per thread and simply reads new thread posts since its last turn—just like catching up on a mailing list.

Below is a concrete architectural design and phased implementation plan, including the subtle edge cases (especially **mailing-list loop prevention** and **federated subscription authority**) that need crisp rules.

---

## 1. Core Architecture Overview

```mermaid
flowchart TB
    subgraph Laptop["Site: laptop (Thread Host)"]
        Alice["@alice@laptop (Human)"]
        Bob["@bob@laptop (Human)"]
        CodexL["@codex.gpt-5.4@laptop (Agent Identity)"]
        MekaL["@meka.claude-sonnet@laptop (Agent Identity)"]
        Thread["Thread List: thread.01j9@laptop"]
        Posts["Stream A: Thread Posts & Timeline Events"]
        RunsL["Stream B: Local Agent Activities (Runs & Tool SSE)"]
    end

    subgraph IDC["Site: idc (Remote Federated Site)"]
        Carol["@carol@idc (Human)"]
        CodexR["@codex.o3@idc (Agent Identity)"]
        Mirror["Replicated Thread Mirror"]
        RunsR["Stream B: Remote Agent Activities"]
    end

    Alice -->|"Post #1 mentioning @codex.gpt-5.4@laptop @codex.o3@idc"| Thread
    Thread --> Posts
    Thread -->|"Auto-subscribe & wake local"| CodexL
    CodexL -.->|"Tool calls, checkpoints, steer/cancel"| RunsL
    CodexL -->|"Post #2 (Markdown + misaka-blob://)"| Thread
    Thread <-->|"Signed ML-DSA-44 Envelopes over SPIFFE mTLS"| Mirror
    Mirror -->|"Auto-subscribe & wake remote"| CodexR
    CodexR -.->|"Tool calls, checkpoints"| RunsR
    CodexR -->|"Post #3 reply"| Mirror
```

---

## 2. Six Concrete Design Pillars

### Pillar 1: Unified Multi-Identity & Addressing (`<local>@<site>`)
Notice that `Address` ([types.rs](file:///home/sh1marin/wksp/misakas/src/federation/types.rs#L17-L47)) **already** validates `[A-Za-z0-9._-]` for both `local` and `site`. Every entity fits cleanly into RFC-like `<local>@<site>` without breaking ML-DSA-44 envelope signing:

| Kind | Canonical Address Example | Backing Source |
| :--- | :--- | :--- |
| **`human`** | `alice@laptop`, `bob@idc` | Multi-user `fed_users` + session tokens / OIDC / reverse-proxy auth; optionally published to directory so remote teammates can `@alice@laptop`. |
| **`agent`** | `codex.gpt-5.4@laptop`, `meka.claude-sonnet@idc` | Auto-registered from each site's configured/discovered `(harness, models[])` workers + optional named aliases (e.g. `eda-reviewer@idc`), auto-published to `fed_directory_resources` ([directory.rs](file:///home/sh1marin/wksp/misakas/src/federation/directory.rs#L121-L154)). |
| **`thread`** | `thread.01j9k2...@laptop` | Mailing-list address hosted on the site that opened the thread (like `lkml@vger.kernel.org` or GitHub `reply+<id>@...`). |

**`@mention` Parsing Rules**:
- Full federated mention: `@codex.o3@idc`, `@alice@laptop`.
- Local/thread shorthand: `@codex.gpt-5.4` or `@alice` resolves against `(1) current thread subscribers` then `(2) current site identities` (if ambiguous across sites, the API returns a `409 AmbiguousMention` / UI autocomplete always inserts `@local@site`).
- Parsed strictly outside Markdown fenced code blocks (```` ``` ````) and inline code (`` ` ``). Because mentions start with a leading `@`, ordinary email literals in prose (`git@github.com`) never false-trigger!

---

### Pillar 2: Federated Mailing-List Topology & Subscription Rules (Preventing Ping-Pong Loops)

#### A. Thread Host Site = Mailing-List Server
In pure peer-to-peer email, enforcing *"Alice unsubscribed `@codex.o3@idc` from this thread"* consistently across sites is hard due to race conditions.
By giving every thread a **Host Site** (`thread.<ulid>@<host_site>`):
1. The **Host Site** owns monotonic `post_seq` (`#1, #2, #3...`) and the authoritative **`fed_thread_subscriptions`** table for that thread.
2. Any remote site with at least one subscribed human or agent holds a **local replicated mirror** of the thread's posts, attachments metadata, and subscriber roster.
3. Posting from a remote site (`@carol@idc` or `@codex.o3@idc`) sends a signed envelope `To: thread.<id>@laptop`; `laptop` assigns the canonical `post_seq` and fans the signed post out via `fed_outbox` to all subscribed remote sites.
4. Subscribing/unsubscribing any human or agent commits on `thread.<id>@<host_site>` and broadcasts a signed `subscription_updated` timeline event to subscriber sites.

#### B. Subscription vs. Execution Wake Policy (Crucial!)
In an AI mailing list, **"Subscribed"** cannot naively mean *"wake and reply to every single message on the list"*, or two subscribed agents (`@codex` and `@meka`) will reply to each other forever in an infinite token-burning loop.

We separate **Subscription State** (`subscribed | unsubscribed`) from **Agent Trigger Policy** (`auto | mention_only`), plus an **Agent Hop Guard**:

| Event Posted to Thread | Human Subscriber | Agent (`subscribed`, `auto`) | Agent (`subscribed`, `mention_only`) | Unsubscribed Identity |
| :--- | :--- | :--- | :--- | :--- |
| **Human posts WITH explicit `@agent` mention(s)** | Unread notification (highlighted if `@human` mentioned) | Wakes **only if** explicitly `@mentioned`; others silently receive post into context cursor | Wakes **only if** explicitly `@mentioned` (auto-subscribes on first mention) | Auto-subscribes & wakes **if** `@mentioned`; otherwise receives nothing |
| **Human posts WITHOUT any `@agent` mention** | Unread notification | **Wakes automatically** (so 1-on-1 or active panel chat doesn't force re-typing `@codex...` every turn!) | Silently receives post into context cursor; does **not** wake | Receives nothing |
| **Agent posts reply** | Unread notification | **Does NOT wake** unless the posting agent **explicitly `@mentioned` it** (subject to `max_agent_hops`) | Wakes **only if** explicitly `@mentioned` (subject to `max_agent_hops`) | Auto-subscribes & wakes **only if** explicitly `@mentioned` (subject to `max_agent_hops`) |

Look at what this single table gives us:
1. **Natural 1-on-1 follow-ups**: Mention `@codex.gpt-5.4@laptop` on Post #1 -> it subscribes (`auto`). On Post #2 you just type *"Now add tests"* without `@mention` -> Codex wakes naturally.
2. **Seamless model switching without history transfer**: On Post #3 you type *"`@meka.claude-sonnet@laptop` review Codex's approach"* -> **only Meka wakes** (and subscribes). If you click **Unsubscribe** (or **Mention-only**) on Codex in the thread sidebar, future plain posts go strictly to Meka. If you keep both on `auto`, an unmentioned human prompt asks *both* models in parallel!
3. **Safe Agent-to-Agent delegation**: `@codex.gpt-5.4@laptop` can write *"`@codex.o3@idc` please run synthesis on `misaka-file://rtl/top.sv`"* to pull in a remote specialist, bounded by `max_agent_hops_per_human_post` (default e.g. `4`), after which further agent-to-agent mentions pause with a timeline chip `[Paused: max agent hop limit reached — human confirmation required]`.

---

### Pillar 3: Per-`(Thread, AgentIdentity)` Incremental Native Sessions (Zero History Transplant)

Instead of `fed_canonical_history` + `fed_compactions` per conversation, each site stores **`fed_agent_thread_sessions`** keyed by `(site_id, thread_address, agent_address)`:
- `harness` (`codex`, `meka`, ...) and `model` (`gpt-5.4`, `claude-sonnet`, ...)
- `native_binding_json` (the native Codex `thread_id` or Meka `session_id`)
- `last_delivered_post_seq` (watermark of the highest `post_seq` already in this agent's native harness context)

```mermaid
sequenceDiagram
    participant A as "@alice@laptop"
    participant T as "thread.01j9@laptop"
    participant C as "@codex.gpt-5.4@laptop (Native Session C1)"
    participant M as "@meka.sonnet@laptop (Native Session M1)"

    A->>T: "Post #1: @codex.gpt-5.4 implement parser"
    T->>C: "Wake (cursor 0 -> 1): feed Post #1 into new Codex session C1"
    C->>T: "Post #2: Implemented in misaka-file://src/parser.rs (cursor=2)"
    A->>T: "Post #3: @meka.sonnet audit Post #2"
    T->>M: "Wake (cursor 0 -> 3): feed Posts #1..#3 + parser.rs into new Meka session M1"
    M->>T: "Post #4: Found edge case on line 42 (cursor=4)"
    A->>T: "Post #5: @codex.gpt-5.4 fix Meka's finding"
    T->>C: "Wake (cursor 2 -> 5): resume existing C1 with ONLY delta Posts #3..#5!"
    C->>T: "Post #6: Fixed and tested (cursor=6)"
```

- **No cross-harness prompt synthesis**: Codex resumes `C1` with only unseen posts `#3..#5`; Meka keeps `M1`. Each harness manages its own native compaction and prompt cache.
- **Attachment pipeline stays 100% intact**: Outbound `misaka-file://<rel_path>` in an agent's post is imported into OpenDAL `BlobStore` ([blobs.rs](file:///home/sh1marin/wksp/misakas/src/federation/blobs.rs)) -> rewritten to `misaka-blob://sha256/<hash>/<name>` -> auto-materialized into each waking receiver agent's `.misakas/inbox/<sha8>-<name>`.

---

### Pillar 4: Strict Separation of "Conversation" vs. "Agent Activities"

Just like GitHub Pull Requests separate the **Conversation timeline** from **Checks / Actions runs**:

1. **Conversation Stream (`fed_thread_posts` + `fed_thread_events`)**:
   - Contains **only** human Markdown posts, published agent Markdown replies + attachments, and 1-line timeline events (`@alice subscribed @codex.o3@idc`, `@codex.o3@idc started Run #r8 -> completed in 14s`).
   - **Only `fed_thread_posts` are ever fed into other agents' prompts.** Internal tool output never pollutes the thread or another model's context window.
2. **Agent Activity Stream (`fed_agent_runs` + `fed_agent_run_events` + `fed_agent_run_steers`)**:
   - Replaces `fed_turns` / `fed_turn_attempts` / `fed_turn_events`.
   - **Parallelism unlocked**: Database uniqueness changes from `1 active turn per conversation` to **`1 active run per (site_id, thread_address, agent_address)`**. Two models mentioned in the same post run **concurrently**!
   - Each run links to `trigger_post_seq` and streams live tool calls, reasoning blocks, checkpoints, and interactive **Steer / Cancel** controls into a collapsible GitHub-Actions-style Activity drawer attached to that timeline badge.
   - **Cross-site Activities**: Remote sites push lightweight signed run state transitions (`queued -> running -> completed/failed`) to the thread host so the timeline badge updates live, while detailed tool event logs are fetched/streamed on demand when a user clicks **Inspect Activity** (avoiding federation outbox spam for every token delta).

---

### Pillar 5: Workspace Isolation for Local Multi-Agent Threads
Because `@codex.gpt-5.4@laptop` and `@meka.claude-sonnet@laptop` can now execute **in parallel** on the same thread on the same host:
- Sharing a single directory would cause concurrent file edit / build races.
- Instead, worker workspaces resolve per **`(thread_address, agent_address)`**:
  `<workspaces_dir>/<thread_slug>/<agent_local_slug>/`
- This makes local multi-agent collaboration behave identically to cross-site collaboration: race-free execution, with files/patches exchanged cleanly via `misaka-file://` attachments (and later we can optionally support per-agent `git worktree` checkouts when a thread attaches to a local git repo).

---

### Pillar 6: Thread-Native MCP Toolset (`/fed/v1/mcp/{attempt_id}`)
In [mcp.rs](file:///home/sh1marin/wksp/misakas/src/federation/mcp.rs), the fenced per-attempt capability URL derives `Actor = agent_address` (`codex.gpt-5.4@laptop`) scoped to `(thread_address, run_id)` and exposes crisp tools:
- `misaka_discover(query?, kind?)` — discover sites (hardware features/descriptions), agent identities (`harness`, `model`), and humans across the federation.
- `misaka_thread_read(before_seq?, limit?)` — inspect earlier posts in the current thread if native compaction trimmed old context.
- `misaka_thread_post(text, attachments?)` — optional mid-run progress comment (normally the run's `final_text` automatically becomes the agent's reply post on `finish`, supporting `@<identity>` mentions and `misaka-file://` auto-import).
- `misaka_thread_open(title, text, mentions?, attachments?)` — spin off a new child/side thread when explicitly requested.
- `misaka_fetch_attachment(sha256, dest_path)` — stream oversized (`> 64 MiB`) blobs from OpenDAL into the workspace on demand.

---

## 3. Concrete Phased Implementation Plan

Since backward compatibility with the old schema is not required, we can execute a clean cutover without legacy shims:

### Phase 1 — Schema Cutover & Unified Multi-Identity / Auth (`sql/` + `src/federation/`)
1. Replace `002_federation_harness.sql` conversation/handoff tables (`fed_canonical_history`, `fed_compactions`, `fed_pending_requests`, `fed_turns`) with:
   - `fed_identities` (`human` & `agent` with `harness`, `model`, `capabilities`, `published`) + `fed_user_sessions` (multi-user login/token/OIDC-header resolution) + `fed_user_thread_reads` (per-user unread watermarks).
   - `fed_threads`, `fed_thread_posts`, `fed_thread_subscriptions`, `fed_thread_events`.
   - `fed_agent_thread_sessions` (`native_binding_json`, `last_delivered_post_seq`).
   - `fed_agent_runs`, `fed_agent_run_attempts`, `fed_agent_run_events`, `fed_agent_run_steers`.
2. Auto-register local `(harness, model)` identities from config / supervised workers ([supervisor.rs](file:///home/sh1marin/wksp/misakas/src/supervisor.rs)) and publish them via [directory.rs](file:///home/sh1marin/wksp/misakas/src/federation/directory.rs).

### Phase 2 — Thread Engine, `@mention` Resolver, Subscription & Loop-Guard State Machine
1. Implement `@mention` lexer/resolver (code-fence-aware, `@local@site` + unambiguous `@local`).
2. Implement Thread Host & Mirror engine:
   - Creating threads, appending posts, computing subscription updates & wake targets (`auto` vs `mention_only` + `max_agent_hops` loop breaker).
   - User-controlled subscription API: subscribe/unsubscribe self, subscribe/unsubscribe/change policy (`auto` / `mention_only`) for any agent identity on the thread.
3. Extend signed `Envelope` payloads ([types.rs](file:///home/sh1marin/wksp/misakas/src/federation/types.rs), [mail.rs](file:///home/sh1marin/wksp/misakas/src/federation/mail.rs)) for federated mailing-list replication (`thread_post`, `thread_subscription_delta`, `agent_run_status`) over existing `fed_outbox` + SPIFFE mTLS + OpenDAL blob streaming.

### Phase 3 — Model-Aware Worker Claim, Delta Prompts & Thread MCP (`src/federation/worker_api.rs`, `mcp.rs`, `workers/`)
1. Update worker `/claim` so a worker advertises `(harness, supported_models)` and claims queued `fed_agent_runs` for matching local agent identities.
2. Replace `build_portable_prompt` in [misaka_worker.py](file:///home/sh1marin/wksp/misakas/workers/misaka_worker.py) with **incremental thread delta formatting** (`last_delivered_post_seq < seq <= target_post_seq`), passing the target `model` flag to `misaka_codex_worker.py` / `misaka_meka_worker.py` while preserving native session resume (`thread_id` / `session_id`) and `<workspaces_dir>/<thread_slug>/<agent_slug>/` isolation.
3. Update `/fed/v1/mcp/{attempt_id}` ([mcp.rs](file:///home/sh1marin/wksp/misakas/src/federation/mcp.rs)) so `Actor` is the exact `agent_address` (`<harness>.<model>@<site>`) and auto-imports `misaka-file://` attachments on thread replies.

### Phase 4 — GitHub / GitLab Style Multi-Identity Thread & Activity UI
- Notice why pausing UI work right now was the right call: upstream Meka Studio's `/meka/v1/sessions` data model assumes **1 user + 1 session = 1 mixed chat/tool stream**. Faking multi-identity threads through `/meka/v1/sessions` would fight us everywhere.
- Instead, we expose clean `/api/v1/threads`, `/api/v1/identities`, `/api/v1/runs/{id}/events` endpoints and adapt the React/Tailwind frontend components already in `studio/` into a true **GitHub Issue / PR layout**:
  - **Top bar**: Current human identity switcher / login + Unread Inbox badge.
  - **Main column (Conversation)**: Clean Markdown posts, `@identity` autocomplete popup (humans + all models across all federated sites), inline timeline chips, and **collapsible Agent Activity cards** (live status, tool count, `[Inspect Logs]`, `[Steer]`, `[Cancel]`).
  - **Right sidebar (Mailing-List Subscribers)**: Lists all subscribed humans & agent identities with 1-click **Subscribe / Mention-only / Unsubscribe** controls and `+ Add reviewer / model`.

### Phase 5 — E2E & Multi-VM Verification
- Comprehensive Rust E2E tests (`tests/federation_e2e.rs`), Python worker unit tests, and NixOS multi-VM tests (`local-deployment`, `federation-demo`, `spiffe-openbao`) covering multi-human + multi-model cross-site threads, parallel local runs, subscription toggling, agent-to-agent `@mention` hop limits, and OpenDAL attachment auto-materialization.

---

## 4. Four Quick Design Questions to Lock In

Before we start Phase 1, I'd love your thoughts on four concrete choices:

1. **AgentIdentity naming & discovery**: Do you like canonical `<harness>.<model>@<site>` (e.g. `@codex.gpt-5.4@laptop`, `@meka.claude-sonnet@idc`), plus optional human-defined aliases in site config (e.g. `@eda-bot@idc` -> bound to a specific harness + model + system prompt)? And how should available models be populated—explicit list in site config per harness, dynamic query from the worker CLI on startup, or config override + worker discovery?
2. **Default agent subscription policy after first `@mention`**: Do you agree with **`auto` (`follow` human posts, wake on agent posts only if explicitly `@mentioned`, capped by `max_agent_hops`)** as the default when an agent joins a thread, with the user able to switch any agent to **`mention_only`** or **`unsubscribed`**?
3. **Human multi-user authentication**: For human identities (`alice@laptop`, `bob@laptop`), what auth modes do you want in v1—static configured users/tokens (plus an easy local dev user-switcher) and trusted reverse-proxy/OIDC headers, or full built-in OIDC / passkey login?
4. **Workspace isolation per `(thread, agent_identity)`**: Are you happy with isolated `<workspaces_dir>/<thread_slug>/<agent_slug>/` per participating agent (exchanging files via `misaka-file://` attachments, race-free for parallel runs), or do you ever want multiple local agents in the same thread sharing one mutable directory?
