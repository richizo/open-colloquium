# Event-sourced core

Status: proposed, awaiting approval.

## Intent

The current prototype keeps protocol state in mutable tables without timestamps,
hashes or history. PROJECT.md requires durable protocol events, provenance,
immutable originals and recovery without duplicated work. This milestone makes
an append-only event log the single source of truth and adds the artifact store
and a fake provider adapter on top of it.

## Goals

- Every state change is an event; state is derived only by replaying events.
- Drafts and reviews are immutable, content-addressed artifacts.
- Restarting the process recovers state without repeating completed work.
- The full protocol runs end to end with fake adapters.
- Existing CLI commands keep their names and arguments.

## Non-goals

Herdr runner, real provider calls, revisions and rebuttals, evidence approval,
encryption at rest, OS-level sandboxing, async runtime.

## Anti-goals

- A second source of truth, such as state tables that can drift from the log.
- Anonymity that depends on hiding labels at display time.
- A generic event-sourcing framework.

## Approaches

| Approach | Trade-off | Outcome |
|----------|-----------|---------|
| A. Split into modules, keep tables | Fast, no audit trail, weak recovery | Rejected |
| B. State tables plus event log | Simple queries, two representations to keep consistent | Rejected |
| C. Full event sourcing | Strongest audit and recovery, more code, state rebuilt on load | **Chosen by the owner** |

## Modules

| Module | Responsibility | Depends on |
|--------|----------------|------------|
| `protocol` | Events, state, `apply` and `decide`. Pure, no I/O | nothing |
| `store` | SQLite event log: append, load, verify | `protocol` |
| `artifacts` | Content-addressed files | nothing |
| `adapters` | Provider trait and fake adapter | nothing |
| `coordinator` | Use cases, job execution, packet building | all above |
| `main` | CLI | `coordinator` |

## Event log

One table, `events(project_id, seq, kind, version, actor, payload, created_at,
prev_hash, hash)`, primary key `(project_id, seq)`.

- Triggers reject `UPDATE` and `DELETE`.
- `hash` is SHA-256 over the previous hash and all other columns.
- A command loads the stream, folds it, decides and appends inside one
  `IMMEDIATE` transaction.
- `payload` is JSON. `version` allows old events to be upgraded on read.

The hash chain detects corruption and naive edits. It does not stop someone with
write access to the database from rewriting the whole chain.

Events: `ProjectCreated`, `DraftSubmitted`, `AliasAssigned`, `ReviewSubmitted`,
`JobStarted`, `JobSucceeded`, `JobFailed`, `JobCancelled`, `ProjectCancelled`.

Barriers are not events. They are facts derived from the replayed state.

## Artifacts

Stored as `artifacts/<project>/<sha256>` next to the database. The file is
written to a temporary name, synced and renamed before its event is appended, so
an event never points at a missing file. Orphan files are harmless. Reads verify
the hash. Maximum size is 1 MiB.

On Unix, directories are created `0700` and files, including the database,
`0600`.

## Anonymity

Aliases are random and recorded in `AliasAssigned`. The identity map exists only
inside the coordinator. Packet builders return text assembled from a projection
that has no author field, and adapters receive only that text. Reviews are
ordered by content, never by reviewer. A review is rejected if it contains any
draft alias other than its target's, or repeats the same reviewer's other review.

## Adapters and jobs

`Provider` exposes `capabilities()` and `run(request, timeout, cancel)`. The
request holds only the prompt for the current phase.

A job is identified by project, phase, agent and target. A succeeded job is never
run again. A `JobStarted` without an outcome after a restart is recorded as
failed (interrupted).

Only one `run` may execute per database, enforced by an exclusive lock file.
Every failure (error, timeout, oversized output, interruption) counts as an
attempt. `run` retries immediately, up to three attempts in total. After that the
slot can still be filled with a manual `submit` or `review`.

`run` finishes when all six reviews are recorded. Synthesis stays a packet
produced by `synthesis-packet`; no agent performs it in this milestone.

The fake adapter is deterministic and can be told to fail, hang or return
oversized output.

New commands: `run` (advance with fake adapters), `cancel` and `verify` (check
the hash chain and artifact hashes).

`cancel` is final: the project accepts no further work. A running `run` notices
the event, signals the adapter and records `JobCancelled`. Pausing is simply not
running `run`; a separate pause and resume state is left for the Herdr milestone.

`init --fake` marks a project as fake in `ProjectCreated`. `run` only acts on
fake projects, and `submit` and `review` work on both, so generated text can
never enter a real research log.

## Open decisions for the owner

1. Is `cancel` final (proposed), or can a cancelled project be reopened?
2. Is an explicit `init --fake` marker (proposed) acceptable?

## Compatibility

No released users exist. A v0.1 database is refused with a message saying so; no
migration is written.

## Dependencies

Adds `serde`, `serde_json` and `sha2`.

## Tests

Barriers, duplicate submission, self-review rejection, cross-project isolation,
cancellation, restart and retry, packet leakage (no agent names, no author
ordering), tampered event, tampered artifact, size limit, file permissions.

## Left to the builder

Internal type names, error types, SQL details and test layout.
