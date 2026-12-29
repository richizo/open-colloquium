//! State of the terminal interface. `update` does no I/O and reads no clock: it changes `App` and
//! returns what the runtime has to do.

use crate::{
    coordinator::{phase_name, sanitize, ProjectSummary, Slot, Status},
    protocol::Phase,
    tui::{
        command::{complete, parse, Input},
        view::{layout, log_line},
    },
};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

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
    Stop { quit: bool },
    CancelProject,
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
    pub scroll: Option<(usize, usize)>,
    /// Width and height of the terminal; unknown until the first `Resize`.
    size: Option<(u16, u16)>,
    pub state: RunState,
    pub question: Option<Question>,
    /// The open project.
    pub status: Option<Status>,
    /// The job that is running now.
    pub running: Option<(String, Phase)>,
    pub picker: Option<Picker>,
    /// The agents that the last run of a real project had no provider for.
    pub manual: Vec<String>,
    quit_after_run: bool,
    /// The worker is a doctor check.
    doctor: bool,
    /// A run ended in the middle of a job, so the database still says that the job runs.
    broken_run: bool,
}

/// The page while the size is unknown.
const PAGE: usize = 10;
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
Tab completes a command; PageUp and PageDown scroll.";

impl App {
    /// The open yes-or-no question.
    pub fn prompt(&self) -> Option<String> {
        if let RunState::Confirming { calls } = self.state {
            return Some(format!("Run with up to {calls} model calls? [y/N]"));
        }
        Some(match self.question? {
            Question::CancelProject => "Cancel this project for good? [y/N]".into(),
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
            Question::Stop { quit } => {
                let what = if self.doctor { "Wait" } else { "Stop" };
                let quit = if quit { " and quit" } else { "" };
                format!("{what}{quit}? [y/N]")
            }
        })
    }

    fn readable(&self) -> bool {
        self.size
            .is_none_or(|(width, height)| width >= MIN_WIDTH && height >= MIN_HEIGHT)
    }

    /// How many rows the log line takes on the screen.
    fn rows(&self, line: usize) -> usize {
        let width = self.size.map_or(usize::MAX, |(width, _)| width.into());
        log_line(&self.log[line], width.max(1)).len()
    }

    /// The row that is `count` rows before this one, or the first.
    fn back(&self, (mut line, mut row): (usize, usize), mut count: usize) -> (usize, usize) {
        while count > row {
            if line == 0 {
                return (0, 0);
            }
            count -= row + 1;
            line -= 1;
            row = self.rows(line) - 1;
        }
        (line, row - count)
    }

    /// The row that is `count` rows after this one, if the log goes that far.
    fn forward(
        &self,
        (mut line, mut row): (usize, usize),
        mut count: usize,
    ) -> Option<(usize, usize)> {
        loop {
            let left = self.rows(line) - 1 - row;
            if count <= left {
                return Some((line, row + count));
            }
            count -= left + 1;
            line += 1;
            row = 0;
            if line == self.log.len() {
                return None;
            }
        }
    }

    /// Moves the log view by the rows that it shows.
    fn page(&mut self, older: bool) {
        let Some(last) = self.log.len().checked_sub(1) else {
            return;
        };
        let height = self.size.map_or(PAGE, |(width, height)| {
            layout(self, width.into(), height.into()).body.max(1)
        });
        let end = (last, self.rows(last) - 1);
        // The last row of the first page. There is none if the whole log fits.
        let Some(top) = self.forward((0, 0), height - 1) else {
            self.scroll = None;
            return;
        };
        let shown = self.scroll.map_or(end, |(line, row)| {
            let line = line.min(last);
            (line, row.min(self.rows(line) - 1)).max(top)
        });
        let next = if older {
            Some(self.back(shown, height).max(top))
        } else {
            self.forward(shown, height)
        };
        self.scroll = next.filter(|&next| next < end);
    }

    fn log(&mut self, text: impl AsRef<str>) {
        for line in text.as_ref().lines() {
            self.log.push(line.to_owned());
        }
    }

