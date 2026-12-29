//! State of the terminal interface. `update` does no I/O and reads no clock: it changes `App` and
//! returns what the runtime has to do.

use crate::{
    coordinator::{phase_name, sanitize, ProjectSummary, ReviewTarget, Slot, Status},
    protocol::Phase,
    tui::{
        command::{complete, parse, Input},
        document::{Pager, Position, Text},
        view::{layout, quoted},
    },
};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RunState {
    #[default]
    Idle,
    /// Waiting for `Planned`, or for the end of a doctor check.
    Checking,
    Confirming {
        calls: usize,
    },
    Running,
    /// Waiting for `RunEnded` after a stop or a refused confirmation.
    Stopping,
}

/// A yes-or-no question apart from the run confirmation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Question {
    Stop {
        quit: bool,
    },
    CancelProject,
    /// How many saved files a run is waiting for.
    DeleteSaved(usize),
}

/// What covers the log. Only here may an alias be drawn, never in the log or the status rows.
#[derive(Debug)]
pub enum Overlay {
    Document(Document),
    Targets(Targets),
    Paste(PasteArea),
}

#[derive(Debug)]
pub struct Document {
    pub title: String,
    pub text: Text,
    /// Terminals report a held key as many presses, which must not save many files.
    saved: bool,
}

/// The drafts that an agent can review.
#[derive(Debug)]
pub struct Targets {
    pub agent: String,
    pub targets: Vec<ReviewTarget>,
    pub selected: usize,
}

/// Collects a draft, or a review of the draft `alias`. It stays open until the text is recorded, so
/// that a refused text can be corrected.
#[derive(Debug)]
pub struct PasteArea {
    pub agent: String,
    pub alias: Option<String>,
    pub text: Text,
}

/// How a letter answered a yes-or-no question. The rest of a typed word follows it, and must not
/// become a research question or join one.
#[derive(Clone, Copy, Debug)]
enum Answered {
    /// Letters are dropped until Enter, Esc or `/`. `typing` is set once there was more than the
    /// answer itself.
    No { typing: bool },
    /// The input line had this many bytes. What follows may be a new question, so it is kept, but
    /// neither a single word nor the rest of a "yes ..." is sent.
    Yes(usize),
}

/// A run that waits until the saved files are gone.
#[derive(Debug)]
enum Start {
    Run,
    Create { question: String, fake: bool },
}

/// The project list, open until a project is picked or Esc.
#[derive(Debug)]
pub struct Picker {
    pub projects: Vec<ProjectSummary>,
    pub selected: usize,
}

#[derive(Debug)]
pub enum Msg {
    Key(KeyEvent),
    Paste(String),
    /// The size of the terminal, sent at the start and on every change.
    Resize {
        width: u16,
        height: u16,
    },
    /// The run is ready and waits for `Confirm`. The runtime must discard keys that were typed
    /// before this question could be seen.
    Planned {
        calls: usize,
        open: usize,
        skipped: Vec<String>,
        /// The agents without a provider in this run.
        manual: Vec<String>,
    },
    Started {
        agent: String,
        phase: Phase,
    },
    Finished {
        agent: String,
        phase: Phase,
        failure: Option<String>,
    },
    /// The worker is gone and its lock released, whether it succeeded or not.
    RunEnded {
        lines: Vec<String>,
    },
    Refreshed(Status),
    Listed(Vec<ProjectSummary>),
    /// Show this text, which is sanitized already.
    Document {
        title: String,
        body: String,
    },
    /// The answer to `ListTargets`.
    Targets {
        agent: String,
        targets: Vec<ReviewTarget>,
    },
    /// The owner's draft or review is stored.
    Recorded {
        agent: String,
        phase: Phase,
    },
    /// The document was saved here.
    Saved(PathBuf),
    /// The answer to `FindSaved`.
    SavedFiles(Vec<PathBuf>),
    Log(String),
    Signal,
}

/// Effects are executed in order. A failure is answered with `Log`, in addition to what each
/// variant says.
#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
    /// Create a project, open it and answer `Refreshed`. On failure, drop the effects that follow
    /// and answer `RunEnded`: a `StartRun` must not reach the project that was open before.
    Create {
        question: String,
        fake: bool,
    },
    /// Open this project and answer `Refreshed`.
    Open(String),
    /// Answer `Listed`, with an empty list if there is no database.
    ListProjects,
    /// Answer `Refreshed`, or nothing if no project is open.
    Refresh,
    /// Answer `Refreshed` and `Log` with the missing work, without aliases.
    ShowStatus,
    /// These three answer `Document`, which `Copy` and `Save` are then about.
    ShowPrompt,
    ShowPacket(String),
    ShowSynthesis,
    /// Send the document to the clipboard of the terminal and answer `Log`.
    Copy,
    /// Save the document to a new file and answer `Saved`.
    Save,
    /// Answer `SavedFiles` with the files of this session that still exist.
    FindSaved,
    /// Delete those files. On failure, drop the effects that follow and answer `RunEnded`: no run
    /// may start while one is left.
    DeleteSaved,
    /// Record a draft and answer `Recorded` and `Refreshed`.
    Submit {
        agent: String,
        body: String,
    },
    /// The same with the text of a file.
    SubmitFile {
        agent: String,
        path: PathBuf,
    },
    /// Answer `Targets` with the two drafts that this agent reviews.
    ListTargets(String),
    /// Record a review and answer `Recorded` and `Refreshed`.
    Review {
        agent: String,
        alias: String,
        body: String,
    },
    /// Start a worker for the open project. It answers `Planned`, waits for `Confirm`, sends
    /// `Started` and `Finished` for each job and always ends with `RunEnded`.
    StartRun,
    /// The answer to `Planned`. After `false` the worker calls nothing and sends `RunEnded`.
    Confirm(bool),
    /// Cancel the worker, which then sends `RunEnded`. A doctor check cannot be cancelled and just
    /// ends.
    StopRun,
    /// Answer `Log` with the result.
    Verify,
    /// Cancel the open project and answer `Log` and `Refreshed`.
    CancelProject,
    /// Check the CLIs on a worker and answer `RunEnded` with the report.
    Doctor,
    Quit,
}

#[derive(Debug, Default)]
pub struct App {
    pub input: String,
    pub log: Vec<String>,
    /// The last log row shown, as a line and a row of it; `None` follows the end.
    pub scroll: Option<Position>,
    /// Width and height of the terminal; unknown until the first `Resize`.
    size: Option<(u16, u16)>,
    pub state: RunState,
    pub question: Option<Question>,
    /// The open project.
    pub status: Option<Status>,
    /// The job that is running now.
    pub running: Option<(String, Phase)>,
    pub picker: Option<Picker>,
    pub overlay: Option<Overlay>,
    /// The last log line since the last key, shown while something covers the log.
    pub notice: Option<String>,
    /// The agents that the last run of a real project had no provider for.
    pub manual: Vec<String>,
    answered: Option<Answered>,
    quit_after_run: bool,
    /// A file was saved and may still exist.
    saved: bool,
    /// Set while `FindSaved` or `Question::DeleteSaved` is not answered.
    pending: Option<Start>,
    /// The worker is a doctor check.
    doctor: bool,
    /// A run ended in the middle of a job, so the database still says that the job runs.
    broken_run: bool,
}

/// The page while the size is unknown.
const PAGE: usize = 10;
const LINE_BREAKS: [char; 7] = ['\n', '\r', '\x0b', '\x0c', '\u{85}', '\u{2028}', '\u{2029}'];
/// The smallest window in which the short form of every question fits, so that `y` may answer it.
const MIN_WIDTH: u16 = 20;
const MIN_HEIGHT: u16 = 2;

const HELP: &str = "\
Type a research question to start a project, or a command:
  /new <question>        the same; /fake <question> uses fake agents
  /projects              pick a project; /open <id> opens one by id
  /run, /stop, /status   run the open project, stop it, show missing work
  /prompt, /packet <agent>, /synthesis
  /submit <agent> [file], /review <agent>
  /verify, /cancel, /doctor, /help, /quit
Tab completes a command; PageUp and PageDown scroll.
In a document, c copies it, s saves it and Esc closes it.";

impl App {
    /// The open yes-or-no question.
    pub fn prompt(&self) -> Option<String> {
        if let RunState::Confirming { calls } = self.state {
            let project = self.status.as_ref().map_or_else(String::new, |status| {
                format!(" for {}", quoted(&status.question))
            });
            return Some(format!(
                "Run with up to {calls} model calls{project}? [y/N]"
            ));
        }
        Some(match self.question? {
            Question::CancelProject => "Cancel this project for good? [y/N]".into(),
            Question::DeleteSaved(files) => {
                format!("Saved files: {files}. Delete them, so that the run can start? [y/N]")
            }
            Question::Stop { quit } => {
                let quit = if quit { " and quit" } else { "" };
                match self.state {
                    RunState::Running => format!(
                        "Stop the running job{quit}? It uses up one of its three attempts. [y/N]"
                    ),
                    _ if self.doctor => format!("Wait for the check to end{quit}? [y/N]"),
                    _ => format!("Stop the run before it starts{quit}? [y/N]"),
                }
            }
        })
    }

