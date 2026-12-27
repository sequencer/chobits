# Studio API audit

## Follow-up verification on 28 December 2026

The fixes address the findings recorded below. The original reproductions
describe the earlier build and are retained for regression testing.

- With two local development identities, the production client created a
  project with an initial member, changed that member's permission, reset
  its color and created a thread. A saved draft retained its selected agent
  and submitting it provisioned the agent in the new thread.
- The client received a minted lease, rejected a stale workspace save with
  HTTP 409 and published a renamed workspace file as a blob attachment.
  Silent Note produced no runnable work. Separate tests covered selective
  suppression across two local federated sites and on snapshot recovery.
- A fresh Chromium session showed a real mention before opening the thread.
  The agent count excluded queued work and increased after a claim.
  During the bulk action animation, the second identity submitted another
  mention. The browser acknowledged through post 5 and post 7 stayed unread
  and visible after reload.
  The worker's two checkpoint batches streamed frame ranges 1–1 and 2–2.
  A reload restored the trace and settled the repeated tool ID.
- An account owner granted one day of borrowing in Chromium. The requester
  subsequently received `already_allowed`. After restart, bootstrap returned
  one worker account, team, cronjob, secret, resource share and approval.
  Automations showed the saved job and the sidebar showed six messages.
- The production build and typecheck passed. Studio passed 296 tests and
  Rust passed 163 tests with one ignored benchmark.

These checks used temporary data and controlled worker protocol traffic.
They did not exercise a deployed peer, provider authentication, live model
inference or every UI interaction. The related-hold conflict was checked
against the wire contract.

## Original audit

28 December 2026 · Working tree based on `3b27ad9`, including uncommitted changes

**Studio uses a real backend. Several features fail or display misleading results.**
All 102 HTTP method and path pairs in the Studio client have Rust handlers.
Four ordinary requests failed because the client and server disagree on field
names. Several other operations returned HTTP 200 despite missing or unintended
effects. The most serious example is Silent Note scheduling an agent.

## Scope and evidence

I ran the normal Vite build in Chromium against the local Rust server, two
development proxy identities, a temporary SQLite database and a temporary
workspace. I also bundled the actual TypeScript HTTP client and called its
exports against that server, forwarding relative URLs to the local proxies.
I compared HTTP responses with the normalized client values, browser views,
SQLite rows and files on disk. I restarted the site to distinguish persistence
from browser state.

The inventory covers 100 request functions, the event stream and blob download.
It includes six list helpers with no production callers identified by source
search. These are the helpers for Fuse drafts, thread invitations, workers,
approval history, gate holds and cronjobs. Some screens obtain equivalent data
from bootstrap or thread detail. The inventory measures API coverage. I tested
selected workflows through Chromium and did not click every control.

The local worker catalog went from empty to showing `codex@audit` when I
connected an isolated `codex-chan`. The worker had no provider login. I used
controlled worker protocol messages for model catalogs, account challenges,
balances, checkpoint data and agent responses. The site handled those messages
and stored real records. No provider login, live quota, model inference, deployed
site, production identity gateway or live remote peer was verified.

The production entry is [main.tsx](../studio/src/main.tsx). [Vite](../studio/vite.config.ts)
selects a separate [demo entry](../studio/src/demo/main.tsx) in demo mode.
The production session requires an authenticated viewer. Browser layout, zoom,
notification permission, drafts in the composer and unsaved edits are local
state. Saved new-thread drafts and user preferences have server routes.

## Highest impact findings