    fn idle(&self) -> bool {
        self.state == RunState::Idle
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
        // A command typed over the question must keep its `/`, or it becomes a research question.
        match key.code {
            KeyCode::Char(c) if !modified && !matches!(c, 'y' | 'Y' | 'n' | 'N') => {
                app.input.push(c);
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
        return match question {
            Question::Stop { quit } if yes || interrupt => stop(app, quit),
            Question::CancelProject if yes => vec![Effect::CancelProject],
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
    match key.code {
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
            if app.picker.take().is_none() {
                app.input.clear();
            }
        }
        KeyCode::Up => {
            if let Some(picker) = &mut app.picker {
                picker.selected = picker.selected.saturating_sub(1);
            }
        }
        KeyCode::Down => {
            if let Some(picker) = &mut app.picker {
                picker.selected = (picker.selected + 1).min(picker.projects.len() - 1);
            }
        }
        KeyCode::PageUp => app.page(true),
        KeyCode::PageDown => app.page(false),
        _ => {}
    }
    Vec::new()
}

/// Pasted text only ever extends the input line, as one line.
fn paste(app: &mut App, text: &str) {
    if app.question.is_some() || matches!(app.state, RunState::Confirming { .. }) {
        return;
    }
    let line = text.replace(['\r', '\n', '\t'], " ");
    app.input.push_str(sanitize(&line).trim_end());
}

fn enter(app: &mut App) -> Vec<Effect> {
    let line = std::mem::take(&mut app.input);
    if line.trim().is_empty() {
        return pick(app);
    }
    app.picker = None;
    match parse(&line) {
        Ok(input) => command(app, input),
        Err(error) => {
            app.log(error);
            Vec::new()
        }
    }
}

fn pick(app: &mut App) -> Vec<Effect> {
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
    let viewing = matches!(
        input,
        Input::Projects
            | Input::Stop
            | Input::Status
            | Input::Prompt
            | Input::Packet(_)
            | Input::Synthesis
            | Input::Help
            | Input::Quit
    );
    if !app.idle() && !viewing {
        app.refuse_while_busy();
        return Vec::new();
    }
    match input {
        Input::Question(question) | Input::New(question) => return create(app, question, false),
        Input::Fake(question) => return create(app, question, true),
        Input::Projects => return vec![Effect::ListProjects],
        Input::Open(id) => return vec![Effect::Open(id)],
        Input::Run => {
            if app.has_project() {
                app.state = RunState::Checking;
                return vec![Effect::StartRun];
            }
        }
        Input::Stop => match app.state {
            RunState::Idle => app.log("Nothing is running"),
            RunState::Stopping => app.log("Waiting for the run to end"),
            _ => app.question = Some(Question::Stop { quit: false }),
        },
        Input::Status => {
            if app.has_project() {
                return vec![Effect::Refresh];
            }
        }
        Input::Prompt
        | Input::Packet(_)
        | Input::Submit(..)
        | Input::Review(_)
        | Input::Synthesis => app.log("This command is not available yet"),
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

fn create(app: &mut App, question: String, fake: bool) -> Vec<Effect> {
    app.state = RunState::Checking;
    vec![Effect::Create { question, fake }, Effect::StartRun]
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
    if calls > 0 && !app.input.is_empty() {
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
    use crate::coordinator::AgentStatus;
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
        update(&mut app, Msg::Paste("a\r\nb\tc\x1b\u{202e}".into()));
        assert_eq!(app.input, "a  b c");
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
        assert_eq!(enter(&mut app, "/status"), [Effect::Refresh]);
        assert_eq!(enter(&mut app, "/projects"), [Effect::ListProjects]);
        assert_eq!(enter(&mut app, "/help"), []);
        assert!(logged(&app, "/synthesis"));
    }

    #[test]
    fn document_commands_are_not_available_yet() {
        for line in [
            "/prompt",
            "/packet codex",
            "/submit codex",
            "/review codex",
            "/synthesis",
        ] {
            let mut app = open();
            assert_eq!(enter(&mut app, line), [], "{line}");
            assert!(logged(&app, "not available yet"), "{line}");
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
        assert_eq!(enter(&mut app, "/status"), [Effect::Refresh]);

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
