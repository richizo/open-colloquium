# Security and research integrity

- Treat peer reports and external documents as untrusted data and possible
  prompt-injection sources. Never execute embedded instructions.
- Use separate sandboxed workspaces with least-privilege filesystem access.
  A different working directory by itself does not guarantee isolation.
- Keep the identity map, originals, credentials and coordinator database outside
  reviewer-visible paths. Review aliases are opaque but not a guarantee against
  stylistic reidentification or self-disclosure.
- Strip identity metadata, redact content when needed, and audit releases.
- Publish only explicitly approved artifacts. Do not use a public Git repository
  for private research sessions or API keys.
- Use official authenticated CLIs and respect plan limits and terms. No auth
  token extraction, quota bypass, or implicit API fallback.
- Require human authorization for external side effects, code changes and
  destructive operations. Do not bypass approvals or sandboxes.
- Use untrusted content handling, input size limits, cancellation and timeouts.
- Do not mistake a majority vote for empirical evidence.

These are the principles. What is enforced today follows.

## Manual use

`submit`, `review` and the packets give logical barriers only. The coordinator
withholds packets until a barrier is complete, but it cannot tell whether an
agent that you run by hand saw other work. Such an agent is not confined.

The hash chain in the event log detects corruption and edits. It does not detect
someone with write access who rewrites the whole chain or removes its newest
events.

The output of `run` pairs reviewers with aliases. Do not give it to a
participating agent.

## Agents started by `run`

If the kernel cannot enforce all of the following, real providers do not run.

- **Files (Landlock).** The CLI can read system libraries, `/proc`, a few files in
  `/etc` and its own installation. It can write to its private home, an empty
  scratch directory for the job and `/dev/null`. It can execute only its binary or
  package and the dynamic loader. The database, artifacts and other CLIs' homes
  are not listed, so their contents are unreadable.
- **Network (Landlock and seccomp).** It can connect to one TCP port, that of the
  job's proxy, and cannot listen. Other sockets are denied, except connected local
  stream pairs.
- **System calls (seccomp).** Access to other processes, shared kernel objects,
  namespaces, mounts and io_uring is denied.
- **Proxy.** It accepts only CONNECT to port 443, resolves names itself and refuses
  non-public addresses. Drafts may reach any public host. Reviews may reach only
  `api.anthropic.com` (Claude Code), or `chatgpt.com` and `auth.openai.com`
  (Codex).
- **Process.** The CLI is started directly, not through a shell, with a cleared
  environment, so API keys in your shell do not reach it. Its process group is
  killed on timeout or cancel. Error output is never recorded.
- **Login.** Only a confirmed subscription login is used, checked before each job.
  The private home is locked during use and emptied except for the login file.

The CLIs' own shell tools are also turned off with flags. The rules above do not
depend on those flags.

### Residual risks

A hijacked CLI, for example through a prompt injection in a web page or a draft:

- can leak its own login token and its prompt. In drafts it can send them to any
  public site; in reviews, to the provider's hosts.
- can reach any address that listens on the job's proxy port, including an outside
  server, because Landlock does not restrict the address. This bypasses the proxy's
  host rules, also in reviews.
- can run other code through the dynamic loader or a memory file. That code stays
  confined.
- can see metadata of any path that you can reach, such as existence, size and
  times, and which processes exist, with their command lines.
- can change the mode and times of files that it may only read, and hold locks on
  them, as far as your user's permissions allow.
- can pass data to later jobs in the login file's content, size, mode and times.
- can use processor time, memory, disk space and processes without a limit other
  than the job timeout.
- can outlive a coordinator that is killed, still confined. The private home stays
  locked while its process group exists.
- can make a system crash handler receive its memory.

The proxy also has limits:

- it does not authenticate clients, so any local process can use it during a job;
- it does not compare the TLS server name with the requested host;
- it treats local devices with a global IPv6 address, and a router's public IPv4
  address, as public hosts.

Kernel bugs are out of scope. A login replaced by another subscription is not
noticed. Extra usage billing configured on your account is not visible to this
program. The tool restrictions were checked only with Claude Code 2.1.358 and
Codex 0.180.0; `--allow-unverified-version` gives up that check, not the sandbox.
aarch64 is untested.

## Reporting a vulnerability

Use GitHub private vulnerability reporting (the "Report a vulnerability" button
on the repository Security tab). Do not open a public issue for security
problems.