    /// The form of `prompt` for a window where that one does not fit.
    pub fn short_prompt(&self) -> Option<String> {
        if let RunState::Confirming { calls } = self.state {
            return Some(format!("{calls} calls? [y/N]"));
        }
        Some(match self.question? {
            Question::CancelProject => "Cancel project? [y/N]".into(),
            Question::DeleteSaved(files) => format!("Delete {files} files? [y/N]"),
            Question::Stop { quit } => {
                let what = if self.doctor { "Wait" } else { "Stop" };
                let quit = if quit { " and quit" } else { "" };
                format!("{what}{quit}? [y/N]")
            }
        })
    }

    /// Whether letters are dropped because they may belong to a refusal such as "no".
    pub fn ignores_letters(&self) -> bool {
        matches!(self.answered, Some(Answered::No { .. }))
    }

    fn readable(&self) -> bool {
        self.size
            .is_none_or(|(width, height)| width >= MIN_WIDTH && height >= MIN_HEIGHT)
    }

    /// Moves the text on the screen by a number of rows, or by the rows that it shows.
    fn scroll(&mut self, older: bool, rows: Option<usize>) {
        let (width, height) = self.size.map_or((usize::MAX, PAGE), |(width, height)| {
            let body = layout(self, width.into(), height.into()).body;
            (width.max(1).into(), body.max(1))
        });
        let (lines, scroll) = match &self.overlay {
            Some(
                Overlay::Document(Document { text, .. }) | Overlay::Paste(PasteArea { text, .. }),
            ) => (text.lines(), text.scroll),
            _ => (&self.log[..], self.scroll),
        };
        let pager = Pager {
            lines,
            width,
            height,
        };
        let next = pager.moved(scroll, older, rows.unwrap_or(height));
        match &mut self.overlay {
            Some(
                Overlay::Document(Document { text, .. }) | Overlay::Paste(PasteArea { text, .. }),
            ) => {
                text.scroll = next;
            }
            _ => self.scroll = next,
        }
    }

    fn log(&mut self, text: impl AsRef<str>) {
        for line in text.as_ref().lines() {
            self.log.push(line.to_owned());
            self.notice = Some(line.to_owned());
        }
    }

    fn idle(&self) -> bool {
        self.state == RunState::Idle
    }

    /// Starts a command on an input line of its own, or it would join what is there.
    fn start_command(&mut self) {
        self.answered = None;
        // It would take the letters that follow as its own keys.
        self.overlay = None;
        let line = std::mem::replace(&mut self.input, "/".into());
        if !line.is_empty() {
            self.log(format!("Not entered: {line}"));
        }
    }

    fn can_add_work(&mut self) -> bool {
        let cancelled = self.status.as_ref().is_some_and(|status| status.cancelled);
        if cancelled {
            self.log("The project is cancelled");
        }
        !cancelled && self.has_project()
    }

    fn has_project(&mut self) -> bool {
        if self.status.is_none() {
            self.log("No project is open; type a question or use /projects");
        }
        self.status.is_some()
    }

    fn refuse_while_busy(&mut self) {
        self.log("Not now: wait for the run to end, or /stop it");
    }

    fn mask_broken_run(&mut self) {
        let Some(status) = self.status.as_mut().filter(|_| self.broken_run) else {
            return;
        };
        for agent in &mut status.agents {
            for slot in std::iter::once(&mut agent.draft).chain(&mut agent.reviews) {
                if *slot == Slot::Running {
                    *slot = Slot::Failed;
                }
            }
        }
    }
}

/// One row of the project list.
pub fn project_line(project: &ProjectSummary) -> String {
    let id = &project.id;
    if let Some(error) = &project.error {
        return format!("{id}  cannot be read: {error}");
    }
    let mut line = format!(
        "{id}  drafts {}/3, reviews {}/6",
        project.drafts, project.reviews
    );
    if project.fake {
        line.push_str(", fake");
    }
    if project.cancelled {
        line.push_str(", cancelled");
    }
    line + "  " + &project.question.replace(['\n', '\t'], " ")
}

pub fn update(app: &mut App, msg: Msg) -> Vec<Effect> {
    match msg {
        Msg::Key(key) if key.kind != KeyEventKind::Release => return on_key(app, key),
        Msg::Key(_) => {}
        Msg::Paste(text) => paste(app, &text),
        Msg::Resize { width, height } => app.size = Some((width, height)),
        Msg::Planned {
            calls,
            open,
            skipped,
            manual,
        } => {
            // A fake run says nothing about the installed CLIs.
            if app.status.as_ref().is_some_and(|status| !status.fake) {
                app.manual = manual;
            }
            return planned(app, calls, open, &skipped);
        }
        // One that arrives after the end of its run would mark a job as running for good.
        Msg::Started { .. } if app.idle() => {}
        Msg::Started { agent, phase } => {
            app.log(format!("Started: {agent} {}", phase_name(phase)));
            app.running = Some((agent, phase));
            return vec![Effect::Refresh];
        }
        Msg::Finished {
            agent,
            phase,
            failure,
        } => {
            let job = format!("{agent} {}", phase_name(phase));
            app.log(match failure {
                Some(reason) => format!("Failed: {job}: {reason}"),
                None => format!("Finished: {job}"),
            });
            app.running = None;
            return vec![Effect::Refresh];
        }
        Msg::RunEnded { lines } => return run_ended(app, lines),
        Msg::Refreshed(status) => {
            // Only another project proves that the broken one is no longer shown.
            let other = |old: &Status| (&old.question, old.fake) != (&status.question, status.fake);
            if app.status.as_ref().is_some_and(other) {
                app.broken_run = false;
            }
            app.status = Some(status);
            app.mask_broken_run();
        }
        Msg::Listed(projects) if projects.is_empty() => {
            app.picker = None;
            app.log("No projects");
        }
        Msg::Listed(projects) => {
            app.picker = Some(Picker {
                projects,
                selected: 0,
            })
        }
        Msg::Document { title, body } => {
            app.picker = None;
            let mut text = Text::new(&body);
            text.scroll = Some((0, 0));
            app.overlay = Some(Overlay::Document(Document {
                title,
                text,
                saved: false,
            }));
            // Finds out whether all of it fits.
            app.scroll(true, Some(0));
        }
        Msg::Targets { agent, targets } => match targets.iter().position(|target| !target.done) {
            None => app.log(format!("Both reviews of {agent} are in already")),
            Some(selected) => {
                app.overlay = Some(Overlay::Targets(Targets {
                    agent,
                    targets,
                    selected,
                }))
            }
        },
        Msg::Recorded { agent, phase } => {
            app.overlay = None;
            app.log(format!("Recorded: {agent} {}", phase_name(phase)));
        }
        Msg::Saved(path) => {
            app.saved = true;
            if let Some(Overlay::Document(document)) = &mut app.overlay {
                document.saved = true;
            }
            app.log(format!(
                "Saved {}; delete it before the next run",
                path.display()
            ));
        }
        Msg::SavedFiles(files) => return saved_files(app, &files),
        Msg::Log(text) => app.log(text),
        Msg::Signal => return signal(app),
    }
    Vec::new()
}

fn on_key(app: &mut App, key: KeyEvent) -> Vec<Effect> {
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    let modified = control || key.modifiers.contains(KeyModifiers::ALT);
    let interrupt = control && key.code == KeyCode::Char('c');
    let yes = !modified && key.code == KeyCode::Char('y');
    app.notice = None;

    let confirming = matches!(app.state, RunState::Confirming { .. });
    if confirming || app.question.is_some() {
        if key.kind != KeyEventKind::Press {
            return Vec::new();
        }
        // Nothing is approved that the owner could not read.
        if yes && !app.readable() {
            app.log("The window is too small to confirm; enlarge it");
            return Vec::new();
        }
        app.answered = None;
        match key.code {
            KeyCode::Char('/') if !modified => app.start_command(),
            KeyCode::Char('y') if !modified => {
                app.answered = Some(Answered::Yes(app.input.len()));
                app.overlay = None;
            }
            KeyCode::Char(c) if !modified => {
                let typing = !matches!(c, 'n' | 'N' | 'Y');
                app.answered = Some(Answered::No { typing });
            }
            _ => {}
        }
    }
    if confirming {
        app.state = if yes {
            RunState::Running
        } else {
            app.log("Not confirmed: no model is called");
            RunState::Stopping
        };
        return vec![Effect::Confirm(yes)];
    }
    if let Some(question) = app.question.take() {
        let pending = app.pending.take();
        return match question {
            Question::Stop { quit } if yes || interrupt => stop(app, quit),
            Question::CancelProject if yes => vec![Effect::CancelProject],
            Question::DeleteSaved(_) => match pending {
                Some(start) if yes => {
                    let mut effects = vec![Effect::DeleteSaved];
                    effects.extend(begin(app, start));
                    effects
                }
                start => {
                    app.log("The run was not started: delete or move the saved files first");
                    if let Some(Start::Create { question, fake }) = start {
                        keep_question(app, question, fake);
                    }
                    Vec::new()
                }
            },
            _ => Vec::new(),
        };
    }
    if interrupt {
        match app.state {
            RunState::Idle => return vec![Effect::Quit],
            RunState::Stopping => app.log("Waiting for the run to end"),
            _ => app.question = Some(Question::Stop { quit: false }),
        }
        return Vec::new();
    }
    if app.ignores_letters() {
        match key.code {
            KeyCode::Char('/') if !modified => app.start_command(),
            KeyCode::Char(_) if !modified => app.answered = Some(Answered::No { typing: true }),
            KeyCode::Enter | KeyCode::Esc => app.answered = None,
            _ => return other_key(app, key, modified),
        }
        return Vec::new();
    }
    other_key(app, key, modified)
}

