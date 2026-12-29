# Terminal interface (TUI)

## Intent
Using Open Colloquium means typing one CLI command per step (and, before the
release binaries, `cargo run`). The owner wants one program that stays open, in
the style of Claude Code or Codex: type a question, or a slash command, and the
program starts the agents itself.

## Goals
- `open-colloquium` with no subcommand, on a terminal, opens the TUI. Existing
  subcommands keep working unchanged. Without a terminal it prints help.
- Text without a leading `/` is a new research question: the program creates the
  project, shows the maximum number of model calls and asks before calling.
- Live progress while jobs run; the screen stays responsive.
- The whole protocol can be completed without leaving the program, including the
  manual Antigravity work.

## Non-goals
Chat about a project; parallel jobs; an Antigravity driver (issue #4); Herdr
automation; a background daemon; mouse support; Windows.

## Anti-goals
Failure even if it works: a model is called without confirmation; the screen
links a name to an alias in the status or log; agent text can control the terminal.

## Anonymity
Blind review keeps the reviewing agents from judging by author. The owner is the
director and is not blind: the manual screens (review packet, the `/review`
picker, the synthesis packet) let them work out authorship, as the CLI does
today. The status and the log never put an alias next to an agent name. Nothing
on screen reaches an agent unless the owner copies it there.

## Constraints
- All UI text, code and docs in English.
- Linux, Ratatui with its crossterm backend. New dependencies must pass
  `cargo audit` and the license list in `about.toml`, and build on Rust 1.89.
- Projects stay in `.council/state.sqlite` under the current directory (`--db`
  overrides). The database is opened or created only when first needed, so that
  just starting the program writes nothing.

## Approaches
1. **In-process TUI (chosen).** The TUI calls `Coordinator` directly; a run goes
   to a worker thread with its own `Coordinator`, and reports events over a
   channel. Closing the program stops the running job, which uses one attempt.
2. TUI spawns `open-colloquium run` and parses its output. Little core change,
   but breaks whenever wording changes.
3. Daemon plus client. Survives closing, but adds a protocol and attack surface.

## Screen
Header (open project: shortened question, fake marker), draft and review status per
agent, a project line saying whether the synthesis packet is ready, a scrollable log or document view, one input line with command
completion.

Status shows, per agent, whether its draft is in and how many of its two reviews
are in (done, running, failed, no attempts left, manual). It never shows an
alias next to an agent name.

## Commands
| Command | Effect |
| --- | --- |
| text | new project, then the run confirmation |
| `/new <question>`, `/fake <question>` | same; `/fake` uses fake agents and calls no model |
| `/projects` | list the projects of this database, newest first; pick one to open |
| `/open <id>` | open a project by its id |
| `/run` | show the call count, confirm, run |
| `/stop` | stop the running job |
| `/status` | refresh and show missing work |
| `/prompt`, `/packet <agent>` | the research prompt or that agent's review packet: view, copy, or save |
| `/submit <agent>`, `/review <agent>` | paste an answer, or `/submit <agent> <file>`; `/review` asks which of the two drafts |
| `/synthesis` | the synthesis packet: view, copy, or save |
| `/verify`, `/cancel`, `/doctor` | as the CLI; `/cancel` asks first |
| `/help`, `/quit` | |

## Behaviour
- **Confirmation:** `y` runs, anything else does not. The number shown is the
  ceiling passed to the run, as today. The rest of a typed "yes" or "no" never
  becomes a question.
- **While a job runs:** the status, the project list and the research prompt can
  be viewed. `/packet`, `/synthesis`, `/run`, `/doctor`, submitting, `/cancel` and
  opening another project are refused. `/doctor` must be refused because checking
  a CLI empties its private home, submitting because agents can read command lines
  and file sizes, and the packets because agents can see when a draft is read.
- **Stopping:** `/stop`, Ctrl-C or `/quit` during a run ask first (a second
  Ctrl-C does not ask), then stop the job and wait for it to be recorded as
  interrupted. Signals behave as in the CLI. When idle, Ctrl-C quits.
- **Manual work** covers any agent, because a CLI that is missing, not verified
  or out of attempts falls back to it. Bracketed paste is required, so pasted
  lines never act as commands.
- **Flags:** starting the TUI takes `--allow-unverified-version` and
  `--timeout`, with the CLI's meaning and defaults (builder's-side call).
- **Files during a run:** saving a document and `/verify` are refused while a
  job runs. `/run` asks to delete files saved by this session that still exist.
- **Lock:** the run lock is taken before the confirmation and held until the
  run ends.
- **Pasting:** pasted text goes straight to the coordinator; no file is
  written. The input line refuses a paste with a line break, which is probably an
  answer. Copy uses the terminal clipboard escape (OSC 52), which some
  terminals and multiplexers block; save to a file is the fallback, and the
  screen reminds the owner to delete it before the next run.
- **Terminal safety:** every string from an agent, a file, the database or the
  environment is sanitized before it is drawn. The terminal is restored on exit,
  error and panic.
- **Errors** appear in the log; they never end the program, except that a
  database that cannot be opened safely is reported and nothing runs.

## Changes to the core
- `Coordinator`: list projects (id, question, creation time, state); a status
  snapshot without aliases; run events for job end and failure, not only start,
  as a closure instead of the `on_start` function pointer; a per-run cancel
  handle, because the signal flag is global and never cleared.
- Move provider setup and the run summary out of `main.rs` so that the CLI and
  the TUI share them; "Not used: ..." becomes data instead of printed lines.
- New module `src/tui/`: input parsing, state update and drawing kept apart.

## Testing
State update as a pure function over keys and run events; drawing checked with
Ratatui's test backend; a full run through fake providers. Tests assert that no
alias appears beside an agent name and that escape sequences are not drawn.
No test calls a model.

## Delivery
One pull request. README and `docs/HERDR.md` (the TUI runs inside a Herdr pane;
it is not a second multiplexer) updated with it. Release `v0.2.0` afterwards;
the demo video comes after that.

## Left to the builder
Layout details, colours (following the brand assets), key bindings for scrolling,
command completion behaviour, module split.
