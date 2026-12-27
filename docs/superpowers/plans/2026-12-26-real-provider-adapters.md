# Real Provider Adapters Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `run` drives a real project with Claude Code, Codex and Antigravity, each confined by Landlock.

**Architecture:** `adapters` splits into the provider trait, the fake, a sandboxed process runner and one CLI definition per agent. The coordinator stays the only reader of the log and artifacts.

**Tech Stack:** Rust 1.89+, `landlock` 0.4, `libc` 0.2 (both Linux-only), existing dependencies.

**Spec:** `docs/superpowers/specs/2026-12-26-real-provider-adapters-design.md`

## Global Constraints

- Everything in the repository is in English.
- New dependencies: `landlock` and `libc` under `cfg(target_os = "linux")`, plus `hyper`, `hyper-util`, `http-body-util` and `tokio` for the proxy, with minimal features. Other platforms build and run fake projects.
- Automated tests never call a model. Real calls happen only in Task 2, announced to the owner before each round, at most 15 in total.
- Never pass `--dangerously-skip-permissions` or `--dangerously-bypass-approvals-and-sandbox`. Never run a CLI through a shell.
- Child environment: only `HOME`, `PATH`, `USER`, `LANG`, `TERM`, plus `HTTP_PROXY`, `HTTPS_PROXY` and lowercase forms set to the job proxy. Never `NO_PROXY`.
- Default job timeout 600 s. Output limit `MAX_ARTIFACT_BYTES`.
- No standard error or prompt text in any event.
- Work on branch `feature/real-provider-adapters`, deliver by PR. Signed commits, no AI attribution.
- `cargo fmt --check`, `cargo test --locked`, `cargo clippy --locked --all-targets -- -D warnings` pass before every commit.

**Task order:** 1, 3, 7, 8, 2, 4, 5, 6. Tasks 7 and 8 were added after the Task 1 review changed the isolation design.

## Review Focus

1. A CLI that leaves a grandchild holding stdout: `run` still returns at the timeout (Task 1).
2. The owner presses Ctrl-C during `run`: no child keeps running (Task 1).
3. A CLI that is missing or logged out: named in the output, no `JobStarted` for it (Task 5).
4. A login that expires mid-run: recorded as exit code only, other agents continue (Task 5).
5. A log written by the previous version (`JobStarted` without provider) still loads (Task 3).

---

### Task 1: Sandboxed process runner

**Files:** Create `src/adapters/{mod.rs,fake.rs,sandbox.rs,process.rs}` (move `src/adapters.rs`), `tests/sandbox.rs`. Modify `Cargo.toml`.

**Interfaces (Produces):**

```rust
// sandbox.rs
pub struct Sandbox { pub read: Vec<PathBuf>, pub write: Vec<PathBuf> }
pub fn supported() -> anyhow::Result<()>;
pub fn confine(command: &mut std::process::Command, sandbox: &Sandbox) -> anyhow::Result<()>;
// process.rs
pub struct Spawn { pub program: PathBuf, pub args: Vec<String>, pub stdin: String,
    pub scratch: PathBuf, pub sandbox: Sandbox }
pub fn execute(spawn: &Spawn, timeout: Duration, cancel: &CancelToken)
    -> Result<String, ProviderError>;
```

`scratch` is the working directory and `TMPDIR`, and is always writable.

- [ ] **Step 1: Write failing tests** with `/bin/sh -c` stubs.

| Test | Assertion |
|------|-----------|
| `prompt_arrives_on_stdin` | stub `cat` returns the prompt |
| `environment_is_filtered` | with `ANTHROPIC_API_KEY=x` set, `env` output lacks it and has `HOME` |
| `decoy_outside_sandbox_is_unreadable` | `cat <decoy>` fails; same file listed in `read` succeeds |
| `write_outside_scratch_fails` | `echo x > <dir>/f` leaves no file |
| `timeout_kills_the_group` | `sleep 30 & wait` with 200 ms returns `Timeout` within 2 s, grandchild gone |
| `cancel_kills_the_group` | returns `Cancelled` |
| `child_dies_with_parent` | kill a helper process running `execute`; its child is gone |
| `oversized_output_is_rejected` | more than the limit returns `Failed("output too large")` |
| `failure_reports_exit_code_only` | stub writes a secret to stderr and exits 3: `Failed("exit code 3")` |
| `non_utf8_output_is_rejected` | `Failed("output is not UTF-8")` |