/// A key that neither answers a question nor belongs to an answer.
fn other_key(app: &mut App, key: KeyEvent, modified: bool) -> Vec<Effect> {
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    let press = key.kind == KeyEventKind::Press;
    match app.overlay {
        Some(Overlay::Document(_)) => return document_key(app, key.code, modified || !press),
        Some(Overlay::Paste(_)) => {
            let send = control && press && key.code == KeyCode::Char('d');
            return paste_key(app, key.code, modified, send);
        }
        _ => {}
    }
    match key.code {
        KeyCode::Char('/') if !modified && matches!(rest_of_yes(app), Some("" | "es")) => {
            if let Some(Answered::Yes(before)) = app.answered {
                app.input.truncate(before);
            }
            app.start_command();
        }
        KeyCode::Char(c) if !modified => app.input.push(c),
        KeyCode::Backspace => {
            app.input.pop();
        }
        KeyCode::Tab => {
            if let Some(completed) = complete(&app.input) {
                app.input = completed;
            }
        }
        KeyCode::Enter => return enter(app),
        KeyCode::Esc => {
            app.answered = None;
            if app.picker.take().is_none() && app.overlay.take().is_none() {
                app.input.clear();
            }
        }
        KeyCode::Up => select(app, true),
        KeyCode::Down => select(app, false),
        KeyCode::PageUp => app.scroll(true, None),
        KeyCode::PageDown => app.scroll(false, None),
        _ => {}
    }
    Vec::new()
}

/// What was typed since a `y` approved something.
fn rest_of_yes(app: &App) -> Option<&str> {
    match app.answered {
        Some(Answered::Yes(before)) => app.input.get(before..),
        _ => None,
    }
}

/// Moves the selection of the open list.
fn select(app: &mut App, up: bool) {
    let (selected, count) = match (&mut app.overlay, &mut app.picker) {
        (Some(Overlay::Targets(list)), _) => (&mut list.selected, list.targets.len()),
        (_, Some(picker)) => (&mut picker.selected, picker.projects.len()),
        _ => return,
    };
    *selected = match up {
        true => selected.saturating_sub(1),
        false => (*selected + 1).min(count - 1),
    };
}

/// `other` is true for a key that is held or modified: a held `s` must not save many files.
fn document_key(app: &mut App, code: KeyCode, other: bool) -> Vec<Effect> {
    match code {
        KeyCode::Up => app.scroll(true, Some(1)),
        KeyCode::Down => app.scroll(false, Some(1)),
        KeyCode::PageUp => app.scroll(true, None),
        KeyCode::PageDown => app.scroll(false, None),
        _ if other => {}
        KeyCode::Char('c') => return vec![Effect::Copy],
        // The sandboxed agents could see the size of a new file.
        KeyCode::Char('s') if !app.idle() => app.refuse_while_busy(),
        KeyCode::Char('s') => match &app.overlay {
            Some(Overlay::Document(document)) if document.saved => {
                app.notice = Some("Saved already; the log has the name of the file".into());
            }
            _ => return vec![Effect::Save],
        },
        KeyCode::Char('q') | KeyCode::Esc => app.overlay = None,
        // Starts a command, whose letters must not copy or save.
        KeyCode::Char('/') => {
            app.overlay = None;
            app.input = "/".into();
        }
        _ => {}
    }
    Vec::new()
}

fn paste_key(app: &mut App, code: KeyCode, modified: bool, send: bool) -> Vec<Effect> {
    let Some(Overlay::Paste(area)) = &mut app.overlay else {
        return Vec::new();
    };
    if send {
        let (agent, body) = (area.agent.clone(), area.text.body());
        return vec![match area.alias.clone() {
            Some(alias) => Effect::Review { agent, alias, body },
            None => Effect::Submit { agent, body },
        }];
    }
    match code {
        KeyCode::PageUp => app.scroll(true, None),
        KeyCode::PageDown => app.scroll(false, None),
        KeyCode::Esc => {
            app.overlay = None;
            app.log("Discarded; nothing was recorded");
        }
        _ => {
            match code {
                KeyCode::Backspace => area.text.pop(),
                KeyCode::Char(c) if !modified => area.text.push(c.encode_utf8(&mut [0; 4])),
                KeyCode::Enter => area.text.push("\n"),
                KeyCode::Tab => area.text.push("\t"),
                _ => return Vec::new(),
            }
            area.text.scroll = None;
        }
    }
    Vec::new()
}

/// Pasted text goes into the paste area, or extends the input line if it is one line. It never acts
/// as keys.
fn paste(app: &mut App, text: &str) {
    if app.question.is_some() || matches!(app.state, RunState::Confirming { .. }) {
        return;
    }
    app.notice = None;
    match &mut app.overlay {
        Some(Overlay::Paste(area)) => {
            area.text.push(text);
            area.text.scroll = None;
            return;
        }
        Some(Overlay::Document(_)) => return app.log("Close the document before you paste"),
        // On the input line, an answer would become a research question.
        Some(Overlay::Targets(_)) => return app.log("Pick a draft before you paste"),
        _ => {}
    }
    // Probably an answer for a paste area that did not open. It must not become a question.
    if text.contains(LINE_BREAKS) {
        app.picker = None;
        return app.log(
            "Not pasted: the input line takes one line without a line break. \
             For an answer, use /submit or /review first",
        );
    }
    app.answered = None;
    app.input
        .push_str(sanitize(&text.replace('\t', " ")).trim_end());
}

fn enter(app: &mut App) -> Vec<Effect> {
    let answer = |rest: &&str| {
        let word = rest.split(|c: char| !c.is_alphabetic()).next();
        !rest.contains(char::is_whitespace)
            || word.is_some_and(|word| word.eq_ignore_ascii_case("es"))
    };
    let rest = rest_of_yes(app).filter(answer);
    let rest = rest.map(str::to_owned);
    if let (Some(Answered::Yes(before)), Some(rest)) = (app.answered.take(), rest) {
        app.input.truncate(before);
        if !rest.is_empty() {
            app.log(format!(
                "Ignored after your y: {rest}. Type it again if you meant it"
            ));
        }
        return Vec::new();
    }
    let line = std::mem::take(&mut app.input);
    if line.trim().is_empty() {
        return pick(app);
    }
    app.picker = None;
    app.overlay = None;
    match parse(&line) {
        Ok(input) => command(app, input),
        Err(error) => {
            app.log(error);
            Vec::new()
        }
    }
}

fn pick(app: &mut App) -> Vec<Effect> {
    if let Some(Overlay::Targets(list)) = &app.overlay {
        let target = &list.targets[list.selected];
        if target.done {
            app.log("That review is in already");
        } else {
            app.overlay = Some(Overlay::Paste(PasteArea {
                agent: list.agent.clone(),
                alias: Some(target.alias.clone()),
                text: Text::default(),
            }));
        }
        return Vec::new();
    }
    let Some(picker) = &app.picker else {
        return Vec::new();
    };
    let project = &picker.projects[picker.selected];
    if !app.idle() {
        app.refuse_while_busy();
    } else if project.error.is_some() {
        let line = project_line(project);
        app.log(line);
    } else {
        let id = project.id.clone();
        app.picker = None;
        return vec![Effect::Open(id)];
    }
    Vec::new()
}

fn command(app: &mut App, input: Input) -> Vec<Effect> {
    // The packets are left out: reading them changes the access times of the stored drafts, which a
    // sandboxed agent can watch.
    let viewing = matches!(
        input,
        Input::Projects | Input::Stop | Input::Status | Input::Prompt | Input::Help | Input::Quit
    );
    if !app.idle() && !viewing {
        app.refuse_while_busy();
        return Vec::new();
    }
    match input {
        Input::Question(question) | Input::New(question) => {
            let fake = false;
            return start(app, Start::Create { question, fake });
        }
        Input::Fake(question) => {
            let fake = true;
            return start(app, Start::Create { question, fake });
        }
        Input::Projects => return vec![Effect::ListProjects],
        Input::Open(id) => return vec![Effect::Open(id)],
        Input::Run => {
            if app.has_project() {
                return start(app, Start::Run);
            }
        }
        Input::Stop => match app.state {
            RunState::Idle => app.log("Nothing is running"),
            RunState::Stopping => app.log("Waiting for the run to end"),
            _ => app.question = Some(Question::Stop { quit: false }),
        },
        Input::Status => {
            if app.has_project() {
                return vec![Effect::ShowStatus];
            }
        }
        Input::Prompt => {
            if app.has_project() {
                return vec![Effect::ShowPrompt];
            }
        }
        Input::Packet(agent) => {
            if app.has_project() {
                return vec![Effect::ShowPacket(agent)];
            }
        }
        Input::Synthesis => {
            if app.has_project() {
                return vec![Effect::ShowSynthesis];
            }
        }
        Input::Submit(agent, file) => return submit(app, agent, file),
        Input::Review(agent) => {
            if app.can_add_work() {
                return vec![Effect::ListTargets(agent)];
            }
        }
        Input::Verify => {
            if app.has_project() {
                return vec![Effect::Verify];
            }
        }
        Input::Cancel => {
            if app.has_project() {
                app.question = Some(Question::CancelProject);
            }
        }
        Input::Doctor => {
            app.state = RunState::Checking;
            app.doctor = true;
            return vec![Effect::Doctor];
        }
        Input::Help => app.log(HELP),
        Input::Quit => match app.state {
            RunState::Idle => return vec![Effect::Quit],
            RunState::Stopping => {
                app.quit_after_run = true;
                app.log("Quitting when the run ends");
            }
            _ => app.question = Some(Question::Stop { quit: true }),
        },
    }
    Vec::new()
}

