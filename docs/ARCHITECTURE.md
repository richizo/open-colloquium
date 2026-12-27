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

## Modules

- protocol: events, replay and decisions; no I/O
- store: hash-chained, append-only SQLite event log
- artifacts: content-addressed draft and review files
- adapters: provider trait, cancellation and the fake provider
- coordinator: use cases, packet construction and job execution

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