Sandbox tests print "skipped: Landlock unavailable" and return when `supported()` errs.

- [ ] **Step 2:** `cargo test --test sandbox` fails to compile.
- [ ] **Step 3:** Implement. Build the Landlock ruleset in the parent with `CompatLevel::HardRequirement`, call `restrict_self` in `pre_exec`; set `PR_SET_PDEATHSIG` there too. Use `process_group(0)` and `libc::kill(-pid, SIGKILL)`. Drain stdout and stderr on separate threads and stop waiting for them once the group is killed.
- [ ] **Step 4:** tests pass.
- [ ] **Step 5:** Commit `Add Landlock-confined process runner`.

### Task 7: Job proxy

**Files:** Create `src/adapters/proxy.rs`. Modify `src/adapters/mod.rs`.

**Interfaces (Produces):**

```rust
pub enum Hosts { AnyPublic, Only(Vec<String>) }
pub struct Proxy;
impl Proxy {
    pub fn start(hosts: Hosts) -> std::io::Result<Proxy>;
    pub fn port(&self) -> u16;            // bound on 127.0.0.1
    pub fn refused(&self) -> Vec<String>; // "host:port" refused so far
    pub fn contacted(&self) -> Vec<String>;
}   // Drop stops the listener and open tunnels
```

`Only` entries match the host exactly, ignoring case and a trailing dot.

- [ ] **Step 1: Write failing tests.** A test-only constructor injects the name resolver, the port and the upstream connector so no test needs the internet.

| Test | Assertion |
|------|-----------|
| `tunnels_an_allowed_host` | 200, bytes flow both ways |
| `refuses_other_ports` | CONNECT to 80 gets 403 |
| `refuses_unlisted_host` | with `Only`, 403 and listed in `refused()` |
| `refuses_non_public_addresses` | 127/8, 10/8, 172.16/12, 192.168/16, 169.254/16, 100.64/10, 0/8, multicast, `::1`, `fc00::/7`, `fe80::/10` and IPv4-mapped forms of these |
| `refuses_name_resolving_to_private_address` | and also when only one of several addresses is private |
| `refuses_non_connect_requests` | GET gets 405 |
| `refuses_oversized_request` | headers over 8 KiB are dropped |
| `drop_closes_tunnels` | |

- [ ] **Step 2:** tests fail.
- [ ] **Step 3:** Implement with `hyper` 1.x (HTTP/1 server with upgrades) on a `tokio` current-thread runtime owned by a background thread, so the public API stays synchronous. Do not write HTTP parsing by hand. Connect to the checked `SocketAddr`, never resolve twice. Cap concurrent connections at 64 and give the request line and headers a 10 s timeout.
- [ ] **Step 4:** tests pass.
- [ ] **Step 5:** Commit `Add filtering job proxy`.

### Task 8: Tighten the sandbox

**Files:** Modify `src/adapters/{sandbox.rs,seccomp.rs,process.rs}`, `tests/sandbox.rs`.

**Interfaces (Produces):**

```rust
pub struct Sandbox { pub read: Vec<PathBuf>, pub write: Vec<PathBuf>,
    pub execute: Vec<PathBuf>, pub port: Option<u16> }
```

`port: Some(p)` allows TCP connect to `p` only and sets the proxy variables to `http://127.0.0.1:p`; `None` allows no TCP. Read and write paths are not executable.

