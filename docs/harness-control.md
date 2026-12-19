# Agent settings and shared harness sign-in

Open **Settings → Harnesses → Agent settings** (`/settings/harnesses`).
Search by name, worker or model and choose **Configure** beside the intended
agent. The same controls appear when creating an agent and when editing its
identity card. The agent creator, worker owner or site administrator can edit
an active agent. The worker and harness remain fixed after creation.

**Save for this agent** applies to new work for the selected agent. Clearing
a field removes its override. **Restore defaults** prepares a draft, including
resetting the agent permission. Review that permission before saving because
the inherited value may allow more access. Current turns keep their settings.
Jobs already admitted can retain the model and effort from their snapshot.

## What each adapter applies

| Adapter | Per-agent behavior |
| --- | --- |
| [Codex App Server](https://developers.openai.com/codex/app-server/) | Model, effort and summary are turn parameters. The [configuration reference](https://developers.openai.com/codex/config-reference/) describes the thread overrides for web search and verbosity. Choose disabled, cached or live search. This setting only controls the search tool. Summary and verbosity depend on model support. |
| [Claude Code](https://code.claude.com/docs/en/cli-reference) | Choose a model alias or ID and an effort level. Uncheck individual tools to remove them from both the available and pre-approved lists. Disabling skills also disables slash commands. A checked box never grants a tool outside the worker's permission and sandbox policy. |
| [Antigravity](https://antigravity.google/docs/cli/reference/) | Set model, effort, a native agent from `agy agents`, a print timeout in seconds and an optional terminal sandbox request. Plan mode removes automatic permission approval. Accept-edits can narrow auto mode. Read-only always runs in plan mode. The CLI sandbox depends on host support. |
| [Meka HTTP API](https://docs.meka.bot/usage/http-api.html) | A profile selects the model and billing account. A project scopes memory. A per-agent HTTP response timeout defaults to 300 seconds. The adapter sends session options separately from the turn message. |

The effort menu lists adapter choices. Check model availability with the
provider. A turn's explicit model and effort take priority over the agent
defaults. Codex and Claude normally reuse a warm process only for the same
agent, session, permission, workspace, model, effort and adapter settings.
Enable **Close the process after each turn** to preserve conversation history
while avoiding warm process reuse.

### Meka provisioning

Set `MISAKAS_MEKA_AGENT_PROFILES=standard,careful` and
`MISAKAS_MEKA_AGENT_PROJECTS=docs,example` on the worker to offer those names.
Each list accepts up to 32 names made of ASCII letters, digits, dots, underscores
and hyphens, starting with a letter, digit or underscore. Restart that worker
after changing the lists. Every agent manager on this queue can select these
names. Delegate only accounts and memory scopes appropriate for everyone on
the queue. Both the server and the worker check these selections.

A selected profile or project is sent on session creation. For a resumed
session the worker checks the current settings and uses `PATCH` before
delivering a new prompt. Changing profile may share existing conversation
history with a new account. Leaving a selection blank keeps the existing
session's choice. A fresh session uses the worker or server default profile
and starts without a project. Clearing an override does not undo a previous
session change. Agents without a Meka configuration retain the original
compatibility API until configured. Profile-based sessions take model and
effort from the profile.

### API and persistence

`POST /fed/v1/studio/agents` and `PATCH /fed/v1/studio/agents/{addr}` accept
`harnessConfig` alongside `model`, `reasoningEffort` and `sandboxMode`.
A supplied object replaces the adapter settings. Omit it to preserve them
on edit or send just the matching `kind` to reset. An example Codex edit follows.

```json
{
  "reasoningEffort": "high",
  "harnessConfig": {
    "kind": "codex",
    "webSearch": "cached",
    "verbosity": "medium",
    "summary": "concise",
    "coldStart": true
  }
}
```

The server persists the validated object in `studio_agents.harness_config`
and copies it on session recovery. It appears in Studio identity data, so
keep secrets out of these fields. Workers receive it as a server-owned
`harness_config` on the claim. Message metadata cannot set this field.
Deploy the database migration, Studio and workers together before relying
on new restrictions. Older workers may ignore the optional claim field.

## Shared worker controls

Site administrators can open **Shared sign-in and workers** to manage the
provider login, queue defaults, permission cap, concurrency, warm pool and
pause switch. These controls affect every agent using that worker, including
separately supervised Python workers. Use an account authorized for the
workload and its billing arrangement.

## Deployment

1. Upgrade the server and Studio before upgrading the workers. The server creates
   `studio_harness_settings` on startup. Configure `site.admins` for authorized
   local operators. Keep the Studio listener behind the authenticated Unix-socket
   proxy. Use HTTPS for browser access outside localhost. Preserve the
   `X-Studio-Action` header and disable request and response body logging for these routes.
2. Run the bundled wrappers with the same worker token as the site. Workers
   contact the server over loopback or HTTPS. Treat every holder of the
   site-wide worker token as trusted infrastructure. Give each account a unique
   harness name and its own OS identity or isolated environment and credential
   store. Two names using the same OS keyring or profile can change each
   other's login. Never pool personal subscriptions between users.
3. For managed workers, keep binary paths and the launch environment in
   `site.workers.entries`. For external workers retain the existing worker
   environment or JSON settings. Install each provider CLI separately.
   [Claude setup](../workers/claude-mod/README.md) still requires workspace
   trust and onboarding. The Studio flow never answers those prompts.
4. A worker without a login now waits for authorization while Studio remains
   reachable. Choose **Sign in**, open the official link, and follow the
   provider flow. Check **Sign out** against the intended queue before
   confirming. CLI logout does not revoke independent API keys or unset
   environment variables. **Check status** runs the adapter's local preflight.
   It cannot verify live entitlement, billing or model availability.

| Adapter | Worker-side flow | Studio interaction |
| --- | --- | --- |
| Codex | `codex login --device-auth` | Enter the displayed device code only on the official page. The CLI polls for completion. Device login must be enabled for the account. |
| Antigravity | `agy login --no-browser` | Open Google sign-in and paste just the one-time authorization code into Studio. |
| Claude Code | `claude auth login --claudeai` or `--console` | Complete the CLI's browser flow. When prompted, paste the one-time code including its state suffix. |
| Meka | External HTTP service | Select a pre-provisioned token alias and a profile for new sessions. The adapter has no interactive OAuth command. |

For Meka, inject `MISAKAS_MEKA_CREDENTIAL_TEAM` through the worker's secret
manager to expose the alias `TEAM`. Suffixes may contain 1–64 ASCII letters,
digits or underscores. Supply at most 64 aliases. Only names are reported. A
missing selected alias suspends claims. Clearing the selection restores the
launch token, or anonymous access if no token was configured. Remove obsolete
aliases at the source and restart the worker after rotating secrets.

## Configuration and rollout

Choose **Shared defaults and limits** to edit a worker revision. Clearing an override restores the
worker default. Reset prepares a clean draft, including resuming claims. Review
and save it to apply. If another administrator saves first, reopen the editor.
The server persists only typed overrides and edit metadata by site, queue and
adapter kind. An agent's explicit model and effort take priority. A permission
cap can reduce the effective tier for the worker, never grant a higher one.
Use the existing sandbox and server policies for isolation.

| Field | Scope and bounds |
| --- | --- |
| Default model, reasoning effort | Used when no turn or agent hint is set. Meka profile sessions use profile settings. Available effort levels depend on the adapter and model. |
| Permission cap | Read only, workspace write, or full access as an upper bound. |
| Concurrency, pause | 1–64 attempts. Pausing stops new claims after the worker observes the change. |
| Warm sessions, idle seconds | Codex and Claude. 0–128 sessions, 1–86400 seconds. Zero sessions disables caching. |
| Antigravity agent | Passed as a single `--agent` value. |
| Meka profile and token alias | Default profile for new sessions. Alias selects the HTTP credential. |

A save or account change stops the worker from starting another claim once
observed. In-flight claims and attempts finish. Idle cached children retire
before new settings or a different login take effect. **Pending** means the
worker has yet to acknowledge the saved revision. Watch this indicator before
relying on a change. If the control endpoint is unreachable, new claims pause
and the worker retries. During a coordinated rollback, setting
`MISAKAS_HARNESS_CONTROL=0` restores the old preflight and claim loop and
disables Studio overrides, including pause and permission caps.

## Control protocol

- The authenticated proxy exposes `GET /fed/v1/studio/harnesses` and
  `POST /fed/v1/studio/harnesses/{harness}`. Mutations use a JSON body and
  `X-Studio-Action: 1`. Supported operations are `login`, `console`, `logout`,
  `refresh`, `submit`, `cancel` and `save`. Submit and cancel require the
  initiating admin and current operation ID. Save requires the current revision.
- The worker listener exposes `POST /fed/v1/worker/harness` under worker bearer
  authentication. A private instance UUID fences overlapping workers. An
  inactive worker loses its registration after 30 seconds. A replacement may
  need to wait for this timeout. The disconnected entry disappears after an hour.
- Login expires five minutes after the request, including any drain time.
  Cancellation, expiry or loss of the operation retires the login subprocess.
  The server forwards pasted input at most once. After an ambiguous delivery,
  cancel and begin a fresh login. Provider tokens remain managed by the CLI.
- Authorization URLs, device codes and pasted input travel through volatile
  state only. The response disables caching. The Studio network recorder, live
  events, turn frames and database exclude these exchanges. The worker accepts
  fixed CLI operations and filters login output. Only recognized HTTPS
  authorization pages are displayed. If a provider changes its prompt, check
  the CLI version and update the adapter and allowlist together.
