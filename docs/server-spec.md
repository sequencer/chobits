# Chobits site server specification

Version 3.0 · Target specification

The [architecture](architecture.md) defines the terms and collaboration rules.
This specification describes what a site must persist, authorize, replicate, and
schedule. The [worker specification](worker-spec.md) defines the exact claim and
checkpoint bodies. These are implementation requirements for v3. Existing HTTP
prefixes such as `/fed/v1` identify route families, independently of this document's version.

**Authority follows the operation.** For a thread hosted at A and an agent at B,
A commits the request and the reply. B authorizes execution, selects a worker,
and retains the native session. A cannot choose a filesystem path or raise a
permission on B. B cannot commit a post on A's behalf.

## 1. Identity and authority

### 1.1 Stable keys

| Object | Key | Authority |
|---|---|---|
| Site | Pinned `site_id` and `site_uuid` | Site operator |
| Human or agent | `(site_id, account_id)` | Issuing site |
| Worker resource | `harness@site` | Executing site |
| Thread | `ThreadRef = {home_site, thread_id}` | Home site |
| Membership | ThreadRef and account identity, with a fresh `membership_id` per admission | Home site |
| Post | ThreadRef and positive `seq` | Home site |
| Wake | ThreadRef and `wake_id` | Home site |
| Turn and attempt | Executing site and respective UUID | Executing site |
| Workspace | Local mapping from ThreadRef to `workspace_id` | Executing site |
| Blob | SHA-256 of the exact stored bytes | Every site verifies its copy |

A thread ID is opaque and unique within its home site. The display number
`#iid` is home-local. A local Studio route may use a local surrogate ID, but it
must resolve to exactly one ThreadRef. Links across sites use
`chobits-thread://<home_site>/<thread_id>#post-<seq>` with the ID encoded as one
URI path segment. Never resolve a remote reference by title, display number, or
bare thread ID. Account and thread keys must survive display-name changes.

### 1.2 Addresses

Accounts use `<name>@<site>~<id>`. A resource uses `<harness>@<site>` and cannot
author a post. Names match `[A-Za-z0-9._-]{1,128}`, site IDs match
`[a-z0-9._-]{1,128}`, and account IDs are lowercase hyphenated UUIDs.
Names compare ASCII case-insensitively. Preserve display case and transmit full
addresses. Compare accounts by site and UUID, including across renames.

Policy patterns use this matching algorithm. A literal account UUID pins the
identity across renames. A bare resource pattern never matches an account.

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

### 1.3 Account lifecycle

Map each verified human `(issuer, subject)` to one local account. Provisioning
and approved agent creation allocate random UUIDv4 IDs. Reserve `deleted` and
enforce case-insensitive name uniqueness across active and archived accounts.
Only a site singleton uses deterministic UUIDv8. The site uses domain
`chobits/site/v1` with no parts. The deleted-account sentinel uses
`chobits/id/v1` with parts `["system", "deleted"]`.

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

An active agent has exactly one ThreadRef, creator, worker resource, harness,
model configuration, permission policy, and native session binding. Bind the
thread before first use. Changing the thread, issuing site, or harness requires
a new agent. The server may rename an idle account, preserving immutable keys,
old post attribution, and signed bytes. Propagate display changes through the home.

Archive disables authentication, new wakes, and active execution. Invalidate
approvals, stop runs, notify affected homes, and clear summary assignments.
Restoration cannot resurrect prior authorizations or replay missed mentions.
Deletion additionally retires the ID, removes grants and active memberships,
and releases the name. Preserve historical authorship by immutable ID or a
tombstone. Never delete a shared workspace with an agent. Only lost-session
recovery in section 6 may transfer live work to a replacement.

## 2. Site boundaries

### 2.1 Listeners and authentication

| Listener | Authentication | Permitted operations |
|---|---|---|
| Auth gateway TCP or Unix socket | Trusted gateway with exactly one nonempty `X-Auth-Issuer` and `X-Auth-Subject` | Studio, account mapping, human APIs |
| Worker TCP | Configured worker bearer token | Claim and checkpoint |
| Agent on worker TCP | Server-issued attempt bearer token held by the worker bridge | Operations scoped to the active thread and attempt |
| Admin Unix socket | Local OS access, socket mode 0600 | Human identity management and peer pairing decisions |
| Peer mTLS | SPIFFE identity and pinned site key after pairing | Pairing, thread operations, authorized blob transfer |

The auth gateway authenticates humans through the site's OIDC frontend.
Resolve `site.auth_gateway` to one mode after environment and CLI overrides.
Omission selects the local Unix socket. An explicit socket path is exclusive
with TCP settings. A null value disables Studio and human HTTP routes.
On TCP require a bind address and a nonempty `site.auth_gateway.trusted_ips`
list. Deny requests without a known and trusted immediate socket peer.
Ignore forwarded client addresses for this decision. The proxy strips incoming
`x-auth-*` and `x-chobits-*`. Reject duplicate, partial, control-character or
hop-by-hop identity headers and `X-Chobits-Actor` with 400. Missing identity
returns 401. Only `POST /fed/v1/users/map` may provision an unmapped identity.
Otherwise return 401 with `details.code = "unmapped_user"` or 403 for archived users.