fn submit(app: &mut App, agent: String, file: Option<PathBuf>) -> Vec<Effect> {
    if !app.can_add_work() {
        return Vec::new();
    }
    let status = app.status.iter().flat_map(|status| &status.agents);
    let mut status = status.filter(|status| status.agent == agent);
    if status.any(|status| status.draft == Slot::Done) {
        app.log(format!("The draft of {agent} is in already"));
        return Vec::new();
    }
    if let Some(path) = file {
        return vec![Effect::SubmitFile { agent, path }];
    }
    app.overlay = Some(Overlay::Paste(PasteArea {
        agent,
        alias: None,
        text: Text::default(),
    }));
    Vec::new()
}

/// Starts a run, unless files saved in this session have to go first.
fn start(app: &mut App, start: Start) -> Vec<Effect> {
    if app.saved {
        app.pending = Some(start);
        return vec![Effect::FindSaved];
    }
    begin(app, start)
}

/// Puts the question of a project that was not created back on the input line.
fn keep_question(app: &mut App, question: String, fake: bool) {
    let line = match fake {
        true => format!("/fake {question}"),
        false if parse(&question) == Ok(Input::Question(question.clone())) => question,
        false => format!("/new {question}"),
    };
    if app.input.is_empty() {
        app.input = line;
    } else {
        // Joined to the question, a command being typed would become part of it.
        app.log(format!("Not started: {line}"));
    }
}

fn begin(app: &mut App, start: Start) -> Vec<Effect> {
    app.state = RunState::Checking;
    match start {
        Start::Run => vec![Effect::StartRun],
        Start::Create { question, fake } => {
            vec![Effect::Create { question, fake }, Effect::StartRun]
        }
    }
}

fn saved_files(app: &mut App, files: &[PathBuf]) -> Vec<Effect> {
    if files.is_empty() {
        app.saved = false;
        let start = app.pending.take();
        return start.map_or_else(Vec::new, |start| begin(app, start));
    }
    for file in files {
        app.log(format!("Still there: {}", file.display()));
    }
    app.question = Some(Question::DeleteSaved(files.len()));
    Vec::new()
}

fn stop(app: &mut App, quit: bool) -> Vec<Effect> {
    app.quit_after_run |= quit;
    app.state = RunState::Stopping;
    vec![Effect::StopRun]
}

fn planned(app: &mut App, calls: usize, open: usize, skipped: &[String]) -> Vec<Effect> {
    if app.state != RunState::Checking {
        return vec![Effect::Confirm(false)];
    }
    // The worker holds the run lock, under which jobs left as running are repaired.
    app.broken_run = false;
    // A `y` meant for the stop question must not confirm calls instead.
    if let Some(Question::Stop { .. }) = app.question.take() {
        app.state = RunState::Stopping;
        app.log("The run was not started: you were stopping it");
        return vec![Effect::Confirm(false)];
    }
    for reason in skipped {
        app.log(format!("Not used: {reason}"));
    }
    // The next key of a line being typed could be a `y`.
    let typing = matches!(app.answered, Some(Answered::No { typing: true }));
    if calls > 0 && (typing || !app.input.is_empty()) {
        app.state = RunState::Stopping;
        app.log("The run was not started: you were typing. Enter /run again");
        return vec![Effect::Confirm(false)];
    }
    let most = match calls {
        0 => "no".into(),
        _ => format!("up to {calls}"),
    };
    app.log(format!(
        "This run makes {most} model calls. Open drafts and reviews: {open}"
    ));
    if calls > 0 {
        app.state = RunState::Confirming { calls };
        return Vec::new();
    }
    app.state = RunState::Running;
    vec![Effect::Confirm(true)]
}

fn run_ended(app: &mut App, lines: Vec<String>) -> Vec<Effect> {
    app.broken_run |= app.running.take().is_some();
    for line in lines {
        app.log(line);
    }
    if let Some(Question::Stop { quit }) = app.question {
        app.question = None;
        app.quit_after_run |= quit;
        app.log("The run ended before it was stopped");
    }
    app.state = RunState::Idle;
    app.mask_broken_run();
    let doctor = std::mem::take(&mut app.doctor);
    if std::mem::take(&mut app.quit_after_run) {
        vec![Effect::Quit]
    } else if !doctor && app.status.is_some() {
        vec![Effect::Refresh]
    } else {
        Vec::new()
    }
}

