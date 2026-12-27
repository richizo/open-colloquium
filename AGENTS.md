# Contributor agent instructions

All source code, comments, documentation, tests, commit messages and public
project artifacts must be in English.

Read PROJECT.md and docs/ before editing. Preserve the terminal-first workflow.
Start by installing or locating stable Rust, then run cargo fmt, cargo test and
cargo clippy. Fix compilation and validation issues before new features.
Generate and commit Cargo.lock for reproducible builds. Inspect the actual Herdr
and provider CLI versions and official documentation before adding adapters.

Do not execute real model calls, consume paid credits, change user accounts,
publish research files or bypass sandbox/approval mechanisms without explicit
permission. Use fake adapters and deterministic fixtures for automated tests.
Do not implement anonymity by merely hiding provider labels in the UI; enforce
phase barriers and protect the identity mapping at the data-access boundary.

Next milestone: modular storage/protocol, artifact manifest and fake provider
adapter, followed by a read-only Herdr runner. Add integration tests for restart,
cross-project isolation, self-review rejection, cancellation and leakage.
Keep the README status honest and update PROJECT.md as milestones are verified.
