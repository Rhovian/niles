# Remote access over Tailscale

An `operate` grant gives shell authority on the host through its agents. Serve the PWA
from the relay on your tailnet. Each Niles host verifies issuer tokens and applies project
grants. Read the [threat model](security.md#remote-api) first.

For chat apps, CI and other MCP clients, see [remote MCP](remote-mcp.md).

## Install the backend and shell on the host

Follow the [terminal guide](../skills/remote-setup/terminal.md) to preview grants,
stage and apply a release, migrate legacy authentication, enroll a host, or recover
a previous deployment. The guide ships with the imported `remote-setup` skill, so
operators can use it from the skill cache.

Use the [two-machine failover guide](../skills/remote-setup/failover.md) to install once at
a shared Tailscale Service URL and reach either host with its own issuer.

Use the same multiplexer backend in the host service and your local Niles sessions. Put the
persistent choice in the service account's user config, or set `NILES_BACKEND` in the service
environment. For an external Herdr server, set `HERDR_SOCKET_PATH` there as well.
See [backend selection](setup.md#backend-selection).

### Configure tsidp

The remote setup skill imports the companion at the same revision. Use the
[tsidp setup skill](../skills/tsidp-setup/SKILL.md) for issuer enrollment, client
registration and tailnet policy, then follow the
[tsidp plan instructions](../skills/remote-setup/terminal.md#configure-tsidp).

## Install on the phone

Open `https://<relay>.<tailnet>.ts.net/` on the phone. Choose **Sign in to** for each host
you want to open and complete sign-in in the same app window. The app reuses each host’s
credentials across launches and refreshes through the selected host when available. Select a live session and send
a harmless message with an `operate` grant. Check that it arrives at the desk. Use the
browser's Add to Home Screen to install the app. On iOS 16.4+, use **Enable notifications**
from the installed app after signing in to all hosts. Notifications arrive even with
Tailscale off, but opening one needs Tailscale. See [notification behavior](../apps/pwa/README.md#notifications).

## Using it

On each host, a grant in `remote.issuers` without `project` covers every current and future
registered project for that issuer and subject. Set `project` to a registered name to limit
the grant to that project. Grants combine, so host-wide `read` can coexist with `operate`
on selected projects. See the [shared grant configuration](remote-mcp.md).

Open **Telemetry** in the PWA menu for token usage across the machines in `hosts.json`, grouped
by machine, project, session and model over rolling windows of 1, 7 or 30 days. These are
24-hour days, unlike the CLI panel’s local-midnight calendar ranges. The overlapping 15-minute
bucket at the beginning of a window is included. **Refresh telemetry** fetches
each machine independently. An unreachable machine retains its last successful snapshot with an
“As of” timestamp; relay gateway failures (502/503/504) and request timeouts are classified as unreachable.
A network failure reaching the relay shows one connection notice suggesting reconnecting Tailscale,
while other API failures are shown as Failed alongside any cached usage. Totals include these stale
snapshots, so check collection times when comparing machines. The browser keeps each
snapshot across launches until sign-in clears it.
An outdated or malformed cache is discarded with a notice and refreshed from the server.
Browser storage failures are reported explicitly while fresh fetched usage remains visible.
The CLI TELEMETRY panel remains local-only.

Each host serves `GET /api/telemetry` through the existing relay route. The versioned JSON contains
`collected_at` and `sessions`; each session has `project`, `id`, `entry`, `family`, nullable `model`,
`created_at`, nullable `closed_at`, and `buckets` mapping UTC 15-minute bucket starts to token counts.
Token accounting follows the local TELEMETRY panel, including input, output and cache tokens.
The endpoint bounds closed-session reads and exported buckets to the last 30 days, including
the overlapping start bucket, rather than exporting all-time history. The `created_at` field
distinguishes incarnations when a worker ID is reused. Historical coverage is limited to
registered projects and retained Niles state/transcripts; no transcript
text is returned. Run matching web/backend releases on every host.

- Messages are sent even mid-turn. A failed send can still have been delivered, so check before
  resending.
- Phone transcripts hide tool calls and code blocks, including diffs and file contents; the full
  transcript stays at the desk. This is a display filter, not secret redaction.
- With an `operate` grant, open a headless agent's chat to answer a permission request.
  Choose an offered option or tap **Cancel** to cancel just that request. A permission
  notification opens the chat. The title may omit important details, so check at the desk
  if the action is unclear. Native menus and ACP forms still need the terminal.
- Tap a worker to read its transcript and message it directly. The entry agent isn't told.
- In the Projects menu, expand a project and choose **Open … lead chat**.
  An `operate` grant lets you start a stopped project’s saved default lead
  and open its chat when ready. Start it once at the desk to save the manifest.
  A read grant can open an existing lead chat. Stop and Close ask for
  confirmation. Stopping a project with many workers can take tens of seconds.
- Agents started from the phone get the service's environment, so credentials set only in your
  shell profile may be missing. A start that fails shows the project as not running.

## Troubleshooting

- For HTTP 401, sign in to the host again and check the issuer, token expiry and audience.
- For HTTP 403, check the issuer, subject and project access in the host’s grants.
- 404 at `/h/<id>/api/sessions`, or HTML instead of JSON: check the manifest ID and Caddy
  `handle_path /h/<id>/*` route. Strip only `/h/<id>`, retaining `/api/...`.
- A 502 for one host usually means its backend is asleep, stopped or unreachable. Run
  `diagnose` on the serving relay to check the local deployment and the peer route.
- No sessions: only registered, running projects appear.
- Message 503: the session has no recorded agent pane. Push 503: run `niles remote init`, then
  restart.
- A device stops getting notifications: a 404 or 410 from its push service removes it. Other push
  errors stop the server: read its log, fix the cause and restart.

## Restart, upgrade and uninstall

Run `niles doctor` to see the documented user service's configured executable, whether that
file includes `remote`, and whether the running service uses it. Older binaries that omit
features from `--version` report `unknown`. If doctor reports a different
running binary, first make sure the configured executable includes `remote`, then restart the
service. For a remote-enabled binary, `niles update` preserves the feature in Cargo instructions
and refuses to run the release updater.

Restart after any config or key change:

```sh
launchctl kickstart -k gui/$(id -u)/dev.niles.remote   # macOS
systemctl --user restart niles-remote                   # Linux
```

For a release upgrade, update `version` in each plan, run `stage` everywhere, then
`apply` on the backends and relay. Close and reopen every app window after activation.
For a checkout build, rerun `scripts/install-remote.sh`.

To uninstall, inspect the files and services recorded by the setup skill. Stop and remove
only the Niles and dedicated Caddy services it created, then remove only its Serve root mount
with `tailscale serve --bg --https=443 --set-path=/ off`. Preserve unrelated mounts and services,
config and push keys. Never use `tailscale serve reset`. Inspect tailnet policy before removing
Niles tags or grants so unrelated access remains intact.

## Shared push through a relay

Generate the VAPID key once with `niles remote init --subject mailto:you@example.com`.
Securely copy `~/.niles/remote/vapid.json` to that same path on every host (including the relay
if it runs Niles), preserving mode 0600 and a private mode 0700 parent directory. Never put
this private file in the PWA directory. Restart every host after installing the key; do not
initialize independent keys per host.

With the relay's `/hosts.json` listing all hosts, Enable notifications verifies that every
host uses the same key, creates or reuses one browser subscription, and registers it through
each `/h/<id>/api/push/subscribe`. All hosts must be awake during registration. A failed
registration names the host; retry after fixing it. Enable notifications again after migrating from relay identity or adding a host. Notifications display the originating host
and open its session even when other hosts use the same session ID.
