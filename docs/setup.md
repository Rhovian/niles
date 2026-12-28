# Interface

## Worker cutover

This is a hard cutover on every source machine, including local-only setups.
Drain all workers and leads before upgrading to UUID-specific reports or
[recorded execution](headless.md#recorded-execution). **This includes launches
from #705** that have a UUID and generation-specific reports but no `execution`.
There is no in-flight upgrade path. A transcript or UUID cannot restore missing
launch facts. The new runtime refuses status submissions, controls and capture for those launches.
Remote chat is read-only and idle detection may remain unknown until wait times out.
Older records remain readable as evidence. A worker without a verified socket
and launch tag cannot be addressed by name. Check `niles workers` for unknown ownership.

1. Pause new launches and automation. In every workspace, use the old
   `niles workers` to inventory all slots, including lost workers. Let agents
   and gates finish. Complete outstanding reports, stages and handoffs.
2. **Before any close or project stop, preserve and verify the data.** The old
   version may remove a worker checkout even when it contains valuable files.
   Make a private backup outside all managed checkouts and Niles cleanup paths.
   Save staged and unstaged changes, untracked and ignored files, local commits,
   caches, and private evidence such as reports, logs and transcripts. Include
   files behind links separately if needed. Keep sensitive copies access-restricted.
   Check that you can restore the work and read the evidence. A Git diff omits
   untracked files. The later record capture cannot recover deleted checkout
   data. If ownership, preservation or recovery is uncertain, stop here.
3. With the old version, close every worker individually in its workspace
   (`niles close <id>`), including lost slots and workers with older briefs. Verify every
   inventory is empty. Resolve unreadable records and failed closes locally
   before continuing. Quarantine does not stop a process or close a worker.
4. Exit all leads with the old runtime. Stop remaining runners, watchers and
   remote services. Verify no launch is still active on any backend or socket.
5. Capture and verify the initial private Niles record baseline once per source
   machine, including the resulting archives. Review skipped records. If capture
   is unavailable or incomplete, defer the upgrade. Retain an already verified
   baseline when upgrading from #705.
6. Replace the runtime and [coordinate remote clients](remote.md#worker-launch-selection-and-cutover).
   Restart services and start fresh leads. Dispatch any remaining work as new
   workers. Verify the expected execution modes in `niles usage` before resuming
   automation. Leave historical records unchanged.

If you upgraded early, pause automation and restore the previous runtime from
a trusted copy. Follow the steps above from the beginning. Keep a separate copy
of the new executable for export and verification. Never start new workers during
this transition.

For example, use the following in **each workspace** with the old executable.
Repeat the close command for every listed ID only after step 2 succeeds.

```sh
niles workers
niles close -- "$WORKER_ID"
niles workers
```

After draining all launches, use the new executable by absolute path without
replacing the installed one. Set `NEW_NILES` to that path. Choose a unique machine
key and a fresh directory in a trusted location outside Git and Niles state.

```sh
umask 077
"$NEW_NILES" export --baseline --machine laptop --all --output "$HOME/niles-initial"
```

Save the printed lowercase digest separately over a trusted channel. Set
`SAVED_MANIFEST_SHA256` to that value. Run this read-only check on the source,
then on the manually transferred private copy with the destination's new binary
and copy path. Do not derive the expected hash from the received manifest.

```sh
"$NEW_NILES" verify-export "$HOME/niles-initial" --sha256 "$SAVED_MANIFEST_SHA256"
```

Inspect coverage, unresolved reports and [usage outcomes](usage-baseline.md).
Record one verified export ID and digest per machine outside Niles. Keep backups
and defer switching if preservation is uncertain. Upgrade v2 servers and web clients
together, refresh MCP schemas and discard old notification links.

The new version refuses mutations, including close, on pre-UUID workers.
Older briefs may name shared reports that the new runtime cannot use for done,
stage, handoff or `niles report`, even after archival. Consult the private
baseline for historical reports. Never invent UUIDs or move old reports into
a new launch.

## Backend selection

Both backends ship in every binary. Niles uses tmux by default. To opt in to Herdr, put
`backend: herdr` in `~/.niles/config.yaml`. Set `NILES_BACKEND=tmux` or `NILES_BACKEND=herdr`
to override the file for one invocation and the sessions it starts. These are the two valid
values. Installed tools, sockets and the enclosing multiplexer do not select a backend.

When starting sessions on Herdr, set `HERDR_SOCKET_PATH` to an absolute path to use your own
server. Niles leaves that server's configuration and startup to you. The recorded multiplexer
and socket determine where Niles can act on an existing session. Run `niles` to open the
explorer and start projects there. Use a Niles project pane for `niles start` and `niles spawn`.

If Niles cannot connect to launch a worker, you can retry immediately. After an uncertain
reply, Niles checks for the new pane and retains the files if the outcome is still unknown.
Reconnect to the same server and run `niles workers`. For a `launch-pending` worker, `niles wait`
withholds `gone` and `niles close <id>` can cancel the launch. If the worker starts during
cancellation, retry close. Wait for close to succeed before reusing the ID. Watcher nudges
wait while the lead is scrolled up, the cursor is hidden, observation fails or the screen changes.

Niles can start a dedicated Herdr server (0.9.5 or later, protocol 22) with session name
`niles`, socket `~/.niles/herdr.sock` and config `~/.niles/herdr.generated.toml`. Herdr keeps
its session data in its own config directory. After closing your projects, stop this server
with `HERDR_SOCKET_PATH="$HOME/.niles/herdr.sock" herdr server stop`.

### Recovering an unreadable worker

One unreadable worker blocks `niles wait` for the whole workspace. Run
`niles workers` to see the error. If you can restore the metadata, retry wait.
To set the worker aside, run `niles quarantine <id>` from a lead or operator
shell in the lead’s workspace. Use the exact ID. For a leading hyphen, use
`niles quarantine -- <id>`. Niles refuses quarantine when `NILES_AGENT_DIR` is
set, when the worker is readable, or when the directory has no published record.

Quarantine prints the evidence path and leaves the terminal, process and checkout
alone. Inspect those resources separately. The worker may still be running.
Retry `niles wait` for the remaining workers. Use a different ID for new work.
The evidence reserves the original ID and case variants, survives `niles prune`,
and is separate from the archives searched by `niles report`.

### Discovering Herdr sockets

Niles automatically checks `~/.niles/herdr.sock` for existing sessions, including
when tmux is the selected backend. To make external Herdr servers available to
Remote and MCP, add their absolute socket paths to `herdr.sockets` in
`~/.niles/config.yaml` under the account that runs `niles remote`. Use the same
path you set in `HERDR_SOCKET_PATH` when starting sessions on that server.

```yaml
herdr:
  sockets:
    - /Users/alex/.local/share/herdr/work.sock
    - /Users/alex/.local/share/herdr/lab.sock
  sound: false
```

Restart `niles remote` and any running Niles explorer processes after changing
the socket list. Herdr can keep running. When you select Herdr,
`HERDR_SOCKET_PATH` chooses the server for new sessions and makes it available to
that process. With the variable unset, new Herdr sessions use the managed socket.
The service can keep its configured default backend and use the socket list to
find sessions started from a shell with different settings.

## Status bar

By default, managed Herdr keeps the explorer and its displayed pane on a single tab with the
tab bar hidden. Selecting an agent moves its pane beside the explorer and parks the previous
pane in a separate workspace. The pane keeps its running process and scrollback. Set
`herdr.tab_bar: true` to put the Niles tabs and home totals in the explorer workspace again.
Run bare `niles` to apply the layout to an existing managed session. User panes and tabs stay
in their workspace. Click a pane to focus it and use Herdr's detach binding (default `Ctrl-b q`)
to leave agents running.
The explorer keys below work on both backends. The `tmux.bindings` setting only affects tmux.

In tmux, each project is a session. Each worker starts in its own window. Niles follows
the worker pane after a rename, even if another window takes its old name. Close targets
only the worker pane and leaves other panes in a split window alone. If local close
reports unknown ownership, it can archive the record while leaving the process and
checkout in place. Verify the terminal and preserve any edits before reusing the ID.
If tmux fails to provide a complete inventory, close stops and leaves the worker
registered. Restore the connection or correct malformed pane data before retrying.

The explorer distinguishes a lost window from an unavailable worker target. An
unavailable target has uncertain ownership. The explorer offers no terminal actions
for that row until it can verify the target again.

Project sessions show two status lines at the top.

- The projects line shows every live project and its entry agent's state: `●` the entry agent or
  one of its workers is working; `⚠` the entry agent is idle with no worker working, so it is
  waiting for you, with how long it has waited.
- The windows line shows the current project's entry agent and workers, with each agent's model,
  state (`●` working, `○` idle, `⚠` waiting for you), token total, and for workers, time since
  spawn.

## Home view

`niles` opens the `niles+home` session: the explorer on the left and a view pane on the right.
The explorer lists every registered project with its entry agent's state, refreshing every two
seconds, under a header that counts projects, agents and tokens.

| Key | Action |
| --- | --- |
| ↑ ↓ | Move |
| → ← | Expand or collapse a running project or skill folder |
| Enter | Show actions for a project or worker, or open the selected panel |
| `[` `]` | Show the previous or next running project |
| `;` `'` | Show the previous or next window of the shown project |
| `?` | Show help in the view pane |
| Esc | Show the selected item again, leaving help |
| `r` | Register a directory as a project |

Click a project or worker for its actions. The disclosure arrow expands or collapses the row.
Run an action with a click or ↑ ↓ then Enter. Click elsewhere or press Esc to dismiss.

The explorer also has three panels:

- CONFIG shows each setting with its value and where it comes from. ← → change simple values in
  place. Enter on a tier opens the same flat form used at startup: edit primaries and ordered
  secondaries, add absent tiers, or choose `entry_agent` from the listed agents. In that form,
  `a` adds a secondary, `d` removes one, `[`/`]` reorder them, and `s` reviews changes to save;
  other settings are read-only.
- TELEMETRY shows tokens spent today, over 7 days or over 30 days, by project, by model and over
  time, with live sessions' context use.
- HELP shows the key reference.

Typing in the view pane goes to the agent shown there.

### tmux navigation

With `tmux.bindings` enabled, `M-\` (Alt/Option + backslash, without a tmux prefix) toggles
focus between the explorer and view. You can also click a pane. While the view is focused, your tmux prefix goes directly to
the shown project's session: splits and new shell windows belong to that project and swap out
when you show another project. Shells use the directory selected by your existing tmux bindings.

To detach home from the view, press `M-\` to focus the explorer, then your tmux prefix and `d`
(`Ctrl-b d` by default). The home session turns on tmux's `mouse` for itself only, so a drag
selects in tmux; hold Option (macOS) or Shift (most Linux terminals) for your terminal's own
selection. With `tmux.bindings` disabled, click the explorer before detaching.

## Settings

Change settings in the CONFIG panel or in `~/.niles/config.yaml`. An unknown key or value is an
error that names the file.

```yaml
backend: tmux
theme: tokyo-night
tmux:
  bindings: true
```

`backend` is read-only in CONFIG. The panel shows the backend of its own process and how it was
selected. Niles-launched panes carry their backend in `NILES_BACKEND` so edits take effect on a
new invocation from your shell.

First-run registration and the explorer's `r` prompt start at `$HOME`. To start somewhere
else, set `registration_home` to an absolute directory path in `~/.niles/config.yaml`, for
example `registration_home: /Users/alice/code`. Enter the project path relative to the
displayed directory. Unattended registration still uses the command's working directory.

`theme` picks the palette, `tokyo-night` by default: `dracula`, `one-dark-pro`, `nord`,
`catppuccin-mocha`, `catppuccin-latte`, `gruvbox-dark`, `gruvbox-light`, `tokyo-night`,
`solarized-dark`, `solarized-light`, `monokai-pro`, `rose-pine`, `kanagawa`, `everforest`,
`cyberpunk` or `midnight-commander`. A project's bar picks up a new theme the next time it starts.

The global CONFIG panel shows built-in defaults and edits preferences for Niles-managed Herdr.
Run `herdr --default-config` for the upstream Herdr settings. The Herdr theme sets the
Herdr interface palette. The top-level `theme` sets the Niles palette.

| Key | Built-in | Values |
| --- | --- | --- |
| `herdr.sound` | `true` | `true` plays background agent notifications. Set `false` to quiet those sounds. |
| `herdr.toast` | `off` | `off`, `herdr` for in-app toasts, `terminal` for terminal notifications, or `system` for OS notifications. |
| `herdr.theme` | `catppuccin` | Herdr's built-in themes, including `terminal`, `tokyo-night`, and `nord`. The CONFIG panel lists them. |
| `herdr.sidebar` | `hidden` | Initial sidebar layout for an attached client. Choose `hidden`, `compact`, or `expanded`. |
| `herdr.pane_borders` | `off` | `off` hides borders, `auto` draws them for split panes, and `always` also frames a lone pane. |
| `herdr.tab_bar` | `false` | Keep the explorer bar hidden. Set `true` for a tab bar with the home totals and clock. |

For example, add this to `~/.niles/config.yaml` to quiet notification sounds and use in-app toasts.

```yaml
herdr:
  sound: false
  toast: herdr
```

The next bare `niles` applies changed preferences to the managed server through Herdr's config
reload, with no server restart required. The sidebar's starting layout is read by a newly
attached client. Herdr gives a saved manual sidebar choice for that socket precedence over
the configured starting layout. A server reached through an explicit `HERDR_SOCKET_PATH`
continues to use its own configuration.

`tmux.bindings`, off by default, adds keys that work from any tmux session:

- `M-\` toggles focus between the explorer and view pane in home.
- `M-n` opens the home view in a popup.
- `M-[` and `M-]` show the previous or next running project.
- `M-;` and `M-'` show the previous or next window of the shown project.

In `niles+home` the four cycling keys act like their plain versions in the explorer. Outside
home, the cycling and focus keys pass through to the current pane. Running `niles` installs the
bindings, replacing any of yours on those six keys. Turning the setting off doesn't remove them; they stay until tmux
restarts.
