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
| `recalculated` | Use the buckets derived from the verified original journal. |
| `ambiguous` | Counts lack a unique association. Preserve separately. |
| `gap` | Evidence is missing or unreadable. The value gives a reason. |

Only the first two supply counts. Use the outcome once. Never add a raw cache,
journal or another copy of those buckets. A gap has unknown usage. An empty
negative cache supplies no counts. Duplicate launches supply no totals. Rows
with missing or over-limit evidence keep their gap reasons. Other duplicates
are ambiguous. A `read_limit` gap means optional local inputs exceeded the
[export limits](configuration.md#local-export-format).

The exporter can verify Niles' own ACP journals for archived UUID workers and
explicitly ended leads. The runner must record a session and a submitted
assignment. Line one must be a complete user prompt with the matching launch
header. If a `binding` field is present, its session must match the runner
and its generation must match the worker UUID or be explicitly null for a lead.
A null, incomplete, malformed or conflicting binding is ambiguous.

Only the initial baseline can use a timestamped prompt with the binding field
entirely absent. An older worker must have the shared report layout and the
original brief header, including its ID, UUID, project and recorded report path.
An older lead must match the start prompt for its original session directory.
The exporter compares recorded paths as text. It never opens them. Only after
that identity check does it read local usage records. The runner state, opening
and usage journal stay on the source machine. Offline verification covers the
recorded outcome and copied caches. Recomputing it requires the private originals.
When a single `usage.json` agrees bucket for bucket
with that independent calculation, the verified totals can be retained. A bare
cache, worker name, timestamp, reused directory or matching grand total cannot
prove ownership. No external provider histories are collected. Keep those private
backups for later analysis. Normal operation never reads the baseline.