- [ ] **Step 1: Write failing tests**, one per row, each with an unconfined positive control where the host allows it: connect to another local TCP port; bind and listen; UDP send; TCP Fast Open (`MSG_FASTOPEN`); MPTCP; netlink and vsock sockets; signal to a process outside the child's group; `prlimit` and priority change on another process; SysV shared memory; POSIX message queue; `keyctl`; `chmod`, `setxattr` and `utime` on an unlisted file; `setsid` and `setpgid`; executing a binary not listed; executing a file written to scratch; `unshare`; new file mode is 0600; a thread and a child process still start; connect to the allowed port succeeds.
- [ ] **Step 2:** tests fail.
- [ ] **Step 3:** Implement. Landlock ABI V4 as a hard requirement, handling `ConnectTcp` and `BindTcp`. seccomp keeps the existing arch and x32 kill, then: `socket` only `AF_INET`/`AF_INET6` + `SOCK_STREAM` + protocol 0 or TCP; `sendto`/`sendmsg`/`sendmmsg` reject `MSG_FASTOPEN`; deny with `EPERM` io_uring, ptrace, `process_vm_*`, `pidfd_open`/`getfd`/`send_signal`, kcmp, SysV IPC, `mq_*`, `keyctl`/`add_key`/`request_key`, bpf, `perf_event_open`, userfaultfd, `unshare`, `setns`, mount calls, `setsid`, `setpgid`, `tkill`, `rt_*sigqueueinfo`, `setpriority`, `ioprio_set`, scheduler setters, path `chmod` (including `fchmodat2`), `chown`, xattr and `utime` calls (allow `fchmod`); `kill` only 0, own pid or own group; `tgkill`, `prlimit64`, `sched_setaffinity` own pid only (the last two also 0); deny `F_SETOWN`, `F_SETOWN_EX`, `FIOSETOWN`, `SIOCSPGRP`, `TIOCSTI`, `TIOCLINUX`; `clone` with namespace flags denied and `clone3` returns `ENOSYS`. `umask(077)` in `pre_exec`. Group the rules so the filter stays readable and table-driven.
- [ ] **Step 4:** all tests pass, including the earlier sandbox tests (adjust those the new rules change, such as TCP staying open).
- [ ] **Step 5:** Commit `Restrict network, syscalls and execution in the sandbox`.

### Task 2: Verification spike (real calls)

**Files:** Create `src/adapters/cli.rs`, `tests/spike.rs`. Modify the spec.

**Interfaces (Produces):**

```rust
pub struct CliSpec {
    pub agent: &'static str,
    pub binary: &'static str,                 // "claude", "codex", "agy"
    pub verified_version: &'static str,
    pub draft_args: &'static [&'static str],
    pub review_args: &'static [&'static str],
    pub hosts: &'static [&'static str],       // provider hosts allowed in reviews
}
impl CliSpec { pub fn sandbox(&self, home: &Path, binary: &Path) -> Sandbox; }
pub const SPECS: [CliSpec; 3];
```

Tests are `#[ignore]` and also require `OC_SPIKE=1`, so no ordinary command can spend quota.

- [ ] **Step 1:** Read each CLI's help and official docs; write `SPECS` from the spec's starting flags and the smallest path list that could work.
- [ ] **Step 2:** For each CLI, without model calls, run its version and login-status commands inside the sandbox. Widen `read` paths one at a time until they work. Record why each path is needed.
- [ ] **Step 3:** Tell the owner the command and the number of calls, then run `OC_SPIKE=1 cargo test --test spike <agent> -- --ignored --nocapture`. Checks: an answer comes back; asked to read a decoy, the answer lacks its content; asked to write a file and run a command, nothing appears; a second call still works; in review mode, a request to fetch a unique URL is refused or reported.
- [ ] **Step 3b:** Each call runs through a proxy. Record `contacted()` to fill `hosts`; do not allow `*.googleapis.com` as a whole. Also check that the CLI uses the proxy, that login refresh works, and that no denied system call or path is needed; widen one rule at a time and report it.
- [ ] **Step 4:** Update the spec's tool table and `SPECS` with what passed. A CLI that failed is marked disabled with the reason. Report to the owner before continuing.
- [ ] **Step 5:** Commit `Verify agent CLIs inside the sandbox`.

### Task 3: Protocol hardening

**Files:** Modify `src/protocol.rs`, `src/coordinator.rs`.

**Interfaces (Produces):**

```rust
pub struct ProviderInfo { pub name: String, pub version: String }
Event::JobStarted { job: JobKey, #[serde(default)] provider: Option<ProviderInfo> }
Command::StartJob(JobKey, Option<ProviderInfo>)
```

- [ ] **Step 1: Write failing tests:** `start_job_needs_open_slot` (filled slot errors); `review_job_needs_draft_barrier`; `self_review_job_rejected`; `old_job_started_still_loads` (JSON without `provider` deserialises); `control_characters_are_removed` (`"a\x1b]0;t\x07b\n\tc\u{202e}"` is stored as `"a]0;tb\n\tc"`, for submit, review and generated output).
- [ ] **Step 2:** tests fail.
- [ ] **Step 3:** Implement. Remove `char::is_control` except `\n` and `\t`, plus the bidi override and isolate characters U+202A to U+202E and U+2066 to U+2069.
- [ ] **Step 4:** tests pass, including the earlier ones.
- [ ] **Step 5:** Commit `Validate jobs in the protocol and strip control characters`.

