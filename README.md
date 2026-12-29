<h1>
  <img src="site/brand/logo/logo-readme.svg" alt="Open Colloquium" width="440">
</h1>

A local-first research coordinator for independent AI investigations, blind peer
review, and evidence-driven decisions. Designed for terminal workflows and
future integration with Herdr. It calls Claude Code and Codex with your own
subscription logins. Google Antigravity takes part by hand for now.

Project site: <https://richizo.github.io/open-colloquium/>

## Status

Early prototype (v0.1.0). The Rust CLI records every state change in an
append-only, hash-chained event log and keeps drafts and reviews as
files verified by their hash. It implements the submission and review barriers,
blind review and synthesis packets, cancellation and verification. `run` fills
in drafts and reviews with Claude Code and Codex in a sandbox, or with generated
text in a fake project. A terminal interface covers the same protocol; it is newer
than v0.1.0, so build from source or use a later release. The synthesis itself,
document exchange, revisions and Herdr automation are planned, not implemented.

Real providers were checked with manual probes of each CLI. A full real run from
question to synthesis packet has not been done yet. Antigravity is disabled
because it needs to listen on a local port, which the sandbox denies
([#4](https://github.com/richizo/open-colloquium/issues/4)).

Databases created before the event log are not supported; use a new `--db` path.
Later ones are upgraded when opened: their artifact files get new names. This is
one-way, because earlier versions do not find the renamed files. Back up the
database and its `artifacts` directory together first if you may need to go back.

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
SQLite stores the event log, the only source of protocol state. The artifact
store next to it holds drafts and reviews. The hash chain detects corruption and
naive edits (every read checks it), but not someone with write access who
rewrites the whole chain or removes its newest events. Agents started by `run`
are confined by the kernel; agents that you run by hand are not. Backups and
encryption are hardening goals, not guarantees.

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
    I --> J[Auditable synthesis - planned, packet only today]
    J --> K[Consensus, dissent, evidence and next steps]
```

Both barriers block progression until their required submissions arrive. Initial
reports remain immutable. Blind review reduces attribution bias but does not
prevent inference from writing style or self-identifying content.

## Install

Releases provide a binary for Linux on x86_64 with glibc 2.35 or later. There
are no builds for Windows or macOS.

```sh
VERSION=v0.1.0
ARCHIVE=open-colloquium-$VERSION-x86_64-linux.tar.gz
URL=https://github.com/richizo/open-colloquium/releases/download/$VERSION
curl -fLO "$URL/$ARCHIVE" -fLO "$URL/SHA256SUMS"
sha256sum -c SHA256SUMS && tar -xzf "$ARCHIVE" open-colloquium &&
  install -D -m 755 open-colloquium ~/.local/bin/open-colloquium
```

`~/.local/bin` must be on `PATH`.

`SHA256SUMS` comes from the same release as the archive, so it only detects a
damaged download. With the GitHub CLI you can also check that this repository's
release workflow built the archive from that tag. Run this before installing:

```sh
gh attestation verify "$ARCHIVE" --repo richizo/open-colloquium \
  --signer-workflow richizo/open-colloquium/.github/workflows/release.yml \
  --source-ref "refs/tags/$VERSION"
```

To build from source instead, install stable Rust 1.89 or later, clone the
repository and run `cargo install --path . --locked`.

## Terminal interface

The v0.1.0 binary does not contain it. It needs a newer release or a build from
source (`cargo install --path . --locked`).

`open-colloquium` without a subcommand opens it; without a terminal it prints the
help instead. `--db`, `--timeout` and `--allow-unverified-version` work as they do
for `run`. Real agents need the setup under [Run with real agents](#run-with-real-agents).

Type a research question to create a project. It shows the maximum number of model
calls and runs only if you press `y`. After any other letter, letters are ignored
until Enter, Esc or `/`.

| Command | Effect |
| --- | --- |
| `/new <question>`, `/fake <question>` | new project and run; `/fake` calls no model |
| `/projects`, `/open <id>` | pick a project, or open one by its id |
| `/run`, `/stop`, `/status` | run the open project, stop it, show missing work |
| `/prompt`, `/packet <agent>`, `/synthesis` | view a text; `c` copies, `s` saves, Esc closes |
| `/submit <agent> [file]` | add a draft from a file, or paste it |
| `/review <agent>` | pick one of the two drafts and paste the review |
| `/verify`, `/cancel`, `/doctor` | as the CLI; `/cancel` asks first |
| `/help`, `/quit` | |

Tab completes a command, PageUp and PageDown scroll, and Ctrl-D sends a pasted
text. The input line refuses a paste with a line break: open `/submit` or `/review`
first. Your terminal must support bracketed paste; without it, pasted lines act as
typed ones.

While a run or a CLI check is active you can view the research prompt, the project
list and the status, but not the packets, and you cannot add work, save, verify,
cancel, check the CLIs or open another project. Do not start another
`open-colloquium` on the same database during a run. `/stop`, `/quit` or Ctrl-C
ask before they stop it; a second Ctrl-C does not ask. Closing the terminal stops
it too. **A stopped job uses up one of its three attempts.** When nothing runs,
Ctrl-C quits.

- **You are not blind.** The status and log show no aliases, but the packets and
  the `/review` screens let you work out who wrote what. Do not paste anything you
  see on screen into a participating agent, except the research prompt or that
  agent's own review packet.
- `s` saves to `runs/` under the current directory. Before the next run, the
  program asks to delete the files saved in the same session. **After you quit it
  no longer knows them: delete them yourself before a later run.** The same
  applies to answer files that you write.
- `c` uses the OSC 52 escape, which your terminal or multiplexer may block without
  telling the program. Save the text instead.

The CLI commands below remain the scriptable way.

## Run with real agents

Requirements:

- Linux on x86_64 or aarch64 (aarch64 is untested), with Landlock ABI 4 enabled
  in the kernel (Linux 6.7 or later). There is no unconfined fallback.
- `claude` and `codex` on `PATH`, each with a subscription. API key logins are
  refused. `codex` must be installed as its complete package.
- No `HTTPS_PROXY`, `HTTP_PROXY` or `ALL_PROXY` set. Upstream proxies are not
  supported yet.

### Log in once

Each CLI gets a private home, separate from your usual login:

```sh
mkdir -m 700 -p ~/.config/open-colloquium ~/.config/open-colloquium/claude ~/.config/open-colloquium/codex
CLAUDE_CONFIG_DIR=~/.config/open-colloquium/claude command claude auth login
CODEX_HOME=~/.config/open-colloquium/codex command codex login
```

`command` bypasses shell aliases, which could add flags. If `XDG_CONFIG_HOME` is
set, use it instead of `~/.config`. Keep nothing else in these directories:
`doctor` and `run` delete everything there except the login file. They refuse a
home that holds a SQLite database, unless a CLI that they started left it there.

### Check the setup

```sh
open-colloquium doctor
```

It shows whether the sandbox is available and, for each CLI, its binary, version,
private home, login type and status. No model is called.

The verified versions are Claude Code 2.1.358 and Codex 0.180.0. `run` skips any
other version unless you add `--allow-unverified-version`. The tool restrictions
were not checked with other versions.

### Run

Projects are stored in `.council/state.sqlite` under the current directory. Run
every command from the same private directory, or pass `--db <PATH>`.

```sh
PROJECT=$(open-colloquium init 'What should we investigate?')
open-colloquium run "$PROJECT"                         # shows the number of calls and stops
open-colloquium run "$PROJECT" --confirm-model-calls   # calls the models
```

The announced number is a ceiling: this run starts no more jobs than that. One
job is one CLI call, which can use several model requests and searches. Each job
stops after 600 seconds, or after `--timeout <SECS>`.

Without Antigravity, a run stops at each barrier, exits with an error and prints
the commands for the missing work. Give Antigravity the prompt in a separate
session, save its answer and continue:

```sh
mkdir -p runs
open-colloquium prompt "$PROJECT" > runs/question.md
open-colloquium submit "$PROJECT" antigravity runs/answer.md
rm runs/answer.md   # its size would tell a reviewer the author
open-colloquium run "$PROJECT" --confirm-model-calls   # Claude and Codex reviews
open-colloquium review-packet "$PROJECT" antigravity > runs/packet.md
# Once for each of the two aliases in the packet:
open-colloquium review "$PROJECT" antigravity '<alias>' runs/answer.md
rm runs/packet.md runs/answer.md   # before any other run
open-colloquium synthesis-packet "$PROJECT" > runs/synthesis.md
```

**Do not show the output of `run` to a participating agent**, and do not start
`run` from its session. The output pairs reviewers with aliases, which reveals
who wrote which draft. Give an agent only the output of `prompt` or its own
`review-packet`.

Each job has three attempts over all runs, and a real run uses at most one of
them. A failed or interrupted job (Ctrl-C, or a killed coordinator) uses one.
Run the same command again to retry. After three, `run` names the job, and you add
the work with `submit` or `review`.

**During a run, do not run `submit`, `review` or any command with a secret in its
arguments**: agents can see the command lines of all processes. A hijacked CLI can
also use its login for anything the account allows, so prefer a dedicated account.

The database cannot be in a directory that an agent CLI can read or next to the
private homes. See the [security model](docs/SECURITY.md) for what the sandbox does
not cover.

## Run by hand

This needs no agent CLI setup. Work in a private directory:

```sh
mkdir -p runs
open-colloquium init 'What should we investigate?'
# Copy the returned UUID into PROJECT.
PROJECT='<project UUID>'
open-colloquium prompt "$PROJECT" > runs/question.md
# Deliver runs/question.md independently to each agent and save its response.
# Repeat for codex and antigravity, one at a time, with the same file name:
open-colloquium submit "$PROJECT" claude runs/answer.md
rm runs/answer.md
# Then for each reviewer. Import six reviews: each evaluates the other two aliases.
open-colloquium review-packet "$PROJECT" claude > runs/packet.md
open-colloquium review "$PROJECT" claude '<alias>' runs/answer.md
rm runs/packet.md runs/answer.md
open-colloquium status "$PROJECT"
# After all six reviews are submitted:
open-colloquium synthesis-packet "$PROJECT" > runs/synthesis.md
```

Delete these files as shown, above all before `run`: agents can see the size of any
file whose name they guess, and the size of a draft or packet tells who wrote what.

Here the coordinator cannot check that the drafts are independent: that depends on
how you run the agents. Keep the coordinator database and source drafts
inaccessible to reviewer agents.
A shared OS account with unrestricted file access is not a security boundary.
The current prototype strips author metadata at export but cannot guarantee
anonymity if the report content itself identifies its author.

## Other commands

```sh
open-colloquium verify "$PROJECT"   # check the event chain and artifact hashes
open-colloquium cancel "$PROJECT"   # stop a project for good
# Fill in drafts and reviews with generated text, without calling any model:
open-colloquium run "$(open-colloquium init --fake 'Dry run')"
```

## Roadmap and technical design

See [PROJECT.md](PROJECT.md), [architecture](docs/ARCHITECTURE.md),
[security model](docs/SECURITY.md), and [Herdr integration](docs/HERDR.md).
See [AGENTS.md](AGENTS.md) for implementation instructions.

## Contributing

Do not commit runtime databases, credentials, or research materials. No
affiliation with Herdr or any model provider is implied.

## License

Licensed under either the [Apache License 2.0](LICENSE-APACHE) or the
[MIT license](LICENSE-MIT), at your option. Release archives also carry the
licenses of the third-party code in the binary.

Unless you state otherwise, any contribution that you intentionally submit for
inclusion in this project, as defined in the Apache License 2.0, is dual
licensed as above, without any additional terms or conditions.
