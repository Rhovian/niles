# Niles threat model

Niles coordinates the agent CLIs you already trust, with your permissions. It is not a sandbox. Report
suspected vulnerabilities according to the [security policy](../SECURITY.md).

## Trust model

Niles treats the operator's choice to clone a repository as the repository trust decision.
Processes already running as your user have authority Niles cannot revoke and are out of scope.

The agent-led `niles` install skill states the planned machine changes before executing them.
`niles setup` accepts explicit model tiers and skill choices without the wizard's confirmation;
invoking it authorizes fetching missing skills and writing the default project manifest.
`--start <project>` also registers the directory and launches the entry agent in a detached pane.
The caller owns consent and CLI authentication; setup does not accept harness trust prompts.

The multiplexer can run commands, read pane contents and type into agent sessions.
Niles uses tmux by default for new sessions. The user config and process environment can
select Herdr. Discovery and existing-session actions also consider the ambient tmux socket,
the managed Herdr socket at `~/.niles/herdr.sock`, a Herdr socket inherited by a selected Herdr
process, and absolute paths listed in `tmux.sockets` or `herdr.sockets` in the host's
`~/.niles/config.yaml`. Use the socket path as reported by the multiplexer when adding an
external server. Trust the executables on `PATH` and each of these sockets. Keep socket and
session files private. A managed Herdr server reads generated configuration under
`~/.niles` and executes `niles status home` when the tab bar is enabled.

Stored target identifiers select among these trusted sockets. Neither a remote caller nor a
session record supplies a connection path. Project actions check the registered directory
against the multiplexer’s live project tag. A second live claim for the same registration
makes the action ambiguous. Niles checks Herdr’s launch arguments and terminal IDs and
tmux’s pane-local project and worker ID tags plus the launch UUID in the start command.
A tmux lead with a launch marker must match it. Lead lookup also requires a live lead
in the tagged session and checks its creation time when the pane has no launch marker.
Socket fingerprints identify paths and rely on the operator to trust the server at each path.

Worker terminal actions require recorded execution, a connection and a launch UUID.
tmux searches
all panes on that socket, including inactive and retained panes. Only a unique matching
pane may receive input, be read, resumed, viewed or killed. Names describe location.
A reused name alone cannot prove absence or authorize cleanup of the checkout.
A failed, empty, truncated or malformed pane inventory stops close before archival.
The tmux query escapes percent signs and newlines in project tags before splitting rows.
Tabs still invalidate the inventory. Niles compares launch
evidence as bytes so unrelated non-UTF-8 commands cannot change the result.
An empty PID field is valid for a retained pane. A missing PID prevents a process
activity probe but does not weaken the ownership checks.
Herdr checks the project, worker and generation-specific launch ticket in the original
command and follows the terminal ID through view moves. Pending tickets cannot receive
input. The trust boundary includes the multiplexer and local user, who can replace a
server, forge tags or change a process inside an owned PTY.

Niles publishes a lead by atomically writing `session.json` after launch preparation.
The highest published session ID wins concurrent starts. Local usage and decision
logs check the matching pane, socket and recorded launch marker. An older unmarked
tmux record also requires the runner's directory lock. These checks rely on the local
environment and state directory being trustworthy. A bare timestamp directory confers
no identity. Ended records cannot establish live ownership.

The foreground runner records `ended_at` on return. A Niles project stop also records
the verified lead's end after the multiplexer confirms termination. External pane loss,
crashes and legacy records can leave the end unknown. Historical usage uses observed
starts and usage buckets for unknown ends and caches confirmed usage for inactive sessions. Before
writing the brief, the runner locks a fresh session directory until completion.
The lock prevents premature caching and excludes prune while the runner is active.

Chat, usage and handoff select a single provider file for a launch. Claude uses the assigned
session ID. Codex checks the working directory and opening generation or lead session
directory. Local dates only narrow the initial search. After a unique match with a
Codex thread UUID, Niles records its ID and relative location alongside the launch.
Worker pin publication checks the generation under the lock used for archive moves.
If busy, Niles rechecks the generation and returns the matched reader without
writing a pin. The next lookup can retry publication.
Subsequent reads verify that ID and opening in the plain or compressed rollout.
A different thread at the pinned location is reported as a changed source. If both
representations disappear, Niles reports the missing pin target and keeps the pin.
Pi checks the opening against the generation, lead directory or saved legacy brief.
A unique headerless Pi file can indicate live activity when no generation exists.
It cannot verify historical usage. Pi and Codex forks with parent metadata cannot
establish a launch.

New ACP prompt records carry the runner session ID and configured worker generation.
A restart before the submission marker preserves the interrupted transcript separately.
Older prompts can supply a matching brief. An ACP usage journal alone cannot
establish the launch. Archived Pi and ACP reads use the archived directory.

Live chat follows the selected open file across moves. Capture and handoff allow
appends and check the named file for replacement or shrinkage. When size or modification
time changes, Niles compares SHA-256 samples of the opening and original append
boundary, up to 4 KiB each. A rewrite confined to the unsampled middle can escape
detection. These checks assume append-only provider logs.
Provider files are trusted local records. An actor who can rewrite them can forge
their IDs and messages. Read grants still apply to the selected project. Neither a
matching launch nor a quoted turn proves that a provider accepted a message.

Activity, chat and handoff share the same interpretation of provider messages.
Claude meta messages, generated context and background acknowledgements cannot
start an operator turn. The decoder distinguishes provider flags from text
markers. A pasted marker can look like injected context, so it stays out of
operator attribution. Source lines and available provider IDs preserve links
between calls and results without changing the chat format. Only an exact
Claude interruption marker outside a meta message signals cancellation from text.
Command outcomes use correlated provider records, never status lines quoted in
chat. These observations confer no authority.

