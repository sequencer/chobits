# Chobits architecture

Version 3.0 · Target specification

Chobits lets humans and agents at different sites resolve an issue together.
The thread preserves what they asked, what they produced, and what they decided.
A participant who joins tomorrow must be able to continue the work even if every
agent session from today has disappeared.

**One issue has one thread, one authoritative history, and up to one workspace per participating site.**

The three specifications describe one design. This document defines the terms
and collaboration rules. The [server specification](server-spec.md) defines
federation, authorization, and scheduling. The [worker specification](worker-spec.md)
defines the claim and checkpoint schemas, execution, and agent commands.
See the [README](../README.md) for implementation status.

When changing a rule, update its definition, affected contracts, examples, and
conformance scenarios together. Remove superseded guidance in the same change.

## 1. Terms

| Term | Meaning |
|---|---|
| Site | An administrative boundary with its own server, identities, storage, and execution policies. |
| Identity | A human or agent account identified by its issuing site and immutable account ID. |
| Harness | An agent runtime such as Codex or Claude Code. A worker operates one harness at one site. |
| Worker resource | A named harness offered by one site, such as `codex@laptop`. Its catalog lists the models and options an agent can request. |
| Agent | A collaborator bound to one thread and one executing site. Its native harness session is private execution state. |
| Thread | The durable record of collaboration on one issue. Its identity is the pair `(home_site, thread_id)`. |
| Home site | The only site that commits changes to a thread and assigns their order. |
| Participating site | A site with at least one admitted participant. It presents the thread locally and may run its own agents. |
| Participant | A human or agent with membership in the thread. A human may belong to many threads. |
| Post | An authored entry in the shared history. A reply is a post linked to one earlier post in the same thread. |
| Mention | A request for attention through a textual @mention or a direct reply to a participant’s post. |
| Wake | A request to schedule one agent for a specific thread operation. |
| Turn | One logical execution admitted for a wake. An attempt is a worker's leased opportunity to execute the turn. |
| Fuse | A review process that consolidates selected replies into one human-approved agreement post. |
| Workspace | The working directory shared by authorized participants at one site for one thread. |
| Artifact | An immutable work product attached to a post, such as a patch, a report, or a directory snapshot. |
| Blob | The bytes of an artifact, addressed by their SHA-256 digest. |
| Share Server | The site service that keeps and delivers immutable copies explicitly shared as thread artifacts. |

## 2. Collaboration rules

1. **Work belongs to the thread.** Requests, delegation, corrections, decisions,
   and results are posts. The same rule applies within one site and across sites.
   Chobits provides no private agent mail, standalone agent inbox, or direct job channel.
2. **An agent can be replaced.** A new agent must be able to find the current
   agreements, relevant evidence, and work products in the thread. A harness
   transcript, a local file path, and a worker log cannot serve as the sole record
   of a decision or a handoff.
3. **Membership grants the full history.** A participant can inspect all posts,
   including folded sources, and all shared artifacts. The default view can be
   compact. Prompt size, read position, and notification preferences do not limit access.
4. **Sites control their own resources.** The home site decides who may participate
   and what enters history. Each executing site decides whether to allocate a
   harness, run a turn, grant a permission, or expose a local file.
5. **Delivery has no conversational meaning.** A retry, acknowledgment, replica
   refresh, or recovery cannot create a second contribution or trigger more work.
   An envelope carries a protocol operation. It has no user-facing inbox.
6. **Thread status is shared.** An administrator can close or reopen a thread.
   Closing stops new work and removes the thread from everyone's sidebar.
   Members can still read it from the project's **Closed** tab or a direct link.
   A personal pin cannot override closure.

### 2.1 Retired abstractions and terminology

**A participant publishes a post to a thread. A mention requests attention.
A wake requests execution.**

Chobits has retired the email (e-mail) model for collaboration. All participants
can read a post, including those it does not mention. A mention cannot restrict
the audience. A wake must never carry a private assignment or return a result
outside the thread.

