# Project specification

## Objective

Create a persistent terminal-first virtual research institute where independent
AI systems contribute findings, exchange selected evidence, evaluate anonymous
work, and produce auditable recommendations. The human remains the director.

## Protocol

1. Intake: record the research question, constraints, success criteria, budget
   and authorized tools.
2. Independent investigation: freeze a common question and isolate each agent's
   inputs until all first drafts are submitted.
3. Evidence release: publish approved documents with source, timestamp, hash,
   provenance and applicable access policy. Do not release author identity in
   blind review packets.
4. Blind review: every agent reviews every other draft using unpredictable
   aliases. Preserve the originals and store the identity map in coordinator
   state only. Require evidence, counterexamples and uncertainty.
5. Rebuttal and revision: send anonymized critiques to authors, preserve
   immutable revisions and record changed positions.
6. Synthesis: produce consensus, dissent, unresolved questions, citations and
   next actions. The director can reopen a topic or stop further rounds.

## Functional requirements

- CLI-first; Herdr panes are an optional presentation and automation backend.
- Provider-independent adapter interface with explicit capabilities and timeouts.
- Human-controlled start, stop, resume, pause and evidence approval.
- SQLite for durable protocol events and Markdown for portable artifacts.
- Project-level storage, isolated workspaces and immutable original submissions.
- Explicit model identity for human audit; blind identities for reviewers.
- No secrets in prompts, logs, exports, or version control.
- No automatic fallback to paid APIs without an explicit choice.
- Support long-running research with retryable jobs, not infinite debate.
- Allow configured review quorum, round limits, and token/time budgets.

## Acceptance criteria for the first integrated milestone

- Three independent agents can run a question using allowed, authenticated CLIs.
- No reviewer receives any peer work before the first-round barrier.
- Each reviewer sees two anonymous drafts and cannot access the identity map.
- Every assertion can be traced to a retained artifact and source where available.
- Restart recovers protocol state without silently duplicating completed work.
- Manual stop and blocked-agent approvals remain under human control.
- A markdown report preserves disagreement and uncertainty.
- Tests demonstrate barriers, duplicate protection, self-review rejection,
  cross-project isolation, cancellation and recovery.
- Live testing validates compatibility with the installed Herdr version.

## Non-goals

A replacement for Herdr, a browser dashboard, training models, storing account
passwords, circumventing quotas, or assuming agreement establishes truth.

## Roadmap

- [x] Sandboxed providers for Claude Code and Codex.
- [ ] Full real run, from question to synthesis packet.
- [x] Interactive terminal interface with slash commands (not in v0.1.0).
- [ ] Pending: integration driver for Antigravity (`agy`) inside the sandbox
  ([#4](https://github.com/richizo/open-colloquium/issues/4)). Until then its
  work is added with `submit` and `review`.

## Verified so far

With automated tests, using fake providers and stub CLIs:

- No review is accepted or built before the first-round barrier.
- Restart recovers protocol state without repeating succeeded jobs.
- Barriers, duplicate protection, self-review rejection, cross-project
  isolation, cancellation and recovery.
- Sandbox and proxy rules, on x86_64 only.
- A real project needs confirmation, stays within the announced number of calls
  and stops at a barrier when a provider is missing.
- The terminal interface completes the protocol with fake providers, keeps aliases
  out of the status and log, and does not draw escape sequences.

With manual probes that made real calls, on 2026-12-27, for Claude Code 2.1.358
and Codex 0.180.0:

- Each CLI answers inside the sandbox with a subscription login.

Not verified:

- A full end-to-end run with real providers.
- The terminal interface with real providers or inside Herdr.
- Refresh of a login token inside the sandbox; it has not been observed.
- aarch64.
- Antigravity, which is disabled.
