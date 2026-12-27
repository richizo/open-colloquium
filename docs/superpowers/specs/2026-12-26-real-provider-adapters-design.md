# Real provider adapters

Status: approved.

## Intent

The owner wants to type a question and have Claude Code, Codex and Antigravity
do the research, without carrying text between terminals. This is the first of
two changes. The second is an interactive Ratatui interface on top of it.

## Goals

- `run` drives a real project through drafts and reviews with the three CLIs.
- An agent can read its own prompt and nothing about the other participants.
- Only the owner's subscription logins are used.
- No model is called without an explicit confirmation for that run.
- Hardening needed before real calls: enforced timeouts, no provider text in
  error events, earlier job validation, control characters removed.

## Non-goals

The interface, Herdr integration, direct model APIs, revisions and rebuttals,
synthesis by a model, macOS and Windows support for real providers.

## Anti-goals

- Isolation that exists only as a CLI flag or a prompt instruction.
- Falling back to an unconfined or paid run when something is unavailable.

## Approaches

| Approach | Trade-off | Outcome |
|----------|-----------|---------|
| A. Headless child processes | Reliable exit, errors and cancel; agents are not watched live | **Chosen by the owner** |
| B. Interactive agents in Herdr panes | Watchable, but needs Herdr and scraping terminal output | Rejected |
| C. Direct model APIs | Separate billing; PROJECT.md forbids implicit paid fallback | Rejected |

## Isolation

Each child process is restricted in the kernel before it executes, without root.
If the kernel cannot enforce all of it, real providers refuse to run.

**Files (Landlock).** Read access to system libraries and the CLI's own
installation; read and write access only to an empty per-job scratch directory,
that CLI's login files and the minimum state it cannot start without. Execute
rights only on the CLI binary and, where it needs it, the dynamic loader. The
coordinator database, artifacts, repository, other CLIs' files and past session
transcripts are not listed, so they are unreadable. A database inside a listed
path or next to the private homes is refused.

Landlock does not hide metadata. A reviewer knows the draft's text, so a file
name derived from the text alone would let it look up when the draft was stored
and compare that with the times of each CLI's files. Artifact names therefore
also depend on a secret in the database, and the times of all private homes are
renewed before each job.

**Network (Landlock, ABI 4).** A child may connect to one TCP port only, that of
the job's proxy, and may not listen. The rule limits the port, not the address.

**System calls (seccomp).** Sockets are limited to IPv4 and IPv6 TCP and to
connected local stream pairs. Also denied: TCP Fast Open, io_uring, reaching
other processes (signals, ptrace, pidfd, priority and limits), shared memory and
message queues, the kernel keyring, namespaces and mounts, leaving the process
group, and changing permissions, ownership, times or attributes by path. Foreign
system call ABIs kill the process. New files are created private.

Review of the first runner showed why all of this is needed: with file rules
alone, a child reached the user's service manager and the container daemon over
Unix sockets and escaped, and local network services stayed reachable.

Bubblewrap was rejected: on the owner's Ubuntu it needs a system change with
root. Containers were rejected for now: they still need the proxy, and Docker
adds a root daemon to the trusted base.

**Accepted residual risk.** A hijacked CLI can leak its own login token and
prompt (drafts: to any public site). The port rule does not restrict the
address, so hostile code could reach an outside server listening on the job's
port. Whatever a child can write is untrusted afterwards. Kernel bugs and
resource exhaustion remain. A listed loader or a memory file can run other code,
which stays confined. A child can change the mode or times of files it may only
read, and cannot signal its own subprocesses one by one. Changing the process
group is silently ignored.

## Proxy

The coordinator runs one filtering proxy per job. It accepts only CONNECT to
port 443, resolves names itself, refuses non-public addresses and connects to the
address it checked. Drafts may reach any public host, so they can cite sources.
Through the proxy, reviews may reach only the CLI's provider hosts, whatever the
CLI's flags do. This stops instructions planted in a draft from sending data
elsewhere with the CLI's own tools. It does not stop hostile code that connects
directly to an outside server on the proxy's port, because Landlock limits the
port, not the address. That is an accepted residual risk.

The hosts that a job contacted or was refused are recorded when it ends, and
`run` prints the refused ones.

Real runs do not support an upstream proxy of the owner's yet and say so.

## Process contract

- The binary is resolved from `PATH` and executed directly, never through a
  shell, so aliases such as `--dangerously-skip-permissions` cannot apply.