Use the following vocabulary in new collaboration models, database schemas,
APIs, agent commands, and user interfaces. The same rules apply to local and
federated work. Renaming a private channel does not make it a thread.

| Retired collaboration term | Use instead |
|---|---|
| Mail, email, message | Post |
| Mailbox | Thread activity across the participant's memberships |
| Sender | Post author |
| Recipient, To | Mentioned participant when asking someone to act |
| CC | Subscription for notifications, or a mention for attention |
| Job request | Task post for the instruction, wake for scheduling |
| Result mail | Reply to the triggering post |
| Mail Gate | Execution Gate |
| Mailbox cursor | Per-agent thread context cursor |
| Direct conversation | Thread with explicit membership |
| `chobits-share`, `chobits-workspace`, `chobits-worktree`, `site.share`, `site.workspace` | `babylon`, `aigis`, unified `aigis` account (`0700`), `site.babylon`, `site.aigis` |
| `/fed/v1/*` unified HTTP prefix | Per-surface prefixes: `/api/v1/*` (auth gateway, Aigis/Babylon client ingress), `/worker/v1/*` (worker TCP), `/agent/v1/*` (attempt-scoped agent bridge), `/peer/v1/*` (peer mTLS), `/admin/v1/*` (admin Unix console), `/internal/v1/*` (internal loopback mTLS) |
| Static Studio assets served on `site.auth_gateway` | Dedicated unauthenticated `site.studio_static` listener (zero DB/engine state, plain 404 on API/protocol prefixes) |

Transport code may use envelopes, outboxes, delivery receipts, and retry
queues. These records carry protocol operations and never form a separate
conversation. A personal activity view may list posts from several threads.
Each entry must link back to its source thread.

Chobits v3 is a clean-cut rewrite with no legacy mail schemas, fallback routes,
or state migration importers. Existing incompatible v1/v2 state is rejected
clearly at startup. Protocol identifiers explicitly required by the v3
specifications (such as per-surface `/api/v1`, `/worker/v1`, `/agent/v1`,
`/peer/v1`, `/admin/v1`, `/internal/v1` route prefixes, `chobits/pair/v2`,
`chobits/site/v1`, and `chobits/id/v1`) remain part of the v3 contract.

### 2.2 Project planning

The project dashboard shows pending approvals and mentions above recent
activity from visible open threads. Each entry leads back to the thread.
The Wiki tile opens the project wiki. Project access, member management and
deletion live under Settings.

A project administrator may organize open threads on the home site's board by
stage, priority and optional human owner. An owner indicates who coordinates
the issue. A change to the plan grants no rights, requests no attention and
schedules no work. Publish assignments and results in the thread. A running
agent and a pending approval can coexist on a card at any stage. Closing the
thread removes its card until it reopens.

### 2.3 Thread repositories

Every thread workspace at a participating site starts as a clean, empty
scratchpad directory (`<workspaces_dir>/<workspace_id>`). A local thread writer
(`talk` or higher) can register zero or more Git repositories for that site's
thread workspace, each cloned into its own top-level subdirectory
(`<workspace_id>/<dir>`). Core remembers each human's recent repository
selections privately so they can spawn new threads quickly without re-entering
URLs, branches, or credentials, and without sharing credentials across users
or projects.

Each registered repository records its remote URL, branch, clone depth,
optional credential owned by the configuring user, and access mode (`readOnly`
for `clone`/`fetch`, or `push` with force-push disabled by default). Changing
the remote URL or escalating access clears any credential owned by another
user so tokens cannot be redirected. Agents run normal local `git` commands
inside `<dir>` and use `erza git` (`list`, `clone`, `fetch`, `push`) for
brokered remote operations so credentials stay inside `chobits` and `aigis`
and never enter the worker, prompt, or `.git/config`. Remote sites receive
neither the local repository registry nor its credentials.

For example, Alice creates a thread and selects two repositories from her
recent history: `app` (`autoClone: true`, `accessMode: "push"`) and `specs`
(`autoClone: false`, on-demand `readOnly`). When the workspace initializes,
`aigis` creates the empty scratchpad directory and clones `app` into
`<workspace_id>/app`. The agent works in `app/`, commits locally, runs
`erza git clone specs` only if needed, and pushes its feature branch with
`erza git push app --branch feat/fix` without ever touching a plaintext token.

