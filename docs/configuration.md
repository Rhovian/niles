# Configuration

Reference for the workspace manifest, CLI model discovery and Niles state. The
[README](../README.md#configuration) shows where the manifest lives and a minimal example.

## Manifest keys

| Key | Where | What it does |
| --- | --- | --- |
| `entry` | top level, required | The skill you talk to. No binding is required. |
| `entry_agent` | top level, required | The agent the entry session runs on; must be a listed tier agent. `niles start --agent` overrides it for one launch. |
| `<skill>` | top level | Optional skill composition; no models or default tier. |
| `tiers` | top level, required | Project-wide model choices for every skill. |
| `standard`, `frontier`, `economy`, `mechanical` | `tiers` | Tiers. `standard` is required; each tier has one `primary` and an ordered `secondaries` list. |
| `always`, `on_stage` | binding | Injected and stage skills; see [skill workflows](skills.md#composing-skills). |
| `gates` | binding | Stage rounds and `post` command gates; see [staging](skills.md#staging). |
| `worktree` | top level | `env` and `setup` for `spawn --worktree`; see [worktrees](#worktrees). |
| `checkin`, `recheck` | top level | Watcher cadence; see [check-ins](#check-ins). |

Tier agents use the [agent spec format](#models). Scalar bindings and `when:` groups are rejected.
For direct editing with native sub-agents, [set `entry: solo`](skills.md#entry-sessions).

`niles spawn <id> --skill <name>` uses the standard primary. `--tier <tier>` picks another listed
tier's primary. `--agent <spec>` picks an exact listed primary or secondary. The two flags
conflict, and an unlisted tier or agent errors. Any installed skill can use any listed tier,
including skills supplied through `--with`. Skill bindings contain composition only;
per-skill models, default tiers and overrides are rejected. Existing manifests must be updated
before upgrading; there is no automatic migration.

## Models

`niles models`, the model picker and the config panel read available models and efforts from
the [configured gateway](#gateway-routes) or the installed CLI for unrouted models. Codex supplies
`debug models`, Claude supplies its stream-JSON initialize response, and Pi supplies
`get_available_models` in RPC mode. Context windows come from session
transcripts, falling back to the model catalogue when available.

Agent specs use `family:model:effort`. Use `family:model` when the catalogue
lists the model without effort levels. If such a model ID contains colons, append `:`, as in
`pi:provider/model:variant:`. The final colon separates the model from its optional effort.
Niles passes explicit model and effort values unchanged to the CLI, which reports unsupported
values at launch. Interactive setup starts with empty tiers. Choose a standard primary and pick
the entry agent from the agents you add. Frontier, economy, and mechanical are optional.
The picker flags failed or empty catalogues.
Manifest loads and launch admission use the stored specs. The picker, unattended setup and
CLI conformance checks use the catalogue to determine when effort may be omitted.

The old `niles.yaml` and `.niles.yaml` files are
no longer read. `niles models` lists the available models independently of manifest tier assignments.
Its columns are `family`, `model`, `effort` and `context_window`; an unavailable context window
is `unknown`.

The picker marks a family with a partial catalogue when a source fails. Models from working
sources in that family remain selectable. The config panel shows both the available models
and any discovery errors. Telemetry shows capacity lookup failures in CONTEXT while retaining token
and event data. `niles models` prints working families and exits nonzero with the failed-family
diagnostics on stderr.

Open a project from the explorer in a terminal to repair a legacy family-only selection or add
an effort required by the catalogue. Review the tier and entry agent changes before saving.
Quitting leaves the original manifest in place. To repair a named setup, run
`niles start --setup ORIGIN:NAME` from the project in a tmux terminal.

Run `niles models check` in a project or use `niles models check --all` to audit registered
projects. Pass `--setup` to inspect named setups. The report names the saved field and explains
catalogue availability, model and effort findings, and any upgrade or retirement the provider
announces. A newer model appearing in the list leaves a valid saved pin unchanged.

Run `niles models replace [FAMILY:MODEL]` in a terminal to review a replacement in the current
project. Repeat `--project NAME` for selected registered projects or use `--all`. Use
`--setup global:NAME` to review a shared setup. In CONFIG, open **Replace models…** to select
projects and a setup. Choose a replacement from the catalogue. Niles keeps supported
efforts and prompts for choices when an effort cannot carry over. The review shows the exact
fields and any provider change. Applying writes each reviewed manifest once and reports files that
changed during review. A shared setup changes for every project that uses the file. Esc cancels
the replacement before applying.

An open view caches catalogue results. Restart Niles after changing routes or CLI configuration or
fixing a discovery error.

### Gateway routes

Niles uses each agent CLI's direct connection by default. A configured route opts a model
into a gateway.

Add `routes` to **`~/.niles/config.yaml`**. Use a trusted HTTP(S) API prefix, with or without
the final `/v1`. The route key is `family:model` and applies at every effort level.

```yaml
routes:
  claude:kimi-k2: {via: http://127.0.0.1:3425}
  codex:provider/model: {via: https://gateway.example/api, billing: api-key, key_env: GATEWAY_KEY}
  "pi:*": {via: http://127.0.0.1:3425, catalogue: litellm}
```

Use `claude:kimi-k2` in the manifest just like any other model. An exact route takes precedence
over `family:*`, which routes the entire family and lists the gateway's full catalogue.
Only the project's exact tier specs authorize launches. The gateway chooses the upstream
model and handles request retries and failover. Another tier agent requires a separate dispatch.

Native and [headless](headless.md) launches send Claude Messages to `/v1/messages` and
Codex and pi Responses to `/v1/responses`. Pi registers a private provider for this launch.
The gateway manages upstream access. Set `billing` to `subscription` (default) or `api-key`
to describe that access. Headless billing must match. If the gateway itself needs a bearer
token, set `key_env` to its environment variable name and export the value in the environment
that launches Niles and the tmux server. Without it, use a gateway that accepts local clients
without a key. Run `niles doctor` to check connectivity. An HTTP response confirms reachability
even when the server requires authentication.

Each new `niles models` invocation refreshes the catalogue. The `catalogue` setting selects a reader.

| Value | Request |
| --- | --- |
| `models` (default) | `GET /v1/models`, including OpenRouter metadata. HTTP 404, 405 or 501 selects the models.dev fallback. |
| `anthropic` | `GET /v1/models` with Anthropic version and API-key headers. |
| `litellm` | `GET /model/info` with nested model metadata. |
| `models-dev` | [models.dev](https://models.dev/api.json) directly. Qualify ambiguous IDs as `provider/model`. |

An exact route can name a private alias absent from models.dev. Its metadata remains unknown.
For a LiteLLM route backed by several deployments, only values the deployments agree on
describe the route. Effort choices use each CLI’s vocabulary. Audit and replacement check
those spellings even when the gateway lists no effort levels.

Pi registers the route’s reported reasoning capabilities, context window and output limit
at launch. If discovery fails, Niles warns and continues with the configured model.
For each missing numeric limit Pi uses the CLI default of 128,000 context tokens
or 16,384 output tokens. Only reported limits appear in the catalogue.

The extra `routes` table shows independent context, input and output limits, reasoning
support and USD rates per token. Missing values stay unknown. `niles usage` estimates cost
from local token counts and current prices only while the configured route still matches
the launch. Estimates exclude non-token charges and cannot identify upstream substitutions.
A missing rate for a used token category leaves the estimate null.

#### Local Magpie example

With a provider already configured in Magpie, start its loopback listener in a separate
terminal. These settings disable account discovery and keychain access for a provider that
uses an explicit key.

```sh
MAGPIE_NO_ACCOUNTS=1 MAGPIE_NO_KEYCHAIN=1 MAGPIE_ADDR=127.0.0.1:3425 magpie serve
```

In `~/.niles/config.yaml`, add an exact route for the model ID returned by Magpie. For an
API-key-backed provider:

```yaml
routes:
  codex:my-provider/my-model: {via: http://127.0.0.1:3425, billing: api-key}
```

Replace `my-provider/my-model` with your model ID. Add `key_env: MAGPIE_GATEWAY_KEY` if your
listener requires a bearer token, and supply that variable in the environment that starts
Niles and its multiplexer. That token grants access to Magpie. The provider credential and
upstream billing live in Magpie. Use `--billing api-key` with a headless launch on this route.

Run `niles doctor` to check the local Magpie CLI version and the gateway URL on separate lines.
Use `niles models` to check the advertised model and efforts, then use a listed spec in the
project's tiers and verify it with `niles models check`.

### Pi models through OpenRouter

Install `@earendil-works/pi-coding-agent`, launch `pi`, and use `/login` to store your OpenRouter
key in `~/.pi/agent/auth.json`. Pi doesn't read `.env` files, and an exported
`OPENROUTER_API_KEY` reaches workers only if the tmux server started after the export.

## Worktrees

```yaml
worktree:
  env:
    CARGO_TARGET_DIR: /absolute/path/to/main/target
  setup: 'test -d "$CARGO_TARGET_DIR"'
```

`env` sets literal environment variables for workers spawned with `--worktree`, including when
joining an existing tree. `$HOME`, `~` and shell substitutions aren't expanded, so use absolute
paths. Pointing `CARGO_TARGET_DIR` at the main checkout reuses its build cache.

`setup` runs once through `sh -c` in each newly created tree, before the worker starts, with
stdin closed; use it for steps such as `uv sync` or `pnpm install`. If it fails, the spawn fails
and Niles asks Git to remove the new checkout. The branch stays, so retry without
`--base`. Setup runs with your permissions. Only put commands here you would run yourself.

### Recovering worktrees

When close detaches a managed checkout, it prints `tree: retained: <path>` for a single
worker or `<id>,tree,retained: <path>` in the group table. If you missed the output, look
in `~/.niles/checkouts/<workspace key>/retired/retained-<uuid>/`. Each directory contains
a JSON `origin` record with the workspace, branch, commit, retention time and checkout
identity. The `files/` directory holds the working files, including
ignored build output and edits saved after the clean check. Prune and deregistration
leave them in place indefinitely.

1. Stop remaining writers and match the branch and commit in `origin`. If `files/` is
   missing, `files/.git` exists or a `gitfile` backup remains, the move may have been
   interrupted. Preserve the directory and check `git worktree list --porcelain` in the
   owning repository before attempting recovery.
2. From the owning repository, run `git worktree add --detach <new-path> <commit-id>`
   using the recorded commit. This gives you the original baseline even if the branch
   has moved or is in use. The commit must still be available in the repository.
3. Compare `files/` with the new checkout, excluding its top-level `.git`. Copy the
   edits you want, review ignored files and reproduce any intended deletions. Run
   `git -C <new-path> status --ignored` and verify the changes. Create a recovery branch
   before committing.
4. Save needed files before [disposing of the checkout](#disposing-of-a-retained-checkout)
   or uninstalling Niles.

### Disposing of a retained checkout

Run these commands from the original workspace in an operator shell.

| Command | Effect |
| --- | --- |
| `niles checkouts list` | Print one JSON object per retained checkout with ID, path, branch, commit, retention time, age in seconds and logical bytes. |
| `niles checkouts dispose <id>` | Preview the target and print an `--apply` token. |
| `niles checkouts dispose <id> --apply <token>` | Permanently remove that one reviewed checkout. |

Inventory and preview are read-only. Bytes count the origin record and every regular
file and link under `files/`, including ignored files. Hard links count once per name.
The total can differ from disk space freed. There is no automatic expiry.

Stop writers and inspect the checkout before applying. Apply deletes the origin record,
the entire reviewed contents of `files/` and their container. This includes late edits
and ignored secrets. It unlinks symlinks inside the payload without following them.
It leaves Git branches, active checkouts, other retained entries and worker state alone.
If the preview becomes stale, inspect the changes and preview again. A failure after
deletion starts can leave a partial tree.

Use the checkout ID from inventory. Paths, legacy trash and incomplete moves are
ineligible. Inventory reports each unsafe entry with `action` set to `ineligible`, its
directory name and the reason. Other entries remain visible. A close in progress
can briefly appear incomplete. Retry after close finishes. Preserve unresolved entries,
including copies with different filesystem identities and trees with special files.
If a storage directory between your home and `retired/` is a symlink, inventory and
disposal stop without following it.
A worker using the directory blocks disposal. Since unreadable worker metadata cannot
identify all shared checkouts, quarantine evidence protects the whole workspace against
checkout retirement, disposal and active checkout removal during deregistration.
Investigate surviving processes and recover work before resolving quarantine.

### Legacy and interrupted checkouts

Niles leaves legacy `~/.niles/trees/<absolute workspace path>/<branch>` checkouts and old
`.trash` entries alone. A directory there can also belong to a nested project. To keep
working in a verified checkout, pass `--tree <path>`. Closing that worker leaves it in place.

To recreate a checkout after an upgrade or interrupted setup, stop setup and any workers
using it. Restore a moved or missing project first. From the owning repository, use
`git worktree list --porcelain` to confirm the exact path and branch. Inspect
`git -C <path> status --ignored` and save local work, including ignored files. Run
`git worktree remove <path>` only for that checkout. Never delete a shared parent directory.
Retry with `--worktree <branch>` without `--base`. For a completed checkout left on another
branch or detached HEAD, finish any rebase or bisect and switch back to the original branch
before rejoining.

You can delete an individual legacy `.trash` entry by hand after confirming it is retired,
contains no work you need and belongs to no nested project. Preserve ambiguous entries.
Older releases may have left partially deleted `retired/<uuid>` directories. Inspect
and recover any remaining files before disposal or running an older version of prune.
Preserve hidden `retired/.<uuid>` entries from interrupted moves by older versions.

## Check-ins

`checkin` sets when the watcher first reminds the entry agent about a quiet worker (default
`5m`); `recheck` sets the interval after that, either a duration or `backoff` (the default,
growing to hourly). Durations are an integer with `ms`, `s`, `m` or `h`. `checkin: 0` or `off`
disables check-ins, and a fixed `recheck` must be above zero. `--checkin` on a command overrides the manifest.

## State layout

- `~/.niles/state/<workspace key>/@state/`: the manifest, sessions, worker briefs, status
  logs and reports. The workspace key is the full SHA-256 digest of the absolute workspace
  path's UTF-8 bytes, formatted as 64 lowercase hexadecimal characters. This bounds the key
  while distinguishing separators, hyphens, case and Unicode bytes. The `@state` leaf keeps
  state separate from keys. Existing state is not carried over on upgrade; Niles does not
  migrate or look up old keys.
- `~/.niles/projects`: registered projects.
- `~/.niles/cache/`: checkouts of skills pinned with `niles skills import`, which also writes a
  `SKILL.ref` pointer under `.niles/skills/` or `~/.niles/skills/`.
- `~/.niles/config.yaml`: settings saved in the config panel.
- `~/.niles/checkouts/<workspace key>/active/<branch key>` for `--worktree` spawns.
  The branch key is the SHA-256 digest of the branch name in lowercase hex. Niles records
  successful setup in the linked worktree's Git directory. Reserve the sibling `retired/`
  directory for retained checkouts and interrupted moves.
- `~/.niles/remote/`: push keys and subscriptions, if you use [remote access](remote.md).
- One tmux session per project, with status bar options set on that session only.

Niles doesn't edit your agent CLIs' or tmux configuration. To remove Niles, choose `close` from each running project’s menu
in the home view, uninstall the binary, and delete `~/.niles`, any
`.niles/` directories in your repositories, and branches left by worktree spawns.

### Launch provenance

Lead `session.json` and worker `meta.json` record what Niles prepared at launch.
Read `provenance` alongside `setup` (name and origin), `agent`, `agent_family`,
`model`, `effort`, `route` and `execution`. With provenance present, an omitted
setup means the default manifest and an omitted route means no Niles gateway.
Historical records without provenance remain readable. Leave missing facts unknown.

- `build` identifies the Niles binary that prepared the original launch by version,
  Git hash, build and HEAD times and feature set. The exporter records its own build.
  A headless worker can resume through the saved launch script after an upgrade.
  The adapter may then run under a different Niles build while the original record
  stays unchanged. A dirty stamp cannot identify individual edits, and unavailable
  build facts may read `unknown`.
- `selection` records `entry_agent`, `explicit_agent` (see `agent`), `default_standard`
  or a requested tier such as `{"tier":"economy"}`. A later observed model switch
  is separate from this initial choice. The route cannot establish upstream handling.
- `skills` lists the lead entry or the worker primary, always and `--with` skills in
  prompt order, keeping the first occurrence of each name. Each entry records its
  local origin or full pinned import and the SHA-256 of its exact UTF-8 body after
  frontmatter, before template expansion. Edits to descriptions alone leave it unchanged.
- `prompt_sha256` covers the rendered lead instructions or composed worker instructions
  including skill headings, before adapter encoding. It excludes the separate user brief.
  Lead templates can include the session directory and startup context, so the rendered
  hash can vary by launch. Compare `body_sha256` across launches for skill changes.

These facts survive setup edits and import changes. They cannot show whether an agent
read or followed the instructions. Worker `on_stage` names record what was configured at launch.
Stage instructions are resolved later and may change. This record cannot identify the
versions supplied at stage time, later skill loads, supporting files or instructions
loaded outside Niles. The private export copies the original metadata.

## Local export format

`niles export --machine laptop --project api --output "$HOME/niles-review"` captures
all retained history for that registration without the dashboard time window. Repeat
`--project` for more names or replace it with `--all`. Keep this plaintext directory
private and outside Git. See [export security](security.md#local-evidence-export).

For the initial transition, run this once on each source machine before replacing any
historical state. Use a distinct machine label. Retain the original state until the
transferred copy has been verified.

```sh
niles export --baseline --machine laptop --all --output "$HOME/niles-initial"
```

The command writes no marker. Track one verified capture per machine by label, export ID and manifest digest.
If capture fails, retry with a fresh output name. Omit `--baseline` for ordinary exports.
In baseline mode the manifest's separate `legacy_usage` array links each original
`usage.json`, `usage-v2.json` or `pi-usage.json` to the project alias, record kind, source directory,
original name and relative payload path. Join that path to `files` for its size and digest.
These bytes may be empty, malformed or associated with another generation. They are
preserved unchanged. Each row has a single [historical usage outcome](usage-baseline.md).
Only the baseline consults provider histories. Its optional `observation` links
the original transcript and journal payloads to session-level token categories.
Neither mode copies runner state, writes conversation pins or updates the dashboard.

Version 1 publishes `manifest.json` last. It contains a fresh `export_id`, UTC start and
export times, the operator's machine label, exporter build, requested selection and observed
projects. Each registration includes the local alias, absolute workspace and state key.
Directory coverage counts records and excluded entries. A null directory was absent.
Each inventory row counts skipped entries within its own directory in `excluded_entries`.
The manifest records `mode` and totals skipped entries by category in `excluded`. Only
observed categories appear. A skipped directory counts once. For a nonempty
Pi directory scanned in baseline mode, each skipped child counts instead.
Counts exclude unselected projects and trees outside the session and worker
roots, including quarantine.
`files` lists every payload, including `inventory.json`, with its bundle-relative `path`,
byte length and lowercase SHA-256 digest.

`inventory.json` is an array. Identify a row by export ID, project alias, kind and source
directory name. Match the alias to the manifest within that export. Each row describes one
retained location, even when worker IDs repeat. Neither machine labels nor paths establish
historical project identity. The exporter build describes the capture only. Consult the
original metadata for [recorded launch facts](#launch-provenance). A null
`launch_id` means no verified metadata marker or generation was available.
Never substitute an archive suffix or timestamp. `launch_phase` preserves a
recorded worker phase when available. It describes the launch at the time of
recording.

- `lead` includes `session.json`, `lead.md` and `decisions.log`. Only a recorded
  `ended_at` establishes an end. A newer lead leaves an unknown end unknown.
- `worker` and `archive` include `meta.json`, `brief.md`, `status.log`, `report.md`,
  `gates.json` and available `gate-<round>-<name>.log` files. The `report.md` inventory
  key refers to the selected report. `report_source` gives the source name when resolved.
  Ordinary capture requires a recorded UUID launch script and uses only
  `<generation>/report.md`. Baseline capture selects
  exactly one location from recorded metadata. A launch script beside the brief
  selects the shared `report.md`. A script in the matching UUID directory selects
  that directory's report. Other layouts are `unresolved` with a reason. A missing
  selected report stays missing even if another exists. `archived_at` comes from
  the archive name. Location, status and gate results do not establish acceptance.
  `missing_gate_logs` counts absent configured logs for ledger rounds. It is zero for a
  worker with no configured gates, even without a ledger. A null count means the
  metadata or required ledger was unavailable or invalid, or the row describes a lead.

Each file has a state and, when copied, a path relative to the bundle root. `missing`
includes optional records never written. `invalid` flags undecodable metadata or ledgers,
`mismatch` flags inconsistent ownership and `partial` flags empty briefs or reports and
unterminated status or decision lines. Original bytes remain available. `included` means
copied without those flags. Live writers may still have more to add. All other content,
including unpublished archives, quarantine, panes, unattributed provider data, other caches, scripts,
environment dumps and credential files, stays out. Exclusion categories describe
filenames only. For example, `auth.json` and `credentials.json` count as
`credentials` without inspecting their contents.

The scan permits 100,000 registrations and state entries combined, 16 MiB per
file, 2 GiB of copied evidence and 256 MiB per generated JSON index. Baseline
classification has separate limits of 100,000 provider directory entries and
2 GiB of reads with 16 MiB per input, including decoded rollouts. Excess
optional input yields a `read_limit` gap. An oversized ACP transcript can
still establish identity through a bounded opening read. Its journal can
supply usage without a transcript copy.

Niles reads the registry before filtering by name. An invalid registration
can prevent selection. Once selected, projects stay fixed for this export.
Use real directories under HOME for `~/.niles`, `projects`, `state` and any
provider stores consulted under `~/.claude` or `~/.codex`. Unsafe links,
changes to mandatory evidence and exceeded mandatory limits stop export.
Missing or inaccessible optional inputs and undecodable provider directory
names leave coverage gaps. Discard any directory lacking a manifest and
retry with a new name. If a selected source disappears or is replaced during
capture (for example, a rollout is compressed during discovery), wait for the
writer to finish before retrying. A selected transcript can grow on the same
inode if the captured bytes remain intact.

### Verify a manual transfer

Save the original `manifest_sha256` value separately over a trusted channel. Copy the
whole directory manually, preserving private permissions. Use independent files.
Hardlinked copies such as `cp -al` fail verification. On the destination machine,
supply the saved lowercase digest. Only the transferred bundle and Niles are needed.

```sh
niles verify-export "$HOME/niles-initial" --sha256 "$SAVED_MANIFEST_SHA256"
```

Verification checks the manifest digest before reading its paths, then checks the byte
length and SHA-256 of every listed file, including the inventory, baseline caches and provider sources.
A missing or changed payload fails verification. Treat any unlisted files as unverified.
A successful check does not establish completeness of the historical evidence, session
liveness, ownership of legacy counts or acceptance of any work.