| Issue | Reproduction and evidence | Source |
|---|---|---|
| Silent Note can wake an agent | In Chromium, mention an enrolled agent and press Alt+Enter. The request included that address in `skippedTargets`. Post 12 created both a waiting `thread_wakes` row and a waiting `thread_runs` row for that agent. The server request type ignores this field. Do not rely on the skip controls to suppress execution. | [Composer action](../studio/src/api/store/composer.ts#L108), [SubmitPostReq](../src/federation/studio_store.rs#L137) |
| Workspace file attachment disappears | Select a workspace file and send it with text. The composer showed the file. The browser sent only `body` and `inReplyTo`. Post 13 had zero attachments after reload. The adapter drops a plain `chobits-file://` selection without a digest. A separate local file upload returned the original bytes on download. | [Picker](../studio/src/features/thread/Composer.tsx#L373), [serializer](../studio/src/api/wireAdapters.ts#L112) |
| Concurrent workspace edits can be overwritten | The file list omitted ETags and the JSON client discarded the PUT response header. With an intervening disk edit, an explicitly versioned stale PUT returned 409. Repeating the editor's unversioned save returned 200 and overwrote the intervening edit. The editor marks content saved before the response and only restores the old saved value on 409. | [Workspace actions](../studio/src/api/store/workspace.ts#L93), [file API](../src/federation/http.rs#L2964) |
| Secret leases are minted but lost by the client | A mint request produced one lease in the HTTP response and in the access history. The client returned zero because it reads `.leases` from an array. Revocation using the stored ID succeeded. Repeated attempts can create additional leases. | [Client](../studio/src/api/httpClient.ts#L915), [handler](../src/federation/http.rs#L3867) |
| Activity can falsely report no work | A second identity mentioned the viewer in post 11. Bootstrap contained `unhandledMentionSeqs: [11]`. On a fresh Activity page Chromium showed zero mentions and zero running agents. Opening the thread and returning showed one mention and three agents, including one queued run. A fresh project view also showed zero messages in the sidebar for a thread with 13 posts. These counts depend on loaded timeline items. | [Dashboard](../studio/src/features/dashboard/ActivityDashboard.tsx#L205), [attention selector](../studio/src/api/studioDerived.ts#L342), [sidebar](../studio/src/features/sidebar/LeftSidebar.tsx#L167) |
| Bulk handling can clear unseen mentions | Sending a watermark of 1 to `POST /inbox/mentions/handle-all` cleared the unhandled mention at 11. The handler does not read the watermarks. The read-all handler also clears all unread receipt rows after processing watermarks. | [Activity actions](../studio/src/api/store/activity.ts), [handlers](../src/federation/http.rs#L3359) |

### Four requests rejected by the server

Each failed using the Studio payload. A control request against the same
operation with the server's expected fields succeeded.

| Action | Studio sends | Server expects | Observed |
|---|---|---|---|
| Spawn in an existing thread | `originThreadId` | `threadId` | 404, empty thread ID. Spawning as part of new-thread creation succeeded separately. |
| Approve or reject a spawn request | `action`, `note` | `decision`, `decisionNote` | 422, missing decision on rejection. Both buttons use the same input type. |
| Change project member permission | `permission` with address in URL | `address` also required in body | 422, missing address |
| Rename workspace file or folder | `fromPath`, `toPath` | `from`, `to` | 422, missing from. The original path remained on disk. |

Compare [Studio requests](../studio/src/api/httpClient.ts) with
[the server request types](../src/federation/studio_store.rs#L270)
and [RenameBody](../src/federation/http.rs#L3598).

### Records missing on reload

After restart the boot ID changed. Each row below had **one SQLite record and
one record in its authenticated GET response**. All six properties were absent
from [bootstrap](../src/federation/studio_store.rs#L5892).
[Studio initializes each to an empty array](../studio/src/api/store/state.ts#L40).
I observed empty views in Chromium. Some records appeared during a live
session through events or mutation responses.

| View | GET under `/fed/v1` | Missing bootstrap key | Additional evidence |
|---|---|---|---|
| Automations | `/cronjobs` | `cronjobs` | Running the job published post 3. Reload kept the post and changed the thread's job count from one to zero. The list helper reads `.cronjobs` from an array. |
| Secrets | `/me/secrets` | `secrets` | The list helper reads `.secrets` from an array, so a refresh also drops existing entries. |
| Teams | `/studio/teams` | `teams` | The team event triggered a list request. Fresh Directory showed zero teams. |
| Worker accounts | `/studio/worker-accounts` | `workerAccounts` | A protocol test slot with a reported balance existed when the fresh Directory showed zero accounts. |
| Resource Control | `/resources/shares` | `resourceShares` | The policy update returned an active one-day grant. Studio has no list helper for this route. |
| Approval History | `/me/approval-history` | `approvalHistory` | Rejecting an account borrow request recorded a decision. The history helper returned it, but the screen showed zero. |

See [list decoders](../studio/src/api/httpClient.ts#L891) and
[event handling](../studio/src/api/studioEventStream.ts#L298).

### Other confirmed gaps

- **Project setup.** Creating a project with one additional member returned
  only the creator. The other identity could not see the project. Adding that
  member separately worked. Resetting blue to the default color with
  `color: null` returned blue. See [creation](../src/federation/studio_store.rs#L6004)
  and [update](../src/federation/studio_extras.rs#L2012).
- **Agent settings.** PATCH returned `updated: true` for changes to name,
  model, reasoning effort and sandbox mode. Only sandbox mode changed.
  A separate display name update worked. [The handler](../src/federation/http.rs#L3498)
  only implements those last two fields. [Bootstrap](../src/federation/studio_store.rs#L5807)
  excludes archived agents and omits `workerAddress` and `originThreadId`.
  The archived identity disappeared on refresh. The restore route still
  worked by address. The [profile editor](../studio/src/components/IdentityPopover.tsx#L119)
  requires a worker address.
- **Account borrowing.** A second user requested a slot and the API returned
  `hold_created`. Bootstrap included a pending hold for `_slot_borrow`.
  The dashboard showed only the unrelated spawn request. The
  [selector](../studio/src/api/studioDerived.ts#L228) filters out holds without
  a visible thread and the [action](../studio/src/api/store/approvals.ts#L39)
  rejects them. Calling the decision endpoint directly succeeded.
- **Run details and traces.** A worker checkpoint produced a stored tool
  activity retrievable from `GET /turns/{turn_id}/activities`. Studio has no
  caller for that endpoint. [Thread detail](../src/federation/studio_store.rs#L2782)
  omitted events, attempt ID and last frame sequence. The client normalized
  the run to zero events. Two further checkpoint batches stored frames 1
  and 2 correctly. Both live [frame events](../src/federation/worker_api.rs#L3867)
  omitted the sequence range, so [Studio](../studio/src/api/studioEventStream.ts#L175)
  numbers both batches from 1 and [merges by sequence](../studio/src/api/runStream.ts#L19).
  This can replace earlier frames. [Automatic recovery](../studio/src/api/runStream.ts#L13)
  also needs a known last sequence. The frames route only uses `after_seq`
  and returns the current attempt even when a client passes `attempt_id`.
- **Directory accuracy.** Chromium rendered `undefined (codex@audit)` and a
  blank trust domain. [The UI types](../studio/src/types/models.ts#L55) require
  worker names and site metadata absent from the payload. Local workers are
  [discovered from polls and leases](../src/federation/studio_store.rs#L4240).
  A live lease can outlast a process.

### Additional source findings

These paths were inspected in code without a live remote peer or a multi-hold
approval scenario.

- [Site bootstrap](../src/federation/studio_store.rs#L5776) labels unblocked
  remote sites online. [The worker list](../src/federation/http.rs#L2672)
  assigns mirrored services online status and a fixed set of permissions.
  These fields do not establish current peer reachability or execution rights.
  Studio's initial catalog is local.
- [The gate](../src/federation/gate.rs#L823) returns
  `related_pending_holds` and expects `confirm_related_holds`.
  [Studio's conflict check](../studio/src/api/studioHelpers.ts#L49) only
  recognizes `unapproved_related_holds` or `rejected_related_holds`,
  and the [decision request](../studio/src/api/httpClient.ts#L721) uses
  different confirmation fields. The holds list also returns an array while
  the unused client helper declares an object with a `holds` field.

## Positive checks and test coverage

- Chromium created a project, a thread and a reply. The reply survived reload.
  A scheduled post appeared via SSE. Project activity fetched live previews.
  After restart the board displayed the saved In review stage, high priority and owner.
- The API handled two-user invitations, membership, thread moves, pins,
  drafts, wiki changes, explicit summaries and a Fuse review and commit.
  A summary refresh with an assigned agent returned a wake ID.
- The workspace API read disk contents and Git reported the actual test
  branch, changed file and original HEAD text. Blob upload and download
  round-tripped the test bytes.
- The test worker claimed a turn, checkpointed frames and completed a turn.
  Steering referenced a committed post. Cancellation succeeded and reconciliation
  succeeded after lease expiry. External provider execution remains unverified.
- Inside `nix develop` the normal Studio typecheck, 267 tests and production
  build passed. `cargo test --locked --tests --no-fail-fast` passed 161 tests
  with one ignored benchmark, including 20 Studio backend scenarios.
  These suites passed with the integration failures above.
- Thread history and tests changed in the shared workspace during the audit.
  On the recheck, all 20 enabled Studio backend scenarios passed. The updated
  client and server returned posts 5–7 for `before=8&limit=3` and 8–10 for
  `after=7&limit=3`. Sending both cursors returned 400 as expected.
  The updated Studio suite had **271 passes and one failure**.
  [The history test](../studio/src/api/store/postHistory.test.ts#L36) expects
  150,001 retained items. [The new history limit](../studio/src/lib/threadHistory.ts#L3)
  keeps 200. Resolve that expectation before treating this suite as green.
  The full browser walkthrough used the earlier build.

## Suggested regression checks

1. Use an isolated site with two users and a worker protocol fixture. Verify
   the wake and receipt effects of Silent Note and skip controls, then check
   that posted attachments remain downloadable after reload.
2. Round-trip every write with the production TypeScript client. Assert the
   persisted values, including changes made by a second workspace writer.
3. Load a fresh browser on Activity, Directory, Settings and Automations
   before opening any thread. Compare each count and record with its API.
   Repeat after restart and after SSE reconnect.
4. Compare two batches of streamed frames with the persisted frame list.
   Exercise borrowing, related hold confirmation, spawn decisions and restored
   agents. Verify live peer and provider status separately in a configured environment.

## HTTP inventory

The paths below share the `/fed/v1` prefix. Status codes are observations from
the local probes, including selected negative cases. A 200 establishes that
the server accepted a request. Refer to the findings for response handling,
persistence and UI behavior. Direct spawn returned 404 with Studio's input,
200 with corrected input and 409 for a duplicate name. The 400s were for a missing summary
agent and mutually exclusive pagination cursors. Other 409s were expected for stale file
versions or premature reconciliation. The three 422 rows show the unmodified
client requests. Their successful control requests used corrected JSON.

| Method and path | Studio function | Rust handler | HTTP |
|---|---|---|---|
| `POST /blobs` | `apiUploadBlob` | `upload_blob_human` | 200 |
| `GET /blobs/{sha256}` | `resolveBlobHttpUrl` | `download_blob_human` | 200 |
| `POST /cronjobs` | `apiCreateCronjob` | `create_cronjob` | 200 |
| `GET /cronjobs` | `fetchCronjobs` | `list_cronjobs` | 200 |
| `PATCH /cronjobs/{job_id}` | `apiUpdateCronjob` | `update_cronjob` | 200 |
| `GET /cronjobs/{job_id}` | `fetchCronjobDetail` | `get_cronjob_detail` | 200 |
| `DELETE /cronjobs/{job_id}` | `apiDeleteCronjob` | `delete_cronjob` | 200 |
| `POST /cronjobs/{job_id}/run` | `apiRunCronjobNow` | `run_cronjob_now` | 200 |
| `GET /gate/holds` | `apiListGateHolds` | `list_holds` | 200 |
| `POST /gate/holds/{hold_id}/decision` | `apiDecideExecutionHold` | `decide_hold` | 200 |
| `PATCH /gate/policy` | `apiUpdateGatePolicy` | `update_studio_gate_policy` | 200 |
| `POST /inbox/mentions/handle-all` | `apiHandleAllMentions` | `handle_all_mentions` | 200 |
| `POST /inbox/read-all` | `apiMarkAllRead` | `mark_all_threads_read` | 200 |
| `GET /me/approval-history` | `apiListApprovalHistory` | `list_approval_history` | 200 |
| `PUT /me/pinned-threads/{thread_id}` | `apiPinUserThread` | `pin_user_thread` | 200 |
| `DELETE /me/pinned-threads/{thread_id}` | `apiUnpinUserThread` | `unpin_user_thread` | 200 |
| `PATCH /me/preferences` | `apiUpdatePreferences` | `update_my_preferences` | 200 |
| `POST /me/secret-leases/{lease_id}/revoke` | `apiRevokeSecretLease` | `revoke_my_secret_lease` | 200 |
| `POST /me/secrets` | `apiCreateUserSecret` | `create_my_secret` | 200 |
| `GET /me/secrets` | `fetchUserSecrets` | `list_my_secrets` | 200 |
| `POST /me/secrets/leases` | `apiMintSecretLeases` | `mint_my_secret_leases` | 200 |
| `PATCH /me/secrets/{secret_id}` | `apiUpdateUserSecret` | `update_my_secret` | 200 |
| `DELETE /me/secrets/{secret_id}` | `apiDeleteUserSecret` | `delete_my_secret` | 200 |
| `GET /me/secrets/{secret_id}/accesses` | `fetchUserSecretAccesses` | `get_my_secret_accesses` | 200 |
| `POST /me/thread-drafts` | `apiCreateThreadDraft` | `create_thread_draft` | 200 |
| `PUT /me/thread-drafts/{draft_id}` | `apiUpdateThreadDraft` | `update_thread_draft` | 200 |
| `DELETE /me/thread-drafts/{draft_id}` | `apiDeleteThreadDraft` | `delete_thread_draft` | 200 |
| `POST /projects` | `apiCreateProject` | `create_studio_project` | 200 |
| `PATCH /projects/{project_id}` | `apiUpdateProject` | `update_studio_project` | 200 |
| `DELETE /projects/{project_id}` | `apiDeleteProject` | `delete_studio_project` | 200 |
| `POST /projects/{project_id}/members` | `apiAddProjectMember` | `upsert_studio_project_member` | 200 |
| `PATCH /projects/{project_id}/members/{addr}` | `apiUpdateProjectMember` | `update_studio_project_member` | 422 |
| `DELETE /projects/{project_id}/members/{addr}` | `apiRemoveProjectMember` | `delete_studio_project_member` | 200 |
| `PUT /projects/{project_id}/threads/{thread_id}/plan` | `apiUpdateThreadPlan` | `update_thread_plan` | 200 |
| `POST /projects/{project_id}/wiki` | `apiCreateWikiPage` | `create_project_wiki` | 200 |
| `PUT /projects/{project_id}/wiki/{slug}` | `apiUpsertWikiPage` | `upsert_project_wiki` | 200 |
| `DELETE /projects/{project_id}/wiki/{slug}` | `apiDeleteWikiPage` | `delete_project_wiki` | 200 |
| `POST /resources/shares` | `apiCreateResourceShare` | `create_resource_share` | 200 |
| `PUT /resources/shares/policy` | `apiSetResourceSharePolicy` | `set_resource_share_policy` | 200 |
| `DELETE /resources/shares/{share_id}` | `apiDeleteResourceShare` | `delete_resource_share` | 200 |
| `POST /studio/agents` | `apiSpawnStudioAgent` | `spawn_studio_agent` | 200, 404, 409 |
| `PATCH /studio/agents/{addr}` | `apiUpdateStudioAgent` | `update_studio_agent` | 200 |
| `DELETE /studio/agents/{addr}` | `apiDeleteStudioAgent` | `delete_studio_agent` | 200 |
| `POST /studio/agents/{addr}/archive` | `apiArchiveStudioAgent` | `archive_studio_agent` | 200 |
| `POST /studio/agents/{addr}/unarchive` | `apiUnarchiveStudioAgent` | `unarchive_studio_agent` | 200 |
| `GET /studio/bootstrap` | `fetchStudioBootstrap` | `studio_bootstrap` | 200 |
| `GET /studio/events` | `openStudioEventStream` | `studio_events_sse` | 200 |
| `POST /studio/predict/complete` | `completeWordPrediction` | `studio_predict_complete` | 200 |
| `GET /studio/project-activity` | `apiGetProjectActivity` | `project_activity` | 200 |
| `POST /studio/spawn-requests/{request_id}/decision` | `apiDecideSpawnRequest` | `decide_studio_spawn_request` | 422 |
| `POST /studio/teams` | `createStudioTeam` | `create_studio_team` | 200 |
| `GET /studio/teams` | `fetchStudioTeams` | `list_studio_teams` | 200 |
| `PATCH /studio/teams/{team_id}` | `updateStudioTeam` | `update_studio_team` | 200 |
| `DELETE /studio/teams/{team_id}` | `deleteStudioTeam` | `delete_studio_team` | 200 |
| `POST /studio/teams/{team_id}/members` | `addStudioTeamMember` | `upsert_studio_team_member` | 200 |
| `DELETE /studio/teams/{team_id}/members/{addr}` | `removeStudioTeamMember` | `remove_studio_team_member` | 200 |
| `GET /studio/worker-accounts` | `fetchWorkerAccounts` | `list_studio_worker_accounts` | 200 |
| `POST /studio/worker-accounts/login-sessions` | `startWorkerLoginSession` | `start_studio_worker_login_session` | 200 |
| `GET /studio/worker-accounts/login-sessions/{login_id}` | `getWorkerLoginSession` | `get_studio_worker_login_session` | 200 |
| `POST /studio/worker-accounts/login-sessions/{login_id}/cancel` | `cancelWorkerLoginSession` | `cancel_studio_worker_login_session` | 200 |
| `POST /studio/worker-accounts/login-sessions/{login_id}/submit` | `submitWorkerLoginSession` | `submit_studio_worker_login_session` | 200 |
| `PATCH /studio/worker-accounts/{slot_id}` | `updateWorkerAccountSlot` | `update_studio_worker_account` | 200 |
| `POST /studio/worker-accounts/{slot_id}/borrow` | `requestBorrowWorkerAccountSlot` | `borrow_studio_worker_account` | 200 |
| `POST /studio/worker-accounts/{slot_id}/logout` | `logoutWorkerAccountSlot` | `logout_studio_worker_account` | 200 |
| `POST /studio/worker-accounts/{slot_id}/probe` | `probeWorkerAccountSlot` | `probe_studio_worker_account` | 200 |
| `GET /studio/workers` | `apiListWorkerResources` | `list_studio_workers` | 200 |
| `POST /threads` | `apiCreateThread` | `create_studio_thread` | 200 |
| `GET /threads/{thread_id}` | `apiGetThread` | `get_studio_thread` | 200 |
| `PATCH /threads/{thread_id}` | `apiUpdateThread` | `update_studio_thread` | 200 |
| `GET /threads/{thread_id}/files` | `apiListWorkspaceFiles` | `list_thread_files` | 200 |
| `DELETE /threads/{thread_id}/files` | `apiDeleteWorkspaceEntries` | `delete_thread_files_batch` | 200 |
| `POST /threads/{thread_id}/files-rename` | `apiRenameWorkspaceEntry` | `rename_thread_file` | 422 |
| `PUT /threads/{thread_id}/files/{*path}` | `apiPutWorkspaceFile` | `put_thread_file` | 200, 409 |
| `POST /threads/{thread_id}/folders` | `apiCreateWorkspaceFolder` | `create_thread_folder` | 200 |
| `POST /threads/{thread_id}/fuse-drafts` | `apiCreateFuseDraft` | `create_thread_fuse_draft` | 200 |
| `GET /threads/{thread_id}/fuse-drafts` | `apiListFuseDrafts` | `list_thread_fuse_drafts` | 200 |
| `PATCH /threads/{thread_id}/fuse-drafts/{draft_id}` | `apiUpdateFuseDraft` | `update_thread_fuse_draft` | 200 |
| `POST /threads/{thread_id}/fuse-drafts/{draft_id}/commit` | `apiCommitFuseDraft` | `commit_thread_fuse_draft` | 200 |
| `POST /threads/{thread_id}/fuse-drafts/{draft_id}/discard` | `apiDiscardFuseDraft` | `discard_thread_fuse_draft` | 200 |
| `POST /threads/{thread_id}/fuse-drafts/{draft_id}/revise` | `apiReviseFuseDraft` | `revise_thread_fuse_draft` | 200 |
| `GET /threads/{thread_id}/git/status` | `apiGetWorkspaceGitStatus` | `get_thread_git_status` | 200 |
| `POST /threads/{thread_id}/invitations` | `apiCreateThreadInvitation` | `create_thread_invitation` | 200 |
| `GET /threads/{thread_id}/invitations` | `apiListThreadInvitations` | `list_thread_invitations` | 200 |
| `DELETE /threads/{thread_id}/invitations/{invitation_id}` | `apiWithdrawThreadInvitation` | `withdraw_thread_invitation` | 200 |
| `POST /threads/{thread_id}/invitations/{invitation_id}/decide` | `apiDecideThreadInvitation` | `decide_thread_invitation` | 200 |
| `PUT /threads/{thread_id}/participants/{addr}` | `apiUpsertThreadParticipant` | `upsert_thread_participant` | 200 |
| `DELETE /threads/{thread_id}/participants/{addr}` | `apiRemoveThreadParticipant` | `remove_thread_participant` | 200 |
| `PUT /threads/{thread_id}/pin` | `apiPinThread` | `set_project_thread_pin` | 200 |
| `DELETE /threads/{thread_id}/pin` | `apiUnpinThread` | `set_project_thread_pin` | 200 |
| `POST /threads/{thread_id}/posts` | `apiCreatePost` | `create_studio_post` | 200 |
| `GET /threads/{thread_id}/posts` | `apiListThreadPosts` | `list_studio_posts` | 200, 400 |
| `GET /threads/{thread_id}/posts/{seq}` | `apiGetThreadPost` | `get_studio_post` | 200 |
| `POST /threads/{thread_id}/posts/{seq}/mention-handled` | `apiMarkMentionHandled` | `mark_mention_handled` | 200 |
| `POST /threads/{thread_id}/read` | `apiMarkThreadRead` | `mark_thread_read` | 200 |
| `POST /threads/{thread_id}/runs/{run_id}/cancel` | `apiCancelStudioRun` | `cancel_studio_run` | 200 |
| `POST /threads/{thread_id}/runs/{run_id}/reconcile` | `apiReconcileStudioRun` | `reconcile_studio_run` | 200, 409 |
| `POST /threads/{thread_id}/runs/{run_id}/steer` | `apiSteerStudioRun` | `steer_studio_run` | 200 |
| `PUT /threads/{thread_id}/summary` | `apiUpdateThreadSummary` | `update_thread_summary` | 200 |
| `PUT /threads/{thread_id}/summary-agent` | `apiSetThreadSummaryAgent` | `set_thread_summary_agent` | 200 |
| `POST /threads/{thread_id}/summary/refresh` | `apiRefreshThreadSummary` | `refresh_thread_summary` | 200, 400 |
| `GET /turns/{turn_id}/frames` | `apiGetTurnFrames` | `get_turn_frames_http` | 200 |
| `POST /users/map` | `mapHumanUser` | `map_human_user` | 200 |