Require a nonempty [worker token](deployment-and-ci.md#worker-token) at startup.
Worker TCP defaults to loopback and rejects proxy identity headers. Operator
probes under `/fed/v1/{health,ready,version,site}` expose no private data.
Never accept a worker credential on a peer or human route. Check live attempt,
owner, lease, membership, and permitted action on every agent request. A
superseded attempt loses access even if its bearer token has yet to expire.

Return JSON errors with `error` (string), `status` (HTTP status), and optional
`details` (object). Use 400 for malformed input, 401 for invalid credentials,
403 for denied actions, 404 for unknown objects, 409 for conflicts, and 413
for size limits. Validate configuration before serving.
Reject unknown configuration fields and duplicate harness entries at startup.

### 2.2 Peer identity and canonical representation

Before parsing a peer request, verify the single SPIFFE URI SAN
`spiffe://<trust_domain>/site/<site_id>` against the configured trust domains.
Reject any conflicting peer header. Verify the pinned target site and trust
domain on outbound connections.

Store the signing seed at `<state_dir>/credentials/site-ml-dsa-44.key` with mode
0600. Encode the 32-byte seed, 1312-byte public key, and 2420-byte signature
using standard padded RFC 4648 Base64.

Use pure ML-DSA-44 on the RFC 8785 canonical UTF-8 JSON of the payload.
Pair requests and acknowledgments retain context `chobits/pair/v2`.
Thread operations and their receipts use distinct contexts
`chobits/thread/v3` and `chobits/thread-receipt/v3`. Serialize the signed
wrapper as `{payload, signature_b64}`. Verify the original payload before
mapping it into application types.

Reject duplicate keys, invalid Unicode, nonfinite numbers, and integers outside
`[-(2^53-1), 2^53-1]`. Preserve array order and exact strings, including RFC 3339
UTC timestamps. Use explicit nulls and empty arrays for declared fields.
Store signed bytes verbatim. `canonical_hash(x)` is lowercase hex SHA-256 of
canonical JSON. A blob digest instead covers the raw bytes.

### 2.3 Pairing and discovery

Only an explicit console request initiates pairing. Neither directory discovery
nor startup initiates a request. Send a signed pairing request to `POST /fed/v1/peer/pair`. The payload
contains `site_id`, `site_uuid`, `endpoint`, `public_key_b64`, `description`,
`features`, `spiffe_id`, `trust_domain`, a fresh UUID `pair_nonce`, and the UTC
RFC 3339 timestamp `issued_at`. Both sites retain the signed issue time as
the request creation time. Cap a future timestamp at local receipt time.
The fixed lifetime is five minutes. At or after the deadline an undecided
request is expired. Preserve expired nonces for replay detection. A restart
cannot reset the deadline and completed decisions keep their status.

1. Require a different site ID, matching certificate identity and domain,
   a valid public key, a valid proof-of-possession signature, and the site
   UUID derived from that key. Accept only HTTPS origins without credentials,
   path, query, fragment, or link-local IP. Loopback requires explicit opt-in.
2. Only the receiving site can decide a pending request. Require its operator
   to approve unless `site.federation.auto_accept_peers` matches the verified
   initiator or an identical pin already exists. Return the inbound request
   ID and status. For a manual decision send the local site tuple, decision
   and original nonce as a signed acknowledgment to `POST /fed/v1/peer/pair/ack`.
   Match the outbound request by peer identity and nonce. Check expiry inside
   the write transaction for every decision, including automatic acceptance,
   the initiating site's response handling and signed acknowledgments.
3. Pin the trust domain, UUID, and key to the site ID. Reject mismatches
   with 409. An authenticated repeat with the identical tuple may refresh
   the endpoint and features.

On the admin socket, `POST /admin/v1/peers/pair` starts a request.
`GET /admin/v1/peers/requests` filters by effective status, including
`expired`. Read one local request at `GET /admin/v1/peers/requests/{id}`
and decide an inbound request at `POST /admin/v1/peers/requests/{id}/decision`.
The two IDs are local to their respective sites. The initiating CLI waits
for its own request and exits successfully only on approval.

Authenticate `GET /fed/v1/discover?q=...`. Match all whitespace-separated tokens
case-insensitively across published metadata. Publish only discoverable, active
resources. Use a 30-second single-flight cooldown for human cache misses.
For agents, directory search reads the local cache of thread participants.
Use the [worker catalog](#52-agent-creation) to find resources for a new agent. Directory entries cannot confer membership, overwrite
pinned keys or endpoints, or authorize execution. A participating site needs
a direct pairing with the home. Participants need no pairings with one another.

## 3. Membership and local presentation

### 3.1 Roles

| Role | Additional rights |
|---|---|
| `read` | Inspect the complete thread, agreements, folded sources, run status, and published artifacts. |
| `talk` | Post, reply, mention, request a spawn, review and commit Fuse drafts, and request run controls. |
| `admin` | Invite and remove participants, approve thread enrollment, assign roles and summary agents, close and reopen the thread. |
| `creator` | Holds administrator rights and cannot be removed without transferring ownership. |

Roles accumulate down the table. Agents may read and contribute to their bound
thread. Only humans can administer, approve execution, or commit agreements.
The home validates the actor on every operation. Site administrators govern
resources on their own site. A remote administrator gains no home privileges.

Project roles can grant home users thread access. Evaluate project grants and
explicit membership together. An unassigned thread is private to its creator,
members, and home administrators. Moving a thread requires administration of the
source and destination and disclosure of the resulting audience. Recompute access
and revoke lost grants atomically. Project wikis and project pins stay at home.
Inviting a remote participant grants only explicit thread rights.

### 3.2 Invitation and removal

1. An administrator chooses a canonical identity and role. Show the site, full
   history disclosure, and attachments before confirmation. The home records
   `invitation_id`, ThreadRef, inviter, invitee, role, and pending status.
2. Send the paired site an invitation with the thread title and inviter.
   Pending invitations disclose no posts or blobs. The invited human may
   accept or decline locally. For an agent, the issuing site verifies the
   thread binding and accepts under its provisioning policy.
3. The home checks that the invitation is pending, the inviter is still
   authorized, and the actor matches. Acceptance commits membership with a
   fresh ID. Decline, withdrawal, and expiration close the invitation without
   granting access. Concurrent decisions resolve in home commit order.
4. The participant's site installs the latest authorized snapshot and catches up
   from its revision. Show the thread in local Studio with its home site.
   Finish initialization before admitting a wake. Do not replay old mentions.
5. On removal or leave, revoke the membership, cancel outstanding wakes,
   invalidate pending approvals, and clear dependent assignments. Queue a
   revocation for the affected site even if it lost its last member. Stop
   ordinary updates to that site when no members remain.

On receiving a revocation, remove access to local views, streams, search,
attachments, and pending operations for that membership. Fence its agent attempts.
Retain other members' access. The home rejects late submissions and sync reads
under the old membership ID, including after reinvitation. A disconnected copy
can be stale until the site learns of revocation. No protocol can recall copies
already shared.

### 3.3 Studio

The local list combines hosted and joined threads. Personal pins, drafts,
subscription, read position, and handled mentions are local to each viewer.
Changing them never changes membership or the shared history. Filter lists,
search, dashboard counts, and live events by current access. File routes
always address the viewer's local workspace under local authorization.

Studio thread detail includes the latest 50 posts. For a history page, use
`GET /fed/v1/threads/{id}/posts` with an exclusive `before` or `after` sequence
cursor. Supplying both returns HTTP 400. With neither cursor the server returns
the latest page. The server returns the nearest matching posts in ascending
sequence order, applies `include_folded` before paging, and clamps `limit` to
1–50 (default 50). For example, `?after=120&limit=20` returns up to 20 visible
posts following #120. Paging does not mark posts read.

Thread lists and details return `viewerSubscribed` even when a viewer has
access through a project alone. Set `subscribed` with a participant PUT for
the viewer. Omit it when updating roles or wake policies. DELETE ends
explicit membership.
Native frames and debugging tools remain on the executing site.

Include both open and closed threads in Studio bootstrap. Only open threads
appear in the sidebar, its search results and counts, the project overview,
and the board. Project totals include both states. Each project, including
Uncategorized, starts with open threads and lists closed threads only under
**Threads → Closed**. Closing preserves membership, pins, planning fields and
direct links. Reopening restores the thread to open lists.

Studio bootstrap groups authorized wiki pages in `wikiByProject`. Project
administrators can
pin threads for the project with `PUT` or `DELETE /fed/v1/threads/{id}/pin`.
Personal pins use `/fed/v1/me/pinned-threads/{id}`.

`GET /fed/v1/studio/project-activity?projectId={id}` requires project access.
Omit the parameter to list visible Uncategorized activity. Each local thread
ID maps to previews of up to six recent unfolded posts and any running agents.
Post bodies over 600 characters are excerpted. These previews never mark
posts read or replace full thread detail.

`PUT /fed/v1/projects/{id}/threads/{localId}/plan` replaces and returns the
shared plan of an open thread hosted in that project. Require project admin
rights. Reject a closed thread with 409 and an unrelated local ID with 404.
For example, a coordinator can place a thread into review with this request.

```json
{"stage":"in_review","priority":"high","owner":null}
```

Stages are `backlog`, `planned`, `in_progress` and `in_review`. Priorities are
`none`, `low`, `medium` and `high`. The optional owner must be an active local
human project member. An absent plan displays as backlog with no priority or
owner. Unset the owner on membership removal. Clear the plan and project pin
on project change or deletion. Return plan and pin metadata to project viewers
in Studio lists and detail. Publish project-scoped updates without changing
the thread revision, post sequence, wakes, approvals or access grants.
Uncategorized has no shared board.

Studio bootstrap includes the viewer-authorized `workerAccounts`, `teams`,
`cronjobs`, `secrets`, `resourceShares` and `approvalHistory` arrays. Secret
entries contain metadata only. The cronjob, secret, lease minting and gate
hold list responses are JSON arrays.

An owner can mint independent leases for the same saved secret through
`POST /fed/v1/me/secrets/leases`. Studio supplies the destination
`threadId` for a reply and omits it for a new thread. It sends
`secretLeaseIds` separately from post text. Each draft uses the most
recently minted lease for each referenced name. Submitting the draft
clears its pending leases. A lease binds to one thread, target agent and
trigger. Reject attempts to move it to another thread or post.

Thread summaries include the visible post count, running agents, unread
count and unhandled mention sequences. Each unhandled mention also includes
its sequence, author, timestamp, viewer flags and up to 300 characters of
text for Activity. Opening the thread loads its paginated timeline separately.
For `POST /fed/v1/inbox/read-all` and `POST /fed/v1/inbox/mentions/handle-all`,
an explicit `watermarks` object maps local thread IDs to inclusive post
sequences. Omitted threads and later posts are untouched. An empty map
acknowledges nothing. Omitting the map applies the operation to the current
visible threads. Handling a mention also marks that post read.

Project creation applies `initialMembers` in the same transaction as the
creator membership. A member PATCH takes the address from the URL and
`permission` from the body. An explicit `color: null` clears the project
color. Omitting the field preserves it. A saved new-thread draft can carry
the same optional `spawnAgent` settings as thread creation. Saving the draft
does not provision an agent. Validate the settings when creating the thread.

For `GET /fed/v1/studio/events`, sample `bootId` and `currentSeq` before the
first bootstrap read. Connect with `?after=<bootId>:<currentSeq>`. On reconnect
prefer `Last-Event-ID`. The first event is `hello` with `bootId`, `currentSeq`,
and one of the following `resume` values.

| Value | Meaning |
|---|---|
| `fresh` | No prior cursor. Begin live delivery. |
| `replayed` | Keep the hello ID at the replay cursor, replay retained events, then continue live without a gap. |
| `resync` | The cursor expired, is invalid, or belongs to an earlier boot. Send `resync_required` with the current cursor and reason. |

Retain up to 60 seconds and 32 MiB of ordered events. Signal resync on
receiver overflow. Recheck viewer rights before every event, including replay.
Permission filtering can create gaps in the local sequence.

Studio shows presence for local human accounts. A human is online while at
least one Studio event stream is connected. The bootstrap reports current
status and each `hello` includes the current `onlineHumans` addresses.
The first connection and last disconnect send ephemeral `presence_updated`
events with `address` and `status` to other local Studio sessions. These
events have no ID and do not advance the replay cursor.

These SSE cursors only resume a local UI stream. Federation uses durable
thread revisions, independent of process restarts and individual viewers.

## 4. Federation protocol

### 4.1 Ordered changes

Each home maintains two counters per thread. Both start at zero. The first
assigned value is one.

- `seq` identifies a post, including an agreement. References remain stable.
- `revision` identifies a committed change. A change can include several effects
  or no post at all. Membership, role, lifecycle, run status, summary, and Fuse
  changes all advance it. A revision is contiguous with its predecessor.

The home writes the new revision, affected records, idempotency outcome, wake
decisions, and durable outbox entries in one serialized transaction. Only after
commit may it notify subscribers or workers. A transaction that aborts consumes
neither counter. A replica applies the entire revision and advances its durable
cursor in one transaction. A local read must never see half a Fuse operation.

### 4.2 Peer operations

All paths below are relative to `/fed/v1/peer`. Use POST with signed JSON except
for blob reads. A request payload has these fields. The example submits a
reply to a thread hosted on another site.

```json
{
  "version": 3,
  "operation_id": "42140c51-9d1a-4bb7-b834-71240f670259",
  "origin_site": "laptop",
  "destination_site": "workstation",
  "thread": {"home_site": "workstation", "thread_id": "th-42"},
  "actor": "bo@laptop~11111111-2222-4333-8444-555555555555",
  "membership_id": "8cf4ecfb-7c70-4b86-9b49-a55608281701",
  "kind": "post",
  "issued_at": "2026-12-25T08:00:00Z",
  "body": {"in_reply_to": 17, "text": "The test passed.", "attachments": [], "silent": true, "skipped_targets": []}
}
```

The sending site authenticates its actor. The receiving site checks protocol
version, signature, pinned origin against mTLS, destination, direction, and the
actor's issuing site. Site operations use a null actor. Invitation decisions
bind the invited identity and invitation ID before membership exists. Other
actor operations require the current membership ID. A site operation without
a member uses a null membership ID. For sync, require an active membership on
the requesting site. For a run update, require the exact executing site and
target membership of the recorded wake. Home events may describe
authors from any site within their committed records.

| Path | Sender and operation | Required body or result |
|---|---|---|
| `/threads/invite` | Home to invited site | Invitation ID, invitee, inviter, role, title, optional expiry |
| `/threads/decide` | Invitee site to home | Invitation ID and accept or decline |
| `/threads/submit` | Member site to home | Proposed post, invitation, membership change, lifecycle change, Fuse action, summary, spawn request, or run control |
| `/threads/changes` | Home to member site | Ordered revisions with committed changes, or final revocation for a removed member |
| `/threads/sync` | Member site to home | `after_revision` or null for initial state. Return a contiguous suffix or a snapshot with its revision |
| `/threads/workers` | Requester's site to home, or home to resource site | Requester identity, executing site filter or null. Return the authorized catalog described in section 5.2 |
| `/threads/provision` | Home to resource site | Approved spawn request ID, requester, ThreadRef, worker resource, requested configuration. Return the bound identity or refusal |
| `/threads/control` | Home to executing site | Wake ID and cancellation, reconciliation, or steer referencing a committed post |
| `/threads/wake` | Home to executing site | Wake ID, target membership, triggering seq, minimum revision, mode, hop depth, expiry |
| `/threads/run` | Executing site to home | Wake ID, ordered status update, optional terminal reply or failure, replacement request when needed |
| `/blobs/{sha256}` | GET by authorized peer | Verified bytes for a specific thread and published artifact or pending transfer |

A provision request may precede the site's first membership. It conveys the
approved resource request only. Send no prompt or history until enrollment.
The resource site confirms the new identity in its signed receipt. For a
remote agent whose site has no existing members, deliver the enrollment
revision as a bootstrap notice and authorize sync for the new membership.

The signed receipt payload contains `operation_id`, reversed origin and
destination, `request_hash = canonical_hash(request.payload)`, `status`,
`revision` (nullable), and `result` (object). A receipt for a write is
`committed`, `pending`, or `rejected`. Pending means durably queued, with the
same operation ID available for retry. A sync response carries its data in
`result`. The sender verifies correlation, signature, and destination before
advancing its outbox. Delivery receipts never wake participants.

### 4.3 Synchronization records

The home sends a list of changes in revision order. Each change has
`revision`, `committed_at`, and an ordered `effects` array. Each effect names
a `collection`, a stable `key` within the thread, and the complete replacement
`value`. A null value removes the record. A post already committed cannot be
deleted or have its original content overwritten. A Fuse operation may update
the source links. The receiving site validates every effect before applying the change.

For example, the following revision marks one membership as removed. The
home includes cancellation and assignment effects in that same revision if
the participant had outstanding work.

```json
{
  "revision": 24,
  "committed_at": "2026-12-25T09:00:00Z",
  "effects": [
    {
      "collection": "memberships",
      "key": "8cf4ecfb-7c70-4b86-9b49-a55608281701",
      "value": null
    }
  ]
}
```

A sync result carries either `{mode: "snapshot", revision, collections}` or
`{mode: "delta", after_revision, revision, changes}`. The latter contains
every change from `after_revision + 1` through `revision`. An empty page
has `revision == after_revision`. Snapshot collections use the same record
keys as effects. Replicate thread metadata, memberships, posts, artifact
manifests, agreements, summaries, spawn decisions, and shared run status.
Exclude session IDs, native frames, approval credentials, local paths, and
viewers' personal state. A final revocation for a site's last member contains
only the affected membership ID and revision. Apply it even across a gap,
invalidate the cache, and require a fresh snapshot on any future readmission.

### 4.4 Retries, catch-up, and partitions

Persist an operation ID before the first send. Enforce uniqueness on
`(origin_site, operation_id)` and preserve the result of a completed mutation.
An identical retry returns that outcome. Reusing the ID with different signed
content returns 409. Read authorization must still hold before returning data.
Local write retries use an `Idempotency-Key` of 1–128 printable ASCII characters
scoped to actor, route, and ThreadRef. Reuse the resulting peer operation ID.
Retry transport failures and 5xx responses with bounded exponential backoff.
Surface definitive rejection to the submitting participant.

A new site installs a snapshot at revision R atomically, then requests
revisions after R. While installing,
buffer later updates or refetch them. A gap requires sync. Ignore identical
duplicates. Stop and resync on conflicting content at the same revision.
If the change log no longer covers the cursor, replace the shared view from a
fresh snapshot. Preserve local workspaces, drafts, read markers, and wake
deduplication records.

A site may cache one copy for several members. Check each viewer separately.
Send each revision once per site and deliver wakes separately to the executing
site. Sync cannot synthesize wakes. A wake arriving first waits for its minimum
revision. On reconnect, refresh membership and cancellation state before
starting queued work. If the home is unavailable, label cached views stale and
keep submissions pending. Do not assign provisional canonical sequence numbers,
elect a second home, or start new remote work on unconfirmed authority.

## 5. Thread operations

### 5.1 Posting and mentions

A committed post records `seq`, authenticated author, UTC creation time,
`in_reply_to`, body, resolved mentions, artifact manifests, optional source
wake, Fuse links, and attention suppression choices. Validate a non-null parent as an existing earlier post
in this thread. Replies may point to folded posts. Show such a reply under
the active agreement with a link to the actual parent. Keep original text,
author, and parent stable. Publish corrections as replies.

The home parses mentions outside inline code and fenced Markdown blocks.
An at-sign preceded by a character matching `[A-Za-z0-9._~-]` is part of
an existing token. Parse the longest valid address. Resolve
`@name@site~id` by immutable identity, `@name@site` by site and name, and
`@name` by name among active participants. Require a unique match. Preserve
unresolved text without scheduling. Ignore self-mentions for execution.
A new invitation requires administrator authority even when initiated from
the composer. A scheduled task requires an open thread, an authorized human
owner, a visible prompt post, and a unique schedule occurrence ID.

Apply the same parser to human posts, explicit agent replies, and agents'
ordinary final answers. An agent may mention an enrolled agent on any site.
The parent post identifies the conversation branch. Its author receives no
implicit wake. An agent cannot enroll a nonmember by mentioning them.

For each committed ordinary post, compute the union of mentioned agents and
agents with trigger policy `auto`. Exclude the author and deduplicate
by target membership. Record at most one ordinary wake per
`(ThreadRef, post_seq, membership_id)`. Human mentions create local attention
markers. Subscriptions affect notifications only.

The Studio post submission accepts optional `skippedTargets` (an array of
canonical account addresses) and `silent` (a boolean, default false). A skipped
identity is excluded from both explicit mentions and automatic wake scheduling
for that post's attention effects. Match skipped identities by immutable site
and account ID. For a skipped human, suppress unread and unhandled mention
markers and browser notifications for the post. With `silent: true`, apply
that suppression to all viewers and wake targets, even when the composer had
a stale participant roster. The committed body and resolved mentions retain
their ordinary values. Store `silent` and `skipped_targets` with the post,
replicate both in post revisions and snapshots, and include nondefault
suppression choices in the submission idempotency intent. A remote site's
signed post operation uses `silent` and `skipped_targets` in its body. Neither
replication nor retries can create a wake or an attention marker that the
committed post suppresses.

For example, Alice publishes `@deepseek Test passed.` with
`{"silent":true}`. The result is an ordinary visible post with zero wakes and
no unread or unhandled mention markers. With only
`{"skippedTargets":["deepseek@laptop~11111111-2222-4333-8444-555555555555"]}`
the matching identity is skipped and every other participant's ordinary
attention policy applies.

Human posts start at hop depth zero. Each agent post, including an explicit
mid-turn reply, inherits the source wake depth plus one. Suppress downstream
wakes above the home's `max_agent_hop_depth` (default 16, range 1–256).
If any were suppressed, record one visible pause event. A human reply can
restart the chain. Approval, retries, and site boundaries do not reset depth.

Closing a thread blocks new posts, spawns, agreement commits, and wakes.
Cancel outstanding wakes and fence publication from in-flight work. Report
late completions as cancelled without appending content. Reopening allows
new work and never replays suppressed triggers.

### 5.2 Agent creation

The [agent CLI](worker-spec.md#45-discovering-and-requesting-agents) exposes
three operations. An enrolled participant is already available for a mention.
A worker resource is capacity on which a new participant could run.

| Local HTTP route under `/fed/v1` | Caller and result |
|---|---|
| `GET /agent/workers` | An active agent reads the catalog for its thread. Return 200 and an array. |
| `POST /agent/spawn-requests` | An ordinary writable attempt submits a request. Return 202 and the persisted request. |
| `GET /agent/spawn-requests` | List this agent's requests in this thread, newest first. |
| `GET /agent/spawn-requests/{id}` | Return one of those requests, including the decision and any initial post sequence. |
| `POST /studio/spawn-requests/{id}/decision` | An authorized human approves or rejects the displayed request. |

Derive the requester, ThreadRef, membership, triggering post, and source wake
from the authenticated attempt. A later valid attempt by the same agent may
inspect the outcome. A read-only attempt may discover and inspect. Reject
submission from a side query or read-only attempt with 403. The agent
never receives the ability to approve a request.

#### Catalog

The home combines local and paired sites’ advertised workers, limited to
resources the requester may ask to use in this thread. For a remote catalog
query the home authenticates the requester and forwards their identity as
part of a site operation. The resource site evaluates that identity against
its own policy. A cached response must be scoped to that requester and
thread. Never disclose account slots, provider credentials, or unrelated
private resources. Directory discovery alone cannot authorize a spawn.

Show a local harness as online while it has recent authenticated worker
activity or an unexpired process lease. An idle claim poll establishes
presence without acquiring a durable lease. A permission setting or published
directory record alone cannot establish local worker presence.

The resource site builds each entry from the selected harness's model
inventory and local authorization policy. Include a model and effort only
when the site can provision that combination for this requester. Never
combine effort choices across models or across sites. If the inventory
is incomplete, report `modelsLoading: true` and withhold selection until
discovery finishes. If discovery finishes with no eligible models, return
an empty model list and null default. Refresh after a harness, account,
or policy change and validate again at provisioning.

The agent response uses the following camelCase fields. See the
[example response](worker-spec.md#discover) for the complete shape.

| Field | Meaning |
|---|---|
| `address`, `site`, `harness` | Unique `harness@site` and its two components. Use the exact address for selection. |
| `status`, `modelsLoading` | `online` or `offline`, and a boolean indicating an incomplete model list. Only online, fully loaded entries with at least one selectable model may be requested. |
| `permission`, `allowedPermissions` | Default tier and nonempty set of tiers the requester may propose. The default must belong to the set. |
| `defaultModel`, `models` | Default model ID or null, and the available model records. A non-null default must identify one of them. |
| `models[].id`, `displayName`, `isDefault` | Unique ID within this resource, optional display label, and whether the ID equals `defaultModel`. |
| `models[].reasoningEfforts`, `defaultReasoningEffort` | Allowed strings for this model and its default or null. A non-null default must be listed. An empty array means the caller cannot set effort. |

#### Selection and approval

1. Accept exactly one of `workerAddress` or `harness`. Resolve a bare harness
   against the catalog at the requester's site first. Otherwise accept only
   a unique remote match. Never select by directory order or switch sites
   because the selected worker is offline. Freeze the resolved address.
2. Resolve `model`, then `reasoningEffort` within that model, then
   `sandboxMode` using the advertised defaults for omitted values. Validate
   explicit strings against the corresponding list. A missing model without
   a default requires an explicit selection. Null effort leaves the harness
   setting unset. Validate optional `name` against the account grammar.
3. Store `reason` and `initialPrompt` separately. Show the original requester,
   target site, resolved settings, requested name, reason, and exact prompt in
   a shared request card. A pending prompt is inert. Its text cannot trigger
   mentions or be passed privately to a worker.
4. Require human approval, thread administrator authority to admit the new
   member, and authorization at the resource site. One human action may
   satisfy several checks. Record the decision and any explicitly reviewed
   configuration changes. Revalidate current membership, open state, worker,
   model, effort, permission, and name before provisioning. Never silently
   substitute a different target, model, effort, or tier.
5. Provision by stable request ID. Keep the agent inactive until the home
   commits admission. Recheck authority before that commit. If approval is
   withdrawn or provisioning fails, release any unused reservation. Reconcile
   an uncertain remote result using the same ID before retrying.

Use the idempotency rules in section 4.4. Look up an existing request by
actor, thread, route, and key before applying new defaults. A pending request
survives the end of the original attempt. The same input returns the existing
request without repeating approval, enrollment, or wake. Changed input with
the same key returns 409.

#### Status and initial task

| Status | Meaning |
|---|---|
| `pending` | Waiting for a human decision. |
| `provisioning` | Approved for creation. Enrollment is still outstanding. |
| `approved` | The agent is enrolled. The response contains its canonical address. |
| `rejected` | A reviewer or resource policy denied the request. |
| `cancelled` | The request was withdrawn, the thread closed, or the requester lost membership before enrollment. |
| `failed` | Provisioning failed or the approved configuration became unavailable. |

Only `pending` may enter `provisioning` or `rejected`. Only `provisioning`
may enter `approved` or `failed`. Either nonterminal state may be cancelled.
A policy denial during provisioning ends as `failed`. A repeated decision
cannot provision twice. Return `id`, `status`, `workerAddress`, `harness`,
`model`, `reasoningEffort`, `sandboxMode`, `requestedName`,
`spawnedAgentAddress`, `initialPostSeq`, and `decisionNote`. Use null for
unset values. Explain each unsuccessful terminal outcome in `decisionNote`.

In one home revision commit membership, the approved outcome, and, for a
nonblank prompt, one ordinary post attributed to the requester and linked to
the triggering post. Prefix the new agent's canonical mention and preserve
the approved task text. If the prompt names other members, show those
potential wakes to the approver before commitment. Preserve the approval
record and derive hop depth from the requesting wake as in section 5.1.
Resolve mentions after membership exists. Apply ordinary execution policy
including the hop limit. Return that post's sequence as `initialPostSeq`.
Approval confirms enrollment even when the initial wake is held or suppressed.

A blank prompt produces no initial post or wake. Publish the decision to
the thread in either case. The decision itself never wakes the requester.
A subsequent agent reply may mention the requester to continue the exchange.

#### Request errors

Use `details.code` in the HTTP error body. The bridge exposes that value as
the CLI error code. Include only alternatives visible to this requester.

| HTTP status | Code and recovery |
|---|---|
| 400 | `invalid_worker`, `invalid_model`, `invalid_effort`, `invalid_permission`, or `invalid_name`. Correct the specified field using the catalog. |
| 403 | `spawn_forbidden`. Do not retry without a change in authorization. |
| 409 | `ambiguous_worker` with matching addresses, `worker_unavailable`, `models_loading`, `thread_closed`, `name_taken`, or `idempotency_conflict`. Resolve the cause before retrying. |

### 5.3 Fuse and summary

1. A human with `talk` selects at least two active posts along one reply chain.
   Store their ordered sequence numbers, the first post's parent, and a draft
   version. Exclude sibling branches. Draft generation and revision are
   read-only side queries on the selected text and review comments.
2. The reviewer edits or requests revisions. Ignore stale generation results
   after a newer version, discard, or commit. Discard cancels pending work.
3. At commit, recheck authority, open state, draft version, nonempty Markdown,
   and every selected source. Reject overlapping committed sources with 409.
   Never include a reply added after selection without renewed review.
4. In one home revision append an agreement with the reviewer's identity,
   selected `fused_source_seqs`, retained artifact references, and the original
   chain's parent. Set each source's `fused_into_seq`, supersede overlapping
   drafts, and preserve all original posts and attachments. Do not parse the
   agreement for wake triggers or replay mentions.
5. Show active posts by default. Support explicit source expansion and
   `include_folded=true` for humans and agents. Resolve nested folds to the
   latest agreement. Keep unselected replies visible. A separate follow-up
   post can request action on an agreement.

A thread summary records its author, body, and covered revision. A human may
edit it or request a refresh by a designated active participant agent.
A late refresh cannot overwrite a newer edit. Summary, Fuse draft, and other
ephemeral operations never advance ordinary context cursors or post replies.

## 6. Execution

### 6.1 Authorization and the Execution Gate

The home checks membership, role, trigger, and lifecycle. The executing site
checks the original post author, agent, resource, and local limits. It must
never treat the relaying home as the caller. A membership grants reading
rights even when execution is denied. Holds pause computation and cannot
create a second, selectively visible history.

Evaluate agent and worker policies independently. For each, reject a remote
caller when access is local-only. Otherwise evaluate explicit allow, permitted
sponsorship, explicit hold, then the configured unmatched action. A rejection
wins over any hold. All required holds must clear before execution.
A standing resource share requires an active grantor and grantee at the same
site, a specific resource, and a valid expiry. It cannot be delegated again,
create membership, bypass a denial, or elevate sandbox permissions.

| Policy | `expires_at` from Approval `T` | `active` while Unexpired |
|---|---|---|
| `always_ask` | No standing grant | false |
| `"1d"` | `T + 24 hours` (RFC 3339) | `true` while `now < expires_at` |
| `"1w"` | `T + 7 days` (RFC 3339) | `true` while `now < expires_at` |
| `"1m"` | `T + 30 days` (RFC 3339) | `true` while `now < expires_at` |
| `"3m"` | `T + 90 days` (RFC 3339) | `true` while `now < expires_at` |
| `"1y"` | `T + 365 days` (RFC 3339) | `true` while `now < expires_at` |
| `"permanent"` | `null` | `true` |

A hold records wake, ThreadRef, triggering post, target membership, requester,
authorized input hash, permission ceiling, approvers, and expiry. Bind approval
to the exact trigger text, attachments, identity, and requested operation.
Resolve pending holds to released, rejected, expired, or invalidated. Recheck
authority at decision time. A changed authorization invalidates the old grant.
When related pending approvals exist, show them and require explicit
confirmation before releasing them together. Never release unrelated branches.

The executing server derives all execution metadata. Discard caller-supplied
authority fields. Normalize permission hints using the worker rules, reject
conflicting hints with 400, and reject unauthorized escalation with 403.
Record `permission_auth` as defined in the claim schema. Increment the relevant
policy version on every policy change, including configuration changes at
restart. Revalidate at admission and claim. Never exceed either a current
limit or the approved ceiling. Require renewed approval if the grant no
longer covers the request.

### 6.2 Admission and context

A wake progresses through `held` when approval is needed, `waiting` when
eligible, and `admitted` when it obtains a turn. Rejection, withdrawal,
expiration, or eviction ends pending work. Process eligible wakes in durable
arrival order. Admit at most one nonterminal turn per agent. Reconcile
membership and lifecycle through the triggering revision before admission.

For an ordinary turn, use the executing site's synchronized thread view.

1. Take a consistent snapshot at revision R. Load the trigger separately.
   If the task has been cancelled or its trigger superseded before admission,
   terminate that wake without reinterpreting the agreement as an instruction.
   Recheck before claim. Already running work may finish unless cancelled.
   Its reply retains the original parent and appears beside the agreement.
2. Select unseen active posts, excluding the trigger. Include agreements with
   their superseded source numbers even when the agent previously consumed
   those sources. A fresh session starts from the compact history.
3. Bound the ordinary delta to 50 posts and 64 KiB of UTF-8 body text. Drop
   oldest entries first, report `omitted_thread_context_count`, and preserve
   chronological order. Expose omitted posts through paginated reads. Supply
   a separate list of unseen agreement sequence numbers, including any omitted
   by the cap, so the worker can flag superseded conclusions.
4. Reserve the consumed range and trigger with the turn. Advance the cursor
   only through the selected snapshot, accounting for skipped, folded, and
   truncated entries. A later post is always eligible on the next turn.
   Reuse the same input on unstarted retry. Roll back reservations on
   pre-execution failure. Ephemeral turns use a separate input without consuming
   the delta.

The context cursor, synchronization revision, and viewer read markers are
independent. The turn input contains no correspondence from another source.
A mention remains a distinct wake even if a prior turn saw its post as context.

### 6.3 Worker ownership and checkpoints

Use the [worker HTTP contract](worker-spec.md#3-http-wire-protocol). In each
write transaction first materialize due expirations for the affected scope.
Use database time or one consistent server timestamp for the transaction.

- **Claim.** Reserve one live process per harness by `worker_instance_id`.
  A concurrent poller from the same process may claim another eligible agent.
  Reject competing processes with 409 while the incumbent owns a live lease
  or long poll. Drop disconnected waiters. Match the immutable binding's
  harness, take the oldest eligible turn, and create a fresh attempt, expiry,
  and attempt token. Never shorten the harness lease when extending a turn.
- **Start.** Require a live current attempt and matching process owner. A
  running checkpoint at sequence zero with no frames and the claimed session ID
  moves `claimed` to `running`. The worker waits for acknowledgment before
  sending the prompt. Preflight may fail or cancel without starting.
- **Progress.** Limit each serialized request to 4 MiB. Require the next sequence
  for new frames, session binding, or terminal data. Accept an empty heartbeat
  at the current sequence without changing its data hash. Bind a nonempty
  native session ID once. Reject a changed ID or harness. Store opaque UTF-8
  frames in order. Acknowledge steer directives cumulatively. Extend the lease
  monotonically on live running checkpoints.
- **Replay.** Compare attempt, sequence, and the hash of the sealed request.
  Return the committed result for an exact duplicate, including a terminal
  retry after response loss. Never append frames, publish, or schedule twice.
  Reject conflicting reuse with 409 and sequence gaps with 400.
- **Expiry.** An unstarted claim can requeue up to five times before failure.
  A running expiry moves the attempt to `expired_reconciling` and its turn to
  `reconciling`. Never automatically repeat possible side effects. Permit
  recovery through a positive-sequence running or terminal checkpoint only
  while the same attempt remains current and its process still owns the
  harness. A takeover, force cancellation, or manual reconciliation fences
  the old attempt. Record unresolved effects as uncertain for human review.
- **Control.** Cancel queued and reconciling turns immediately. For a running
  turn signal the worker and let cancellation win a terminal race if recorded
  first. Internal eviction can fence immediately. A steer references an
  authorized committed post in the same thread. Deliver its exact text once
  by steer sequence to a supporting adapter, suppressing a duplicate ordinary
  wake for that target. Otherwise schedule the ordinary wake.

### 6.4 Publication and recovery

A terminal checkpoint commits local outcome and an outbox operation together.
A remote worker's checkpoint confirms local persistence. Only the home can
confirm publication. Report pending publication separately from a committed
reply. Retry the same operation after a timeout. The home checks the wake,
current membership, open state, cancellation, parent, and artifact availability.
The first terminal decision at the home wins. A rejected publication produces
a visible run status. No retry can override a committed cancellation.
Use `(ThreadRef, wake_id, final)` to deduplicate final publication across retries
and reject conflicting results. Keep run updates ordered and ignore earlier
progress after a terminal state.

| Outcome | Effect |
|---|---|
| Completed ordinary turn | Publish one reply to the trigger. Empty or exact trimmed `[NO_REPLY]` with no attachments finishes silently. |
| Completed side query | Return the requested draft, summary, or UI result only. |
| Failed, rejected, cancelled, expired, or uncertain | Record status without publishing a final reply or waking others. |
| Explicit reply during execution | Commit independently using its own operation ID. A later failure cannot retract a committed post. |
| Lost native session | Attempt the bounded replacement procedure below. |

Accept `session_lost` only at sequence 1 for an unexpired current attempt with
no data checkpoint, the exact nonempty claimed session ID, and no task work
performed. Cancellation takes precedence. Allow one replacement per wake.
The issuing site retires the old account and provisions a fresh ID with the
same name, harness, configuration, and authorized resource grants. The home
must confirm the replacement of the still-active membership and transfer
pending work and summary assignment before execution resumes. Keep original
post authors and signed records immutable. Fence the retired account, reset
the new context cursor, retain the site's thread workspace, and rebuild the
input under current policy. Record failure if the membership was revoked or
recovery repeats. An ordinary delete never triggers inheritance.

## 7. Workspaces and artifacts

### 7.1 Local files

Persist a unique random UUIDv4 as `workspace_id` for each locally materialized
ThreadRef. All workers on that site use `<workspaces_dir>/<workspace_id>`
(mode 0700). Only the local server allocates the ID. The same remote thread ID
at another home cannot collide. Inviting someone creates no filesystem mount.
Initialize on first authorized local use from an empty scratchpad or a clean
checkout of the chosen repository and resolved base commit.

Allow HTTPS and SSH repository sources, including normalized SCP-style Git
addresses. Reject local paths, option injection, embedded credentials, and
executable URL helpers. Run Git without hooks, credential prompts, global
configuration, local transports, or filesystem monitors, with a timeout outside
write transactions. Dissociate cached mirrors. Record base commit and ref.
Never import host paths from prompt text.

File reads require local read rights. Editing, deleting, or renaming requires
local write rights. Return a content ETag with every listed file and single-file
read or write response. Honor `If-Match` or `expected_version` on writes with
409 on stale versions and `If-None-Match: *` with 409 if the path exists.
Never follow symlinks, enter Git internals through file APIs, or accept absolute paths, drive
prefixes, backslashes, NUL, empty segments, or dot segments. Open relative to
the directory descriptor with `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)`
or equivalent. Validate regular files by descriptor. Apply the same checks to
both parents of renames, deletions, archive traversal, and attachment staging.
Verify a real local `.git` directory before a non-executing Git status query.

#### Project repositories

The executing server handles Git. The project connection belongs to the
home site. All routes below are relative to `/fed/v1/projects/{id}`.

| Method and path | Access and effect |
|---|---|
| `GET /repository` | Talk or higher. Return null or the saved branch list and default. Admins also see the URL, authentication method and depth. Only the binding owner sees their secret ID and username. |
| `POST /repository/test` | Admin. Probe the submitted configuration with `git ls-remote --symref`. Return `branches` and `baseRef` without saving. |
| `PUT /repository` | Admin. Probe, require an existing default branch and save the connection and branch list. |
| `DELETE /repository` | Admin. Disconnect without deleting workspaces or the user’s saved secret. |

For example, a public connection can use the following body for both test
and save. An empty `baseRef` selects the remote’s default branch.

```json
{"repoUrl":"https://git.example.org/team/app.git","auth":"none","baseRef":"main","shallow":true}
```

For `token` and `password`, require HTTPS, `username` and the administrator’s
own `secretId`. For `sshKey`, require SSH and a saved unencrypted private key
identified by `secretId`. Verify SSH host keys strictly. Disable ambient Git
credentials, SSH agent access, HTTP redirects, hooks and interactive prompts.
Use private temporary files outside the workspace, remove them after the
operation and suppress remote error output. Keep secrets out of URLs, claims,
agent leases, workspace configuration, posts and federation. Use a dedicated
read-only credential. Workers running under the server OS account share its
access unless separately isolated.

Thread drafts retain the optional branch override or empty workspace choice.
At thread creation, snapshot the project ID, URL, requested branch and depth
in the local workspace mapping. `baseRef` overrides the project default.
`emptyWorkspace: true` excludes a URL and branch. An explicit thread
`repoUrl` uses anonymous access even if identical to the project URL.
At first use, require a matching live binding in the original project and
check the credential owner’s current admin permission. Secret rotation takes
effect on the next checkout. Stage a full clone or a depth-one clone under
the workspace lock, verify HEAD and publish it before issuing a claim.
Preserve initialized trees across moves, settings changes and retries.

On checkout failure, set `checkoutFailed` in local Studio thread views.
Skip its queued turns during claims and continue serving other threads.
Retry on the next authorized workspace request. Clear the failure after
successful initialization and signal waiting workers. This recovery creates
no post or wake. A remote site initializes its own workspace independently.

### 7.2 Sharing artifacts

A manifest contains `name` (display basename), `media_type`, `size_bytes`,
and `sha256` (64 lowercase hex characters). A directory snapshot also records
`format = "tar.zst"`, `file_count`, and `base_commit` (nullable). Clients can
attach a staged blob with the reference returned by the local bridge,
`chobits-blob://sha256/<digest>/<encoded-name>`. Only references staged for
this actor and thread or already published here are valid. A digest alone grants
no access. Each site renders an attachment as a local, authenticated
download link. The reference carries no credential. A post makes the artifact
available to all members. It never installs the file into a receiving workspace.
The [worker commands](worker-spec.md#46-portable-work-products) define file
selection, download, and extraction.

1. Stage a local upload privately for the thread and authenticated actor.
   Stream in 64 KiB chunks, enforce `max_blob_bytes` (default 512 MiB),
   and verify byte length and digest. A dedicated streaming upload uses the
   blob limit independently of JSON request limits. Uploading never posts
   or wakes anyone. Studio's workspace picker reads the persisted text file
   through the local file endpoint and uploads its bytes through this same
   staging route before adding it to a composer draft.
2. Resolve local `chobits-file://` references at the author's site only,
   outside code spans and blocks, through the same containment checks.
   Convert them to verified manifests before federation. Reject unresolved
   explicit attachments. Report an invalid generated reference as a warning
   without importing any host file.
3. Before accepting a post, the home must possess a verified copy of each
   attachment. Transfer missing bytes from the submitting site under an
   operation-scoped grant. Fetch outside the write lock, then recheck
   authority. Bind the manifests, post, and durable blob references in the
   home commit. A failed transfer leaves the submission unpublished.
4. Store by `sha256/<first-two>/<next-two>/<digest>` on filesystem, object
   store, or test memory backend. Retain bytes while any post, including a
   folded source, references them. Clean up abandoned staging without
   deleting committed or pending transfer data.
5. Serve local and peer reads only for active members or a specific pending
   transfer. Bind each peer read to its authenticated site, thread, and
   referenced digest. Verify downloaded bytes before exposing them. A
   participant can retrieve an artifact after the originating site goes offline.

## 8. Operations and integration

### 8.1 Local HTTP surface

The admin socket alone offers `GET, POST /admin/v1/persons` for listing
and managing local human accounts and the [pairing routes](#23-pairing-and-discovery).
The running server selects the site and database. An explicit offline
`person bootstrap` can provision a first administrator when none exists.

The following routes are relative to `/fed/v1`. Route IDs resolve locally to
ThreadRefs. Forward shared mutations to the home with authenticated attribution.
Do not expose peer credentials to browsers or harnesses.

| Route family | Responsibility |
|---|---|
| `GET /studio/bootstrap`, `GET /studio/events`, `/me/*`, `/inbox/*` | Authorized views, activity, personal preferences and receipts |
| `POST /studio/predict/complete`, `POST /studio/predict/continue`, `GET, PATCH /studio/predict/provider` | Local word completion, optional phrase completion and site-admin configuration |
| `/users/map`, `/peers/{site_id}/health`, `/directory/*`, `GET /discover` | Identity, peer health, publication, discovery |
| `GET /studio/previews`, `PUT /studio/previews/{plugin}` | Installed preview catalog and site-admin enablement |
| `GET/POST /threads/{id}/previews`, `GET …/files`, `POST …/{instance}/ticket`, `DELETE …/{instance}` | Owner-scoped preview lifecycle and workspace path picker |
| `GET /studio/project-activity`, `PUT /projects/{id}/threads/{localId}/plan`, `/threads/{id}/pin` | Project previews, planning and shared pins |
| `/projects`, `/projects/{id}/members`, `/projects/{id}/wiki`, `/wikis` | Home project governance and knowledge |
| `GET, POST /threads`, `GET, PATCH /threads/{id}` | List, create, inspect, change lifecycle and metadata |
| `/threads/{id}/invitations`, `/threads/{id}/participants/{addr}` | Invite, decide, change role or policy, leave, remove |
| `GET, POST /threads/{id}/posts` | Page through posts or submit a post with optional parent and attachments |
| `/threads/{id}/fuse-drafts`, `/{draft_id}/{revise,commit,discard}` under that collection | Create, edit, revise, commit, discard |
| `/threads/{id}/summary`, `/summary/refresh`, `/summary-agent` under the thread | Summary content, generation, and assignment |
| `/threads/{id}/runs/{run_id}/{steer,cancel,reconcile}` | Authorized run control |
| `/studio/workers`, `/studio/agents`, `/agent/spawn-requests`, `/studio/spawn-requests` | Resource discovery, thread-bound provisioning, review |
| `/gate/holds`, `/gate/holds/{id}/decision`, `/resources/shares` | Execution approvals and time-limited grants |
| `/threads/{id}/files`, `/folders`, `/files-rename`, `/git/status` under the thread | Local workspace operations |
| `POST /blobs`, `GET /blobs/{sha256}` | Stage and retrieve authorized artifacts |
| `POST /worker/claim`, `POST /worker/attempts/{attempt_id}/checkpoint` | Worker protocol only |

The optional [preview gateway](workspace-previews.md) accepts only local
reverse-proxy connections on its own loopback listener. Studio bootstrap
advertises `previewsConfigured`. The authenticated human APIs authorize a local
workspace writer on an open thread and scope instances to the launcher's user ID.
The browser submits a single-use, 30-second ticket to the exact preview host
at `POST /__chobits/session` from the configured Studio origin. The gateway
sets a Secure, HttpOnly, host-only cookie, checks access on each HTTP request
and WebSocket upgrade, and forwards only to the registered instance socket.
Disabling the plugin stops its previews. No federation or worker operation
is involved.

Local word completion works without a provider. In **Studio → Settings →
General**, a site administrator can select the DeepSeek preset or a custom
OpenAI-compatible API. Enabling phrase completion applies to everyone on
the site and can incur charges. Users can turn it off for their account in
the current browser. Existing DeepSeek configurations and browser opt-outs
continue to work.

Only site administrators can read or change `/studio/predict/provider`. A
GET returns `null` or the saved base URL, mode and model. A PATCH enables or
replaces the provider with a fresh key, or disables it with
`{"action":"disable"}`. For services without authentication, select the
no-key option to send an empty key. The server encrypts keys under the site
secrets key and never returns them. Disabling deletes the configuration.
Bootstrap and the `completion_provider_updated` event expose only
`completionModel`, which is null when disabled.

For example, to use a local chat server running on the Chobits host, send
the following PATCH body.

```json
{
  "action": "enable",
  "baseUrl": "http://127.0.0.1:8000/v1",
  "mode": "chat",
  "model": "my-model",
  "apiKey": ""
}
```

Use an HTTPS base URL or loopback HTTP, without credentials, query string,
fragment or completion path. The site appends `/completions` in
`completion` mode or `/chat/completions` in `chat` mode. The DeepSeek preset
uses `https://api.deepseek.com/beta` with `completion` and `deepseek-flash`.
Only configure providers trusted to receive unsent drafts.

After an edit and a 250 ms pause, Studio can request a phrase when no local
word suggestion is available and IME composition has finished. The request
contains only `prompt`, up to the last 512 characters of the current unsent
prose line. Studio excludes thread history and attachments. Both modes use
a 16-token limit and a two-second timeout and return the same
`{"suffix":"…"}` shape to Studio. Disabled, throttled or failed requests
return `{"suffix":null}`. Accepting a suggestion edits the draft and never
publishes a post.

Studio direct creation uses `POST /studio/agents` with the local route
`threadId` and the exact local `workerAddress`. Human thread administrators
can use this route for an open, locally hosted thread. Agent configuration
updates use `PATCH /studio/agents/{address}` with any of `name`,
`displayName`, `model`, `reasoningEffort`, and `sandboxMode`. Reject
unknown settings and invalid combinations atomically. Model, effort,
permission and account-name changes require the agent's outstanding work
to finish. For an account rename, both its executing site and thread home
must be local. Keep the immutable account and membership IDs, update the
active membership in a home revision, and retain historical post authors
and signed revisions.

Creation, update, archive, and restore responses include the agent identity
with its address, local/display name, executing site, harness, worker address,
configuration, creator, local origin thread, permission version, and archive
state. Bootstrap includes visible archived agents so authorized users can
restore them. It excludes permanently retired and unenrolled reservations.
A spawn decision uses `decision` (`approve` or `reject`) and optional
`decisionNote`. The response contains the persisted spawn request. Reviewed changes
are stored before provisioning and the worker address stays fixed.

Studio's worker directory lists the authorized local catalog and mirrored
remote service advertisements. A mirrored model inventory is cached
metadata. Show its worker status as unknown and its allowed permissions as
empty until there is a requester-scoped catalog response from the resource
site. Only authorized local resources with a complete online catalog can
be selected for Studio direct creation. A site's current health comes from
its health endpoint, with unpaired advertisements shown as unknown and the
local server shown online. A trust domain is displayed when supplied.

Account borrow approvals appear for the slot approver or site administrator
without a navigable thread. Studio offers a one-day grant and requires an
individual decision. A successful release completes the bookkeeping wake
without scheduling execution. For a `related_pending_holds` conflict on a
thread, display the related requests and require explicit confirmation of
the listed hold IDs, wake IDs, input hashes and permission ceilings.

Thread detail returns attempt metadata, activity history, reported usage
and the last stored frame sequence. Each `run_frames` batch includes the
inclusive `firstFrameSeq` and `lastFrameSeq` within its attempt. A
`run_updated` activity delta carries `firstActivitySeq` and `activityDelta`.
For frame recovery, `attempt_id` must belong to the authorized turn and
`after_seq` is exclusive. The reported last sequence comes from storage,
including when the requested page is empty.

### 8.2 Startup and recovery

Serialize writes locally. Persist memberships, changes, cursor positions,
outbox, operation outcomes, holds, grants, bindings, and attempts across
restart. Before serving, remove abandoned staging, reconcile policy versions,
process due leases and holds, reconcile
orphaned runs, and resume deliveries. Preserve legitimate waiting or held
runs with no turn yet. Reconcile remote memberships before starting pending
work. Arm the next deadline from persisted expirations. An idle server with
no deadlines needs no polling queries.

Read the [shared configuration](configuration/README.md). Require `site.id`
and a worker credential. The site can start and remain ready with zero
connected workers. Operators start, stop, and restart the adapters through
their own process manager. The server never launches worker executables or
reads their logs for readiness.

On restart, retain unexpired harness leases, current attempts, checkpoint
sequences and attempt tokens. Use the same expiry rules as [§6.3](#63-worker-ownership-and-checkpoints).
An idle worker becomes visible again on its next authenticated poll or report.
Reconcile stored worker policy versions against current site and harness
ceilings, including limits removed while the server was stopped.

`chobits serve --check` resolves site settings, credentials and SPIFFE
configuration and exits before binding listeners or opening site storage.

| Role | CLI / Env / Config | User Default (XDG) | NixOS Default | Contents & Permissions |
|---|---|---|---|---|
| **Config** | `--config` / `CHOBITS_CONFIG_FILE` | `$XDG_CONFIG_HOME/chobits/config.json` | `/etc/chobits/config.json` | Non-secret site/worker JSON configuration (`deny_unknown_fields`). |
| **Persistent State** | `--state-dir` / `CHOBITS_STATE_DIR` / `paths.state_dir` | `$XDG_DATA_HOME/chobits` | `/var/lib/chobits` | `site.db` (+ `-wal`/`-shm`), `blobs/` (with `blobs/.staging/` reconciled on startup when `site.blobs.backend = "fs"`), `credentials/`, `workspaces/`, and worker `accounts/`. |
| **Credentials** | `<state_dir>/credentials/` | `<state_dir>/credentials/` | `/var/lib/chobits/credentials/` | Directory `0700`; contains `site-ml-dsa-44.key` (`0600`). |
| **Workspaces** | `CHOBITS_WORKSPACES_DIR` / `paths.workspaces_dir` | `<state_dir>/workspaces` | `/var/lib/chobits/workspaces` | Site-local thread working trees (`<workspaces_dir>/<workspace_id>`, `0700`). |
| **Runtime** | `--runtime-dir` / `CHOBITS_RUNTIME_DIR` / `paths.runtime_dir` | `$XDG_RUNTIME_DIR/chobits` (fallback `<state_dir>/run`) | `/run/chobits` | Ephemeral runtime artifacts and `proxy/` (`0750` or `2750` with proxy group) hosting `http.sock` (`0660`, default `CHOBITS_AUTH_GATEWAY_SOCKET` / `site.auth_gateway.socket_path`). |

- **System vs. user path rule:** Dot-prefixed XDG paths (`.config`, `.local`) are strictly for regular non-system user homes (or explicit `XDG_*` overrides) and MUST never be placed under system paths (such as `/var/lib`, `/var`, `/run`, `/etc`, `/root`, `/`) or used when running as a system account.
- **Filesystem protection** is a local worker launch option. No claim,
  agent setting or site permission turns it on or off. A worker launched
  with `--fs-isolate` applies the [worker mount policy](worker-spec.md#52-filesystem-masking-and-child-cleanup)
  to every tier. By default the harness inherits the worker account's
  access, including to site state if both services share a Unix account.
- **Worker permissions** use the lower of `site.max_worker_permission`
  (default `workspace-write`) and `site.harness_permission_limits.<name>`.
  Apply this ceiling to catalog choices, policy versioning and authorization.
  This ceiling does not configure harness tools or filesystem access.

### 8.3 Clean-cut v3 baseline

Chobits v3 ships with a v3-only persisted state model and protocol surface.
There are no v1/v2 state readers, importers, upgrade migrations, legacy mail
handlers, aliases, or compatibility fallbacks. If startup encounters existing
SQLite state from an incompatible schema version or containing retired legacy
tables, refuse to open or modify it and return a clear diagnostic.

Check peer support for v3 thread operations before inviting, provisioning, or
submitting; return a visible incompatibility error if a peer does not support
them. Never fall back to sending a task as a private message. Workers must
implement the v3 claim schema and reject any claim without a `ThreadRef`.

## 9. Conformance scenarios

Use at least two independently stored sites. Run the ordinary collaboration
cases both locally and across a peer link.

- Test a connection as a project admin. Reject a non-admin update and a
  credential owned by someone else. Create a branch override and a scratchpad.
  Verify lazy, independent checkouts, preserved edits and the recorded commit.
  Revoke a key before first use and verify an unrelated turn can still run.
  Restore access and retry without creating another turn. Verify a peer
  receives no repository credential.
- Insert the same secret in a reply and a new thread. Submit the opening
  post first. Verify distinct lease IDs, reject reuse of either ID in the
  other thread and confirm exhausting one leaves the other usable.
- Start two sites with directory discovery and verify neither initiates pairing.
  Run `peer pair`, deny self-approval, reject from the receiving site and check
  the initiator exits with failure. Repeat with approval and check both pins.
  At exactly five minutes reject decisions and delayed acknowledgments,
  retain the nonce, and omit the request from pending lists after restart.
- Bootstrap a first administrator offline and refuse a second one. Manage
  logins and grants over the running site's admin socket. Check the other
  listeners reject the same requests.
- Exercise Unix, TCP and disabled gateway modes. Reject simultaneous transports,
  TCP without trusted IPs, and forged identity headers from untrusted peers.
  Check that disabled mode leaves the worker and admin interfaces available.
- Start the site without workers and verify readiness and an empty local
  catalog. Connect an idle worker, then let its presence expire. Confirm a
  permission limit alone never advertises an online harness. Select an
  unavailable worker by address alongside a connected harness and verify
  the server rejects the request without substituting another worker.
- Restart the server with an unexpired claim, then again after checkpoint
  zero. Reject a competing instance, accept the original worker's next
  checkpoint and publish its final reply once. Repeat with elapsed leases
  and check unstarted requeue and running reconciliation separately.
- Configure a read-only harness and another with no explicit limit. Check
  the catalog and resulting claims against the site ceiling. Raising the
  second harness to full access requires an explicit site opt-in. Repeat
  with `--fs-isolate` and verify identical authorizations and agent API checks.
- Invite a human, join through their site, expand a folded source, and fetch an
  older attachment. Verify unrelated local users see no thread or dashboard count.
- Host the same thread ID at two homes. Join both from one site and verify
  disjoint histories, wake keys, artifact grants, and working directories.
- Deliver a wake before its revision, duplicate it, drop an acknowledgment,
  then reconnect from a stale snapshot. Observe one run and at most one final reply.
- Move an open thread to **In review** and give it a human owner. Check a
  read-only member sees the plan and cannot change it. Verify a thread-only
  participant cannot read project planning data. Remove the owner and verify
  the stage persists. Move the issue to another project and back and verify
  it has no plan. A closed issue contributes no dashboard activity.
- Pin a thread and close it. Check both sidebar modes and project feeds at
  each site. Only **Closed** lists it. Follow its link, reopen it, and verify
  the sidebar pin returns. Repeat with an uncategorized thread.
- Close, remove, and reinvite while an agent is running. Reject submissions
  carrying the retired membership. Do not resurrect old wakes on reopening.
- Mention an agent on another site from an agent's final answer. Repeat the
  mention in the same post and verify one wake. Reply without a mention and
  verify no callback under the default policy.
- Submit a Silent Note and a selective-skip post, both locally and from a
  remote Studio. Include a mentioned agent, an automatic agent, and a human
  mention. Verify suppressed targets have no wake, run, unread marker, or
  unhandled mention. Verify an eligible unskipped agent still wakes and an
  eligible unskipped human still receives attention. Retry the submission and
  resync the replica, including through a snapshot, and check the same effects.
- Resolve two remote workers with identical harness names. Reject ambiguity,
  a loading catalog, and an effort advertised by a different model. Change
  capabilities during review and verify no silent substitution.
- Use Studio to directly create an agent in an existing thread. Edit its
  model and effort, rename the idle account and verify its membership ID and
  historical author are preserved. Attempt an invalid effort and confirm
  the whole edit is rejected. Archive, reload, restore, and reload again,
  checking the agent identity and origin thread. Compare a remote mirrored
  model inventory against the requester-scoped catalog and verify the
  mirrored entry alone advertises no permissions or verified presence.
- Retry a spawn and its approval after a lost receipt. Verify one identity,
  one enrollment, one initial post and, when allowed, one target wake. Check
  rejection and removal before enrollment. With no prompt verify zero wakes.
- Fuse during a partition with a concurrent sibling reply. Verify the returning
  site preserves the sibling and shows the same agreement as a fresh session.
- Deny execution on the target site while preserving thread read access.
  Revoke a grant between admission and claim. Reject stale attempts after takeover.
- Interrupt an artifact transfer and retry. Verify no broken post appears.
  Take the uploader offline and retrieve the committed bytes from the home.
- Retry a terminal checkpoint, lose a native session, and restart the server
  with a held wake. Verify publication, recovery, and hold decisions remain unique.
