# Niles PWA

Installable Preact PWA, built independently of Cargo. Requires Node 24 and pnpm
10.8.1 (pinned in the root package.json). It is a package of the repository's pnpm workspace;
one install covers every app.

```sh
cd apps/pwa
pnpm install --frozen-lockfile
pnpm dev
```

Open the printed localhost URL. Development uses in-memory mock sessions (including
`solo`); messages are echoed, SSE snapshots are sent on every connection, and status
changes follow sends. Push endpoints return 501 in the local mock; real push requires the remote server. Mock state disappears
when Vite stops and is never included in the production client.

`pnpm lint`, `pnpm typecheck`, `pnpm test`, and `pnpm build` run in web CI. `pnpm preview` serves a previously built `dist/` without the mock API.
The service worker is registered only in production. Install from the browser's
install/Add to Home Screen control over HTTPS (localhost also works).
The manifest requests `minimal-ui`, keeping a small browser toolbar in installed apps
to avoid Chrome’s separate “Tap to copy the URL for this app” notification.

For installation from `niles-web.tar.gz`, relay Tailscale Serve/Caddy configuration,
tailnet policy and shared VAPID initialization, follow the [remote setup guide](../../docs/remote.md).
Only the built shell directory is served; Cargo never builds this frontend.
The [threat model](../../docs/security.md#remote-pwa-frontend) covers sanitized markdown,
shell-only caching, CSP and the known framing gap. API responses must use no-store;
no transcript or outgoing message is saved in browser storage.

Updates install in the background and activate when existing app windows close;
close all Niles tabs/app windows, then reopen to load a newer shell. An API mismatch
blocks chat and shows an update banner. Once the service worker has installed the built
shell and assets, offline navigation serves that cached shell and shows a tailnet
connection banner; it does not replay transcripts or queue messages for later.

## API v2 contract

`src/api.ts` is the single client contract and runtime JSON parse boundary. All
API URLs are same origin. `hosts.json` supplies the issuer and OAuth client IDs.
The PWA uses the host’s API URL as its audience and signs in using authorization
code and S256 PKCE. Each host's access token persists across launches in local
storage. The app sends it as a bearer on API requests and event streams. A host’s
HTTP 401 triggers refresh if the host’s confidential client issued a refresh token.
An invalid refresh grant prompts sign-in for that host. The API applies read or operate grants by
project. JSON property names use snake_case. IDs are opaque strings;
the client percent-encodes session IDs in URL path segments.

- `GET /api/projects` → `200 {"api_version":2,"projects":[Project]}`. The endpoint uses the explorer's registered-project snapshot. `Project` contains
  `name`, `state` (`missing`, `not running`, `running`, `starting`, `waiting`), and
  `workers: [{id, generation, skill, lost, model?}]`. Skill names are nonempty ASCII letters, digits,
  hyphens and underscores; groups are alphabetical. Filesystem paths, window targets, and agent prompts are excluded.
- `GET /api/sessions` → `200 {"api_version":2,"sessions":[Session]}`.
  `Session = {id, project, agent:{family, entry_skill, model?}, waiting, worker_count}`.
  `id`, `project`, `family`, `entry_skill` are strings; `id` is nonempty;
  `waiting` reflects the entry agent alone, independently of worker activity; `worker_count` is a nonnegative integer. The foreground
  **agent** can have any entry skill (including `lead` and `solo`). The list refreshes
  every 15 seconds and on window focus; waiting sessions sort first.
- `GET /api/sessions/:id/events` → `200 text/event-stream`. Named events:
  `snapshot` with `{"turns":[Turn],"truncated":boolean}`, `turn` with `Turn`,
  `status` with `Session`. Send a snapshot of at most the **200 most recent turns**
  in order on every connection/reconnection, before deltas. `truncated` means older
  turns were omitted; the UI tells users to read earlier history at the desk. The
  client stays “catching up” until a snapshot arrives and retains at most 200 turns
  during live updates. This bounds turn count, not the byte size of a single turn.
  `Turn = {id, role, text}`: stable nonempty string ID, role `agent` or `user`, and
  markdown text. The server omits tool calls and assistant Markdown code blocks
  (fenced or indented) before sending snapshots or live turns. Empty filtered turns
  are omitted; surrounding prose, inline code, and operator messages remain intact.
  Tool results were already excluded by the shared transcript reader. A `turn` replaces the same ID or appends a new turn. Status
  replaces selected-session metadata and must match the stream's session ID.
  EventSource owns reconnection; bounded snapshots avoid a cursor retention and
  restart protocol. Unchanged Markdown bubbles are memoized by text.
- For operators, snapshots include an optional `permissions` array. Each `permissions`
  event replaces the whole array. Each entry has an opaque `instance`, a `title` and
  ordered `options` with `name` and `kind`. All fields except the arrays are strings.
  Preserve option order and clear missing permissions on reconnect.
- `POST /api/sessions/:id/permission` takes the displayed `instance` and an `answer`.
  Send the zero-based option position as in `{"Selected":0}`, or `"Cancelled"`. The API returns
  200 on success, 409 for stale requests and 422 for unknown options.
- `POST /api/sessions/:id/message`, JSON `{text: string}` → **200** when accepted
  (body ignored; mock returns `{}`). Text must be nonempty. Optimistic bubbles
  enter one displayed timeline in send order. HTTP 200 changes their status to
  “Sent”; an exact-text user echo supplies the server ID while preserving the
  original UI key, position, Markdown rendering, and Sent label. Existing server
  IDs reconcile first, so replayed snapshots cannot consume another identical
  send. There is no client ID/cross-device correlation or automatic retry.
  Failed/unconfirmed POSTs restore the draft; a network failure can occur after
  acceptance, so check the transcript before resending. Local state is memory-only.
- `GET /api/push/vapid` → `200 {public_key: string}`, base64url uncompressed
  application server key. `POST /api/push/subscribe` accepts browser subscription
  JSON (`endpoint`, `keys.p256dh`, `keys.auth`; expirationTime may be present),
  returns 200 with empty body. Both require the remote server's authorization;
  503 means initialize push and restart the server first. Subscription JSON is
  capped at 4096 bytes. The local mock responds 501.
- Push payload: `{session_id: string, project: string, reason: string}`; no
  transcript. Notifications contain plain text, and clicks construct only the
  same-origin `/#/sessions/<encoded-id>` URL. Existing windows are navigated/focused;
  new windows use that URL. Invalid payloads still show a generic visible notification.


- `GET /api/projects/:project/workers/:id/launches/:generation/events`, `POST .../message` and `POST .../permission`
  use the session chat schemas and limits. Worker SSE omits status. Worker notification
  links use `project/worker-id/generation` as the session ID.
  Lost workers have readable transcripts; sending returns 503. Unknown IDs return 404.
- `PUT /api/projects/:project/session` starts the saved manifest's entry skill,
  bypassing the skill picker. Success returns 200.
  Start returns 409 with a fixed plain-text reason:
  `Project directory missing`, `No saved manifest; start once at the desk`,
  or `Project session belongs to another directory`.
- `DELETE /api/projects/:project/session` closes workers then stops the tagged project
  session. Send a JSON object mapping each listed worker ID to its generation UUID,
  including lost workers. Send `{}` for an empty list. The server checks the selected
  session before closing any worker and rechecks each launch under its reservation.
  Worker errors disable Stop. An unreadable worker or missing launch UUID blocks
  remote stop with a worker-unavailable conflict. Resolve it locally.
  `DELETE /api/projects/:project/workers/:id/launches/:generation` closes one
  live or lost worker. A stale generation returns 409. Refresh and select again.
  Both return 200 on success, 404 when already gone/unregistered. Stop/Close ask for
  confirmation. Actions refetch the menu; they do not update it optimistically.

An incompatible `api_version` is detected before parsing version-specific session
data. Malformed JSON/events surface errors; an invalid stream closes and disables
sending, with an explicit reconnect action. Links open in a separate tab with
`noopener noreferrer`. The server's errors are status codes except fixed plain-text 409 conflicts;
all are rendered as text, never trusted HTML.

## Notifications

After [server initialization](../../docs/remote.md#install-the-backend-and-shell-on-the-host),
choose **Enable notifications** in this app; permission is requested
only in response to that button. Existing browser subscriptions are re-registered
with the host; a failed save is visible and can be retried. The UI never claims
success before the server accepts registration. Reopening the app shows the enable
button again so the server can recover registration if necessary.

On iOS 16.4+, add the PWA to the home screen first. Every push displays a notification,
including a malformed/empty payload. Valid notifications show the project name in the
title and project/reason in the body. A new push replaces the active notification
for that session without alerting again; different sessions remain separate. Once
dismissed, the next push can alert again. Delivery can arrive with Tailscale off via the
public push service; opening the session and all API operations still need Tailscale.
An ended session link reports that it has ended. No transcript is stored by push or
in offline caches. Notification clicks navigate the app, so finish any draft first.
Dismiss any notifications left by the older, untagged app version once after upgrading.

The hamburger menu lists all registered projects and workers grouped by skill,
including lost workers. **Open … lead chat** opens the entry chat and, with an
operate grant, starts the saved default lead if the project is stopped. The project
name is remembered in local storage across visits and entry restarts. Notification
session links still open the corresponding project. With no selection, the main
screen shows the Niles logo and invites opening projects on the sidebar. Worker
rows open direct chat. Stop and Close end sessions and workers, respectively.
The local mock refuses control and worker chat with 501.

Chat panes share a toolbar with the menu button, pane skill/name, recorded
model label, and Niles logo. Connection notices appear in the chat. Older leads
use their agent family when the model is missing. Legacy workers use their
saved agent label. Model fields are optional API v2 metadata. The
chat follows the latest content through viewport and content resizing.
Scrolling up pauses following until the operator scrolls back to the bottom.
No extra scroll controls are shown.

## Host manifest

Serve a noncached `/hosts.json` beside the shell in every deployment:

```json
{
  "issuer": "https://login.example.com",
  "hosts": [
    {"id": "desktop", "name": "Desktop", "client_id": "niles-phone"},
    {"id": "laptop", "name": "Laptop", "client_id": "niles-phone"}
  ]
}
```

The list must be nonempty. Relay IDs are unique routing names, starting with an
ASCII letter or digit and containing only letters, digits, `_` and `-`. Names
are nonempty display labels. The relay forwards `/h/<id>/api/...` to the host’s
`/api/...` on the tailnet. A single direct host uses an empty ID and `/api/...`
at the PWA origin. The development mock uses
the direct single-host manifest. A missing or invalid manifest stops loading.

Projects and workers are grouped under each host; identical names and IDs remain
separate. Remembered project keys and session link IDs are JSON tuples
`["host-id","raw-id"]` (percent-encoded for `#/sessions/<id>` links). Raw session,
project and worker IDs are percent-encoded only when constructing API paths.
API compatibility is checked independently for each host's projects and sessions.
An incompatible or invalid host cannot open chat; healthy hosts remain usable.

Each host refreshes independently every 15 seconds and on window focus, with an
eight-second request timeout. Network failures, timeouts and relay 502/503/504
responses show **Asleep**, clear that host's chat, and recover on a later refresh.
The last telemetry snapshot stays available across launches for unreachable hosts.
Each host entry supplies its `client_id` and can override the top-level `issuer`.
With host token exchange enabled, client IDs must be distinct within each issuer.
Notification registration verifies a shared VAPID key and registers one browser
subscription through every host’s `/h/<id>/api/push/...` endpoints. No transcripts,
host responses or outgoing messages are cached or queued.
