# Architecture

Coordinator owns protocol state and the identity map. Providers handle model
execution. The presentation layer renders progress without owning state. The
diagram shows the target; Herdr panes, evidence, revisions and synthesis are
planned.

```mermaid
flowchart TD
    H[Human director] --> C[Coordinator CLI]
    C --> S[(SQLite state)]
    C --> E[Evidence artifact store]
    C --> A[Provider adapters]
    A --> P[Herdr panes or headless CLI]
    P --> D[Independent reports]
    D --> B[Barrier and blind packet builder]
    B --> P
    P --> R[Reviews and revisions]
    R --> F[Auditable synthesis]
```

## Overview

The target architecture keeps orchestration, identity mapping, and persistence
under coordinator control. Herdr provides the terminal workspace; provider
adapters connect authenticated agent sessions without requiring a separate web UI.

```mermaid
flowchart TD
    U[Human director] <--> H[Herdr terminal workspace]
    H <--> C[Open Colloquium - Rust coordinator]
    C <--> A[Provider adapters]
    A <--> O[OpenAI Codex]
    A <--> N[Anthropic Claude Code]
    A <--> G[Google Antigravity]
    C --> W[Serialized database writes]
    W --> S[(SQLite state and identity map)]
    S --> C
    C <--> F[Controlled filesystem artifact store]
    C --> B[Blind review packet builder]
    B --> A
```

The coordinator is the sole owner of the identity map. Agents receive only
phase-specific inputs and approved artifacts, not direct database access.
SQLite stores the event log, the only source of protocol state. The artifact
store next to it holds drafts and reviews. The hash chain detects corruption and
naive edits (every read checks it), but not someone with write access who
rewrites the whole chain or removes its newest events. Agents started by `run`
are confined by the kernel; agents that you run by hand are not. Backups and
encryption are hardening goals, not guarantees.

## Modules

- protocol: events, replay and decisions; no I/O
- store: hash-chained, append-only SQLite event log
- artifacts: draft and review files, verified by hash, with names that agents
  cannot predict
- adapters: provider trait, cancellation, the fake provider and the agent CLIs
  - cli: how each CLI is found, checked, confined and called; `doctor` uses it
  - sandbox, seccomp: Landlock rules and the system call filter
  - process: one child process with bounded time and output
  - proxy: filtering CONNECT proxy, the child's intended way to the network
  - home, tree: locking and emptying of each CLI's private home
- coordinator: use cases, packet construction and job execution
- session: provider setup shared by the CLI and the terminal interface
- tui: terminal interface; input parsing, state update and drawing are apart from
  the effects, and a run goes to a worker thread with its own coordinator

## Real runs

`run` takes the lock that allows one run per database and closes jobs that a dead
coordinator left running. It then checks every CLI, announces the largest number of calls and needs
`--confirm-model-calls`. After that it runs one job at a time. For each job it:

1. records `JobStarted` with the provider name and CLI version;
2. locks and empties the CLI's private home, and confirms a subscription login;
3. starts a proxy for this job and the CLI in the sandbox, with the prompt on
   standard input;
4. stores the output as a draft or review, or records a failure category, together
   with the hosts that the proxy contacted and refused.

A job without a usable CLI is skipped. If that leaves a barrier incomplete, the
run stops there and lists the commands for the missing work. A job that a dead
coordinator left running is recorded as interrupted by the next run, or as
cancelled in a cancelled project, and keeps its used attempt.

Antigravity is disabled
([#4](https://github.com/richizo/open-colloquium/issues/4)). The reasons for this
design are in the
[adapters design](superpowers/specs/2026-12-26-real-provider-adapters-design.md).

Planned: herdr (automation backend), evidence (manifest and redacted
distribution), reporting (provenance, dissent and synthesis) and policy (budget,
permission and workspace boundaries).

## Reference projects

- LLM Council: https://github.com/karpathy/llm-council (independent answers and blind evaluation).
- Claude Council: https://github.com/hex/claude-council (CLI provider integrations and rebuttals).
- Council of High Intelligence: https://github.com/0xNyk/council-of-high-intelligence (structured deliberation).
- Herdr: https://herdr.dev/ (terminal sessions and automation).

Reference only: no upstream code was copied. Check licensing before importing
any implementation.