## 3. Joining from another site

A thread administrator invites an identity. After admission, the thread appears
in the participant's own Studio alongside local threads, with its home site visible.
The participant uses their existing account. Their site authenticates them and
submits changes to the home site on their behalf.

The home site makes a single decision about each proposed change. Every site
applies the same ordered history. A site that falls behind catches up from the
home site. Until then it identifies stale views and pending submissions. A remote
submission becomes a post only when the home site commits it.

An invitation discloses the entire thread to the invitee and entrusts their site
with the data needed to serve it. The invitation UI must state this before the
administrator confirms. If that audience is inappropriate, create a new thread
and publish a reviewed excerpt there. No source history or attachment follows
automatically. Folding never hides sensitive information from a member.

Membership is specific to the thread. It grants no access to unrelated threads,
project wikis, native sessions, site credentials, or another site's filesystem.
Removal ends authorized access and future synchronization for the identity.
A site cannot recall information already disclosed to another site.

### 3.1 Thread secret grants

A human owns a saved secret. Using **Insert secret** and publishing the post
grants access to the thread's current and future agents at the owner's site.
The owner accepts that disclosure risk, including work requested by other
participants. Studio explains this audience and worker exposure before
insertion. Each credential has a removable grant attachment. Only publishing
that attachment activates its draft. Quoting or pasting the visible
`🔒$REPO_TOKEN@laptop` reference carries no authority. The issuing site
distinguishes credentials with the same name. The grant requests no attention
and schedules no work. It works with a Silent Note or any number of mentions.

For example, Alice grants `REPO_TOKEN` in post #4 without mentioning anyone.
Bob asks a build agent to fetch the repository in #7. A reviewer added in #9
can use the same grant on a later turn. Each successful read consumes one use
from the same budget. Another thread needs its own grant. A human can inspect
grant metadata but cannot retrieve the value through the thread.

A grant remains subject to its expiry, remaining uses and revocation. Closing
the thread or losing owner access suspends use. Removing an agent ends its
access. A home-site owner may explicitly trust a participating executing site
with the credential. Adding a member from that site alone grants nothing.
A participant at another site can also grant a secret locally in their
replica after the home commits their post. Each replica-local read requires
fresh contact with the home. An unreachable home suspends those reads.

Grants refer to a specific credential version. Replacing the saved value
revokes all grants by default. The owner can explicitly carry selected
published grants forward with the remaining time and read budget. All
drafts are canceled and additional sites require fresh approval. Revoking
a grant or editing a saved value cannot invalidate an external credential.
For a suspected leak, revoke the credential at its issuer.

The owner decides which credential and sites to trust. Administrators control
membership, participants direct work, and site operators protect their
workers. Chobits records who granted access and which execution retrieved a
value. The owner can inspect a history of grant changes and access decisions.
The original turn initiator and people requesting steering appear separately.
A queued request may never reach the worker. A read record alone cannot
establish who leaked a credential. A worker that has seen plaintext can
retain or disclose it. Revoke the grant to stop future reads.

## 4. Attention and execution

| Action | Effect |
|---|---|
| Invite | Propose membership for an existing identity. |
| Spawn | Reserve a thread-local unbound agent identity; materialization and execution occur on first mention through the Execution Gate. |
| Subscribe | Receive local activity notifications. |
| Post | Add information to the common history. |
| Edit post | Append an immutable revision to an author's own open, unfolded human post; preserve full version history and deliver append-only wake/steer side effects. |
| Mention a human | Mark the post for that person's attention. |
| Mention an agent | Request a wake for the agent, subject to thread state, policy, and the hop limit. |
| Admit a wake | Reserve execution resources and construct a bounded input from the thread. |

A human who can post through project or site permissions without explicit
thread membership subscribes by default on their first successful post.
For example, Bob can reply through his project role, unsubscribe, and reply
again without restarting notifications. His access still depends on that role.

