# Event-Sourced Core Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make an append-only event log the only source of truth, with hashed artifacts and a fake provider that runs the whole protocol.

**Architecture:** A pure `protocol` module replays events and decides new ones. `store` persists a hash-chained log in SQLite, `artifacts` holds content-addressed files, and `coordinator` wires them to the CLI and to `adapters`.

**Tech Stack:** Rust 1.89+, rusqlite 0.44 (bundled), clap 4, serde, serde_json, sha2.

**Spec:** `docs/superpowers/specs/2026-12-26-event-sourced-core-design.md`

## Global Constraints

- Everything in the repository is in English.
- `rust-version = "1.89"`. New dependencies: `serde` (derive), `serde_json`, `sha2` only.
- Existing CLI commands keep their names and arguments.
- No real provider calls. Tests use fake adapters.
- `MAX_ARTIFACT_BYTES = 1_048_576`, `MAX_ATTEMPTS = 3`, agents `claude`, `codex`, `antigravity`.
- Unix: directories the program creates are `0700`, files and the database `0600`.
- `cargo fmt --check`, `cargo test --locked` and `cargo clippy --locked --all-targets -- -D warnings` pass before every commit.
- Commit and push to `main` are authorized. Commits are signed, imperative, with no AI attribution.
- Tests use a unique directory under `std::env::temp_dir()`, no extra dev-dependency.

## Review Focus

1. A project argument that is not a UUID (`../x`): "Unknown project", nothing created on disk (Task 5).
2. A huge or non-UTF-8 input file: clear error, no unbounded read, no event (Task 5).
3. A manual `submit` while `run` is working on the same slot: one draft in the log, job recorded as failed (Task 6).
4. A second `run` on the same database: refused with "another run is active" (Task 6).
5. A v0.1 database: refused with a clear message and left unmodified (Task 2).

---

### Task 1: Protocol

**Files:** Create `src/protocol.rs`. Modify `src/lib.rs` (add `pub mod protocol;`), `Cargo.toml`.

**Interfaces (Produces):**

```rust
pub const AGENTS: [&str; 3];
pub const MAX_ATTEMPTS: u32 = 3;
pub enum Phase { Draft, Review }
pub struct JobKey { pub phase: Phase, pub agent: String, pub target: Option<String> }
pub struct ArtifactRef { pub hash: String, pub size: u64 }
pub enum FailureReason { Error(String), Timeout, Oversized, Interrupted }
#[serde(tag = "kind")]
pub enum Event {
    ProjectCreated { question: String, fake: bool },
    DraftSubmitted { agent: String, artifact: ArtifactRef },
    AliasAssigned { agent: String, alias: String },
    ReviewSubmitted { reviewer: String, target: String, artifact: ArtifactRef },
    JobStarted { job: JobKey },
    JobSucceeded { job: JobKey },
    JobFailed { job: JobKey, reason: FailureReason },
    JobCancelled { job: JobKey },
    ProjectCancelled,
}
pub enum Command {
    Create { question: String, fake: bool },
    SubmitDraft { agent: String, alias: String, artifact: ArtifactRef },
    SubmitReview { reviewer: String, target: String, artifact: ArtifactRef },
    StartJob(JobKey), SucceedJob(JobKey), FailJob(JobKey, FailureReason), CancelJob(JobKey),
    Cancel,
}
pub struct Draft { pub alias: String, pub artifact: ArtifactRef }
pub struct JobState { pub attempts: u32, pub running: bool, pub succeeded: bool }
pub struct State {
    pub question: String, pub fake: bool, pub cancelled: bool,
    pub drafts: BTreeMap<String, Draft>,                     // by agent
    pub reviews: BTreeMap<(String, String), ArtifactRef>,    // (reviewer, target alias)
    pub jobs: BTreeMap<JobKey, JobState>,
}
impl State { pub fn drafts_complete(&self) -> bool; pub fn reviews_complete(&self) -> bool; }
pub fn replay(events: &[Event]) -> anyhow::Result<Option<State>>;
pub fn decide(state: Option<&State>, command: Command) -> anyhow::Result<Vec<Event>>;
```