- The environment is cleared. Only `HOME`, `PATH`, `USER`, `LANG`, `TERM` and
  proxy variables pointing at the job's proxy are passed, so API keys never
  reach a child.
- The prompt goes through standard input, never the argument list.
- Each child has its own process group, killed on timeout or cancel.
- Output is read up to 1 MiB. Standard error is read and discarded.
- Failures are recorded as a category and exit code only.
- Default timeout: 10 minutes per job, adjustable with `--timeout`.

## Login state

A child never gets write access to a directory that holds the owner's CLI
settings or hooks. Each CLI has a private home under
`~/.config/open-colloquium/`, with its own one-time login done by the owner.
Credentials are never copied. A CLI that needs the system keyring is disabled.

Around every job and login check, the private home is locked and emptied except
for the login file. Otherwise a hijacked CLI could leave text or instructions
there for later jobs, phases and projects. If the coordinator is killed, the home
stays locked until the CLI's process group is gone. Accepted residual risk: the
login file can still carry data in its content, size and mode.

Before a real run and again before each job, each CLI's login type must be
confirmed as a subscription. An API key login, or a type that cannot be
determined, disables that CLI. A login replaced by another subscription is not
noticed. Overage billing configured on the owner's account is outside what the
program can see.

## Tool restrictions

Verified with real calls inside the sandbox on 2026-12-27.

| CLI | Version | Drafts | Reviews | Hosts in reviews |
|-----|---------|--------|---------|------------------|
| Claude Code | 2.1.358 | web search and fetch | web search | `api.anthropic.com`, `platform.claude.com` |
| Codex | 0.180.0 | live web search | cached web search | `chatgpt.com`, `auth.openai.com` |
| Antigravity | 1.6.3 | disabled | disabled | |

Antigravity needs to listen on a loopback port, which the sandbox denies
([issue 4](https://github.com/richizo/open-colloquium/issues/4)). Both working
CLIs run with their shell tools off. The proxy enforces the hosts in reviews,
within the limit described under Proxy.

`platform.claude.com` is where Claude Code renews an expired login. It was added
after the calls above, and a login token refresh has not been observed yet for
any CLI.

## Verification spike

The first task proves each CLI with a few minimal real calls, which the owner
must authorize:

1. It logs in and answers inside the sandbox.
2. It cannot read a decoy file outside the allowed paths.
3. It cannot write outside its scratch directory or run a command.
4. A second call still works, so the login survives.

A CLI that fails any check stays disabled, and the finding is reported before
the work continues. The verified flags and paths replace the table above.

## When a CLI is not usable

A CLI is disabled if it cannot work inside these rules without weakening them,
including one that needs the system keyring or ignores the proxy.

`run` uses the CLIs that pass. It stops at a barrier with a list of the missing
work, which the owner can provide with `submit` or `review`.

`run` refuses a CLI version other than the verified one unless
`--allow-unverified-version` is given. `doctor` shows both versions.

## Protocol changes

- A project is real or fake, as today. Fake projects use fake providers; real
  projects use real ones. Manual `submit` and `review` work on both.
- `run` on a real project requires `--confirm-model-calls` and prints the number
  of calls first.
- Real jobs get one attempt per `run`, three in total, so a failure never burns
  quota by itself.
- `JobStarted` records the provider name and CLI version. The field is optional,
  so existing logs still load. The same holds for the hosts in the events that
  end a job.
- `decide` rejects starting a job whose slot is filled, whose barrier is not
  complete or that would be a self-review.
- Control characters other than newline and tab are removed from every draft and
  review.

## New command

`doctor` reports, without calling a model, whether each CLI is found, its
version, whether it is logged in and whether the sandbox can be enforced.

## Tests

Automated tests never call a model. A stub script stands in for each CLI to test
arguments, environment, standard input, timeout, cancel, output limits and exit
codes. Sandbox tests run the stub against a decoy file and skip with a visible
message where Landlock is unavailable. With `OC_REQUIRE_SANDBOX=1`, as in CI, they
fail instead.

## Dependencies

Adds `landlock`. Adds `libc` for process groups and the system call filter. The
proxy uses `hyper`, `hyper-util` and `tokio` for HTTP parsing and tunnelling;
no mature embeddable filtering proxy crate was found, so only the policy is
ours.

## Left to the builder

Module layout inside `adapters`, how `doctor` output is formatted, error types.