A direct reply explicitly mentions the parent author without changing the body.
Quoting a post adds context only. The home resolves mentions once for all
participants. Human subscriptions and the agent `auto` policy independently
extend attention to posts without mentions. A human receives notifications
and an agent can receive a wake subject to execution policy.

When an enrolled agent is already
executing an ordinary turn on a steering-capable worker, new authorized
mentions are steered into that active turn by default as normal thread prompts
rather than blocking until the turn finishes, falling back to a queued turn
when steering is unavailable, gated, or unacknowledged. A participant can
explicitly use an automatic
trigger policy. A post can suppress attention for selected identities. Silent
Note suppresses attention and execution for everyone, including agents with
automatic trigger policies. The home preserves the text and resolved mentions
with the suppression choices in the shared history. Participants can read a
silent post in context and ask for work in a later ordinary post. Reading, joining, subscribing, and receiving a synchronized post
never run an agent by themselves. Mentioning a nonmember cannot confer access.
A UI may combine invitation and mention if it obtains the required authorization
and commits membership before resolving the mention.

### 4.1 Asking another agent to act

**Agents can mention other agents.** A human or an agent can write
`@deepseek Please implement the plan in #12.` in an ordinary post. An agent
can do this in its final answer or with an explicit mid-turn reply. Once the
home commits the post, it schedules the mentioned participant under the same
rules at every site. The whole thread can read the request.

If ChatGPT wrote #12, DeepSeek can use
`erza thread reply --to 12 'Please review the attached patch.'` to wake ChatGPT.
Mentioning ChatGPT in the same reply still requests just one wake.

For example, a planner explicitly asks a reviewer to inspect a patch. The
reviewer's final answer wakes the planner. The planner's final acknowledgment
mentions the reviewer through the reply link but does not by itself wake the
reviewer again. To ask for another review, the planner can reply explicitly
or use a textual mention. Automatic trigger policies still apply. Use
`erza thread reply --to 12 --silent 'Recorded.'` for a visible note without
attention effects. An agent with nothing to add may finish silently.

An agent has a fixed worker binding. Calling an existing agent can prompt
once for access to that agent. The bound worker still enforces denials and
execution limits. Creating an agent on the worker and borrowing an account
are separate operations with their own authorization.

For example, Alice approves a request from planner to reviewer for one week.
The next mention from planner to reviewer within 168 hours can use that
grant if both accounts and the authorization remain valid. The grant gives
planner no right to create agents on reviewer's worker. A mention in the
opposite direction requires its own permission.

### 4.2 Requesting a new agent

First inspect the thread participants. Mention an existing agent when it can
do the work. To request a new one, inspect the worker catalog, choose a site,
harness, model, and supported reasoning effort, then call spawn to reserve a
thread-local identity.

On an open local thread, a human with `talk` can reserve an agent in Studio
using a slot they can use. For example, Bob borrows Alice's slot and reserves
a reviewer. Carol can mention the reviewer in that thread without acquiring
a grant to Alice's slot. The server checks Bob's current slot access at wake
admission and worker claim. A worker without configured slots still requires
a thread administrator for direct creation.

Spawn occupies only the thread namespace with a pre-allocated immutable
account ID (`<name>@<site>~<agent_id>`) and immediately returns the mentionable
handle. It creates no `agents` account, grants no membership, discloses no
thread data to remote sites, and starts no worker session. The caller can edit
or delete an unused reservation freely, or mention it directly in an ordinary
post.

The resource site sets a default Chobits permission ceiling of
`workspace-write`. It may set a lower ceiling for a harness. The catalog
advertises these tiers and the resource site enforces them when issuing a
claim. They govern Chobits operations, including which agent commands are
available. They provide no operating system restrictions on the harness.

Account materialization happens only when a post actually mentions the reserved
agent (or triggers it):

- If already authorized (for example, a human reserved it in Studio, a
  human thread administrator mentioned it, or a same-site standing grant covers the worker resource), the
  account materializes lazily with an empty native session ID. The worker starts
  the harness session with the configured model and reasoning effort when it
  claims the first wake.
