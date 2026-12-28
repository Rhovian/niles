# Skill workflows

## Write a skill

1. Create `.niles/skills/<name>/SKILL.md` in the repository, or `~/.niles/skills/<name>/SKILL.md`
   for every project. A workspace skill overrides a global one with the same name. Names use
   ASCII letters, digits, `-` and `_`.
2. Start it with YAML frontmatter: `name` must match the directory, and `description` must be
   nonempty and should say when to use the skill. Other keys are allowed; the body follows.
3. Launch it with `niles spawn <id> --skill <name>` on a project tier. Add a
   [composition binding](configuration.md#manifest-keys) when needed; `niles skills` lists
   installed skills, entry first, with their sources and descriptions.

`niles skills` scans workspace and global skill directories, resolves workspace overrides,
and reads each installed skill for its source and description. Invalid discovered skills are
skipped with loud warnings on stderr; valid skills remain listed and the command succeeds.
Manifest and model configuration errors still fail. Launches resolve only their named skills
and fail when one is missing. A skill directory holds exactly one of `SKILL.md` or an import's
`SKILL.ref`. Workspace skill files and directories can't be symlinks; global ones can.

The skill's body reaches the agent as system instructions: `--append-system-prompt` for Claude
and pi, `--config developer_instructions` for Codex. The opening user turn carries the task and
paths. A new worker gets its skills from the current launch, including on a handoff.

## Entry sessions

`entry:` names the skill you talk to. It needs no binding and can't be spawned. This repository's
[`skills/`](../skills/) has two: `lead` coordinates workers, and `solo` does the work itself,
spawning workers only when asked. Native sub-agents get no Niles status line, wake or usage
rollup.

```yaml
entry: solo
entry_agent: claude:sonnet:high
tiers:
  standard:
    primary: claude:sonnet:high
    secondaries: []
```

Entry skills can use `{workspace}`, `{agent}`, `{dir}`, `{manifest}` and `{startup_context}`;
unknown placeholders stay literal. Startup context is fixed for the session.

## Spawning

`niles spawn <id> --skill <name>` launches an installed skill on the project tier list.
Pass any supporting report paths in the task text. How the shipped `lead` skill decides what to
spawn is in its [`SKILL.md`](../skills/lead/SKILL.md).

### Hand off to another family

From the same workspace, start a new worker while the source worker is still open.
For example, if `parser` uses Codex and the project lists this Claude agent, run

```sh
niles spawn parser-next --skill worker --agent claude:sonnet:high --handoff-from parser \
  "Continue the parser fix. Keep the public API unchanged."
```

Choose the destination as for any spawn. To share uncommitted edits, pass the same
`--worktree` or `--tree` and make sure the source has stopped editing. It keeps its own
window, report and check-in. Niles never initiates a handoff automatically.

The brief quotes up to 16,000 UTF-8 bytes before your full task. The allowance shrinks to
keep the launch argument within 131,071 bytes. Niles refuses a task containing NUL or a
brief that cannot fit. The selection prioritizes the original request, latest user and
assistant text and latest recorded command outcome. Other recent records fill the remaining
space. Long records can be clipped, so restate critical constraints in your new task.

Line numbers point into the named source transcript. On a second handoff, earlier records
point to the opening line that contains them. Keep the source open while using the pointers.
Niles reserves it through launch, but closing it afterwards can move its files. Handoffs
require a matching opening brief. Native Codex sources also need the launch ID in that
brief, so start those workers with a version that supports handoffs. For compressed Codex
rollouts the brief also names the plain file. If Codex unpacks the rollout, check that
the opening generation matches before following the same line numbers there.

Chat and usage use the same transcript selection as handoff. If the opening record
has yet to arrive, chat can start empty and usage can be unavailable. Niles checks again
on later reads. Unconfirmed historical Codex usage has a five-minute retry delay.
Niles reports missing pinned files, ambiguity, changed sources and read failures
and omits the affected usage. Other sessions remain available. Resolve duplicate records or
restore the selected thread before retrying. A reused report path cannot identify
Codex worker history without a launch generation. A transient read error at check-in
nudges and re-arms the watcher without reporting the worker blocked.

Before upgrading any source machine, preserve its historical caches using the
[one-time baseline procedure](usage-baseline.md). Normal reads never import old caches.

Only hand off [history you can share with the destination](security.md#boundaries).
Messages, the first line of a shell command and headless command titles can contain secrets.
Niles skips raw tool output, attachments, reasoning and known injected messages. Older
headless sessions may lack command outcomes.

## Orchestration contract

Every spawned worker's opening brief points to `niles agent status --help` for the
orchestration contract. It applies to every skill, including replacements.

Write the report at the exact `report_file` path in the brief. Each new launch has
its own directory for `report.md`. Preserve `NILES_AGENT_DIR` and `NILES_AGENT_GENERATION`
when submitting outcomes with `niles agent status <kind> <detail>`. A stale submission
fails. Niles owns `status.log`.
Unknown kinds, empty details and control characters are rejected before a status line is
appended. `done` also requires a nonempty `report.md` and completion of any configured staging
protocol. Correct a rejected submission and resubmit; a rejected command doesn't wake anyone.

`done`, `failed`, `blocked` and `needs-decision` wake the entry agent. `working` and `stage`
don't. `done` hands back the dispatch; the worker stays live for `niles send` until closed.
Niles records exit or closure as `closed`, which ends a check-in and carries no wake.
A `gone` wake signals exit or idle without a report. An `attention` wake asks for operator
input, including workspace trust, and leaves the assignment open. Only newline-terminated
records count. Workers with a published wake remain pending until acknowledgement or
a follow-up that skips it.
`niles wait` prints wake lines and a final `ack: <token>` line to stdout, with diagnostics
on stderr. Pass the token to the next wait with `niles wait --ack <token>`. Only the latest
batch token can be acknowledged, and unacknowledged wakes can replay. Wait exits 0 for
a wake, 11 when superseded, or 22 on timeout.

Finding tags such as `code` and `policy`, role names, and routing between skills are
optional skill conventions. The binary doesn't interpret findings or choose their recipient.
The operator and coordinating skill decide those workflows.

## Composing skills

Every entry and worker startup advertises: “`niles skills` lists skills;
`niles agent skill <name>` loads one.”
Resolution checks the workspace before global skills. Entry commands use the current directory
as the workspace, so run them from the workspace root; workers use their recorded project.
Skills compose by asking the agent to load another skill. A literal
`niles agent skill <name>` command with an actual skill name declares a required skill for import;
no composition binding is needed. The command must fill a Markdown code span or a text line
(including fenced code). Prose mentions, help flags, symbolic placeholders such as `<name>`,
`{name}` or `$name`, and all-uppercase template arguments such as `NAME` are ignored.

`lead` loads `hub-spoke` for coordination and adds implementation and review rules.
Importing `lead`, including through setup, installs both. Other workflows can load `hub-spoke` alone.

A binding can add skills around its primary one:

```yaml
worker:
  always: [coding-rules]
  on_stage: [self-review]
```

- `always` bodies follow the primary in the system instructions, then `--with <name>` bodies.
  A name appears once, at its first place.
- `on_stage` bodies are delivered at [staging](#staging).

Spawn prints where injected skills came from. A running worker keeps its stage configuration.
The former binding `skills` field and spawn `--menu` option are removed; delete `skills` from
existing bindings and install remote skills with `niles skills import` before loading them.

## Staging

Staging runs post-work skills and command gates before a worker reports `done`. Enable it in a
binding with `on_stage: [reviewer]`, or with `gates: {rounds: 2}` alone; `rounds` limits stage
rounds (default 1, range 1–10). `gates.post` adds sequential `run:` argv gates.

The worker writes a nonempty report, runs `niles agent status stage "summary"`, applies the
printed skills, then reports `done` without approval from the entry agent. A failed gate requires
another stage while rounds remain; at the round limit, failures are annotated on `done`. Stage
wakes nobody and doesn't answer check-ins.

## Imports

Pin a skill from any GitHub repository:

```sh
niles skills import anthropics/skills/skills/pdf@main
niles skills import Rhovian/niles/skills/lead@<full-sha> --global
```

A ref is `[github.com/]<owner>/<repo>[/<path>][@<rev>]`, where the revision is a branch, tag or
full SHA, and remote HEAD when omitted. The last path segment, or the repository name, is the
skill's name and must match its frontmatter. Import writes the resolved SHA to
`.niles/skills/<name>/SKILL.ref`, or under `~/.niles/skills/` with `--global`, and the skill then
works like a local one. Import recursively installs every required skill named by a literal
`niles agent skill <name>` command in its body, from `skills/<name>` in the same repository
at the same resolved commit. Dependencies use the same destination (workspace or `--global`)
and each name is imported once. Cycles back to the root reuse its explicitly imported path.
All required skills are fetched and checked before any pointers are published. Missing or invalid
dependencies and local `SKILL.md` conflicts fail the import; local files are never overwritten.
Reimport to update the skill and all its required skills together; each changed pointer prints
its old and new SHAs. Existing dependency imports in that destination are updated too.
Delete a skill's directory to uninstall it; its dependencies remain installed.

Private repositories use your Git credentials. Niles never runs an imported skill's scripts,
though agents may. Fetched skills are cached under `~/.niles/cache/skills/`; deleting a cache
entry fetches it again.

## Named setups

A named setup is a whole alternative manifest. Select it with `--setup tdd` or `NILES_SETUP=tdd`
(the flag wins). `.niles/setups/tdd.yaml` in the repository overrides `~/.niles/setups/tdd.yaml`;
`--setup global:tdd` or `--setup workspace:tdd` picks one. Setups are never merged, and the skill
picker saves to the selected file. To switch, start a new entry session; running sessions keep
theirs. Selected workspace setups run their commands with your permissions; see
[Named setups](security.md#named-setups) for execution details.

## Limits

| What | Limit |
| --- | --- |
| Description | 1,024 characters (shown clamped to 200) |
| `SKILL.md` file | 131,072 bytes, including frontmatter |
| Assembled system instructions | 65,536 bytes; Codex's encoded argument 131,071 bytes |
| `on_stage` bodies | 32,768 bytes in total |
| Imported directory | 8 MiB of checked-out content |
