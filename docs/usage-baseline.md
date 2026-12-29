# Initial historical usage baseline

Follow the [worker cutover](setup.md#worker-cutover) on every source machine.
Before any old close, stop or upgrade, privately back up and verify the original
caches, transcripts, other evidence and all checkout work. Keep those backups.
The export covers registered projects and cannot recover evidence already removed.

Use a stable, distinct machine key. Keep a private ledger outside the bundle and
Niles state. After offline verification and coverage review, record the machine
key, manifest `export_id` and separately saved `manifest_sha256` together.
Select exactly one successful baseline for that machine. A retry gets a fresh
directory and ID. Replace a rejected attempt in the ledger and never add retries
or routine exports to that machine's baseline. For a failed transfer, recopy the
original bundle and verify against the original digest. Niles writes no completion
marker, migrates no files and imports no dashboard totals.

## Reading the evidence

Join `inventory.json` to the manifest's `legacy_usage` by project alias, kind and
source within that export. Each original cache has a relative path into `files`
with its size and digest. Preserve malformed or conflicting bytes as well.
Each inventory row has one `historical_usage` outcome in baseline mode only.

| Status | Meaning |
| --- | --- |
| `retained` | Independent launch evidence confirms every original time bucket. |
| `recalculated` | Use the buckets derived from the captured session sources. |
| `ambiguous` | Counts lack a unique association. Preserve separately. |
| `gap` | Evidence is missing or unreadable. The value gives a reason. |

Only the first two supply counts. Use the outcome once. Never add a raw cache,
journal or another copy of those buckets. A gap has unknown usage. An empty
negative cache supplies no counts. Duplicate launches supply no totals. Rows
with missing or over-limit evidence keep their gap reasons. Other duplicates
are ambiguous. A `read_limit` gap means optional local inputs exceeded the
[export limits](configuration.md#local-export-format).

## Source attribution

Claude uses the launch session ID and its subagent directory. Codex uses the
recorded thread pin when present, otherwise a unique rollout matching workspace
and first operator prompt. A plain rollout takes precedence over its compressed
twin. A selected compressed rollout retains its original zstd bytes. Pi requires
a matching opening, including the saved brief for legacy workers. Directory
evidence alone is insufficient. A worker archive supplies its own local files.
Legacy Pi copies with the same original worker directory and saved opening
are ambiguous. A repeated assigned Claude session or Codex thread also
supplies no totals. An unreadable rollout opening can leave several unpinned
launches with gaps because uniqueness cannot be established for their dates.
An unterminated native opening record yields `incomplete_json`. If a source
is replaced during capture, follow the [retry procedure](configuration.md#local-export-format).

For ACP, the runner must record a session and a submitted
assignment. Line one must be a complete user prompt with the matching launch
header. If a `binding` field is present, its session must match the runner
and its generation must match the worker UUID or be explicitly null for a lead.
A null, incomplete, malformed or conflicting binding is ambiguous.

Only the initial baseline can use a timestamped prompt with the binding field
entirely absent. An older archived worker must have the shared report layout and the
original brief header, including its ID, UUID, project and recorded report path.
An explicitly ended older lead must match the start prompt for its original session directory.
Runner state stays private on the original machine. Keep the backups for
ownership review.

## Offline reconciliation

Transfer the private bundle manually for the separate research repository.
Keep raw files outside Git. Verify each copy with the separately saved digest
before reading its manifest. Never follow paths found inside the transcripts.

1. Select the ledger entry for each machine. Scope row identity to machine,
   export ID, project alias, kind and source. Local session IDs can collide.
   Compare row counts per project and kind with the manifest directory records.
   Sum directory exclusions and row `excluded_entries` and compare with the
   manifest's `excluded` counts. These describe inventory scope, not all
   unrelated provider conversations considered during discovery.
2. For [launch provenance](configuration.md#launch-provenance), look up
   `files["session.json"]` on a lead or `files["meta.json"]` on a worker or
   archive. Use only an `included` entry and match its relative `path` to the
   verified manifest's `files`. Read `provenance.build` in that payload for
   the launch and `exporter` in the manifest for capture. Leave missing
   provenance unknown even if the skill or agent name is familiar.
3. Join each `observation.sources[].path` to one manifest file. Roles are
   `main`, `subagent` and `journal`. Each source is the original byte sequence
   used for that observation. ACP usage comes from the journal. An oversized
   ACP transcript records `transcript_gap: read_limit` when its opening fits. A partial
   or invalid journal can be copied while its usage remains unknown.
4. Sum `observation.usage` once per retained or recalculated row. The four
   disjoint fields are uncached `input_tokens`, `cache_read_tokens`,
   `cache_write_tokens` and `output_tokens`. `reasoning_output_tokens` is a
   subset of output. Track null categories and missing observations separately
   from measured zero. Codex uses cumulative snapshots. Claude and Pi message
   IDs collapse repeated counters, including shared Claude subagent messages.
   ACP journal entries are increments. Bucket totals and cache copies are
   alternate views of these counts.
5. Review `observation.cache`. A single `usage.json` or `usage-v2.json` can be `equal` or
   `different` by UTC bucket. Other states are `absent_or_empty` and
   `unverified`. A bare cache cannot prove ownership. Record gaps even when
   the original cache contains a number.

The synthetic fixture in `tests/export/native.rs` selects one of two overlapping
east exports and one west export after removing both source environments.
Both machines reuse the same lead ID. East lacks launch provenance and West
records an earlier launch build. Each selected inventory has four rows,
including a metadata-less replacement. West lacks the archived Pi history.
Known subtotals are 11 uncached input, 37 cache reads, 24 cache writes and
22 output. Both Codex write counts are unknown. The two recorded reasoning
tokens are already included in output. These are session observations within
the manifest capture interval. They establish neither task acceptance nor billing.