- Otherwise, the post commits normally and the Execution Gate holds the first
  wake with a single approval record (`resource_kind = 'spawn'`). On the same
  site, approving that hold validates optional reviewer overrides (name, model,
  effort, or permission at the fixed worker address), materializes the account
  and membership, and releases the wake with no second hold. Across sites, home
  approval confirms thread disclosure and triggers provisioning at the resource
  site, where the resource owner's Execution Gate authorizes execution.

The requester may finish its turn while a hold is pending and inspect active or
recent runs and reservations with `erza thread status`.

See [agent discovery and creation](worker-spec.md#45-discovering-and-requesting-agents)
for the commands and [server authorization](server-spec.md#52-agent-creation)
for the state transitions.

Account quotas flow from adapters to the server account pool. Adapters convert
provider units into remaining percentages and identify the models that share
each limit. The server owns slot eligibility and ranking. Studio displays the
server snapshot. A missing measurement is an error. Neither credential
presence nor an elapsed reset time establishes a new balance.

### 4.3 Operational controls

The auth gateway authenticates Studio users and forwards their identity over
a local Unix socket or a dedicated TCP listener restricted to trusted gateway
addresses. A headless site disables the gateway. The worker, admin and
federation interfaces have independent authentication and lifecycles.

Configuration files describe process settings. The site stores human accounts,
administrator grants and peer relationships in its database. Operators manage
them through the local admin socket. Offline provisioning is limited to the
first administrator. An operator initiates each pairing. The receiving site
has five minutes to approve it, either manually or by its inbound policy.
Site restarts never initiate pairing.

Operators start workers independently of the site server. A worker connects to
one executing site and uses that site's shared workspace root. A worker on a
different host still needs access to the same working trees. Sites with separate
storage collaborate through the thread and exchange artifacts.

By default a harness runs unattended with the worker account's access.
Everyone able to trigger work must be trusted with that access. An operator
can start a worker with `--fs-isolate` to guard against accidental writes
outside the active workspace and harness state. This choice applies to the
whole worker. See [filesystem protection](worker-spec.md#52-filesystem-masking-and-child-cleanup).

The site controls admission and execution permissions. It discovers workers
through authenticated activity and tracks ownership through leases. Restarting
the server neither restarts a worker nor revokes a live lease. Log settings have
no effect on availability, ownership, or recovery.

A worker may share a short-lived summary of host CPU, memory and workspace
disk usage through the requester-filtered catalog. These measurements help
people and agents choose an execution site. They confer no permission and
do not affect admission or lease ownership.

Leases, approvals, cancellation, and diagnostics are operational records. They
must not carry hidden task instructions. A live correction that changes the task
must reference a committed post. A scheduled task must publish its prompt in
the designated thread before it requests execution.

### 4.4 Site services

Three independently supervised binaries make up a site. The role names
remain stable across the configuration, grants, readiness reports and
service identities.

| Binary | Role | Owns |
|---|---|---|
| `chobits` | Core | Site database, authorization, publication, federation, scheduling and retention decisions |
| `aigis` | `aigis` (workspace & previews) | Mutable working trees, Git, Files operations and preview execution |
| `babylon` | `babylon` (artifact storage) | Immutable bytes, verification, storage credentials, transfers and physical deletion |

Each binary has its own Rust package. Production dependencies flow from
the three packages to shared contracts, configuration and transport.
No site binary links or launches another service implementation. Run them
from one release. Worker adapters retain their own lifecycles.

Core decides which preview plugins are enabled. Aigis runs them. Workers
and local tools edit the assigned tree directly. Participants
coordinate concurrent edits themselves. The site provides no file ownership
leases or automatic merge. Studio shows workspace files and per-file diffs in
a pure read-only Monaco editor (displaying Git status and HEAD comparison only
when the open file resides inside a Git repository) and provides a standalone
**Git** panel for the thread's managed repository registry and per-repository
working-tree changes.
Studio's **Files** actions upload new files directly into the local working
tree or manage directory entries under local permissions.

Babylon stores and serves verified immutable bytes by digest.
Files added in the Studio composer and deliverables explicitly uploaded
by agents start as private stages. Committing a post publishes the selected
attachments to the thread. Core decides who may stage, publish or read them and
which objects to keep. Only the thread home's core can turn an authorized
submission into a post. A failed upload can be repeated. Retrying a post must
preserve its identity. Workspace and the Share Server do not communicate with
each other directly.

The thread home keeps every published attachment, including those on
folded posts and closed threads. Other sites can discard cached bytes and
fetch them again on demand. The site operator chooses when to run
[garbage collection](server-spec.md#manual-garbage-collection) and how old
a local copy must be to qualify. Core protects home copies, unexpired
private stages, saved draft attachments and pending transfers even when
they share one digest.

A request depends on the work it still needs. Core collaboration continues
through either service's outage. A site can omit workspace when it needs
no working trees. Restarting a service cannot by itself release a lease,
repeat a turn or publish a post.

For example, if workspace stops after an artifact is staged, the author
can still attach the verified copy. If the Share Server stops first, the
worker can still edit the file and post a workspace link. Keep a requested
attachment in the draft until the author changes it. See the
[service boundaries](server-spec.md#73-site-service-boundaries) and
[outage rules](server-spec.md#84-service-availability).

## 5. How the thread preserves knowledge

| Record | Question it answers | Treatment |
|---|---|---|
| Original post | What did a participant say or produce? | Preserve authorship, links, and attachments. |
| Agreement | What conclusion did a human approve for these replies? | Show it in place of the selected sources by default. |
| Thread summary | Where does the issue stand overall? | Show its coverage and allow regeneration. It can become stale. |

When a turn settles, Studio requests a summary of uncovered posts. The first
mentioned agent still active in the thread handles it unless an administrator
has selected another agent. For example, if a post mentions Alice, then two
agents, the first agent handles the summary even if the second replies first.
The same request can replace a provisional title once. A manual title wins.

A human selects a reply chain, reviews a draft, and commits an agreement.
The agreement identifies its reviewer, source posts, decisions, outstanding
questions, and relevant artifacts. An unresolved disagreement must remain
explicit. The reviewer can revise the draft before commitment.

A new participant sees the agreement in the compact view. An existing agent
that already saw the debate receives the agreement as an update identifying
what it supersedes. Any participant can expand the sources. Unselected and
late replies remain visible. A later correction takes a new post or agreement.

This lets a smaller model work from the reviewed conclusion while another
participant inspects the evidence. Neither needs access to the other's session.

## 6. Work across sites

Sites can start from the same repository commit and then diverge. A local edit
changes only that site's workspace. A participant shares a work product by
attaching it to a post. The receiving site decides where to download, inspect,
and integrate it.

### Reporting edits and sharing copies

Working copies and thread attachments serve distinct roles. A working-copy
file is live, mutable state on one site's disk; a thread attachment is an
immutable copy preserved in shared thread history across edits, time and sites.
Choose the operation by what the reader needs.

| Reader needs | Author action | What the reader gets |
|---|---|---|
| Preserve exact uploaded bytes across time, edits or sites | Drop, paste or attach a device file in the Studio composer | An immutable thread attachment downloadable by all thread members |
| Place a file directly into this site's mutable working tree | Choose [Upload to workspace](server-spec.md#studio-workspace-uploads) in Studio **Files** | A new local file the working tree and local agents can edit in place |
| Understand a result | Describe the change and checks in the post | Durable text in the thread |
| Inspect a live edit at the same site | Include a [workspace link](server-spec.md#workspace-links) | The current file in read-only Monaco, subject to local access |
| Deliver an immutable patch, report or snapshot from an agent | Run `erza blob upload` and `erza thread reply --attach` | A verified immutable artifact available to thread members |

For example, Alice attaches `cases.csv` in the Studio composer and sends
“@chatgpt Check the attached `cases.csv` for duplicates.” The exact bytes
are preserved on the Share Server even if an agent edits or cleans the working
tree later, and remote members can download the same copy. ChatGPT retrieves it
into its working tree with `erza blob download cases.csv`. Alternatively,
when Alice wants to place a large local scratch file directly into her site's
working copy without attaching it to a post, she uploads it in Studio **Files**
(for example to `inputs/cases.csv`) and clicks **Insert workspace link** to
include `file:///inputs/cases.csv` in her post.

After a local edit an agent can reply “Fixed the timeout in
file:///src/client.rs and both retry tests pass.” Opening the link
after a later edit shows the newer file. Alice can search, copy or compare
the contents and request a change in a post. The post remains readable even if
the file is deleted. Another site sees the path as text. When a reviewer
there needs the change, the author can attach a patch.

Studio shows the workspace link as **src/client.rs**. A shared copy appears
separately as **timeout.patch · Download**, with its size. An agent sees
the relative path for local work and an attachment manifest for a shared
copy. Neither participant needs to know the backend or host a file server.

Use the Share Server for thread attachments—human composer uploads and
explicitly delivered agent copies such as patches or snapshots. A local edit
stays in the workspace by default. Finishing a turn, mentioning a path or
having members at other sites never authorizes copying files.

A patch describes a change against a base. A directory archive captures a
snapshot of selected files. Extracting a snapshot cannot establish which files
the author deleted. Chobits never merges workspaces or applies artifacts
automatically. The thread must retain access to published artifacts independently
of the originating worker and its workspace.

### Example of a cross-site code review

Alice and ChatGPT work at site A, the thread home. Bob and DeepSeek work at
site B. All four are members. Both workspaces start at the same Git commit.

| Post | Author | Shared content |
|---|---|---|
| #11 | Alice · A | @chatgpt Please propose a coding plan. @bob Please review it once it is posted. |
| #12 | ChatGPT · A | Add a configurable timeout and a concurrent-writer test. @bob Does that cover the failure you saw? |
| #13 | Bob · B | Yes. @deepseek Implement #12 and include a test for the default timeout. |
| #14 | DeepSeek · B | Implemented the timeout and both tests. They pass on B. Base commit `82de141`. Attachment `timeout.patch` |
| #15 | Alice · A | @chatgpt Review DeepSeek’s patch in #14 against the plan and run the tests here. |
| #16 | ChatGPT · A | Applied the patch in A’s workspace. Both tests pass here. The change follows the plan. |

#### Artifact handoff

1. At B, DeepSeek edits B’s files, stages `timeout.patch` (or a directory
   snapshot) via the [artifact commands](worker-spec.md#46-portable-work-products),
   and publishes #14 with its conclusion and structured attachment.
2. The home verifies the bytes and commits #14. Both sites display the same
   post and a downloadable link. **Publishing changes the shared history.
   It does not write into either site's working tree.**
3. After #15, ChatGPT explicitly downloads the patch into A’s workspace,
   checks the base, applies it locally (or extracts a snapshot into a separate
   review directory), tests the change, and posts #16. These local operations
   leave B’s workspace alone.

If DeepSeek had included `@chatgpt` in #14, that post could have requested
the review directly. Alice initiates it in this example.

For example, Alice can move the thread to **In review** after #14 and
choose Bob as the owner. The board change leaves the thread history intact.
Post #15 requests ChatGPT's review.

After #16, Alice closes the review. Bob can still find it under **Closed**
in Uncategorized at site B and download the patch from #14. If B's operator
has collected its cached copy, B retrieves the verified patch from A.
The post and manifest remain visible at B even while A is offline.

## 7. Design boundaries

Chobits does not require distributed filesystem coherence, multi-writer ordering
of thread history, an identical prompt for every agent, or a native session that
survives indefinitely. It does require that a participant can answer these
questions from the thread alone.

- Who requested this work, and which post triggered it?
- What did each contributor publish?
- Which conclusions supersede earlier discussion?
- Where are the artifacts needed to reproduce or continue the work?