- [ ] **Step 1: Write failing tests** in `src/protocol.rs`. A helper `apply(&mut Vec<Event>, Command) -> Result<()>` replays, decides and extends.

| Test | Assertion |
|------|-----------|
| `draft_emits_submission_and_alias` | `SubmitDraft` returns `[DraftSubmitted, AliasAssigned]` |
| `duplicate_and_unknown_agent_rejected` | second draft and agent `"gpt"` are errors |
| `review_needs_all_drafts` | error "Independent draft barrier is not complete" with two drafts |
| `self_review_rejected` | error "Self-review is forbidden" |
| `unknown_target_rejected` | alias from another project: "Unknown draft in this project" |
| `same_review_twice_rejected` | same reviewer, same `artifact.hash` on the other target is an error |
| `job_attempts_are_bounded` | three `StartJob`/`FailJob` rounds pass, fourth `StartJob` errors |
| `succeeded_job_never_restarts` | `StartJob` after `SucceedJob` errors |
| `cancel_is_final` | after `Cancel`, `SubmitDraft`, `StartJob`, `SucceedJob`, `Cancel` error; `CancelJob` of a running job passes |

- [ ] **Step 2:** `cargo test protocol` fails to compile.
- [ ] **Step 3:** Implement `replay` and `decide`. No I/O, randomness or clock.
- [ ] **Step 4:** `cargo test protocol` passes.
- [ ] **Step 5:** Commit `Add event protocol with pure replay and decisions`.

### Task 2: Event store

**Files:** Create `src/store.rs`. Modify `src/lib.rs`.

**Interfaces:**
- Consumes: `protocol::Event`.
- Produces:

```rust
pub struct EventStore { /* rusqlite::Connection */ }
impl EventStore {
    pub fn open(path: &Path) -> Result<Self>;
    pub fn load(&self, project: &str) -> Result<Vec<Event>>;
    pub fn execute(&self, project: &str, actor: &str,
        decide: impl FnOnce(&[Event]) -> Result<Vec<Event>>) -> Result<Vec<Event>>;
    pub fn verify(&self, project: &str) -> Result<()>;
}
```

- [ ] **Step 1: Write failing tests**

| Test | Assertion |
|------|-----------|
| `events_survive_reopen` | execute, drop, open, `load` returns the same events |
| `streams_are_isolated` | project A's events never appear in B |
| `failed_decision_appends_nothing` | closure returns `Err`, `load` unchanged |
| `update_and_delete_are_rejected` | raw SQL `UPDATE events` and `DELETE FROM events` error |
| `tampering_is_detected` | drop triggers, edit a payload, `verify` errors naming the `seq` |
| `legacy_database_is_refused` | file with a `projects` table: error contains "v0.1"; file bytes unchanged |
| `database_is_private` | mode of the new database is `0600`, new parent directory `0700` |

- [ ] **Step 2:** `cargo test store` fails.
- [ ] **Step 3:** Implement. Table and columns as in the spec; `execute` uses `Transaction::new_unchecked(.., TransactionBehavior::Immediate)`; `busy_timeout` 5 s; `created_at` from SQLite `strftime('%Y-%m-%dT%H:%M:%fZ','now')`; `version = 1`. Hash input is each field prefixed by its byte length, in column order, with `prev_hash` first, so field boundaries cannot be shifted. Create the file with mode `0600` before SQLite opens it. Do not change the mode of a directory that already exists.
- [ ] **Step 4:** `cargo test store` passes.
- [ ] **Step 5:** Commit `Add hash-chained SQLite event log`.

### Task 3: Artifact store

**Files:** Create `src/artifacts.rs`. Modify `src/lib.rs`.

**Interfaces:**
- Consumes: `protocol::ArtifactRef`.
- Produces:

```rust
pub const MAX_ARTIFACT_BYTES: usize = 1_048_576;
pub struct ArtifactStore { /* root: PathBuf */ }
impl ArtifactStore {
    pub fn new(root: PathBuf) -> Self;
    pub fn put(&self, project: &str, body: &str) -> Result<ArtifactRef>;
    pub fn get(&self, project: &str, artifact: &ArtifactRef) -> Result<String>;
}
```