### Task 4: CLI providers and doctor

**Files:** Modify `src/adapters/{mod.rs,cli.rs,fake.rs}`, `src/main.rs`, `tests/cli.rs`.

**Interfaces:**
- Consumes: `process::execute`, `SPECS`, `ProviderInfo`.
- Produces:

```rust
pub struct Request { pub prompt: String, pub phase: Phase }
trait Provider { /* existing */ fn info(&self) -> ProviderInfo; fn is_fake(&self) -> bool; }
pub struct Diagnosis { pub agent: &'static str, pub binary: Option<PathBuf>,
    pub version: Option<String>, pub verified_version: &'static str,
    pub subscription_login: bool, pub problem: Option<String> }
pub fn diagnose(spec: &CliSpec, env_path: &OsStr, home: &Path) -> Diagnosis;
pub fn provider(spec: &CliSpec, diagnosis: &Diagnosis, allow_unverified: bool)
    -> Result<Box<dyn Provider>, String>;
```

- [ ] **Step 1: Write failing tests** with a stub executable per CLI in a temporary `PATH`: `missing_binary_is_reported`; `api_key_login_disables`; `unknown_login_disables`; `unverified_version_disables_unless_allowed`; `draft_and_review_use_their_args`; `doctor_lists_all_three` (CLI test).
- [ ] **Step 2:** tests fail.
- [ ] **Step 3:** Implement. Login type comes from each CLI's status command as verified in Task 2. Each call gets a fresh private scratch directory, removed afterwards. Add the `doctor` command.
- [ ] **Step 4:** tests pass.
- [ ] **Step 5:** Commit `Add sandboxed CLI providers and doctor`.

### Task 5: Real runs

**Files:** Modify `src/coordinator.rs`, `src/main.rs`, `tests/cli.rs`.

**Interfaces:**

```rust
pub struct RunOptions { pub timeout: Duration, pub attempts_per_run: u32 }
pub struct RunReport { pub succeeded: usize, pub failed: usize, pub complete: bool,
    pub missing: Vec<String> }
impl Coordinator {
    pub fn pending_calls(&self, project: &str) -> Result<usize>;
    pub fn run(&self, project: &str, providers: &BTreeMap<String, Box<dyn Provider>>,
        options: RunOptions) -> Result<RunReport>;
}
```

- [ ] **Step 1: Write failing tests**

| Test | Assertion |
|------|-----------|
| `real_project_rejects_fake_provider` | and a fake project rejects a real one; no event appended |
| `real_job_gets_one_attempt_per_run` | failing provider: one `JobStarted` per slot per run, three after three runs |
| `missing_provider_stops_at_barrier` | two providers: two drafts, `missing` names the third, no review job |
| `one_failing_agent_does_not_stop_the_others` | |
| `pending_calls_counts_open_slots` | 9 on a new project, 8 after one manual submit |
| `tests/cli.rs::real_run_needs_confirmation` | without `--confirm-model-calls`: error naming the number of calls, nothing appended |

Stubs on a temporary `PATH` stand in for the CLIs.

- [ ] **Step 2:** tests fail.
- [ ] **Step 3:** Implement. `run <project> [--confirm-model-calls] [--timeout <secs>] [--allow-unverified-version]`. Real runs use one attempt per run, fake runs keep three. `JobStarted` records `info()`.
- [ ] **Step 4:** tests pass.
- [ ] **Step 5:** Commit `Run real projects with confined providers`.

### Task 6: Documentation, review and PR

**Files:** `README.md`, `docs/{ARCHITECTURE,SECURITY}.md`, `PROJECT.md`, `site/index.html`.

- [ ] **Step 1:** Document `doctor`, real runs, what the sandbox does not cover (network, Unix sockets, the CLI's own token) and which CLIs passed.
- [ ] **Step 2:** Run the three required reviews (bugs, security, ISO 27001); fix critical and high findings.
- [ ] **Step 3:** Commit, push the branch, open the PR, wait for CI.
