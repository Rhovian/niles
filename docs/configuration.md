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
A hidden `.<uuid>` directory under `retired/` indicates an interrupted move. Inspect it and
the owning repository's worktree list before recovering files or removing anything.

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
  directory for Niles. Prune deletes UUID-named directories there regardless of their contents.
- `~/.niles/remote/`: push keys and subscriptions, if you use [remote access](remote.md).
- One tmux session per project, with status bar options set on that session only.

Niles doesn't edit your agent CLIs' or tmux configuration. To remove Niles, choose `close` from each running project’s menu
in the home view, uninstall the binary, and delete `~/.niles`, any
`.niles/` directories in your repositories, and branches left by worktree spawns.
