<h1>
  <picture>
    <source srcset="site/brand/logo/logo-horizontal-dark.svg" media="(prefers-color-scheme: dark)">
    <img src="site/brand/logo/logo-horizontal-light.svg" alt="Open Colloquium" width="440">
  </picture>
</h1>

A local-first research coordinator for independent AI investigations, blind peer
review, and evidence-driven decisions. Designed for terminal workflows and
future integration with Herdr, using existing authenticated Claude Code, Codex,
and Google Antigravity sessions where supported by their plans.

Project site: <https://richizo.github.io/open-colloquium/>

## Status

Early scaffold (v0.1.0). The Rust CLI implements local project creation, immutable
first drafts, a submission barrier, blind review packets, cross-review
submission, a review barrier, and synthesis packet generation. Agent
execution, document exchange, revisions, and Herdr automation are planned, not
implemented. The current code builds, passes its tests and is clippy-clean on
stable Rust 1.98.

## Architecture overview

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
SQLite stores protocol state, metadata, and review records; the planned artifact
store holds documents, research evidence, and code. WAL mode, backups, optional
SQLCipher encryption, and OS-enforced workspace isolation are hardening goals,
not guarantees of the current scaffold.

## Research and blind peer-review workflow

```mermaid
flowchart TD
    Q[Research question] --> A[Independent investigation A]
    Q --> B[Independent investigation B]
    Q --> C[Independent investigation C]
    A --> D[Freeze original submissions]
    B --> D
    C --> D
    D --> E{All three submitted?}
    E -->|Yes| F[Random aliases and blind review packets]
    F --> G[Each agent reviews the other two reports]
    G --> H{All six reviews submitted?}
    H -->|Yes| I[Revision and rebuttal - planned]
    I --> J[Auditable synthesis]
    J --> K[Consensus, dissent, evidence and next steps]
```

Both barriers block progression until their required submissions arrive. Initial
reports remain immutable. Blind review reduces attribution bias but does not
prevent inference from writing style or self-identifying content. Automated
agent execution, controlled artifact exchange, revisions, and Herdr integration
are planned; the current CLI supports manual submission and packet generation.

## Quick start

Install a stable Rust toolchain. Work in a private directory:

```sh
cargo test
mkdir -p runs
cargo run -- init 'What should we investigate?'
# Copy the returned UUID into PROJECT.
PROJECT='<project UUID>'
cargo run -- prompt "$PROJECT" > runs/question.md
# Deliver runs/question.md independently to each agent and save its response.
cargo run -- submit "$PROJECT" claude runs/claude-draft.md
cargo run -- submit "$PROJECT" codex runs/codex-draft.md
cargo run -- submit "$PROJECT" antigravity runs/antigravity-draft.md
cargo run -- review-packet "$PROJECT" claude > runs/review-claude.md
cargo run -- review-packet "$PROJECT" codex > runs/review-codex.md
cargo run -- review-packet "$PROJECT" antigravity > runs/review-antigravity.md
# Import six reviews: each reviewer evaluates the other two aliases.
cargo run -- review "$PROJECT" claude '<alias>' runs/review.md
cargo run -- status "$PROJECT"
# After all six reviews are submitted:
cargo run -- synthesis-packet "$PROJECT" > runs/synthesis.md
```

Keep the coordinator database and source drafts inaccessible to reviewer agents.
A shared OS account with unrestricted file access is not a security boundary.
The current prototype strips author metadata at export but cannot guarantee
anonymity if the report content itself identifies its author.

## Roadmap and technical design

See [PROJECT.md](PROJECT.md), [architecture](docs/ARCHITECTURE.md),
[security model](docs/SECURITY.md), and [Herdr integration](docs/HERDR.md).
See [AGENTS.md](AGENTS.md) for implementation instructions.

## Contributing

Do not commit runtime databases, credentials, or research materials. No open
source license has been chosen yet. No affiliation with Herdr or any model
provider is implied.
