<h1>
  <img src="site/brand/logo/logo-readme.svg" alt="Open Colloquium" width="440">
</h1>

A terminal tool that has AI coding agents answer a research question
independently and then review each other without knowing who wrote what. You
remain the director and get a packet to write the synthesis from.

![Simulated demo of the terminal interface; no models were called](site/demo.gif)

[Project site](https://richizo.github.io/open-colloquium/) · early prototype (v0.2.0)

## How it works

1. **Draft.** Each agent answers the question on its own.
2. **Review.** Once all three drafts are in, each agent reviews the other two,
   which carry random aliases instead of names.
3. **Synthesize.** After the six reviews, you get one packet with drafts and
   critiques. Writing the synthesis is still up to you.

Blind review hides names, not writing style or self-identifying content.

Claude Code and Codex run automatically, in a Linux sandbox, with your own
subscriptions. Google Antigravity takes part by hand
([#4](https://github.com/richizo/open-colloquium/issues/4)). A full real run
from question to packet has not been done yet. Document exchange, revisions, an
automated synthesis and Herdr automation are planned, not implemented.

## Install

Releases provide a binary for Linux on x86_64 with glibc 2.35 or later. There
are no builds for Windows or macOS.

```sh
VERSION=v0.2.0
ARCHIVE=open-colloquium-$VERSION-x86_64-linux.tar.gz
URL=https://github.com/richizo/open-colloquium/releases/download/$VERSION
curl -fLO "$URL/$ARCHIVE" -fLO "$URL/SHA256SUMS"
sha256sum -c SHA256SUMS && tar -xzf "$ARCHIVE" open-colloquium &&
  install -D -m 755 open-colloquium ~/.local/bin/open-colloquium
```

`~/.local/bin` must be on `PATH`.

<details>
<summary>Verify the download, or build from source</summary>

`SHA256SUMS` comes from the same release as the archive, so it only detects a
damaged download. With the GitHub CLI you can also check that this repository's
release workflow built the archive from that tag (needs a recent `gh` with
`gh attestation`). Run this before installing:

```sh
gh attestation verify "$ARCHIVE" --repo richizo/open-colloquium \
  --signer-workflow richizo/open-colloquium/.github/workflows/release.yml \
  --source-ref "refs/tags/$VERSION"
```

To build from source instead, install stable Rust 1.89 or later, clone the
repository and run `cargo install --path . --locked`.

</details>

## Set up the agents

Skip this to try it with `/fake`, which calls no model. Real agents need:

- Linux 6.7 or later with Landlock ABI 4 enabled (x86_64; aarch64 is untested).
  There is no unconfined fallback.
- `claude` and `codex` (complete package) on `PATH`, each with a subscription.
  API key logins are refused.
- No `HTTPS_PROXY`, `HTTP_PROXY` or `ALL_PROXY` set.

Log each CLI into its own private home, once:

```sh
mkdir -m 700 -p ~/.config/open-colloquium ~/.config/open-colloquium/claude ~/.config/open-colloquium/codex
CLAUDE_CONFIG_DIR=~/.config/open-colloquium/claude command claude auth login
CODEX_HOME=~/.config/open-colloquium/codex command codex login
open-colloquium doctor   # checks the setup; calls no model
```

Keep nothing else in those directories: `doctor` and `run` delete everything but
the login file. `command` bypasses shell aliases, which could add flags.
If `XDG_CONFIG_HOME` is set, use it instead of `~/.config`. The verified versions
are Claude Code 2.1.358 and Codex 0.180.0; others need
`--allow-unverified-version` and their tool restrictions were not checked.

## Use it

Start in a private directory, because projects are stored in
`.council/state.sqlite` under it:

```sh
open-colloquium
```

Databases from earlier versions are upgraded when opened, which renames their
artifact files. This is one-way, as earlier versions do not find the renamed
files: back up the database and its `artifacts` directory together first if you
may need to go back. Databases from before the event log are not supported.

Type a question. It shows the maximum number of model calls and runs only if you
press `y`.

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

Tab completes, PageUp and PageDown scroll, Ctrl-D sends a pasted text.

> [!IMPORTANT]
> - **You are not blind.** Never paste what you see on screen into a
>   participating agent, except the research prompt or its own review packet.
> - Delete saved files and answer files, wherever they are, before the next run.
>   The program only offers to delete the ones saved in the current session.
> - A stopped or failed job uses up one of its three attempts.
> - Agents can see the command lines of all processes: keep secrets out of them
>   while a run is active. Prefer a dedicated account for each CLI.
> - During a run, do not `submit` or `review` from another shell, do not start a
>   second instance on the same database, and never show a participating agent
>   the output of `run`.

<details>
<summary>More about the terminal interface</summary>

`open-colloquium` without a subcommand opens it; without a terminal it prints the
help instead. `--db`, `--timeout` and `--allow-unverified-version` work as they do
for `run`. Real agents need the setup under [Run with real agents](#set-up-the-agents).

After any other letter at a question, letters are ignored until Enter, Esc or `/`.
The input line refuses a paste with a line break: open `/submit` or `/review`
first. Your terminal must support bracketed paste; without it, pasted lines act
as typed ones. `c` uses the OSC 52 escape, which your terminal may block without
telling the program; save the text instead.

While a run or a CLI check is active you can view the prompt, the project list and
the status, but not the packets, and you cannot add work, save, verify, cancel,
check the CLIs or open another project. Do not start another `open-colloquium` on
the same database during a run. `/stop`, `/quit` or Ctrl-C ask before stopping;
a second Ctrl-C does not ask. Closing the terminal stops the run too. When
nothing runs, Ctrl-C quits.

</details>

<details>
<summary>Command line, for scripts</summary>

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

To run every agent by hand, with no CLI setup, work in a private directory:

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

```sh
open-colloquium verify "$PROJECT"   # check the event chain and artifact hashes
open-colloquium cancel "$PROJECT"   # stop a project for good
# Fill in drafts and reviews with generated text, without calling any model:
open-colloquium run "$(open-colloquium init --fake 'Dry run')"
```

</details>

## Documentation

[Specification and roadmap](PROJECT.md) · [Architecture](docs/ARCHITECTURE.md) ·
[Security model](docs/SECURITY.md) · [Herdr integration](docs/HERDR.md) (planned) ·
[Agent instructions](AGENTS.md)

Do not commit runtime databases, credentials or research materials. No
affiliation with Herdr or any model provider is implied.

## License

Licensed under either the [Apache License 2.0](LICENSE-APACHE) or the
[MIT license](LICENSE-MIT), at your option. Release archives also carry the
licenses of the third-party code in the binary.

Unless you state otherwise, any contribution that you intentionally submit for
inclusion in this project, as defined in the Apache License 2.0, is dual
licensed as above, without any additional terms or conditions.