- [ ] **Step 1: Write failing tests:** `put_then_get_round_trips`; `same_body_same_hash`; `oversized_body_rejected` (`MAX_ARTIFACT_BYTES + 1` bytes, no file left); `tampered_file_rejected` (overwrite, `get` errors); `other_project_cannot_read` (`get` with project B errors); `files_are_private` (`0600`, directories `0700`); `non_uuid_project_rejected` (`put("../x", ..)` errors, nothing created).
- [ ] **Step 2:** `cargo test artifacts` fails.
- [ ] **Step 3:** Implement: temporary file, `sync_all`, rename to `<root>/<project>/<sha256 hex>`.
- [ ] **Step 4:** `cargo test artifacts` passes.
- [ ] **Step 5:** Commit `Add content-addressed artifact store`.

Also update the module table in the spec: `artifacts` depends on `protocol` for `ArtifactRef`.

### Task 4: Provider adapters

**Files:** Create `src/adapters.rs`. Modify `src/lib.rs`.

**Interfaces (Produces):**

```rust
pub struct Capabilities { pub max_output_bytes: usize }
pub struct Request { pub prompt: String }
pub enum ProviderError { Failed(String), Timeout, Cancelled }
#[derive(Clone, Default)] pub struct CancelToken(Arc<AtomicBool>);  // cancel(), is_cancelled()
pub trait Provider: Send + Sync {
    fn capabilities(&self) -> Capabilities;
    fn run(&self, request: &Request, timeout: Duration, cancel: &CancelToken)
        -> Result<String, ProviderError>;
}
pub enum FakeBehavior { Succeed, Fail, FailTimes(u32), Hang, Oversized }
pub struct FakeProvider;  // new(variant: u8, behavior: FakeBehavior)
```

- [ ] **Step 1: Write failing tests:** `success_is_deterministic` (same request, same output); `output_depends_on_prompt`; `fail_times_recovers` (`FailTimes(2)`: two `Failed`, then `Ok`); `hang_times_out` (10 ms timeout gives `Timeout`); `hang_honours_cancel` (cancel from another thread gives `Cancelled`); `oversized_exceeds_limit` (`output.len() > max_output_bytes`).
- [ ] **Step 2:** `cargo test adapters` fails.
- [ ] **Step 3:** Implement. Output is `"Fake output, variant {n}. Reference: {first 12 hex of sha256(prompt)}"`; it never contains an agent name or an alias.
- [ ] **Step 4:** `cargo test adapters` passes.
- [ ] **Step 5:** Commit `Add provider trait and deterministic fake adapter`.

### Task 5: Coordinator and manual CLI flow

**Files:** Create `src/coordinator.rs`, `tests/cli.rs`. Rewrite `src/lib.rs` (module declarations only, `Council` removed). Modify `src/main.rs`, `prompts/review.md`.

**Interfaces:**
- Consumes: Tasks 1 to 3.
- Produces:

```rust
pub struct Coordinator { /* store, artifacts, db path */ }
impl Coordinator {
    pub fn open(db: &Path) -> Result<Self>;
    pub fn init(&self, question: &str, fake: bool) -> Result<String>;
    pub fn question(&self, project: &str) -> Result<String>;
    pub fn submit(&self, project: &str, agent: &str, body: &str) -> Result<()>;
    pub fn review_packet(&self, project: &str, reviewer: &str) -> Result<String>;
    pub fn review(&self, project: &str, reviewer: &str, alias: &str, body: &str) -> Result<()>;
    pub fn synthesis_packet(&self, project: &str) -> Result<String>;
    pub fn counts(&self, project: &str) -> Result<(usize, usize)>;
    pub fn cancel(&self, project: &str) -> Result<()>;
    pub fn verify(&self, project: &str) -> Result<()>;
}
```

Artifacts live in `<db parent>/artifacts`. Manual actions use actor `director`.

- [ ] **Step 1: Write failing tests.** Move both existing tests from `src/lib.rs`, adapted to a temporary directory, keeping their assertions. Add:

| Test | Assertion |
|------|-----------|
| `packets_never_name_agents` | neutral bodies; neither packet contains any of `AGENTS` |
| `review_mentioning_other_alias_rejected` | error; own target's alias is accepted |
| `empty_input_rejected` | blank question, draft and review error |
| `state_survives_reopen` | reopen mid-round and finish it |
| `verify_detects_missing_artifact` | delete a file, `verify` errors |
| `non_uuid_project_is_unknown` | every method with `"../x"` errors "Unknown project" |
| `tests/cli.rs::full_manual_round` | existing commands work end to end; `cancel` then `submit` fails; `verify` succeeds |
| `tests/cli.rs::bad_input_files` | a 1 MiB + 1 file and a non-UTF-8 file fail; `status` shows `Drafts: 0/3` |

- [ ] **Step 2:** `cargo test` fails.
- [ ] **Step 3:** Implement. Reviews in the synthesis packet stay ordered by body. The CLI reads input files through `Read::take(MAX_ARTIFACT_BYTES + 1)`. Add `init --fake`, `cancel <project>`, `verify <project>`. Append to `prompts/review.md`: "Do not mention any draft alias other than the one the review is about."
- [ ] **Step 4:** `cargo test` passes.
- [ ] **Step 5:** Commit `Move the coordinator onto the event log`.

### Task 6: Fake run and documentation

**Files:** Modify `src/coordinator.rs`, `src/main.rs`, `tests/cli.rs`, `README.md`, `PROJECT.md`, `docs/ARCHITECTURE.md`, `site/index.html`.

**Interfaces:**
- Consumes: `Provider`, `FakeProvider`, `Coordinator`.
- Produces:

```rust
pub struct RunReport { pub succeeded: usize, pub failed: usize }
impl Coordinator {
    pub fn run(&self, project: &str, providers: &BTreeMap<String, Box<dyn Provider>>,
        timeout: Duration) -> Result<RunReport>;
}
```

CLI: `run <project>` with three `FakeProvider`s (variants 1 to 3) and a 30 s timeout.

- [ ] **Step 1: Write failing tests**

| Test | Assertion |
|------|-----------|
| `run_completes_fake_project` | counts `(3, 6)`; a second `run` reports 0 succeeded and appends no event |
| `run_refuses_real_project` | error for a project created without `--fake` |
| `interrupted_job_is_retried` | pre-append `JobStarted`; `run` records `Interrupted`, then succeeds |
| `three_failures_exhaust_slot` | `Fail`: three attempts, then manual `submit` fills the slot |
| `timeout_and_oversized_are_recorded` | reasons `Timeout` and `Oversized` in the log |
| `review_jobs_see_one_anonymous_draft` | a recording provider's review prompt holds one alias and no agent name |
| `cancel_interrupts_running_job` | `Hang`, `cancel` from a second `Coordinator` in a thread: `run` returns, log ends with `JobCancelled` |
| `manual_submit_during_run` | provider submits the same slot before returning: one draft, job `JobFailed` |
| `concurrent_run_refused` | hold the lock: error "another run is active" |

- [ ] **Step 2:** `cargo test` fails.
- [ ] **Step 3:** Implement. Lock `<db>.lock` with `std::fs::File::try_lock`. Jobs run one at a time, each in a scoped thread, while the caller polls the log every 50 ms and triggers the `CancelToken` on `ProjectCancelled`. A review job's prompt is the question, `prompts/review.md` and the single target draft. Success appends the submission events and `JobSucceeded` in one `execute`. Actor is `coordinator`.
- [ ] **Step 4:** `cargo test` passes.
- [ ] **Step 5:** Update README (status, new commands, limits of the hash chain), PROJECT.md (verified criteria only), ARCHITECTURE.md (modules as built) and the site's status paragraph.
- [ ] **Step 6:** Run the three required reviews (bugs, security, ISO 27001), fix critical and high findings.
- [ ] **Step 7:** Commit `Run the protocol with fake providers`, push, confirm CI and Pages are green.