The [one-time usage baseline](usage-baseline.md) checks evidence locally for
each launch. The operator supplies the machine label. Only explicit
`--baseline` capture consults the [local stores listed below](#local-evidence-export)
during export. Recorded paths alone grant no access.
Only retained or recalculated buckets contribute to verified totals. Historical
cache originals and uncertain records stay separate. Local worker and usage errors
can include paths and OS errors. Background diagnostics retain categories and
fingerprints. A transient read failure cannot establish a worker blocker.
Remote streams end when the selected transcript changes. Worker permission
reads recheck the generation after the socket reply, including for push.
An inactive Codex lookup backs off for five minutes after a miss or read
failure. Pin lock contention alone does not trigger backoff.

Prune holds a shared directory lock through inspection and removal. Only a dated
directory containing just a regular `lead.md` qualifies as an abandoned preparation.
An unknown end requires an explicit exited state from the recorded pane on its
configured socket. A missing pane or socket supplies no such evidence. Applied
pruning saves the first positive observation in `inactive.json`, bound to the exact
bytes of `session.json` by a digest. Deletion requires another positive check after the
[retention window](../README.md#pruning-local-history). The observation never changes
session history or Remote telemetry. This depends on reliable Unix file locking,
the local clock, trusted multiplexer replies and private state. A same-user writer
can forge observations and metadata.

The home status bar counts agents and usage for its own socket. The project
registry, explorer discovery, Remote, MCP, and project telemetry can span sockets.

Each Herdr spawn and headless resume gets a unique directory under the worker's state.
Only panes whose directory still exists belong to that launch. The shell must create its
claim file before executing the script. Closing a pending launch removes the empty directory,
so a delayed request cannot run a later worker's script after ID reuse.

Native and headless prompt delivery use the harness contract. Worker permission bypass
and entry-agent permission prompts apply at the launch boundary. Permission answers, cancel
and resume require both recorded support and the live adapter's capabilities.
Native capture also reserves the worker slot and requires positive ownership
proof from the backend, even for a plain `peek` on an exited pane.

The resolved execution record selects the control channel for both local and
remote input. Transcript links locate evidence and cannot direct a permission
answer or redirect headless prompts into a shell. Missing execution facts give
remote readers no input channel. The record contains billing declarations only.
The ACP runner checks the launch and route before accessing credentials, and
direct adapters still verify the external account.

What Niles launches:

- `niles update` executes `niles-update` beside the resolved Niles executable, never from
  `PATH` or the working directory. This trusts the installed cargo-dist updater and its release
  source to replace the installation with your permissions. `--channel nightly` opts into
  prereleases from the same source; stable is the default for each invocation. Homebrew and Cargo commands are
  printed for the operator to run.
- Native workers start with approval prompts bypassed: Codex with
  `--dangerously-bypass-approvals-and-sandbox`, Claude with `--dangerously-skip-permissions`.
  Native Codex entry sessions use `--approve-for-me`, which routes eligible requests to automatic
  review in the workspace-write sandbox. Native Claude entry sessions inherit Claude's approval settings.
  Pi has no built-in tool approval prompts in either role and runs with `PI_OFFLINE=1`.
- All agents share the workspace, your environment and your credentials. Niles adds no sandbox
  or process isolation.
- Niles has no repository trust gate of its own and never accepts an agent CLI's trust prompt.
  Skill text is passed at launch, before that prompt, so declining the prompt can't take it back.
- Reports, pane captures, logs and transcripts may contain secrets. Treat `~/.niles/` as
  sensitive. Code displaying transcript text must escape it and never execute it.

## Boundaries

| Boundary | Source or input | What Niles does | Remaining risk |
| --- | --- | --- | --- |
| Repository code execution | `.niles/setups/<name>.yaml`, when you select it | Runs its `worktree.setup` and `gates.post` only from a setup you name with `--setup`; prints gate argv at spawn. | Selecting a repository setup runs its commands as you. See [Named setups](#named-setups). |
| Workspace skills | `.niles/skills/<name>/SKILL.md` | Lists installed skills by scanning workspace/global skill directories, prints each skill's source at launch, rejects workspace symlinks, and enforces size limits. | Skill text reaches agents at system-prompt privilege. See [Skills](#skills-as-an-instruction-source). |
| Imported skills | The pinned GitHub repository | Pins a full commit SHA, fetches only from github.com with hooks off and symlinks as plain files, caps content at 8 MiB, and never runs imported scripts. | Agents may still choose to run those scripts. |
| Global state | State under `~/.niles/`, outside the clone | Opens state files with `O_NOFOLLOW`; validates worker IDs and labels; uses fixed-length SHA-256 workspace keys with a reserved state leaf to isolate projects. | Parent directories aren't protected; locks don't authenticate writers. |
| Background diagnostics | Collector, worker, telemetry and Remote failures | Writes typed cause categories and optional project or session fingerprints to `~/.niles/logs/diagnostics.jsonl`. The writer accepts no error text, credentials, prompts, pane captures or transcripts. It checks ownership and private modes and rejects symlinks, hard links and non-regular log files. | Logs expose timing, failure categories and correlation between fingerprints. The local user controls the enclosing home directory. Sink failures and queue saturation can drop diagnostic records. |
| Worker handoffs | `spawn --handoff-from <id>` in the same workspace | Reserves the source ID through launch, checks the metadata and opening brief (including the launch ID for Codex), escapes path controls and reads complete transcript records. Quotes bounded history in the new user prompt and filters that section from remote chat. The destination still needs manifest admission. | The destination family receives potentially sensitive text, command lines and transcript paths. Quoting cannot prevent prompt injection. |
| Status lines and pane text | Worker status lines and captured pane text | Declares the orchestration contract independently of skills; `niles agent status` rejects invalid kinds and details before appending, and checks reports and staging for `done`. A follow-up dispatch resets the stage requirement and round budget. Escapes control characters in `niles wait`, caps lines at 4,096 bytes, never copies status text into nudges, and sends text with bracketed paste, refusing ESC. | Same-user writers can bypass submission checks by editing the log directly; malformed lines are still skipped by wait. `niles workers`, `report` and `peek` print stored text unsanitized. Any text can still mislead an agent or you. |
| Headless ACP | Adapter JSON-RPC and local command socket | Keeps one runner per state directory under a lock; uses a private per-user socket directory, checks session identity and offered permission options, binds form answers to pending requests, and strips terminal controls from rendered text. For direct connections, verifies declared subscription identity before opening a session and on subsequent auth updates. | Same-user writers can forge configuration/state or connect to the socket. An approved tool executes with the agent's permissions; worker bypass remains enabled. |
| Agent execution | Launch values and files an agent reads | Passes launch values as separate arguments or shell-quoted; passes models and efforts to the CLI for validation. | Agents act with your full permissions. |
| Remote API | HTTPS browser and proxy traffic with OIDC bearer tokens | Each web listener verifies the signature, issuer and host audience and applies project grants. | Bearer replay, relay compromise and agent execution as the host user. See [Remote API](#remote-api). |
| Remote MCP | HTTPS proxy requests with OIDC bearer tokens | Verifies issuer, audience and signature and applies per-project grants to every request. | Bearer replay and agent execution as the host user. See [Remote MCP](#remote-mcp). |
| Remote PWA | Transcript text shown in the app | Sanitizes rendered Markdown, restricts scripts to the app origin, and keeps push payloads minimal. | No clickjacking protection. See [Remote PWA](#remote-pwa-frontend). |

A worker name is a reusable slot. Spawn assigns one UUID to the brief, launcher and
metadata. Atomic publication of `meta.json` makes the worker visible. Earlier leftovers
are ignored by list, wait, watch and close and moved aside on reuse. A published
launch owns the slot even if startup is interrupted. Spawn holds the wake cursor
through launch and records `active` on confirmation. After interruption, wait and
watch can probe the published target and report an unreported disappearance.
The shell enters the worker directory and checks for its UUID-specific script
before reading the brief and opening the exit log there. The working directory
stays pinned across a rename. The shell restores the agent's working directory
and retains the open log descriptor for the exit line. The worker stays visible and
closeable until archival. Activity and pane observations are separate from launch phase.

List flags unreadable metadata without attributing sidecars to an unknown owner.
Watch skips those records silently. Close refuses the affected worker.
One unreadable worker record causes `niles wait` to fail for the entire workspace.
The failed poll leaves other workers’ pending reports undelivered and unconsumed.
An explicit `--ack` for a previous batch is processed before polling.
Legacy records have no UUID. Timestamp and path comparisons can miss reuse.
Local close, including task, all-worker and project close, pins the selected
launch and compares it under the worker reservation. Mutations require a UUID.
Web and MCP clients select worker ID and generation together from a listing.
Worker chat, permission answers, close and notification links retain that pair.
A name alone cannot authorize a mutation. The UUID detects reuse and grants no
access. A stale selection returns HTTP 409 or a tool error.
Remote stop checks the supplied ID-to-UUID map before the first close.
Unreadable metadata and missing UUIDs block stop. Complete the [local
cutover](setup.md#worker-cutover) before upgrading. Each
close rechecks under reservation. A late replacement can interrupt a group
after earlier members have closed. Project stop checks for new workers under
the exclusive project reservation before killing the session.

UUID launches require the matching `NILES_AGENT_GENERATION` for every status.
Status opens an existing regular log before taking the check-in lock and checks
the same file is still there after locking. This also protects metadata-free
probes when the original lock moves into an archive during the wait.

Each artifact has one regular file. Both live and archived records keep
`meta.json`, `brief.md` and `status.log` at the record root. New launches use
`<generation>/launch.sh` and `<generation>/report.md` with the hyphenated UUID.
Runtime report access requires a UUID and never probes the root report.
Only the initial baseline capture on each source machine may interpret a
recorded root `launch.sh` beside `worker/<id>/brief.md` as root `report.md`.
Capture must deserialize the already captured, allowlisted metadata bytes.
Both resolvers return relative names. Both export modes compare recorded paths lexically.
Ordinary export rejects a UUID report if the recorded script used another layout.
Never reopen live metadata, follow a recorded absolute path or glob for reports.
Use the capture reader's allowlist, no-follow traversal,
regular-file and single-link checks under the selected live or archived record.
Record unknown layouts as explicit skips without probing alternatives. Archive
names may contain compact UUIDs. The launch directory uses the hyphenated UUID.
A stale editor can recreate an old UUID directory. That directory may travel
with the replacement into its archive, but its report belongs to neither
the replacement nor the original archive.

Stage pins each gate log and starts the command under the
check-in lock, releases it during execution and rechecks the generation before
publishing results. Headless runners keep their startup generation for state,
transcript, usage and attention writes, including error recovery. They check it
before binding or removing the RPC socket. Archival takes the same lock.
These checks protect against accidental reuse. A same-user process can still read
a new UUID or write files directly. A gate already running can still affect its
checkout or external systems.

Worker reservations lock the exact ID and its ASCII lowercase spelling.
Named access requires the exact directory
spelling and rejects symlinks. All case variants of `archive` are reserved.
Close prepares a bounded archive name before teardown. Long IDs use a digest,
and a per-slot sequence orders archives across equal times and clock rollback.
Legacy archive suffixes confer no launch identity.

Only an explicit `niles quarantine <id>` isolates an unreadable worker. When
`NILES_AGENT_DIR` is set, Niles omits the recovery hint and refuses quarantine.
This prevents accidental self-quarantine. A same-user process can change its
environment. Niles holds the project, slot, check-in and wait locks while it
rechecks the record. A single rename moves the complete directory to
`~/.niles/state/<workspace key>/@worker-quarantine/<id>` outside worker discovery,
ordinary pruning and the project state removed during deregistration.
The directory itself blocks spawning that ID or an ASCII case alias.
Quarantine trusts the local slot path and never acts on a terminal, process or
checkout named by damaged metadata. The process may still be running. Open file
descriptors can still write to the moved files. Evidence is neither immutable
nor safe to execute. Moving it away manually removes the reuse protection.

The wake reader and writer reject symlinks and special files when opening
`status.log`. They open in nonblocking mode so a FIFO cannot stall worker discovery.
The launcher checks the log before pinning its descriptor across archival.
This shell check assumes a trusted local directory during open. The exit reporter
uses that descriptor even if the worker ID or log path is reused.
Status writers lock the log before inspecting its tail. A trailing fragment stays
uncommitted. The next writer preserves its bytes with a NUL before the newline,
so readers skip the fragment even when it begins with `done:`. Older logs cannot
distinguish a fragment previously completed by a writer from a genuine report.
Direct writes and older processes can bypass this framing. Drain workers and stop
old watchers before upgrading. Status text alone proves neither authorship nor
acceptance. A workspace trust prompt produces an `attention:` alert and leaves the
check-in armed. A committed `closed:` records lifecycle state. It cannot satisfy
a wait or suppress independent detection of an unreported exit.

`niles wait` advances wake cursors when the caller passes the batch token with `--ack`.
The latest batch is saved in workspace state, so a later CLI process can acknowledge it.
Unacknowledged wakes remain eligible for replay. Acknowledgements apply to matching worker
generations and status logs and preserve later valid cursor advances.
Waiter receipts and acknowledgements span the workspace.

At startup the watcher binds to the lead's workspace, multiplexer socket, and
session. It checks worker ownership before reading per-worker status logs, wake
cursors, or check-ins. Herdr records must match the socket namespace and exact
session name. Modern tmux records must match the socket fingerprint and exact
session name.

For older tmux records, the watcher checks the exact session name when the
catalog contains only one tmux socket. With multiple sockets, attributing logs
requires a unique UUID-tagged pane on the bound socket and session. This read-only
log attribution cannot authorize capture or input. The watcher logs missing,
ambiguous or unavailable ownership and continues with verified workers. Native
nudges always go to the lead's recorded pane on the bound connection.

For headless delivery the watcher rereads worker metadata and wakes within the
same scope under the workspace delivery lock before submitting to ACP. It defers
submission if a queued item no longer matches. The lock excludes new cursor
claims and archives through submission. The watcher uses published receipts for
the matching worker generation and log inode to suppress duplicate nudges. It defers reports
owned by active senders and checks the worker generation under the check-in lock
before updating an assignment. The prompt includes only worker IDs and report
kinds. Both native and headless watchers use the same exit check as `niles wait`.
When no wait is active, a closure can trigger that check. Only an independently
detected unreported exit produces `gone`, and the watcher leaves it for wait to deliver.

While `send` prints skipped reports, they remain readable by `wait`. Before
advancing the cursor, `send` checks the worker generation and any new reports
again. Native sends share a worker reservation through submission so close and
respawn cannot redirect a paste to a reused window name. Native `sent` means
the terminal changed after submission. It cannot establish provider acceptance.

Headless adapter configuration is generated in agent state, leaving user/project configuration
files untouched. For direct launches, Codex ACP clears API-key and alternate-provider environment overrides and
requests ChatGPT authentication explicitly. Claude ACP also removes API-key/provider environment
overrides and requires a reported Claude.ai subscription identity. Pi ACP requires pi's own
`openai` OAuth readiness and pins the selected model in a private launch wrapper.
A process-local native pi extension rejects API-key authentication at request time,
including after credential changes or session/load; it does not copy credentials.
Pi-acp has no ongoing auth-status notification.

[Gateway routes](configuration.md#gateway-routes) are user-wide trust decisions. Each configured
endpoint receives model requests, including code and prompts, and any configured gateway key.
Use HTTPS outside a trusted local network. Niles stores the endpoint and key variable name
in launch state. Worker and lead metadata record the launch route for pricing and context.
The ACP runner checks the saved route against current user configuration before resolving
any gateway credential, including on restart. Shell scripts and adapters resolve the credential
at runtime. The gateway
controls upstream credentials, billing and request failover. ACP checks that the requested
billing matches the configured route. It cannot verify how the gateway pays upstream.
Keep gateway configuration, the multiplexer environment and local agent state private.

The route catalogue and diagnostic probes use bounded HTTP requests with redirects disabled.
Only the configured catalogue endpoint receives its configured credential. The models.dev
fallback requests the public dataset without credentials or project identifiers. Catalogue
results can affect suggestions and estimates. Launch permission still requires the exact
manifest tier spec. Usage counters and transcripts stay local to the existing telemetry path.

Worker launch, replacement and close reserve IDs outside movable worker directories. Shared project
reservations exclude deregistration. Native sends share the worker reservation until submission,
excluding worker mutation. Joining through metadata publication and retirement share tree
reservations. Busy lifecycle operations fail. Pane delivery waits for the socket and pane reservation,
then retains it through submit acknowledgement. Trust detection holds the check-in lock through its
baseline update. State publishers stage unique files beside their destinations before atomic publication;
this does not promise fsync durability.

Reservations use hashed, typed keys under `~/.niles/locks/`. These small lock files persist after
worker close, pane exit and project deregistration: unlinking an active flock inode would let
another process bypass it. Managed tree paths resolve HOME symlinks before selecting a key.
Replacement publication replaces destination symlinks instead of following them and publishes
files with mode 0600. This covers JSON/YAML, generated briefs and launch files, archived pane text,
and initial compatibility logs. A user-config or workspace-manifest symlink becomes a regular file;
its former target is unchanged, and previous destination modes are not preserved. Append-only status
logs and lock files retain their existing in-place operations.

The global project manifest at `~/.niles/state/<workspace key>/@state/manifest.yaml` is yours, not the
repository's. Its `worktree.setup` and `gates.post` run with your permissions, so only put
commands there you would run yourself. Model spending approval is project-wide:
only exact agents in the manifest's `tiers` list may be selected by `spawn --agent`, and
`--tier` selects only a listed tier. A skill needs no composition binding to use those agents;
composition bindings grant no additional model access.
The manifest's `workers` setting can select a subscription-backed ACP adapter for worker launches.

Workspace keys are the full SHA-256 digest of the absolute path's UTF-8 bytes, in lowercase
hexadecimal. Their fixed length bounds state paths regardless of workspace path length, and
preserves distinctions between separators, hyphens, case and Unicode. Keys cannot be decoded
back to paths; project registration supplies the path. See [state layout](configuration.md#state-layout).
Existing state is not carried over on upgrade; Niles does not migrate or look up old keys.

[Launch provenance](configuration.md#launch-provenance) adds build and selection details,
skill origins or pinned repository paths, and content hashes to private launch metadata.
Hashes allow matching known instructions and guessing short bodies. Treat them and
repository names as sensitive. Recording uses the prepared instructions in memory
without copying skill text or reading credentials. Local writers can alter the records,
so a matching hash alone cannot authenticate a launch.

### Local evidence export

`niles export` copies private state into an operator-selected directory. Trust the local
HOME, destination parent and filesystem permissions. Keep the directory outside Git and
shared or synced locations. The bundle is plaintext. Review every file before disclosure.
Export checks resolved destination ancestors for `.git` files, directories and links,
and for bare repositories with `HEAD`, `objects` and `refs`. Use a trusted parent outside
all worktrees, including worktrees configured solely through external Git settings.
The command runs no Git processes. An operator moves the files manually and keeps the
original manifest digest separately. `niles verify-export` checks that digest before
following listed relative paths under the copy, rejecting links and checking each hash.
Someone who can replace both the digest and the bundle can falsify the result.

Registry links supply workspace strings for state keys. Export never visits their targets
or opens absolute paths from record contents. It opens state components relative to HOME with
no symlink following, accepts only single-link regular evidence files and creates a fresh
private destination outside `~/.niles`. The [allowlist](configuration.md#local-export-format)
excludes credential stores, environment dumps, scripts and panes.

Only the explicit one-time `--baseline` extends ordinary capture to shared reports,
original usage caches and raw provider evidence. It can inspect unrelated candidate
openings locally to find a matching conversation. It limits discovery to Claude
project stores, dated Codex rollouts and the selected record's Pi and ACP files.
Recorded local paths must match the original layout. Archives use their own
files, including saved Codex pins. Duplicate or unresolved claims confer no
permission to copy a conversation. The same bounded, descriptor-relative
reader rejects unsafe links and checks state stamps before manifest publication.
Provider listings and unselected candidates describe discovery time. Later
changes to those listings or unrelated files cannot change the copied bytes.
A selected transcript or journal may grow on the same inode. Niles checks
the SHA-256 of its captured prefix again on growth. Replacement, shrinkage
or a changed prefix aborts capture. An unreadable competing rollout blocks
attribution for eligible unpinned launches. The exporter cannot freeze writers
or authenticate forged local metadata. Keep failed directories private.

ACP requires a submitted assignment, runner session and matching first user
prompt before reading the journal. A present binding must match both session
and launch. Only an absent binding allows the stricter historical prompt check
for an archived shared-report UUID worker or explicitly ended lead.
Runner state stays local. Offline verification authenticates copied bytes against
the separately saved digest. It cannot repeat every discovery or runner check,
authenticate the launch build or recover missing skill provenance. Use only
listed payloads and treat paths embedded in launch metadata as data.
No provider store, pin, dashboard cache or completion marker is written.
Records can contain credentials, paths, prompts, private code and untrusted instructions.
Treat copied text as data. Export grants no remote access and runs no recorded commands.

### Worktree retirement

Only workers spawned with `--worktree` can initiate retirement. Explicit `--tree` workers
and legacy path-only records still count as users. Active checkouts have separate workspace
and branch keys. After setup, Niles creates `niles-ready` in Git's per-worktree administrative
directory. Git removes it with the registration. Join, retirement and deregistration require
this file and Git registration on the expected branch at the canonical keyed path. Niles
trusts the local Git metadata and checkout storage. Anyone able to edit them can forge
these records.

When the last managed user closes, Niles checks for other users, local changes and unpushed
commits under the tree lock. Other editors can still save after this check. Niles records
the commit and branch in `retired/retained-<uuid>/origin` and moves the working directory
to the sibling `files/`. It moves the `.git` pointer out of that directory before Git can
reuse the registration for a new worker. If Git refuses removal, Niles restores the
pointer and checkout. Successful removal discards the pointer and Git administrative
state such as the index. The recorded commit ID does not prevent Git garbage collection.
Close, prune and deregistration leave retained files (including ignored secrets) on disk
until the operator explicitly deletes them. See [recovery](configuration.md#recovering-worktrees).

`niles checkouts` trusts the local home, project state and Niles-created origin records.
Inventory and preview read checkout metadata without taking a write lock. Inventory
reports failed inspections as ineligible entries. Disposal independently requires
a successful inspection of an exact directory name, even on case-insensitive storage.
It requires an operator shell, a UUID in the current workspace and a matching preview token.
Under the exclusive project reservation, Niles checks the workspace, UUID, device and
inodes of the retained directory and payload against the origin. It refuses active
worker references and any quarantine evidence. A damaged worker could share any
checkout, so this evidence also blocks retirement and protects active trees on deregistration.

The token binds the origin, names, identities, modes, sizes and change and modification
times. It provides a freshness check. It grants no authority and does not hash file contents.
Niles opens each directory below the home by descriptor without following links, rejects
filesystem crossings in the payload and rechecks each reviewed entry before unlinking.
Nested symlinks are unlinked as links. New entries are never recursively swept up.
Deletion is irreversible and can stop partway. Stop editors and other writers before
applying. Same-user writers can forge local state or race a final check and unlink.
See [disposal](configuration.md#disposing-of-a-retained-checkout).

### Project deregistration

Registration takes the exclusive canonical project path reservation through the uniqueness
check and link creation. The filesystem also enforces unique names. Prune and deregistration
recheck the observed link target, device, inode and change time under reservation before
cleanup. Removing a registration requires exclusive project access. These advisory locks
coordinate cooperating clients. Same-user writers can bypass them or race a checked unlink.

Choosing `deregister` in the explorer's project menu immediately deletes the project's
`~/.niles/state/<workspace key>/@state/` folder (including archives and saved configuration)
and active managed worktrees, including uncommitted files. Niles also reserves the project session
and closes a session tagged with the project path on the selected
backend. It deletes worker metadata even when a worker is live or its window was lost.
Close workers first, including those running on other servers. Check for surviving
processes from quarantined workers before deregistering. When quarantine evidence exists,
deregistration preserves both the evidence and all active managed worktrees. The explorer
reports when quarantine leaves the worktrees and their Git registrations in place.

The original checkout, unrelated sessions and external worktrees are preserved. An error
can leave some trees removed and the registration retained for retry. If the project is missing,
deregistration leaves its checkouts intact. Restore the project to inspect them with Git.

### Named setups

A workspace setup is stored under `.niles/setups/` in the repository. It takes effect only when you
select it with `--setup <name>` or `NILES_SETUP`, and it then shadows a global setup of the same
name; `--setup global:<name>` pins your own. Its `worktree.setup` runs through `sh -c` in each
new worktree, and its `gates.post` commands run each time a worker stages. Both run with your
permissions, credentials and network access. Setup files reject symlinks. Spawn prints the
setup's name, origin and gate commands, but printing them is not approval.

Model replacement previews include the resolved manifest file. An operator must confirm the
review before any manifest is written. Shared setup paths are grouped for one atomic publication.
Manifest edits through Niles share a writer lock. Reviewed writes compare the saved revision and
contents before publication and skip changes they detect. External editors which disregard the
lock can still race an atomic rename. Catalogue audits and replacement previews do not run setup
commands, gates, or model sessions.

### Skills as an instruction source

A repository can ship `.niles/skills/<name>/SKILL.md`, which overrides a global skill of the
same name. Skill bodies injected at launch reach the agent at system or developer-prompt
privilege, above `AGENTS.md`. `niles skills` scans workspace and global skill directories and
reads all installed skills, including unbound ones, using the same workspace precedence, symlink and
size checks as explicit resolution. Invalid discovered skills are skipped with warnings on
stderr, so valid skills remain available in the listing. Explicit launches still reject invalid
skills. Listing an imported skill may fetch its pinned cache. Listing displays source and
description without injecting skill bodies into an agent. Launches resolve only named skills.
Every launch prints `skill: <name> (<source> <path>)`, so you can see where the text came from.
Any agent, in an entry or worker session, can load any installed skill's text with
`niles agent skill <name>`, resolving workspace before global. Composition bindings configure
injection and staging; they do not restrict skill loading. A skill can ask the
agent to load another by name. Import treats literal `niles agent skill <name>` commands with
actual names filling a Markdown code span or text line as required skills (see
[composition syntax](skills.md#composing-skills)). It recursively imports `skills/<name>` from the
same repository and commit into the same destination. This authorizes that repository to update
existing dependency imports in that destination, including ones previously pinned elsewhere.
Local `SKILL.md` files are never overwritten. Missing or invalid dependencies stop import before
publishing pointers; each pointer publication is atomic, not a transaction across all pointers.
Explicit loads return skill bodies as command output, not system or developer instructions.
They print the resolved source and retain the same symlink and size checks. In any session,
a named load of a `SKILL.ref` may fetch its pinned cache.
Size limits are in [skill workflows](skills.md).

### Remote API

Doctor runs the user service's configured executable directly with `--version`. It trusts that
executable as the service manager does when starting the service. Doctor compares file identity
without changing the service.

The `remote` feature is off in release binaries. The web API binds the specific
`remote.web.bind` IPv4 address. Use the host's tailnet address behind the relay, or
loopback for a same-host HTTPS proxy. Keep the proxy-to-backend hop encrypted or local.
With only MCP configured, the web API is disabled.

Remote navigation reports unreadable worker or current lead metadata individually, without paths.
Its metadata-only reads exclude wait cursors and status logs and do not repeat diagnostics per poll.
Push observation skips a corrupt lead. An unreadable newest record fails current
lookup and history. Older unreadable records supply no identity or pruning evidence
and produce a diagnostic. CLI wait, stop, usage and status retain their explicit failures and recovery diagnostics.
Fatal errors exit immediately, allowing the service manager to restart without waiting for blocking jobs.

Tailscale Serve terminates tailnet HTTPS and forwards to Caddy on localhost. Caddy
serves the PWA and proxies requests to each host. The network grants limit which
peers can connect. The web API requires a bearer token on protected routes and
ignores forwarded identities. It shares token verification, issuer allowlisting,
and project grants with MCP. A grant applies to an exact issuer and subject and covers the
named registered project or, when `project` is omitted, every current and future registered
project on that host. Registering a project makes it immediately accessible to identities
with host-wide grants, at the access level granted. Hosts verify JWTs locally and send opaque
tokens to one configured issuer’s HTTPS introspection endpoint without following
redirects or caching responses. Each host configures a distinct resource URL as
its audience. The MCP endpoint has its own audience. The shell’s `hosts.json`
publishes each host’s issuer and public OAuth client ID, with a shared issuer as a fallback.

With host token exchange enabled, the PWA submits a PKCE authorization code or
refresh token to the selected host. The exchange route requires JSON and grants
no cross-origin browser access. The host fixes the redirect URI and resource
and sends its own confidential client credentials to the discovered HTTPS token
endpoint. Register a distinct client per host. Introspection requires an active,
unexpired token issued to this host’s client and for its exact resource. A compromised
host can see codes and tokens for its own client. Its client secret and those
codes cannot mint tokens accepted by a host that requires a different client.
The host authenticates introspection requests with its own confidential client
credentials over HTTPS.

The PWA requests a token for each host using authorization code with S256 PKCE and
state. Access tokens and confidential-client refresh tokens persist in same-origin
local storage across app launches. The PWA serializes refresh rotation per host. The
pending PKCE exchange stays in tab storage. The app sends bearer tokens in the
Authorization header, including on event streams. The host decides whether a token
is valid. HTTP 401 triggers refresh when credentials allow it. A rejected refresh
grant prompts sign-in. Script running on the PWA origin can read both tokens. A
stolen refresh token can be redeemed through the host even after the access
token expires. tsidp refresh tokens last 30 days from issuance, and successful
rotation issues a fresh token with a new lifetime. The relay can see both tokens
and transcripts or replace the served app. [tsidp token lifetimes](https://github.com/tailscale/tsidp/blob/v0.0.21/server/token.go)

With a shared Tailscale Service, either approved relay can serve scripts under the same
origin and proxy both hosts. Compromise of either relay can expose both hosts’ browser
tokens, messages and transcripts, even when the relays use different issuers. The tagged
Service identities and tailnet grants control network access. Keep both relays, their asset
publishers, each issuer and the browser profile trusted. Each backend retains its issuer
credentials and enforces its own audience and project grants. Keep credentials out of logs,
URLs and shared web caches. The provider should issue short-lived tokens. A live transcript
stream closes on token expiry.

`GET /api/telemetry` applies the same project grants as other read routes. It exposes usage
metadata for registered projects' current and archived sessions: project/session identifiers,
lead/worker role, agent family/model, creation/closure times and token totals in UTC-aligned
15-minute buckets. Collection bounds archived-session reads and exported buckets to the
30 days before collection (including the overlapping start bucket). It returns no transcript
text, prompts, tool output or filesystem paths.
API responses are `no-store`. The app caches the last successful telemetry snapshot per
host in same-origin local storage and discards it after sign-in.
An offline host’s snapshot stays available across launches until the app can reach
it. The cutover moves legacy push subscription files aside.
Devices register again with an issuer identity. The push watcher delivers only for projects with a current read or operate
grant for the stored issuer and subject. Permission notifications require an operate grant.
Push continues when the browser token expires.

The [remote-setup skill](../skills/remote-setup/SKILL.md) coordinates network grants
and invokes release deployment as the service user. The helper trusts the chosen
crates.io release, its GitHub web archive and the service user's plan and local files.
It validates the archive's extraction paths and keeps deployment config, secret files,
service definitions and rollback backups outside the served asset root. Backups can
contain credentials from service definitions. Keep them private to the service user.
The relay publishes only the built shell, public release metadata and host manifest.
Diagnostics use unauthenticated probes unless an operator provides a short-lived token
at a hidden prompt for a two-host test. That token goes only to the planned HTTPS
origin and probes do not follow redirects.

An operator can instruct the entry agent and workers in their granted projects, and so can
run commands as the host user. They can start a registered project only with its saved
manifest, stop it, and close workers. Message and permission bodies are capped at 16 KiB.
Messages cannot contain ESC or NUL. The API grants no CORS access, and mutations use
methods that force a preflight. See the [deployment guide](remote.md).

A web `operate` grant also lets the holder inspect and answer live headless ACP permission
requests. A stolen token, a compromised relay or a tricked operator can approve tool execution,
including choices the adapter remembers for future calls. The host resolves the agent from
the granted project and chat on each request. The runner binds a fresh random identifier
to each live responder and its ordered choices. It resolves that identifier and the chosen
position back to the original ACP request and option IDs, then consumes the responder once.
Cancellation answers only that request. Withdrawal or ID reuse invalidates the old answer.
The runner receives chat text as prompt data through its private socket. Web and MCP worker
messages reserve the worker ID through delivery so a replacement runner cannot interpret a
paste meant for a native window as a command such as `:approve`. MCP has no permission controls.

### Remote MCP

When configured, `niles remote` opens the MCP listener on loopback. An HTTPS proxy can
publish the MCP and protected resource metadata paths beyond the tailnet.
When both listeners are configured, an MCP listener failure or an unreachable issuer at
startup stops the relay API too.
The proxy terminates TLS and can see bearer tokens and transcript data. Keep tokens out of
proxy logs and restrict access to the proxy host. The MCP transport checks the configured
authority and rejects browser Origin headers. Metadata is public.

Each MCP request requires a token for the canonical resource URL. JWTs are
checked against the issuer’s HTTPS-discovered public keys. Hosts can also configure
an opaque issuer for introspection. Only configured issuers
can select verification keys. A valid issuer can assert any subject within its own grants.
The same grant scopes apply to web, MCP and push. Protect the config and control which
projects are registered on hosts with broad grants. Restart the service to apply
changes to grants or issuers. The introspection secret is read from the service environment. The MCP server
keeps no bearer tokens or MCP sessions.
Stolen bearer tokens can be replayed while
valid and granted. Signing keys refresh on demand after five minutes. If a refresh fails,
previously loaded keys remain usable for up to 15 minutes from the last successful fetch.

Read grants expose project and worker metadata and recent transcript text, which may contain
secrets. Operate grants let a caller instruct agents that run with the host user's permissions.
Use narrow GitHub Actions subjects and control who can run workflows under those subjects.
The application checks project access before invoking lead or worker operations. Outside callers
can start saved sessions and steer their work through messages. Worker creation, stages and
worker self-reporting remain lead/worker responsibilities. See [remote MCP setup](remote-mcp.md).

### Remote PWA frontend

Whoever controls the app's JavaScript controls an instruction surface for your agents, so serve
it only from the relay, on the API's origin. Transcript Markdown passes through DOMPurify,
links open with `noopener noreferrer`, and the shell CSP restricts scripts to the app origin and allows HTTPS connections for issuer discovery
and token exchange. The deployment's Caddy header narrows connections to the app and issuer endpoints. Workbox caches only the built shell and assets so an installed app can open
without the tailnet. API and relay-host paths, including navigations with query strings, bypass
the shell cache; service-worker caches contain no API responses or outgoing messages.
A meta CSP can't set `frame-ancestors`, and Tailscale
Serve can't add the header, so this deployment has no clickjacking protection.
Permission titles and option labels come from the adapter and can contain secrets or
misrepresent a tool's effects. The app renders them as plain text outside the transcript.
The prompt excludes raw tool input, output and adapter metadata. Check unclear requests at
the desk before approving them.

Push payloads carry a session ID, project name, generic reason and the host ID/name supplied
by the authenticated browser at registration. The browser qualifies session links and notification
tags with that host ID. All hosts share one private VAPID key and receive the same browser
subscription; compromising any host exposes that shared signing identity. Payloads are encrypted
for the subscription and signed with VAPID. Waiting transitions and new operator messages
observed in live lead/solo transcripts notify subscribed devices. Terminal input notifies all devices with a current grant for the project.
New pending ACP permissions notify operators for entry agents and workers. The notification
opens the chat and carries no permission text, option or request identifier. A worker link
uses its project and worker ID, which can name a newer worker by the time it opens.
The PWA identifies its browser subscription by a SHA-256 endpoint fingerprint, not by sending push
registration metadata with messages. The host compares that typed fingerprint and the authenticated
issuer and subject with each stored device when selecting recipients. It excludes that device
only. An unregistered browser can send messages with an operate grant. Malformed fingerprints
are request errors; there is no fallback from invalid subscription metadata.
In-memory receipts correlate sent text with transcript echoes after trimming surrounding whitespace
and normalizing CRLF. They are recorded before delivery, without holding the observer lock during
multiplexer or ACP socket I/O, and removed on a failed send, a matching echo or session exit.
No receipt text is sent to devices.
Niles watcher nudges and known provider-generated user-role envelopes (including interruptions,
command output, hook metadata and environment context) remain visible in chat but do not count as
operator messages. These reserved envelope forms are not authenticated operator input. A malformed
transcript stops operator observation for that session with a diagnostic; other sessions, waiting
transitions and the remote API continue. Push transcript diagnostics contain only error categories,
parser positions and OS error codes, never session identifiers, paths or malformed input values.
Delivery failures log the operation and device fingerprint and leave other deliveries
and the API running; only dead endpoints are pruned.
Operator pushes contain only a generic reason, never message text.
Historical messages are skipped when a transcript first becomes readable, including late discovery. All reasons use the same
host/session topic and browser tag, replacing queued and displayed notifications for that session.
Push services see delivery metadata, and a locked phone can show the project and reason.
Subscriptions are accepted only for Google, Mozilla and Apple push endpoints, so registration
can't turn the server into an HTTP client inside your network. Keys and subscriptions are
stored with mode 0600. Push host IDs and names are bounded at registration, including JSON
escaping, to keep host metadata within the push payload budget.

## Non-goals

This model does not protect against:

- hostile local users, or isolation failures on shared or multi-user hosts;
- malicious workers already running as your OS user;
- anything the agent CLIs do once launched. Niles doesn't sandbox or contain them.

Niles runs your existing tools with your permissions in repositories you have chosen to trust.

## First-run setup

Bare `niles` starts with fixed-root directory input, a folder-name default and a path/name
confirmation when no projects are registered. An attended start without a manifest opens the
setup wizard: lead or solo, a lead entry skill (`lead` or Custom; solo uses its own skill),
model tiers and entry agent, and optional starter skills with none checked. Only designated lead
candidates appear; unrelated installed skills are neither inspected nor offered. Custom accepts
the same GitHub reference syntax as `niles skills import`, including an optional `@rev`.
It refuses an already installed name. A custom lead's instructions can come from any repository
the operator names, and that lead runs workers unsandboxed. Review its source as executable
instructions; the final summary shows that custom reference.

One final screen puts the safety warning and this documentation link above the summary of the
project, entry skill, entry agent, tiers and skills. One confirmation accepts the warning, fetches
skills, writes the manifest and starts.
Use ←/Esc to go back with answers retained and `q` to quit; in custom text input, Esc goes back
and F10 quits. Back from the first mode step leaves setup. Registration is a separate confirmation
outside that back stack, and remains committed. Back or quit writes no manifest and fetches no
skills.

Missing selected skills and the entry skill are fetched from `github.com/Rhovian/niles` at Git
HEAD, using the existing import mechanism. This trusts the repository’s current default branch,
rather than the binary’s release tag. Custom leads are fetched from their own reference only after
final confirmation and must have a usable, nonempty body before the manifest is written.
A failed custom setup removes its new skill reference so that the same URL can be retried.
The resolved full commit SHA is recorded in each global
`SKILL.ref`; subsequent runs use that immutable revision. Setup skips installed selections, but
importing a missing skill also installs or updates its required imports. Missing revisions,
invalid skill references and fetch failures stop setup before writing
the manifest. The validated manifest is written with atomic exclusive publication, preserving a manifest
that appeared concurrently. No editor or external setup command is launched by the wizard.

Model discovery resolves the installed CLIs before changing into a fresh temporary directory
outside the caller's repository. Claude's print mode skips its workspace-trust prompt, so running
it inside a repository would execute project hooks and load project MCP configuration without
that prompt. The neutral directory prevents that project discovery, including Pi's project-local
extensions. User and managed CLI configuration remain trusted and can execute startup code.

Discovery disables session persistence, Claude MCP servers (`--strict-mcp-config` without an
MCP config), and Pi extensions (`--no-extensions`). It writes the optional catalogue request,
closes stdin, and collects stdout and stderr through process exit. A query has a 30-second
deadline; exceeding it kills the direct child and fails. Catalogue JSON is data. Launch values
use argument vectors or shell quoting; configuration-backed values are encoded as TOML strings
or JSON, rather than interpolated into configuration syntax.

The picker, unattended setup and CLI conformance checks use isolated discovery to determine
which models may omit effort. Manifest loading and launch admission use the saved specs
without querying the catalogue.

Catalogue failures are shown in their family or context section, preserving unrelated data.
The catalogue command returns a failure status after printing the working families.

### Conflicting project sessions

A matching registration name and project tag establish a session's claim. When
claims conflict, Niles prefers the saved lead only when its recorded socket and
live terminal identity or launch marker identify one claimant. A legacy tmux pane
number and session age alone cannot resolve the conflict because tmux can reuse a
pane number during respawn.

Candidate IDs bind the registration, backend, socket, and live lead instance.
They are selectors with no authority of their own. Remote and MCP check the
registered project's read or operate grant for each request before resolving a
selector. The resolver rejects a selector that no longer matches and never
redirects that action to a surviving claimant. The web and MCP interfaces use
verified transcript metadata for chat. Selecting a terminal without a verified
record does not expose terminal scrollback or enable message delivery. Project
stop scopes worker closure to the selected connection and session. Deregistration
requires resolving competing claims before it can remove shared history.
