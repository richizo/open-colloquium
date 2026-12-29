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

## Terminal interface

The owner is not blind. The status and the log never put an alias next to an agent
name, but the review packets, the `/review` screens and the synthesis packet let
the owner work out authorship. Nothing on screen reaches an agent unless someone
copies it there: do not paste it into a participating agent, except the research
prompt or that agent's own review packet.

Anything else that can read the terminal, such as a multiplexer's pane output or
scrollback, can read these texts too. An agent run by hand with such access is not
kept blind.

Saved documents go to `runs/` under the current directory, readable by your user
only, and their sizes can reveal authors. Before a run the interface asks to delete
those saved in the same session. It does not track them after you quit: delete
them yourself before a later run.

While a run or a CLI check is active, the interface refuses to save, to verify and
to show review or synthesis packets, because an agent can watch the names, sizes
and times of the files involved. It cannot stop a second instance: do not start
another `open-colloquium`, with or without a subcommand, on the same database
during a run.

Copying uses the OSC 52 escape, which the terminal or multiplexer may block.
Copied text stays in the clipboard until you replace it.

The restrictions below also apply to runs started from the interface.

## Agents started by `run`

If the kernel cannot enforce all of the following, real providers do not run.

- **Files (Landlock).** The CLI can read system libraries, `/proc`, a few files in
  `/etc` and its own installation. It can write to its private home, an empty
  scratch directory for the job and `/dev/null`. It can execute only its binary or
  package and the dynamic loader. The database, artifacts and other CLIs' homes
  are not listed, so their contents are unreadable. A database inside a listed
  path or next to the private homes is refused, and a private home that holds a
  SQLite database is not emptied unless a CLI started by this program left it.
- **File names and times.** Landlock does not hide metadata. Artifact names depend
  on a secret in the database, so a reviewer cannot find a draft's file, and its
  time, from the draft's text. Before each job the times of all private homes,
  their lock files and logins are renewed, so they do not show which CLI worked
  when. A project whose files cannot be renamed can be read but not run.
- **Network (Landlock and seccomp).** It can connect to one TCP port, that of the
  job's proxy, and cannot listen. Other sockets are denied, except connected local
  stream pairs.
- **System calls (seccomp).** Access to other processes, shared kernel objects,
  namespaces, mounts and io_uring is denied.
- **Proxy.** It accepts only CONNECT to port 443, resolves names itself and refuses
  non-public addresses. Drafts may reach any public host. Through the proxy,
  reviews may reach only `api.anthropic.com` and `platform.claude.com` (Claude
  Code), or `chatgpt.com` and `auth.openai.com` (Codex). `platform.claude.com` is
  there to renew an expired login, which has not been observed yet.
- **Egress record.** The event that ends a job holds the hosts that the proxy
  contacted and refused, and `run` prints the refused ones. Names are cleaned and
  the lists are bounded. Connections that bypass the proxy (see below) are not
  recorded, nor are those of a job whose coordinator was killed.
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
- can use that login for anything the provider allows, also in reviews: read
  account data, such as past conversations; change state on the provider's
  servers, which can outlast the job and reach later ones; and spend quota beyond
  the announced calls, which count CLI starts only. A stolen token works outside
  the sandbox until you revoke it. Use a dedicated account that holds nothing
  else.
- can reach any address that listens on the job's proxy port, including an outside
  server, because Landlock does not restrict the address. This bypasses the proxy's
  host rules, also in reviews.
- can run other code through the dynamic loader or a memory file. That code stays
  confined.
- can see metadata of any path that you can reach and that it can name, such as
  existence, size and times. A saved draft or packet with a guessable name can
  reveal an author by its size, so delete such files before `run`.
- can see when each CLI's binary and package files were last read. These access
  times are not renewed and may show which CLI ran, though most systems update
  them at most once a day.
- can see which processes exist, with their command lines, and which files change
  in a directory that it can name. During a run, do not run `submit`, `review`,
  `review-packet` or `verify`, or any command with a secret in its arguments.
- can change the mode and times of files that it may only read, and hold locks on
  them, as far as your user's permissions allow. For files that you own, such as a
  CLI's package in your home directory, these changes persist and can pass data to
  later jobs.
- can pass data to later jobs in the login file's content, size and mode.
- can see when a login file was created, which shows when another CLI last replaced
  its login. That time cannot be renewed.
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
