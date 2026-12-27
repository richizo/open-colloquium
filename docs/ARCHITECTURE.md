# Architecture

Coordinator owns protocol state and the identity map. Providers handle model
execution. The presentation layer renders progress without owning state.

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

## Planned modules

- protocol: phase transitions and quorum rules
- storage: migrations, events, transactional barriers and immutable artifacts
- adapters: process lifecycle, streaming, cancellation and allowed capabilities
- herdr: versioned automation backend
- evidence: hashed manifest and redacted distribution
- review: randomized alias mapping and packet construction
- reporting: provenance, dissent and synthesis
- policy: budget, permission and workspace boundaries

The current scaffold combines protocol and persistence in src/lib.rs to keep the
first implementation small. Refactor into modules after tests pass.

## Reference projects

- LLM Council: https://github.com/karpathy/llm-council (independent answers and blind evaluation).
- Claude Council: https://github.com/hex/claude-council (CLI provider integrations and rebuttals).
- Council of High Intelligence: https://github.com/0xNyk/council-of-high-intelligence (structured deliberation).
- Herdr: https://herdr.dev/ (terminal sessions and automation).

Reference only: no upstream code was copied. Check licensing before importing
any implementation.