fn signal(app: &mut App) -> Vec<Effect> {
    if app.idle() {
        return vec![Effect::Quit];
    }
    app.question = None;
    app.quit_after_run = true;
    let effects = match app.state {
        RunState::Confirming { .. } => vec![Effect::Confirm(false), Effect::StopRun],
        RunState::Stopping => Vec::new(),
        _ => vec![Effect::StopRun],
    };
    app.state = RunState::Stopping;
    effects
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coordinator::{AgentStatus, ReviewTarget};
    use crate::protocol::AGENTS;

    fn press(app: &mut App, code: KeyCode) -> Vec<Effect> {
        update(app, Msg::Key(KeyEvent::new(code, KeyModifiers::NONE)))
    }

    fn ctrl_c(app: &mut App) -> Vec<Effect> {
        let key = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        update(app, Msg::Key(key))
    }

    fn enter(app: &mut App, line: &str) -> Vec<Effect> {
        for c in line.chars() {
            assert_eq!(press(app, KeyCode::Char(c)), []);
        }
        press(app, KeyCode::Enter)
    }

    fn status(draft: Slot) -> Status {
        Status {
            question: "Q".into(),
            fake: false,
            cancelled: false,
            agents: AGENTS.map(|agent| AgentStatus {
                agent,
                draft,
                reviews: [draft; 2],
            }),
            synthesis_ready: false,
        }
    }

    fn open() -> App {
        let mut app = App::default();
        update(&mut app, Msg::Refreshed(status(Slot::Open)));
        app
    }

    fn planned(app: &mut App, calls: usize) -> Vec<Effect> {
        let skipped = vec!["antigravity: not found".into()];
        update(
            app,
            Msg::Planned {
                calls,
                open: 9,
                skipped,
                manual: vec!["antigravity".into()],
            },
        )
    }

    fn confirming() -> App {
        let mut app = open();
        assert_eq!(enter(&mut app, "/run"), [Effect::StartRun]);
        assert_eq!(planned(&mut app, 4), []);
        app
    }

    fn running() -> App {
        let mut app = confirming();
        assert_eq!(press(&mut app, KeyCode::Char('y')), [Effect::Confirm(true)]);
        app
    }

    fn started(app: &mut App) -> Vec<Effect> {
        let agent = "claude".into();
        update(
            app,
            Msg::Started {
                agent,
                phase: Phase::Draft,
            },
        )
    }

    fn ended(app: &mut App) -> Vec<Effect> {
        let lines = vec!["Jobs: 1 succeeded, 0 failed".into()];
        update(app, Msg::RunEnded { lines })
    }

    fn logged(app: &App, text: &str) -> bool {
        app.log.iter().any(|line| line.contains(text))
    }

    fn summary(id: &str, error: Option<&str>) -> ProjectSummary {
        ProjectSummary {
            id: id.into(),
            question: format!("question {id}"),
            fake: false,
            cancelled: false,
            drafts: 0,
            reviews: 0,
            error: error.map(Into::into),
        }
    }

    #[test]
    fn text_creates_a_project_and_starts_a_run() {
        for (line, question, fake) in [
            ("Why?", "Why?", false),
            ("/new Why?", "Why?", false),
            ("/fake Why?", "Why?", true),
        ] {
            let mut app = App::default();
            let question = question.into();
            assert_eq!(
                enter(&mut app, line),
                [Effect::Create { question, fake }, Effect::StartRun]
            );
            assert_eq!(app.state, RunState::Checking);
            assert_eq!(app.input, "");
        }
    }

    #[test]
    fn run_needs_an_open_project() {
        for line in ["/run", "/verify", "/cancel", "/status"] {
            let mut app = App::default();
            assert_eq!(enter(&mut app, line), [], "{line}");
            assert!(logged(&app, "No project is open"), "{line}");
            assert_eq!(app.question, None);
        }
    }

    #[test]
    fn a_plan_with_calls_asks_and_only_y_confirms() {
        let mut app = confirming();
        assert_eq!(app.state, RunState::Confirming { calls: 4 });
        assert!(logged(&app, "up to 4 model calls"));
        assert!(logged(&app, "Not used: antigravity: not found"));
        assert!(app.prompt().unwrap().contains('4'));
        assert_eq!(press(&mut app, KeyCode::Char('y')), [Effect::Confirm(true)]);
        assert_eq!(app.state, RunState::Running);

        for code in [
            KeyCode::Char('n'),
            KeyCode::Char('Y'),
            KeyCode::Char('/'),
            KeyCode::Enter,
            KeyCode::Esc,
        ] {
            let mut app = confirming();
            assert_eq!(press(&mut app, code), [Effect::Confirm(false)], "{code:?}");
            assert_eq!(app.state, RunState::Stopping);
            assert_eq!(press(&mut app, KeyCode::Char('y')), []);
        }
        for modifiers in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            let mut app = confirming();
            let key = KeyEvent::new(KeyCode::Char('y'), modifiers);
            assert_eq!(update(&mut app, Msg::Key(key)), [Effect::Confirm(false)]);
        }
        let mut app = confirming();
        assert_eq!(ctrl_c(&mut app), [Effect::Confirm(false)]);
    }

    #[test]
    fn key_releases_are_ignored() {
        let mut app = confirming();
        let mut key = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
        key.kind = KeyEventKind::Release;
        assert_eq!(update(&mut app, Msg::Key(key)), []);
        assert_eq!(app.state, RunState::Confirming { calls: 4 });
    }

    #[test]
    fn pasted_text_never_answers_or_runs() {
        let paste = || Msg::Paste("y\n/run\n".into());
        for mut app in [confirming(), running(), open()] {
            let state = app.state;
            assert_eq!(update(&mut app, paste()), []);
            assert_eq!(app.state, state);
        }
        let mut app = running();
        ctrl_c(&mut app);
        assert_eq!(update(&mut app, paste()), []);
        assert_eq!(app.question, Some(Question::Stop { quit: false }));
        assert_eq!(app.input, "");

        let mut app = open();
        update(&mut app, Msg::Paste("a\tb\x1b\u{202e}".into()));
        assert_eq!(app.input, "a b");
    }

    #[test]
    fn a_paste_of_several_lines_never_becomes_a_question() {
        let mut app = App::default();
        update(&mut app, Msg::Refreshed(status(Slot::Done)));
        enter(&mut app, "/submit codex");
        for text in ["An answer\nin lines", "a\rb", "a\r\n", "a\u{2028}b"] {
            let lines = app.log.len();
            assert_eq!(update(&mut app, Msg::Paste(text.into())), []);
            assert_eq!((app.input.as_str(), app.log.len()), ("", lines + 1));
            assert_eq!(press(&mut app, KeyCode::Enter), [], "{text:?}");
        }
        assert!(logged(&app, "Not pasted"));

        for c in "/new ".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        update(&mut app, Msg::Paste("a\nb".into()));
        assert_eq!(app.input, "/new ");
        update(&mut app, Msg::Paste("Why?".into()));
        assert_eq!(press(&mut app, KeyCode::Enter).len(), 2);

        // Under the list, the refusal could not be seen.
        let mut app = open();
        update(&mut app, Msg::Listed(vec![summary("a", None)]));
        update(&mut app, Msg::Paste("a\nb".into()));
        assert!(app.picker.is_none());
    }

    /// Each kind of question, in the state in which it is asked.
    fn asking() -> Vec<App> {
        let mut cancel = open();
        enter(&mut cancel, "/cancel");
        let mut stop = running();
        enter(&mut stop, "/stop");
        let mut delete = open();
        update(&mut delete, Msg::Saved("runs/prompt-1.md".into()));
        enter(&mut delete, "/run");
        update(
            &mut delete,
            Msg::SavedFiles(vec!["runs/prompt-1.md".into()]),
        );
        vec![confirming(), cancel, stop, delete]
    }

    fn creates(effects: &[Effect]) -> bool {
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::Create { .. } | Effect::FindSaved))
    }

    #[test]
    fn a_typed_answer_never_creates_a_project() {
        for word in [
            "yes",
            "no",
            "Yes",
            "NO",
            "y",
            "n",
            "yeah",
            "nope",
            "no thanks",
            "yes please",
            "yes, do it",
            "yES please",
            "maybe",
        ] {
            for at_once in [false, true] {
                for mut app in asking() {
                    let mut effects = Vec::new();
                    for c in word.chars() {
                        effects.extend(press(&mut app, KeyCode::Char(c)));
                    }
                    if at_once {
                        ended(&mut app);
                    }
                    effects.extend(press(&mut app, KeyCode::Enter));
                    assert!(!creates(&effects), "{word}: {effects:?}");
                    assert_eq!(app.input, "", "{word}");
                    let yes = effects.contains(&Effect::Confirm(true));
                    assert!(!yes || word.starts_with('y'));
                    // The next line counts again.
                    ended(&mut app);
                    let next = enter(&mut app, "Why is it so?");
                    assert!(creates(&next), "{word}: {next:?}");
                }
            }
        }
        // The question may have closed by itself, or not be asked yet.
        for word in ["yes", "No", "y", "N"] {
            let mut app = open();
            assert_eq!(enter(&mut app, word), []);
            assert!(logged(&app, "/new"));
        }
    }

    #[test]
    fn a_kept_question_is_not_sent_by_the_rest_of_the_answer() {
        let mut app = open();
        update(&mut app, Msg::Saved("runs/prompt-1.md".into()));
        enter(&mut app, "Why?");
        let files = || Msg::SavedFiles(vec!["runs/prompt-1.md".into()]);
        update(&mut app, files());
        assert_eq!(enter(&mut app, "no"), []);
        assert_eq!(app.input, "Why?");
        assert_eq!(press(&mut app, KeyCode::Enter), [Effect::FindSaved]);

        update(&mut app, files());
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(enter(&mut app, "/status"), [Effect::ShowStatus]);
        assert!(logged(&app, "Not entered: Why?"));
    }

    #[test]
    fn stray_keys_do_not_join_a_command() {
        for mut app in asking() {
            for c in "xyz".chars() {
                press(&mut app, KeyCode::Char(c));
            }
            assert_eq!(app.input, "");
            assert_eq!(enter(&mut app, "/status"), [Effect::ShowStatus]);
        }
        // What was typed before the question does not join it either.
        for keys in ["/status", "n/status", "y/status"] {
            let mut app = running();
            press(&mut app, KeyCode::Char('w'));
            ctrl_c(&mut app);
            for c in keys.chars() {
                press(&mut app, KeyCode::Char(c));
            }
            assert_eq!(press(&mut app, KeyCode::Enter), [Effect::ShowStatus]);
            assert!(logged(&app, "Not entered: w"));
        }
    }

    #[test]
    fn esc_ends_the_discarding_and_clears_nothing() {
        let mut app = confirming();
        press(&mut app, KeyCode::Char('n'));
        press(&mut app, KeyCode::Esc);
        ended(&mut app);
        assert_eq!(enter(&mut app, "Why?").len(), 2);
    }

    #[test]
    fn letters_after_an_answer_do_not_save_the_document() {
        for word in ["yes", "nos"] {
            let mut app = running();
            show(&mut app, "text");
            ctrl_c(&mut app);
            press(&mut app, KeyCode::Char(word.chars().next().unwrap()));
            ended(&mut app);
            assert_eq!(enter(&mut app, &word[1..]), []);
            assert_eq!(app.input, "");
        }
    }

    #[test]
    fn a_plan_says_which_agents_are_manual() {
        let mut app = confirming();
        assert_eq!(app.manual, ["antigravity"]);
        let plan = || Msg::Planned {
            calls: 0,
            open: 9,
            skipped: Vec::new(),
            manual: Vec::new(),
        };
        app.status.as_mut().unwrap().fake = true;
        update(&mut app, plan());
        assert_eq!(app.manual, ["antigravity"]);
        app.status.as_mut().unwrap().fake = false;
        update(&mut app, plan());
        assert!(app.manual.is_empty());
    }

    #[test]
    fn a_plan_without_calls_runs_without_asking() {
        let mut app = open();
        enter(&mut app, "/run");
        assert_eq!(planned(&mut app, 0), [Effect::Confirm(true)]);
        assert_eq!(app.state, RunState::Running);
    }

    #[test]
    fn an_unexpected_plan_is_refused() {
        let mut app = open();
        assert_eq!(planned(&mut app, 0), [Effect::Confirm(false)]);
        assert_eq!(app.state, RunState::Idle);
    }

    #[test]
    fn busy_refuses_what_changes_or_checks_things() {
        for line in [
            "/run",
            "/doctor",
            "/verify",
            "/cancel",
            "/new x",
            "/fake x",
            "/open x",
            "/submit codex",
            "/review codex",
            "/packet codex",
            "/synthesis",
            "plain text",
        ] {
            let mut stopping = confirming();
            press(&mut stopping, KeyCode::Esc);
            let mut checking = open();
            enter(&mut checking, "/run");
            for mut app in [checking, running(), stopping] {
                let (state, lines) = (app.state, app.log.len());
                assert_eq!(enter(&mut app, line), [], "{line} in {state:?}");
                assert_eq!(app.state, state);
                assert_eq!(app.question, None);
                assert_eq!(app.log.len(), lines + 1, "{line}");
            }
        }
    }

    #[test]
    fn viewing_is_allowed_while_busy() {
        let mut app = running();
        assert_eq!(enter(&mut app, "/status"), [Effect::ShowStatus]);
        assert_eq!(enter(&mut app, "/projects"), [Effect::ListProjects]);
        assert_eq!(enter(&mut app, "/help"), []);
        assert!(logged(&app, "/synthesis"));
    }

    fn control(app: &mut App, c: char) -> Vec<Effect> {
        let key = KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
        update(app, Msg::Key(key))
    }

    const ALIAS: &str = "0a1b2c3d-0000-4000-8000-000000000001";

    fn show(app: &mut App, body: &str) {
        let (title, body) = ("Research prompt".into(), body.into());
        assert_eq!(update(app, Msg::Document { title, body }), []);
        assert!(matches!(app.overlay, Some(Overlay::Document(_))));
    }

    fn targets(app: &mut App, done: [bool; 2]) {
        let target = |done| ReviewTarget {
            alias: ALIAS.into(),
            done,
        };
        let (agent, targets) = ("codex".into(), done.map(target).into());
        assert_eq!(update(app, Msg::Targets { agent, targets }), []);
    }

    fn pasted(app: &App) -> String {
        match &app.overlay {
            Some(Overlay::Paste(area)) => area.text.body(),
            other => panic!("no paste area: {other:?}"),
        }
    }

    #[test]
    fn documents_need_a_project_and_only_the_prompt_is_shown_while_busy() {
        for (line, effect) in [
            ("/prompt", Effect::ShowPrompt),
            ("/packet codex", Effect::ShowPacket("codex".into())),
            ("/synthesis", Effect::ShowSynthesis),
        ] {
            let mut app = App::default();
            assert_eq!(enter(&mut app, line), [], "{line}");
            assert!(logged(&app, "No project is open"), "{line}");
            assert_eq!(enter(&mut open(), line), [effect], "{line}");
            // The others are read from files, whose access times an agent can watch.
            let shown = usize::from(line == "/prompt");
            assert_eq!(enter(&mut running(), line).len(), shown, "{line}");
        }
    }

    #[test]
    fn a_document_is_copied_saved_and_closed() {
        let mut app = open();
        show(&mut app, "text");
        assert_eq!(press(&mut app, KeyCode::Char('c')), [Effect::Copy]);
        assert_eq!(press(&mut app, KeyCode::Char('s')), [Effect::Save]);
        for code in [KeyCode::Char('x'), KeyCode::Enter, KeyCode::Tab] {
            assert_eq!(press(&mut app, code), []);
        }
        assert_eq!(update(&mut app, Msg::Paste("/quit\n".into())), []);
        assert_eq!(app.input, "");
        press(&mut app, KeyCode::Esc);
        assert!(app.overlay.is_none());

        // Otherwise the letters of a command would copy and save.
        show(&mut app, "text");
        assert_eq!(enter(&mut app, "/submit codex"), []);
        assert_eq!(pasted(&app), "");
    }

    #[test]
    fn a_command_typed_over_a_question_closes_the_document() {
        let mut app = running();
        show(&mut app, "text");
        ctrl_c(&mut app);
        assert_eq!(enter(&mut app, "/status"), [Effect::ShowStatus]);
    }

    #[test]
    fn a_document_is_saved_once() {
        let mut app = open();
        show(&mut app, "text");
        assert_eq!(press(&mut app, KeyCode::Char('s')), [Effect::Save]);
        // Not saved, for example because the disk is full.
        assert_eq!(press(&mut app, KeyCode::Char('s')), [Effect::Save]);
        update(&mut app, Msg::Saved("runs/prompt-1.md".into()));
        let lines = app.log.len();
        assert_eq!(press(&mut app, KeyCode::Char('s')), []);
        assert!(app.notice.as_ref().unwrap().contains("Saved already"));
        assert_eq!(app.log.len(), lines);
        show(&mut app, "text");
        assert_eq!(press(&mut app, KeyCode::Char('s')), [Effect::Save]);
    }

    #[test]
    fn a_question_that_waits_for_the_deletion_is_kept() {
        let refused = |line: &str, answer| {
            let mut app = open();
            update(&mut app, Msg::Saved("runs/prompt-1.md".into()));
            enter(&mut app, line);
            update(&mut app, Msg::SavedFiles(vec!["runs/prompt-1.md".into()]));
            assert_eq!(press(&mut app, answer), []);
            app
        };
        for (line, kept) in [
            ("Why?", "Why?"),
            ("/new Why?", "Why?"),
            ("/new /etc?", "/new /etc?"),
            ("/new yes", "/new yes"),
            ("/fake Why?", "/fake Why?"),
            ("/run", ""),
        ] {
            for answer in [KeyCode::Char('n'), KeyCode::Char('Y'), KeyCode::Esc] {
                assert_eq!(refused(line, answer).input, kept, "{line}");
            }
        }
        // A command typed over the question must not be added to it.
        let app = refused("Why?", KeyCode::Char('/'));
        assert_eq!(app.input, "/");
        assert!(logged(&app, "Not started: Why?"));
    }

    #[test]
    fn save_is_refused_while_running() {
        let mut checking = open();
        enter(&mut checking, "/run");
        let mut stopping = confirming();
        press(&mut stopping, KeyCode::Esc);
        for mut app in [checking, running(), stopping] {
            show(&mut app, "text");
            assert_eq!(press(&mut app, KeyCode::Char('s')), []);
            assert!(logged(&app, "Not now"));
            assert_eq!(press(&mut app, KeyCode::Char('c')), [Effect::Copy]);
        }
    }

    #[test]
    fn a_document_starts_at_its_top_and_scrolls() {
        let mut app = open();
        resize(&mut app, 40, 20);
        let scroll = |app: &App| match &app.overlay {
            Some(Overlay::Document(document)) => document.text.scroll,
            other => panic!("{other:?}"),
        };
        show(&mut app, "short");
        assert_eq!(scroll(&app), None);
        show(&mut app, &"line\n".repeat(100));
        let (top, _) = scroll(&app).unwrap();
        press(&mut app, KeyCode::Down);
        assert_eq!(scroll(&app), Some((top + 1, 0)));
        press(&mut app, KeyCode::PageDown);
        assert_eq!(scroll(&app), Some((2 * top + 2, 0)));
        for _ in 0..3 {
            press(&mut app, KeyCode::PageUp);
        }
        assert_eq!(scroll(&app), Some((top, 0)));
        assert_eq!(app.scroll, None, "the log stays where it is");
    }

    #[test]
    fn a_pasted_draft_is_text_until_it_is_sent() {
        let mut app = open();
        assert_eq!(enter(&mut app, "/submit codex"), []);
        let text = "one\r\n/quit\n/run\n";
        assert_eq!(update(&mut app, Msg::Paste(text.into())), []);
        assert_eq!(enter(&mut app, "/quit"), []);
        let body = "one\n/quit\n/run\n/quit\n".to_owned();
        assert_eq!(pasted(&app), body);
        let agent = "codex".into();
        assert_eq!(control(&mut app, 'd'), [Effect::Submit { agent, body }]);

        // A refused text can be corrected.
        update(&mut app, Msg::Log("Artifact is larger".into()));
        assert!(pasted(&app).starts_with("one"));
        let recorded = |app: &mut App| {
            let (agent, phase) = ("codex".into(), Phase::Draft);
            update(app, Msg::Recorded { agent, phase })
        };
        recorded(&mut app);
        assert!(app.overlay.is_none());
        assert!(logged(&app, "Recorded: codex draft"));

        enter(&mut app, "/submit claude");
        update(&mut app, Msg::Paste("text".into()));
        assert_eq!(press(&mut app, KeyCode::Esc), []);
        assert!(app.overlay.is_none() && logged(&app, "Discarded"));
    }

    #[test]
    fn a_file_is_submitted_without_a_paste_area() {
        let mut app = open();
        let (agent, path) = ("codex".into(), "my answer.md".into());
        assert_eq!(
            enter(&mut app, "/submit codex my answer.md"),
            [Effect::SubmitFile { agent, path }]
        );
        assert!(app.overlay.is_none());
    }

    #[test]
    fn work_that_cannot_be_recorded_is_refused_early() {
        let mut app = App::default();
        update(&mut app, Msg::Refreshed(status(Slot::Done)));
        for line in ["/submit codex", "/submit codex x.md"] {
            assert_eq!(enter(&mut app, line), []);
            assert!(app.overlay.is_none());
        }
        assert!(logged(&app, "is in already"));
        app.status.as_mut().unwrap().cancelled = true;
        assert_eq!(enter(&mut app, "/review codex"), []);
        assert_eq!(enter(&mut app, "/submit codex"), []);
        assert!(logged(&app, "is cancelled"));
    }

    #[test]
    fn a_review_asks_which_draft() {
        let mut app = open();
        let list = Effect::ListTargets("codex".into());
        assert_eq!(enter(&mut app, "/review codex"), [list]);
        targets(&mut app, [true, false]);
        press(&mut app, KeyCode::Up);
        assert_eq!(press(&mut app, KeyCode::Enter), []);
        assert!(logged(&app, "is in already"));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Enter), []);
        update(&mut app, Msg::Paste("good".into()));
        assert_eq!(
            control(&mut app, 'd'),
            [Effect::Review {
                agent: "codex".into(),
                alias: ALIAS.into(),
                body: "good".into()
            }]
        );
        assert!(!logged(&app, &ALIAS[..8]));

        let mut app = open();
        targets(&mut app, [false, false]);
        update(&mut app, Msg::Paste("an answer".into()));
        assert_eq!(app.input, "");
        press(&mut app, KeyCode::Esc);
        assert!(app.overlay.is_none());
        targets(&mut app, [false, false]);
        assert_eq!(enter(&mut app, "/status"), [Effect::ShowStatus]);
        assert!(app.overlay.is_none());
        targets(&mut app, [true, true]);
        assert!(app.overlay.is_none() && logged(&app, "Both reviews"));
    }

    #[test]
    fn run_asks_to_delete_saved_files() {
        let create = || Effect::Create {
            question: "Why?".into(),
            fake: false,
        };
        let saved = || {
            let mut app = open();
            update(&mut app, Msg::Saved("runs/prompt-1.md".into()));
            assert!(logged(&app, "delete it before the next run"));
            app
        };
        let found = || Msg::SavedFiles(vec!["runs/prompt-1.md".into()]);
        for (line, start) in [
            ("/run", vec![Effect::StartRun]),
            ("Why?", vec![create(), Effect::StartRun]),
        ] {
            // The owner has moved them.
            let mut app = saved();
            assert_eq!(enter(&mut app, line), [Effect::FindSaved]);
            assert_eq!(update(&mut app, Msg::SavedFiles(Vec::new())), start);
            assert_eq!(app.state, RunState::Checking);

            let mut app = saved();
            enter(&mut app, line);
            assert_eq!(update(&mut app, found()), []);
            assert_eq!(app.question, Some(Question::DeleteSaved(1)));
            let mut all = vec![Effect::DeleteSaved];
            all.extend(start);
            assert_eq!(press(&mut app, KeyCode::Char('y')), all);
            assert_eq!(app.state, RunState::Checking);

            let mut app = saved();
            enter(&mut app, line);
            update(&mut app, found());
            assert_eq!(press(&mut app, KeyCode::Char('n')), []);
            assert_eq!((app.question, app.state), (None, RunState::Idle));
            assert!(logged(&app, "was not started"));
            assert_eq!(enter(&mut app, "/run"), [Effect::FindSaved]);
        }
    }

    #[test]
    fn mistyped_commands_are_logged() {
        let mut app = open();
        assert_eq!(enter(&mut app, "/rnu"), []);
        assert!(logged(&app, "/rnu"));
        assert_eq!(app.state, RunState::Idle);
        let lines = app.log.len();
        assert_eq!(enter(&mut app, "  "), []);
        assert_eq!(app.log.len(), lines);
    }

    #[test]
    fn stop_asks_and_warns_about_the_attempt() {
        let mut app = running();
        assert_eq!(enter(&mut app, "/stop"), []);
        assert!(app.prompt().unwrap().contains("one of its three attempts"));
        assert_eq!(press(&mut app, KeyCode::Char('n')), []);
        assert_eq!((app.question, app.state), (None, RunState::Running));

        enter(&mut app, "/stop");
        assert_eq!(press(&mut app, KeyCode::Char('y')), [Effect::StopRun]);
        assert_eq!(app.state, RunState::Stopping);
        assert_eq!(ctrl_c(&mut app), []);
        assert_eq!(enter(&mut app, "/stop"), []);
        assert_eq!(ended(&mut app), [Effect::Refresh]);
        assert_eq!(app.state, RunState::Idle);
    }

    #[test]
    fn a_second_ctrl_c_does_not_ask() {
        let mut app = running();
        assert_eq!(ctrl_c(&mut app), []);
        assert_eq!(app.question, Some(Question::Stop { quit: false }));
        assert_eq!(ctrl_c(&mut app), [Effect::StopRun]);
        assert_eq!(ended(&mut app), [Effect::Refresh]);
    }

    #[test]
    fn quit_while_running_stops_first() {
        let mut app = running();
        assert_eq!(enter(&mut app, "/quit"), []);
        assert_eq!(press(&mut app, KeyCode::Char('y')), [Effect::StopRun]);
        assert_eq!(ended(&mut app), [Effect::Quit]);
    }

    #[test]
    fn quit_while_stopping_waits_for_the_end() {
        let mut app = confirming();
        press(&mut app, KeyCode::Esc);
        assert_eq!(enter(&mut app, "/quit"), []);
        assert_eq!(ended(&mut app), [Effect::Quit]);
    }

    #[test]
    fn idle_quits_at_once() {
        assert_eq!(ctrl_c(&mut open()), [Effect::Quit]);
        assert_eq!(enter(&mut open(), "/quit"), [Effect::Quit]);
        assert_eq!(update(&mut open(), Msg::Signal), [Effect::Quit]);
    }

    #[test]
    fn a_signal_stops_and_then_quits() {
        let mut app = running();
        assert_eq!(update(&mut app, Msg::Signal), [Effect::StopRun]);
        assert_eq!(update(&mut app, Msg::Signal), []);
        assert_eq!(ended(&mut app), [Effect::Quit]);

        let mut app = confirming();
        assert_eq!(
            update(&mut app, Msg::Signal),
            [Effect::Confirm(false), Effect::StopRun]
        );
        assert_eq!(ended(&mut app), [Effect::Quit]);
    }

    #[test]
    fn a_plan_arriving_during_a_stop_question_is_refused() {
        // An unanswered /quit does not quit.
        for line in ["/stop", "/quit"] {
            let mut app = open();
            enter(&mut app, "/run");
            enter(&mut app, line);
            assert!(app.question.is_some());
            assert_eq!(planned(&mut app, 4), [Effect::Confirm(false)]);
            assert_eq!((app.question, app.state), (None, RunState::Stopping));
            assert_eq!(press(&mut app, KeyCode::Char('y')), []);
            assert_eq!(ended(&mut app), [Effect::Refresh], "{line}");
        }
    }

    #[test]
    fn a_command_typed_over_a_question_is_kept() {
        let mut app = open();
        enter(&mut app, "/cancel");
        assert_eq!(enter(&mut app, "/run"), [Effect::StartRun]);

        let mut app = confirming();
        assert_eq!(
            press(&mut app, KeyCode::Char('/')),
            [Effect::Confirm(false)]
        );
        for c in "quit".chars() {
            assert_eq!(press(&mut app, KeyCode::Char(c)), []);
        }
        ended(&mut app);
        assert_eq!(press(&mut app, KeyCode::Enter), [Effect::Quit]);

        let mut app = running();
        enter(&mut app, "/stop");
        assert_eq!(enter(&mut app, "/status"), [Effect::ShowStatus]);

        for answer in ['y', 'Y', 'n', 'N'] {
            let mut app = confirming();
            press(&mut app, KeyCode::Char(answer));
            assert_eq!(app.input, "", "{answer}");
        }
        let mut app = confirming();
        ctrl_c(&mut app);
        assert_eq!(app.input, "");
    }

    #[test]
    fn a_plan_arriving_while_the_owner_types_is_refused() {
        let mut app = open();
        enter(&mut app, "/run");
        press(&mut app, KeyCode::Char('w'));
        press(&mut app, KeyCode::Char('h'));
        assert_eq!(planned(&mut app, 4), [Effect::Confirm(false)]);
        assert_eq!(app.state, RunState::Stopping);
        assert!(logged(&app, "/run again"));
        assert_eq!(press(&mut app, KeyCode::Char('y')), []);
        assert_eq!(app.input, "why");

        // Without calls there is nothing to confirm by accident.
        let mut app = open();
        enter(&mut app, "/run");
        press(&mut app, KeyCode::Char('w'));
        assert_eq!(planned(&mut app, 0), [Effect::Confirm(true)]);
    }

    #[test]
    fn a_plan_arriving_in_the_middle_of_an_answer_is_refused() {
        let answered = |word: &str| {
            let mut app = open();
            enter(&mut app, "/run");
            enter(&mut app, "/stop");
            for c in word.chars() {
                press(&mut app, KeyCode::Char(c));
            }
            app
        };
        for word in ["not yet", "no", "w"] {
            let mut app = answered(word);
            assert_eq!(planned(&mut app, 4), [Effect::Confirm(false)], "{word}");
            assert!(logged(&app, "/run again"));
            assert_eq!(press(&mut app, KeyCode::Char('y')), []);
            assert_eq!(app.state, RunState::Stopping);
        }
        // Neither a whole answer nor a finished line is typing.
        let mut finished = answered("not yet");
        press(&mut finished, KeyCode::Enter);
        for mut app in [answered("n"), answered("N"), finished] {
            assert_eq!(planned(&mut app, 4), []);
            assert_eq!(app.state, RunState::Confirming { calls: 4 });
        }
        assert_eq!(planned(&mut answered("not"), 0), [Effect::Confirm(true)]);
    }

    #[test]
    fn only_a_key_press_answers_a_question() {
        let mut key = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
        key.kind = KeyEventKind::Repeat;
        let mut app = confirming();
        assert_eq!(update(&mut app, Msg::Key(key)), []);
        assert_eq!(app.state, RunState::Confirming { calls: 4 });
        let mut app = open();
        enter(&mut app, "/cancel");
        assert_eq!(update(&mut app, Msg::Key(key)), []);
        assert_eq!(app.question, Some(Question::CancelProject));
    }

    #[test]
    fn a_late_start_is_ignored() {
        let mut app = open();
        assert_eq!(started(&mut app), []);
        assert_eq!(app.running, None);
        assert!(!logged(&app, "Started"));
    }

    #[test]
    fn a_stopped_check_refuses_the_late_plan() {
        let mut app = open();
        enter(&mut app, "/run");
        ctrl_c(&mut app);
        assert_eq!(ctrl_c(&mut app), [Effect::StopRun]);
        assert_eq!(planned(&mut app, 0), [Effect::Confirm(false)]);
        assert_eq!(app.state, RunState::Stopping);
    }

    #[test]
    fn the_end_of_a_run_answers_the_stop_question() {
        for (line, end) in [("/stop", Effect::Refresh), ("/quit", Effect::Quit)] {
            let mut app = running();
            enter(&mut app, line);
            assert_eq!(ended(&mut app), [end], "{line}");
            assert_eq!((app.question, app.state), (None, RunState::Idle));
            assert!(logged(&app, "ended before it was stopped"));
            assert!(logged(&app, "Jobs: 1 succeeded"));
        }
    }

    #[test]
    fn jobs_are_reported_and_refresh_the_status() {
        let mut app = running();
        assert_eq!(started(&mut app), [Effect::Refresh]);
        assert_eq!(app.running, Some(("claude".into(), Phase::Draft)));
        let finished = Msg::Finished {
            agent: "claude".into(),
            phase: Phase::Draft,
            failure: Some("timed out".into()),
        };
        assert_eq!(update(&mut app, finished), [Effect::Refresh]);
        assert_eq!(app.running, None);
        assert!(logged(&app, "Started: claude draft"));
        assert!(logged(&app, "Failed: claude draft: timed out"));
    }

    #[test]
    fn no_job_stays_running_after_the_run_ended() {
        let mut app = running();
        started(&mut app);
        update(&mut app, Msg::Refreshed(status(Slot::Running)));
        ended(&mut app);
        assert_eq!(app.running, None);
        let marked =
            |app: &App| {
                app.status.as_ref().unwrap().agents.iter().any(|agent| {
                    agent.draft == Slot::Running || agent.reviews.contains(&Slot::Running)
                })
            };
        assert!(!marked(&app));
        // The log of a broken run still says that the job runs.
        update(&mut app, Msg::Refreshed(status(Slot::Running)));
        assert!(!marked(&app));
        // Neither a failed open nor a failed create shows another project.
        enter(&mut app, "/open x");
        update(&mut app, Msg::Refreshed(status(Slot::Running)));
        assert!(!marked(&app));
        enter(&mut app, "Why?");
        ended(&mut app);
        update(&mut app, Msg::Refreshed(status(Slot::Running)));
        assert!(!marked(&app));
        // Another process may run a project that is opened later.
        let mut other = status(Slot::Running);
        other.question = "Other".into();
        enter(&mut app, "/open y");
        update(&mut app, Msg::Refreshed(other));
        assert!(marked(&app));
    }

    #[test]
    fn a_locked_run_shows_running_jobs_again() {
        let mut app = running();
        started(&mut app);
        ended(&mut app);
        enter(&mut app, "/run");
        update(&mut app, Msg::Refreshed(status(Slot::Running)));
        let draft = |app: &App| app.status.as_ref().unwrap().agents[0].draft;
        assert_eq!(draft(&app), Slot::Failed);
        planned(&mut app, 0);
        update(&mut app, Msg::Refreshed(status(Slot::Running)));
        assert_eq!(draft(&app), Slot::Running);
    }

    #[test]
    fn cancel_asks_first() {
        let mut app = open();
        assert_eq!(enter(&mut app, "/cancel"), []);
        assert_eq!(app.question, Some(Question::CancelProject));
        assert_eq!(update(&mut app, Msg::Paste("y".into())), []);
        assert_eq!(press(&mut app, KeyCode::Char('y')), [Effect::CancelProject]);
        for answer in [KeyCode::Char('n'), KeyCode::Enter, KeyCode::Esc] {
            enter(&mut app, "/cancel");
            assert_eq!(press(&mut app, answer), []);
            assert_eq!(app.question, None);
        }
        enter(&mut app, "/cancel");
        assert_eq!(ctrl_c(&mut app), []);
        assert_eq!(app.question, None);
    }

    #[test]
    fn verify_and_doctor() {
        let mut app = open();
        assert_eq!(enter(&mut app, "/verify"), [Effect::Verify]);
        assert_eq!(enter(&mut app, "/doctor"), [Effect::Doctor]);
        assert_eq!(app.state, RunState::Checking);
        assert_eq!(ended(&mut app), []);
        assert_eq!(app.state, RunState::Idle);
    }

    #[test]
    fn a_project_is_picked_from_the_list() {
        let mut app = App::default();
        assert_eq!(enter(&mut app, "/projects"), [Effect::ListProjects]);
        let list = vec![summary("a", None), summary("b", Some("damaged"))];
        assert_eq!(update(&mut app, Msg::Listed(list)), []);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        assert_eq!(press(&mut app, KeyCode::Enter), []);
        assert!(logged(&app, "damaged"));
        press(&mut app, KeyCode::Up);
        assert_eq!(press(&mut app, KeyCode::Enter), [Effect::Open("a".into())]);
        assert!(app.picker.is_none());
    }

    #[test]
    fn the_list_cannot_open_a_project_while_busy() {
        let mut app = running();
        update(&mut app, Msg::Listed(vec![summary("a", None)]));
        assert_eq!(press(&mut app, KeyCode::Enter), []);
        press(&mut app, KeyCode::Esc);
        assert!(app.picker.is_none());
        update(&mut app, Msg::Listed(Vec::new()));
        assert!(app.picker.is_none());
        assert!(logged(&app, "No projects"));
    }

    #[test]
    fn a_listed_project_shows_why_it_cannot_be_read() {
        assert!(project_line(&summary("a", None)).contains("question a"));
        let line = project_line(&summary("b", Some("damaged")));
        assert!(line.contains('b') && line.contains("damaged"));
    }

    fn resize(app: &mut App, width: u16, height: u16) {
        assert_eq!(update(app, Msg::Resize { width, height }), []);
    }

    #[test]
    fn y_is_refused_while_the_window_is_too_small() {
        for (width, height) in [(19, 40), (80, 1), (0, 0)] {
            let mut app = confirming();
            resize(&mut app, width, height);
            assert_eq!(press(&mut app, KeyCode::Char('y')), []);
            assert_eq!(app.state, RunState::Confirming { calls: 4 });
            assert!(logged(&app, "too small to confirm"));
            assert_eq!(app.input, "");
            resize(&mut app, 20, 2);
            assert_eq!(press(&mut app, KeyCode::Char('y')), [Effect::Confirm(true)]);

            let mut app = running();
            enter(&mut app, "/stop");
            resize(&mut app, width, height);
            assert_eq!(press(&mut app, KeyCode::Char('y')), []);
            assert_eq!(app.question, Some(Question::Stop { quit: false }));
            assert_eq!(press(&mut app, KeyCode::Char('n')), []);
            assert_eq!(app.question, None);
            // A second Ctrl-C does not depend on reading the question.
            ctrl_c(&mut app);
            assert_eq!(ctrl_c(&mut app), [Effect::StopRun]);

            let mut app = open();
            enter(&mut app, "/cancel");
            resize(&mut app, width, height);
            assert_eq!(press(&mut app, KeyCode::Char('y')), []);
            assert_eq!(app.question, Some(Question::CancelProject));
        }
    }

    #[test]
    fn editing_completion_and_scrolling() {
        let mut app = App::default();
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Char('d'));
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.input, "/doctor");
        press(&mut app, KeyCode::Backspace);
        assert_eq!(app.input, "/docto");
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.input, "");

        update(&mut app, Msg::Log("one\ntwo".into()));
        assert_eq!(app.log, ["one", "two"]);
        press(&mut app, KeyCode::PageUp);
        assert_eq!(app.scroll, None, "everything fits");
        update(&mut app, Msg::Log("line\n".repeat(30)));
        press(&mut app, KeyCode::PageUp);
        assert!(app.scroll.is_some());
        let anchor = app.scroll;
        update(&mut app, Msg::Log("newer".into()));
        assert_eq!(app.scroll, anchor, "a scrolled view stays where it is");
        press(&mut app, KeyCode::PageDown);
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.scroll, None);
    }
}
