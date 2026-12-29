<img alt="Niles" src="assets/niles-lockup-amber.svg" width="800">

[![CI](https://github.com/Rhovian/niles/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/Rhovian/niles/actions/workflows/ci.yml?query=branch%3Amain)
[![crates.io](https://img.shields.io/crates/v/niles)](https://crates.io/crates/niles)

Niles orchestrates multi-agent and multi-family workflows across projects from one terminal
window. It runs Claude Code, Codex, and pi side by side in Herdr or tmux. Your skills decide how
they work together. See the [roadmap](ROADMAP.md) and [releases](https://github.com/Rhovian/niles/releases).

![Niles demo](assets/niles-demo.gif)

## Is it for you

It suits you if you want to use several model families rather than commit to one. Small work can
stay with one agent; complex work can get a second family's scrutiny. Most of the extra cost is
in starting and stopping agents, so you choose when it's worth it.

It isn't for you if you don't want to be in the terminal at all; the [remote PWA](#remote-access-opt-in)
keeps that time small.

> **Trust:** Niles's default worker launch flags bypass agent approval prompts, and Niles provides no
> sandbox. Read the [threat model](docs/security.md) before running agents on a repository.

## Requirements

On Unix, install tmux or [Herdr](https://herdr.dev/) (0.9.5 or later), plus at least one agent CLI.
Put them on `PATH` and log in to the agent CLI. Cargo installs also need Rust 1.89+.

Both backends ship in every binary. Niles uses tmux by default. Set `backend: herdr` in
`~/.niles/config.yaml` to opt in, or set `NILES_BACKEND=herdr` for one invocation.
See [backend selection](docs/setup.md#backend-selection) for sessions and services.

The following versions are tested. Magpie is an optional [gateway](docs/configuration.md#local-magpie-example).
Include your version when reporting a problem.

| CLI | Tested version |
| --- | --- |
| Claude Code | 2.1.334 |
| Codex | 0.172.0 |
| pi coding agent | 1.7.0 |
| tmux | 3.8a |
| Herdr | 0.9.5 |
| Magpie | 0.1.6636 |

## Upgrading to UUID-specific worker reports

**Before any old-version close, back up and verify caches, private evidence
and all uncommitted work outside the checkouts.** Close can delete checkout
data. Finish reports, preserve the work, close every worker with the old
version and capture the historical baseline once per source machine before
replacing Niles. Follow the [local cutover steps](docs/setup.md#worker-cutover).

## Quickstart

For agent-led installation (requires Node.js 22.20+), run this in your repository to add the
[niles skill](skills/niles/SKILL.md) to your coding agent:

```sh
npx skills add Rhovian/niles --skill niles
```

Then ask your agent to install Niles for this repository. It previews the changes, installs
prerequisites, and uses `niles setup` to configure and launch an entry agent without the wizard.

1. Install Niles with one of:

   ```sh
   brew tap Rhovian/niles && brew install niles
   curl --proto '=https' --tlsv1.2 -LsSf https://github.com/Rhovian/niles/releases/latest/download/niles-installer.sh | sh
   cargo install niles
   ```

   Complete the [worker cutover](docs/setup.md#worker-cutover) first when upgrading
   to UUID-specific reports. Run `niles update` to update a shell installation. Homebrew and Cargo installations show
   their package-manager command. Older shell installations need the installer run once more
   to get the updater.

   Use `niles update --channel nightly` to include nightly prereleases from main;
   the default `--channel stable` only considers stable releases. The updater only
   installs newer versions, so returning to stable may require waiting for the next
   stable release or rerunning the stable shell installer. Channel selection applies
   to this invocation; nightly requires a shell installation. Nightly binaries and
   installer receipts both use the versioned nightly tag (without its `v` prefix).

2. Run Niles in your repository and answer the setup prompts:

   ```sh
   cd <repo> && niles
   ```

   Confirm the folder and name, then follow the picker: lead or solo, a lead entry skill
   (`lead` or a custom skill import reference), model tiers and entry agent preselected from
   detected CLIs, and optional starter skills (none checked). Edit primaries and ordered secondaries
   in the tier form. Use ←/Esc back and `q` quit; in text input, use Esc back and F10 quit.
   Review the safety warning above the summary on one final screen; Enter accepts the warning,
   writes the manifest and starts the entry agent.
   Registration is optional; `r` in the home view registers later projects.

Detach with `Ctrl-b d`; agents keep running. See the [interface reference](docs/setup.md) for keys and
the status bar.

## Headless agents (ACP)

Headless mode uses the Agent Client Protocol (ACP) to run agents.
In a project window, run `niles start --mode headless --billing subscription`.
See [headless setup and controls](docs/headless.md).

## How it works

Each project has its own agent session. You talk to the entry agent. A lead spawns workers
in their own windows and reads their reports. Solo does the work itself. The manifest defines
project-wide model tiers usable by every skill. Write specs as
`family:model:effort`, or as `family:model` when `niles models` lists the model without effort levels.
Update older entries such as `claude:haiku` to include a listed effort, for example
`claude:haiku:high`.

You can [route models through a gateway](docs/configuration.md#gateway-routes) in native and
headless sessions. The gateway supplies the catalogue and handles request failover. Project
tiers still control which agents can launch.

## Skills in this repository

The binary embeds no skill text. Setup fetches the entry skill and selected starter skills from
this repository’s latest Git HEAD into `~/.niles/skills`, recording the resolved commit SHA.
Imports also install or update required skills at the same commit. Copy or pin others with
`niles skills import Rhovian/niles/skills/<name>@<rev>`.

- `lead` coordinates: talks to you, spawns agents, forwards their work.
- `solo` does your request directly in one session.
- `worker` implements a change and runs focused checks.
- `reviewer` reviews correctness, idiom, economy, and tests.

Installing a skill plugin doesn't install the Niles binary or configure a workspace. Skills that
operate Niles, such as `lead` and `cost-analysis`, still need its CLI and configured state;
use the [quickstart](#quickstart) to set those up. Niles continues to import the same skill
files through `niles skills import`.

### Install in Codex

Install all skills directly in Codex, independently of a Niles-launched session:

```sh
codex plugin marketplace add Rhovian/niles
codex plugin add niles@niles
```

Start a new Codex session and select a skill with `/skills`. The plugin exposes the whole
[`skills/`](skills/) directory, including skills added in future marketplace updates.
To refresh the marketplace, run `codex plugin marketplace upgrade niles`, then
`codex plugin add niles@niles` to refresh the installed plugin.

These commands use Codex's [repo marketplace support](https://developers.openai.com/plugins/build/plugins).

### Install in Claude Code

In Claude Code, add the marketplace and install the bundle:

```text
/plugin marketplace add Rhovian/niles
/plugin install niles@niles
```

Invoke a skill by its plugin-qualified name, such as `/niles:reviewer` or `/niles:claude-trim`.
The plugin packages only [`skills/`](skills/) and includes every skill in that directory.
See Claude Code's [marketplace documentation](https://code.claude.com/docs/en/plugin-marketplaces).

## What Niles changes on your machine

Niles writes under `~/.niles/` (state, project list, skill cache, config, worktrees, remote keys),
fetches selected skills from GitHub’s latest Git HEAD on first setup and records their commit SHAs,
opens agent panes, and creates branches for worktree spawns. The [managed Herdr server](docs/setup.md#backend-selection)
uses its own generated config and named session. Your CLI and multiplexer configs stay unchanged.

To remove Niles, choose `close` from each running project’s menu in the home view, stop the
managed Herdr server if running, uninstall the binary, and delete `~/.niles` and any `.niles/`
in your repositories. See [state layout](docs/configuration.md#state-layout) for details.

### Exporting local history

Use a new directory under a trusted parent outside Git and `~/.niles`. **The export can
contain secrets**, including in reports, briefs, commands and gate output. Keep it private
and review it before sharing. Niles creates directories with mode 0700 and files with 0600.

```sh
niles export --baseline --machine laptop --all --output "$HOME/niles-initial"
niles export --machine laptop --project api --project web --output "$HOME/niles-review"
```

Use `--baseline` once per source machine to preserve historical reports, usage caches,
**private provider transcripts** and [session observations](docs/usage-baseline.md).
Omit it for subsequent captures. Choose a distinct label per machine.
Save the printed `manifest_sha256` separately, transfer the bundle manually
and run [offline verification](docs/configuration.md#local-export-format) on the copy.
The checkout can be gone. Neither command needs running sessions, providers or network.

### Pruning local history

Run `niles prune` to preview removals across registered projects. Only `niles prune --apply`
deletes paths or updates retention observations. Standard output lists removals. Standard
error explains uncertain cases and changes to inactivity observations.

`--older-than DAYS` defaults to 14. A worker archive must be older than that cutoff.
For leads, the clock starts at the recorded end. An abandoned start uses the directory
timestamp and qualifies only when the directory is unlocked and contains just `lead.md`.
Niles keeps empty directories and ambiguous history. Links to missing projects have no age
requirement. Prune leaves everything under `retired/` and legacy `.trash/` directories
alone. Use `niles checkouts list` from the workspace to see retained sizes, ages and
origins. See [recovery](docs/configuration.md#recovering-worktrees) and
[disposal with preview](docs/configuration.md#disposing-of-a-retained-checkout).

When a lead has no recorded end, the first applied prune that confirms the recorded
pane exited saves an inactivity observation. A later apply must confirm exit again
after more than 90 days or the requested number of days, whichever is longer.
For example, `--older-than 0` keeps the 90-day minimum and `--older-than 120` extends
it to 120 days. A live pane resets the observation on apply. Missing panes, unavailable
servers and uncertain ownership cannot establish inactivity. Prune never writes an end time.

## Diagnostics

Background warnings and recoveries go to `~/.niles/logs/diagnostics.jsonl`. Watch them with
`tail -f ~/.niles/logs/diagnostics.jsonl`. Each entry includes a timestamp, level, component,
operation and, where available, a project or session fingerprint. The current log and its previous
generation, `diagnostics.jsonl.1`, each keep up to 256 KiB.
Explorer diagnostics include a pane-scoped fingerprint so views with different selections can
report independently.

Set `NILES_LOG=warn` in the process environment to keep warnings and their recoveries,
or `NILES_LOG=off` to disable file logging. The default, `info`, also includes advisories.
The explorer shows current collection problems next to the affected project and clears the
warning when collection recovers.

## Configuration

Each project's manifest lives at `~/.niles/state/<workspace key>/@state/manifest.yaml`
(see [state layout](docs/configuration.md#state-layout) for the encoding). First-run setup
generates it from your installed agent CLIs. It names the entry skill and the agent it runs on, and defines project-wide tiers with a `primary`
and ordered fallback `secondaries`:

```yaml
entry: lead
entry_agent: codex:gpt-6.1-sol:medium
tiers:
  standard: {primary: codex:gpt-6.1-sol:medium, secondaries: [claude:opus:medium, pi:deepseek/deepseek-v4.1-flash:high, pi:z-ai/glm-5.3-flash:high, claude:sonnet:high]}
  frontier: {primary: claude:fable:high, secondaries: [codex:gpt-6-astra:high, claude:fable:medium, codex:gpt-6-astra:medium, claude:opus:high]}
  economy: {primary: claude:sonnet:medium, secondaries: [codex:gpt-6-luna:high, codex:gpt-5.6-terra:xhigh, codex:gpt-6.1-sol:low, claude:opus:low]}
  mechanical: {primary: claude:sonnet:low, secondaries: [pi:z-ai/glm-5.3-flash:low, codex:gpt-6-luna:medium, codex:gpt-5.6-terra:high, pi:deepseek/deepseek-v4.1-flash:low, codex:gpt-6-luna:low, claude:haiku:high]}
```

The manifest's worktree `setup` runs with your permissions, so keep it trusted. See
[configuration](docs/configuration.md) and [skill workflows](docs/skills.md) for the rest.

## Remote access (opt-in)

The installable [PWA](apps/pwa/README.md) lists sessions, chats with the foreground agent, and sends
Web Push when attention is needed. Phone access is shell access on the host. Prebuilt binaries
omit the `remote` feature; follow the [remote setup guide](docs/remote.md) and read the
[threat model](docs/security.md#remote-api).

## Contributing and security

See [CONTRIBUTING.md](CONTRIBUTING.md) to contribute. Report suspected vulnerabilities privately
according to the [security policy](SECURITY.md).

## License

Licensed under [MIT](LICENSE-MIT).

By intentionally submitting a contribution for inclusion in this project, you agree to license
your contribution under MIT.
