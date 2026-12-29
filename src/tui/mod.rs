//! Terminal interface. Input parsing and state are pure; drawing and effects are apart.

pub mod app;
pub mod command;
pub mod view;

use crate::{
    adapters::{
        process::{install_interrupt_handler, interrupted},
        CancelToken,
    },
    coordinator::{
        check_location, phase_name, Coordinator, RunEvent, RunOptions, RunReport, Slot, Status,
    },
    protocol::{Phase, AGENTS},
    session::{
        diagnose_all, diagnosis_text, providers, sandbox_text, timeout_and_attempts, Providers,
        Settings,
    },
};
use anyhow::{bail, ensure, Context, Result};
use app::{update, App, Effect, Msg, RunState};
use ratatui::{
    crossterm::{
        event::{self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode},
        execute,
    },
    DefaultTerminal,
};
use std::{
    collections::VecDeque,
    io::{self, stdout},
    panic,
    path::Path,
    sync::{
        mpsc::{channel, Receiver, RecvTimeoutError, Sender},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const TICK: Duration = Duration::from_millis(50);
/// Nobody reads a question faster than this.
const UNREAD: Duration = Duration::from_millis(200);

/// `session::providers`, except in tests, which must not start an installed CLI.
type Setup = fn(bool, bool) -> Result<(Providers, Vec<String>)>;
type Doctor = fn(&Path) -> Result<Vec<String>>;

/// Runs the terminal interface until the owner quits. The database is opened when first needed.
pub fn run(settings: Settings) -> Result<()> {
    install_interrupt_handler();
    // Declared first, so that the terminal is restored before a job left by an error is awaited.
    let mut runtime = Runtime::new(settings, providers, doctor);
    let (_screen, mut terminal) = Screen::open()?;
    let draw = |app: &mut App| {
        // Asked for on each frame, because a change before the first read causes no event.
        let size = terminal.size()?;
        let (width, height) = (size.width, size.height);
        update(app, Msg::Resize { width, height });
        terminal.draw(|frame| view::draw(frame, app))?;
        Ok(())
    };
    let events = terminal_events()?;
    let mut next = |wait| match events.recv_timeout(wait) {
        Ok(event) => event.map(Some),
        Err(RecvTimeoutError::Timeout) => Ok(None),
        Err(RecvTimeoutError::Disconnected) => Err(io::Error::other("The terminal is closed")),
    };
    runtime.run(draw, &mut next)
}

/// Reads the terminal on a thread that is never joined: crossterm does not return from reading a
/// terminal that was closed, nor from half an escape sequence. `Runtime::run` then still sees the
/// signal or the failure to draw, and ends the process.
fn terminal_events() -> Result<Receiver<io::Result<Event>>> {
    let (sender, receiver) = channel();
    thread::Builder::new().spawn(move || loop {
        let event = event::read();
        let failed = event.is_err();
        if sender.send(event).is_err() || failed {
            return;
        }
    })?;
    Ok(receiver)
}

/// Restores the terminal when dropped.
struct Screen;

impl Screen {
    fn open() -> Result<(Self, DefaultTerminal)> {
        // Before the first change, so that a failure half way is undone too.
        let screen = Self;
        let terminal = ratatui::try_init().context("Cannot use this terminal")?;
        let restore_and_print = panic::take_hook();
        let owner = thread::current().id();
        panic::set_hook(Box::new(move |info| {
            // The panic of another thread is reported in the log. Printing it, or leaving the
            // alternate screen, would garble a screen that is still in use.
            if thread::current().id() == owner {
                let _ = execute!(stdout(), DisableBracketedPaste);
                restore_and_print(info);
            }
        }));
        execute!(stdout(), EnableBracketedPaste)?;
        Ok((screen, terminal))
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // The hook has restored it already, and must not be changed during a panic.
        if thread::panicking() {
            return;
        }
        let _ = execute!(stdout(), DisableBracketedPaste);
        let _ = ratatui::try_restore();
        drop(panic::take_hook());
    }
}

/// Asks the terminal for an event and waits this long for one.
trait Next: FnMut(Duration) -> io::Result<Option<Event>> {}
impl<F: FnMut(Duration) -> io::Result<Option<Event>>> Next for F {}

struct Runtime {
    app: App,
    executor: Executor,
    /// The run confirmation is open but not drawn yet.
    unseen: bool,
    signalled: bool,
}

impl Runtime {
    fn new(settings: Settings, setup: Setup, doctor: Doctor) -> Self {
        Self {
            app: App::default(),
            executor: Executor::new(settings, setup, doctor),
            unseen: false,
            signalled: false,
        }
    }

    fn run(
        &mut self,
        mut draw: impl FnMut(&mut App) -> Result<()>,
        next: &mut impl Next,
    ) -> Result<()> {
        loop {
            draw(&mut self.app)?;
            if self.discard_approval(next)? || self.read(TICK, next)? {
                return Ok(());
            }
            if interrupted() && !self.signalled {
                self.signalled = true;
                if self.handle(Msg::Signal) {
                    return Ok(());
                }
            }
            if self.deliver(next)? {
                return Ok(());
            }
        }
    }

    /// Like the methods below, returns true if the program has to end.
    fn handle(&mut self, msg: Msg) -> bool {
        // The answers come before the next key, which may be about the project just opened.
        let mut waiting = VecDeque::from([msg]);
        while let Some(msg) = waiting.pop_front() {
            let effects = update(&mut self.app, msg);
            if effects.contains(&Effect::Quit) {
                return true;
            }
            waiting.extend(self.executor.execute(effects));
        }
        false
    }

    fn input(&mut self, event: Event) -> bool {
        self.handle(match event {
            Event::Key(key) => Msg::Key(key),
            Event::Paste(text) => Msg::Paste(text),
            Event::Resize(width, height) => Msg::Resize { width, height },
            _ => return false,
        })
    }

    /// Handles all waiting events.
    fn read(&mut self, mut wait: Duration, next: &mut impl Next) -> Result<bool> {
        while let Some(event) = next(wait)? {
            wait = Duration::ZERO;
            if self.input(event) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Handles what the worker sent.
    fn deliver(&mut self, next: &mut impl Next) -> Result<bool> {
        while let Some(msg) = self.executor.next_message() {
            let planned = matches!(msg, Msg::Planned { .. });
            // What was typed before the question must not answer it.
            if planned && self.read(Duration::ZERO, next)? {
                return Ok(true);
            }
            if self.handle(msg) {
                return Ok(true);
            }
            self.unseen |= planned && matches!(self.app.state, RunState::Confirming { .. });
        }
        Ok(false)
    }

    /// Right after the question was first drawn, drops each `y` typed before it could be read. Any
    /// other key only refuses, so it counts.
    fn discard_approval(&mut self, next: &mut impl Next) -> Result<bool> {
        if !std::mem::take(&mut self.unseen) {
            return Ok(false);
        }
        let drawn = Instant::now();
        while let Some(event) = next(UNREAD.saturating_sub(drawn.elapsed()))? {
            let approval = matches!(&event, Event::Key(key) if key.code == KeyCode::Char('y'));
            if !approval && self.input(event) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// A run or a doctor check. It returns the lines for `RunEnded`.
struct Worker {
    thread: JoinHandle<Vec<String>>,
    confirm: Sender<bool>,
    cancel: CancelToken,
}

/// Carries out effects.
struct Executor {
    settings: Arc<Settings>,
    setup: Setup,
    doctor: Doctor,
    /// Opened by the first effect that needs it.
    coordinator: Option<Coordinator>,
    /// The open project.
    project: Option<String>,
    answers: Vec<Msg>,
    worker: Option<Worker>,
    sender: Sender<Msg>,
    receiver: Receiver<Msg>,
}

impl Executor {
    fn new(settings: Settings, setup: Setup, doctor: Doctor) -> Self {
        let (sender, receiver) = channel();
        Self {
            settings: Arc::new(settings),
            setup,
            doctor,
            coordinator: None,
            project: None,
            answers: Vec::new(),
            worker: None,
            sender,
            receiver,
        }
    }

    /// Returns the answers, except those that a worker sends later.
    fn execute(&mut self, effects: Vec<Effect>) -> Vec<Msg> {
        for effect in effects {
            let busy = matches!(
                effect,
                Effect::Create { .. } | Effect::StartRun | Effect::Doctor
            );
            if let Err(error) = self.perform(effect) {
                self.answers.push(Msg::Log(reason(&error)));
                if busy {
                    self.answers.push(Msg::RunEnded { lines: Vec::new() });
                    // The effects that follow are for the project that was not created.
                    break;
                }
            }
        }
        std::mem::take(&mut self.answers)
    }

    fn perform(&mut self, effect: Effect) -> Result<()> {
        match effect {
            Effect::Create { question, fake } => {
                let c = self.coordinator()?;
                let project = c.init(&question, fake)?;
                self.open(project)
            }
            Effect::Open(project) => {
                ensure!(self.has_database()?, "Unknown project");
                self.open(project)
            }
            Effect::ListProjects => {
                let projects = match self.has_database()? {
                    true => self.coordinator()?.projects()?,
                    false => Vec::new(),
                };
                self.answers.push(Msg::Listed(projects));
                Ok(())
            }
            Effect::Refresh => match self.project.clone() {
                Some(project) => self.open(project),
                None => Ok(()),
            },
            Effect::StartRun => {
                let project = self.open_project()?;
                let (settings, setup) = (self.settings.clone(), self.setup);
                let sender = self.sender.clone();
                self.start(move |answer, cancel| {
                    work(&settings, &project, setup, &sender, &answer, cancel)
                })
            }
            Effect::Confirm(yes) => {
                if let Some(worker) = &self.worker {
                    // A worker that has already ended needs no answer.
                    let _ = worker.confirm.send(yes);
                }
                Ok(())
            }
            Effect::StopRun => {
                if let Some(worker) = &self.worker {
                    worker.cancel.cancel();
                    let _ = worker.confirm.send(false);
                }
                Ok(())
            }
            Effect::Verify => {
                let project = self.open_project()?;
                self.coordinator()?.verify(&project)?;
                let text = "Verified: the event log and the stored texts are intact";
                self.answers.push(Msg::Log(text.into()));
                Ok(())
            }
            Effect::CancelProject => {
                let project = self.open_project()?;
                self.coordinator()?.cancel(&project)?;
                self.answers
                    .push(Msg::Log("The project is cancelled for good".into()));
                self.open(project)
            }
            Effect::Doctor => {
                let (settings, doctor) = (self.settings.clone(), self.doctor);
                self.start(move |_, _| doctor(&settings.db))
            }
            Effect::Quit => Ok(()),
        }
    }

    fn has_database(&self) -> Result<bool> {
        Ok(self.coordinator.is_some() || self.settings.db.try_exists()?)
    }

    /// Creates the database if it does not exist.
    fn coordinator(&mut self) -> Result<&Coordinator> {
        if self.coordinator.is_none() {
            self.coordinator = Some(Coordinator::open(&self.settings.db)?);
        }
        self.coordinator.as_ref().context("No database is open")
    }

    fn open_project(&self) -> Result<String> {
        self.project.clone().context("No project is open")
    }

    /// If the project cannot be read, the one that was open stays open.
    fn open(&mut self, project: String) -> Result<()> {
        let status = self.coordinator()?.status(&project)?;
        self.project = Some(project);
        self.answers.push(Msg::Refreshed(status));
        Ok(())
    }

    fn start(
        &mut self,
        job: impl FnOnce(Receiver<bool>, CancelToken) -> Result<Vec<String>> + Send + 'static,
    ) -> Result<()> {
        // A second worker would empty the private homes that the first one uses.
        ensure!(self.worker.is_none(), "Another run or check is active");
        let (confirm, answer) = channel();
        let cancel = CancelToken::default();
        let token = cancel.clone();
        let job = move || match job(answer, token) {
            Ok(lines) => lines,
            Err(error) => vec![reason(&error)],
        };
        let thread = thread::Builder::new().spawn(job)?;
        self.worker = Some(Worker {
            thread,
            confirm,
            cancel,
        });
        Ok(())
    }

    /// The next message, if there is one. The end of the worker is seen from its thread, so
    /// `RunEnded` also follows a panic.
    fn next_message(&mut self) -> Option<Msg> {
        if let Ok(msg) = self.receiver.try_recv() {
            return Some(msg);
        }
        if !self.worker.as_ref()?.thread.is_finished() {
            return None;
        }
        // It may have sent something between the two checks.
        if let Ok(msg) = self.receiver.try_recv() {
            return Some(msg);
        }
        let ended = self.worker.take()?.thread.join();
        let lines = ended.unwrap_or_else(|_| vec!["Ended by an internal error".into()]);
        Some(Msg::RunEnded { lines })
    }
}

impl Drop for Executor {
    /// Stops the worker and waits, so that its job is recorded as interrupted.
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.cancel.cancel();
            drop(worker.confirm);
            let _ = worker.thread.join();
        }
    }
}

/// One run, from taking its lock to releasing it.
fn work(
    settings: &Settings,
    project: &str,
    setup: Setup,
    sender: &Sender<Msg>,
    answer: &Receiver<bool>,
    cancel: CancelToken,
) -> Result<Vec<String>> {
    let send = |msg| {
        // Nobody listens any more if the program is ending, which also cancels the run.
        let _ = sender.send(msg);
    };
    let stopped = || cancel.is_cancelled() || interrupted();
    let c = Coordinator::open(&settings.db)?;
    // Refuses a cancelled or busy project before any CLI is started.
    let lock = c.lock_run(project)?;
    let fake = c.is_fake(project)?;
    if stopped() {
        bail!("Stopped before any model call");
    }
    let (providers, skipped) = setup(fake, settings.allow_unverified_version)?;
    if stopped() {
        bail!("Stopped before any model call");
    }
    let calls = match fake {
        true => 0,
        false => c.planned_calls(project, &providers)?,
    };
    let without = AGENTS
        .iter()
        .filter(|&&agent| !providers.contains_key(agent));
    send(Msg::Planned {
        calls,
        open: c.pending_calls(project)?,
        skipped,
        manual: without.map(|agent| agent.to_string()).collect(),
    });
    if !answer.recv().unwrap_or(false) {
        return Ok(Vec::new());
    }
    let (timeout, attempts_per_run) = timeout_and_attempts(fake, settings.timeout);
    let on_event = |event: RunEvent| {
        send(match event {
            RunEvent::Started { agent, phase } => Msg::Started {
                agent: agent.to_owned(),
                phase,
            },
            RunEvent::Finished {
                agent,
                phase,
                failure,
            } => Msg::Finished {
                agent: agent.to_owned(),
                phase,
                failure,
            },
        })
    };
    let options = RunOptions {
        timeout,
        attempts_per_run,
        max_calls: (!fake).then_some(calls),
        on_event: &on_event,
        cancel: cancel.clone(),
    };
    let report = c.run(&lock, &providers, options)?;
    Ok(summary(&report, &c.status(project)?, stopped()))
}

/// The failures are left out because the log has them already. `missing` and `exhausted` of the
/// report are not used because they put aliases next to agent names.
fn summary(report: &RunReport, status: &Status, stopped: bool) -> Vec<String> {
    let (succeeded, failed) = (report.succeeded, report.failed);
    let mut lines = vec![format!("Jobs: {succeeded} succeeded, {failed} failed")];
    lines.extend(report.refused.iter().map(|job| format!("Refused: {job}")));
    if status.synthesis_ready {
        lines.push("All drafts and reviews are in".into());
        return lines;
    }
    if status.cancelled {
        lines.push("The project was cancelled".into());
        return lines;
    }
    if stopped {
        lines.push("The run was stopped".into());
    }
    lines.extend(missing_work(status));
    lines.push("Add missing work with /submit or /review, or try again with /run".into());
    lines
}

/// The open work of the current phase.
fn missing_work(status: &Status) -> Vec<String> {
    let drafts_in = status.agents.iter().all(|agent| agent.draft == Slot::Done);
    let mut lines = Vec::new();
    for agent in &status.agents {
        let slots = match drafts_in {
            true => &agent.reviews[..],
            false => std::slice::from_ref(&agent.draft),
        };
        let open = slots.iter().filter(|&&slot| slot != Slot::Done).count();
        if open == 0 {
            continue;
        }
        let work = match drafts_in {
            true => format!("{open} of 2 {}s", phase_name(Phase::Review)),
            false => phase_name(Phase::Draft).into(),
        };
        let exhausted = match slots.contains(&Slot::Exhausted) {
            true => ", no attempts left",
            false => "",
        };
        lines.push(format!("Missing: {} {work}{exhausted}", agent.agent));
    }
    lines
}

fn doctor(db: &Path) -> Result<Vec<String>> {
    // The checks empty the private homes, which would delete a database there.
    if db.try_exists()? {
        check_location(db)?;
    }
    let mut lines = vec![sandbox_text()];
    lines.extend(diagnose_all()?.iter().map(diagnosis_text));
    Ok(lines)
}

/// An error in one line. A parser's message is left out because it can quote a damaged event.
fn reason(error: &anyhow::Error) -> String {
    let causes = error.chain();
    let causes = causes.take_while(|cause| !cause.is::<serde_json::Error>());
    let causes: Vec<_> = causes.map(ToString::to_string).collect();
    causes.join(": ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        adapters::{cli::private_home, Capabilities, Provider, ProviderError, Request},
        coordinator::RunLock,
        protocol::ProviderInfo,
        session,
        testutil::temp_dir,
        tui::app::{Question, RunState},
    };
    use ratatui::crossterm::event::{KeyEvent, KeyModifiers};
    use std::path::PathBuf;
    use uuid::Uuid;

    /// Stands in for an installed CLI, which no test may start.
    struct StandIn(fn(&CancelToken) -> Result<String, ProviderError>);

    impl Provider for StandIn {
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                max_output_bytes: 1024,
            }
        }

        fn info(&self) -> ProviderInfo {
            ProviderInfo {
                name: "stand-in".into(),
                version: "1".into(),
            }
        }

        fn is_fake(&self) -> bool {
            false
        }

        fn run(
            &self,
            _: &Request,
            _: Duration,
            cancel: &CancelToken,
        ) -> Result<String, ProviderError> {
            (self.0)(cancel)
        }
    }

    type Answer = fn(&CancelToken) -> Result<String, ProviderError>;

    fn stand_ins(agents: &[&str], answer: Answer) -> Result<(Providers, Vec<String>)> {
        let provider = |agent: &&str| {
            let provider: Box<dyn Provider> = Box::new(StandIn(answer));
            (agent.to_string(), provider)
        };
        let skipped = AGENTS.iter().filter(|agent| !agents.contains(agent));
        let skipped = skipped.map(|agent| format!("{agent}: no CLI")).collect();
        Ok((agents.iter().map(provider).collect(), skipped))
    }

    fn unique(_: &CancelToken) -> Result<String, ProviderError> {
        Ok(format!("answer {}", Uuid::new_v4()))
    }

    fn hang(cancel: &CancelToken) -> Result<String, ProviderError> {
        let started = Instant::now();
        while !cancel.is_cancelled() {
            assert!(started.elapsed() < Duration::from_secs(20));
            thread::sleep(Duration::from_millis(5));
        }
        Err(ProviderError::Cancelled)
    }

    fn all(_: bool, _: bool) -> Result<(Providers, Vec<String>)> {
        stand_ins(&AGENTS, unique)
    }

    fn two(_: bool, _: bool) -> Result<(Providers, Vec<String>)> {
        stand_ins(&["claude", "codex"], unique)
    }

    fn hanging(_: bool, _: bool) -> Result<(Providers, Vec<String>)> {
        stand_ins(&AGENTS, hang)
    }

    fn panicking(_: bool, _: bool) -> Result<(Providers, Vec<String>)> {
        stand_ins(&AGENTS, |_| panic!("expected by a test"))
    }

    fn fakes(fake: bool, _: bool) -> Result<(Providers, Vec<String>)> {
        assert!(fake, "the installed CLIs must not be started");
        session::providers(true, false)
    }

    fn broken(_: bool, _: bool) -> Result<(Providers, Vec<String>)> {
        panic!("expected by a test")
    }

    fn runtime_at(db: PathBuf, setup: Setup) -> Runtime {
        let settings = Settings {
            db,
            allow_unverified_version: false,
            timeout: None,
        };
        Runtime::new(settings, setup, |_| Ok(vec!["checked".into()]))
    }

    fn runtime(setup: Setup) -> Runtime {
        runtime_at(temp_dir().join("state.sqlite"), setup)
    }

    fn key(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn typed(text: &str) -> Vec<Event> {
        text.chars()
            .map(|c| match c {
                '\n' => key(KeyCode::Enter),
                c => key(KeyCode::Char(c)),
            })
            .collect()
    }

    /// A terminal on which these events are waiting.
    fn waiting(events: Vec<Event>) -> impl FnMut(Duration) -> io::Result<Option<Event>> {
        let mut events = events.into_iter();
        move |_| Ok(events.next())
    }

    impl Runtime {
        fn enter(&mut self, line: &str) -> bool {
            self.read(Duration::ZERO, &mut waiting(typed(line)))
                .unwrap()
        }

        /// Delivers what the worker sends until `done`. Returns whether the program quits.
        fn until(&mut self, done: impl Fn(&App) -> bool) -> bool {
            let started = Instant::now();
            while !done(&self.app) {
                let log = &self.app.log;
                assert!(started.elapsed() < Duration::from_secs(20), "{log:#?}");
                if self.deliver(&mut waiting(Vec::new())).unwrap() {
                    return true;
                }
                thread::sleep(Duration::from_millis(2));
            }
            false
        }

        fn until_idle(&mut self) -> bool {
            self.until(|app| app.state == RunState::Idle)
        }

        fn until_asked(&mut self) {
            self.until(|app| matches!(app.state, RunState::Confirming { .. }));
        }

        fn logged(&self, text: &str) -> bool {
            self.app.log.iter().any(|line| line.contains(text))
        }

        fn project(&self) -> &str {
            self.executor.project.as_deref().unwrap()
        }

        fn stored(&self) -> Coordinator {
            Coordinator::open(&self.executor.settings.db).unwrap()
        }

        /// None if another run holds the lock.
        fn lock(&self) -> Option<RunLock> {
            self.stored().lock_run(self.project()).ok()
        }

        fn assert_no_alias(&self) {
            let c = self.stored();
            for agent in AGENTS {
                for target in c.review_targets(self.project(), agent).unwrap() {
                    assert!(!self.logged(&target.alias[..8]), "{:#?}", self.app.log);
                }
            }
        }
    }

    #[test]
    fn fake_question_runs_to_completion() {
        let mut tui = runtime(fakes);
        tui.enter("/fake Why?\n");
        let asked = |app: &App| matches!(app.state, RunState::Confirming { .. });
        tui.until(|app| asked(app) || app.state == RunState::Idle);
        assert!(!asked(&tui.app), "a fake run needs no confirmation");
        assert_eq!(tui.stored().counts(tui.project()).unwrap(), (3, 6));
        assert!(tui.logged("Jobs: 9 succeeded, 0 failed"));
        assert!(tui.logged("All drafts and reviews are in"));
        tui.until(|app| app.status.as_ref().is_some_and(|s| s.synthesis_ready));
        tui.assert_no_alias();
    }

    #[test]
    fn a_confirmed_run_makes_the_announced_calls() {
        let mut tui = runtime(all);
        tui.enter("Why?\n");
        tui.until_asked();
        assert_eq!(tui.app.state, RunState::Confirming { calls: 9 });
        assert_eq!(tui.stored().counts(tui.project()).unwrap(), (0, 0));
        tui.enter("y");
        tui.until_idle();
        assert!(tui.logged("Jobs: 9 succeeded, 0 failed"));
    }

    #[test]
    fn missing_work_is_reported_without_aliases() {
        let mut tui = runtime(two);
        tui.enter("Why?\n");
        tui.until_asked();
        assert_eq!(tui.app.manual, ["antigravity"]);
        assert!(tui.logged("Not used: antigravity: no CLI"));
        tui.enter("y");
        tui.until_idle();
        assert!(tui.logged("Missing: antigravity draft"));
        assert!(!tui.logged("Missing: claude"));

        let c = tui.stored();
        c.submit(tui.project(), "antigravity", "by hand").unwrap();
        tui.enter("/run\n");
        tui.until_asked();
        assert_eq!(tui.app.state, RunState::Confirming { calls: 4 });
        tui.enter("y");
        tui.until_idle();
        assert!(tui.logged("Missing: antigravity 2 of 2 reviews"));
        tui.assert_no_alias();
    }

    #[test]
    fn exhausted_reviews_are_reported_without_aliases() {
        fn failing(_: bool, _: bool) -> Result<(Providers, Vec<String>)> {
            stand_ins(&["claude"], |_| Err(ProviderError::Failed("exit 1".into())))
        }
        let mut tui = runtime(failing);
        let c = Coordinator::open(&tui.executor.settings.db).unwrap();
        let project = c.init("Why?", false).unwrap();
        for agent in AGENTS {
            c.submit(&project, agent, &format!("by {agent}")).unwrap();
        }
        tui.enter(&format!("/open {project}\n"));
        for _ in 0..3 {
            tui.enter("/run\n");
            tui.until_asked();
            tui.enter("y");
            tui.until_idle();
        }
        assert!(tui.logged("Missing: claude 2 of 2 reviews, no attempts left"));
        tui.assert_no_alias();
    }

    #[test]
    fn busy_lock_is_reported() {
        let mut tui = runtime(broken);
        let c = Coordinator::open(&tui.executor.settings.db).unwrap();
        let project = c.init("Why?", false).unwrap();
        let _lock = c.lock_run(&project).unwrap();
        tui.enter(&format!("/open {project}\n/run\n"));
        tui.until_idle();
        assert!(tui.logged("another run is active"), "{:?}", tui.app.log);
    }

    #[test]
    fn refused_database_location_is_reported() {
        let home = private_home("codex").unwrap();
        let db = home.join(format!("{}/state.sqlite", Uuid::new_v4()));
        let mut tui = runtime_at(db.clone(), broken);
        tui.enter("Why?\n");
        tui.until_idle();
        assert!(tui.logged("agents can"), "{:?}", tui.app.log);
        assert!(!tui.logged("internal error"));
        assert!(tui.executor.project.is_none() && tui.app.status.is_none());
        assert!(!db.parent().unwrap().exists());
    }

    #[test]
    fn a_failed_create_does_not_run_the_open_project() {
        let mut tui = runtime(fakes);
        tui.enter("/fake First\n");
        tui.until_idle();
        let first = tui.project().to_owned();
        let db = tui.executor.settings.db.clone();
        let raw = rusqlite::Connection::open(db).unwrap();
        raw.execute_batch("DROP TABLE events").unwrap();
        tui.enter("Second\n");
        assert!(tui.executor.worker.is_none());
        tui.until_idle();
        assert_eq!(tui.project(), first);
    }

    #[test]
    fn quit_during_confirmation_releases_the_lock() {
        let mut tui = runtime(all);
        tui.enter("Why?\n");
        tui.until_asked();
        assert!(tui.lock().is_none(), "held while the question is open");
        assert!(!tui.handle(Msg::Signal));
        assert!(tui.until(|_| false), "quits when the run has ended");
        assert!(tui.lock().is_some());
        assert_eq!(tui.stored().counts(tui.project()).unwrap(), (0, 0));

        // Also if the program ends without waiting for the worker's last message.
        let mut tui = runtime(all);
        tui.enter("Why?\n");
        tui.until_asked();
        let c = tui.stored();
        let project = tui.project().to_owned();
        drop(tui);
        c.lock_run(&project).unwrap();
        assert_eq!(c.counts(&project).unwrap(), (0, 0));
    }

    #[test]
    fn type_ahead_does_not_confirm() {
        let mut tui = runtime(all);
        tui.enter("Why?\n");
        // The key is waiting when the plan arrives.
        let mut terminal = waiting(typed("y"));
        let started = Instant::now();
        while tui.app.state == RunState::Checking {
            assert!(started.elapsed() < Duration::from_secs(20));
            tui.deliver(&mut terminal).unwrap();
        }
        assert_eq!(tui.app.input, "y");
        tui.until_idle();
        assert!(!tui.logged("Started"));
        assert_eq!(tui.stored().counts(tui.project()).unwrap(), (0, 0));
    }

    #[test]
    fn a_key_older_than_the_drawn_question_does_not_confirm() {
        let mut tui = runtime(all);
        tui.enter("Why?\n");
        tui.until_asked();
        assert!(tui.unseen);
        tui.discard_approval(&mut waiting(typed("y"))).unwrap();
        assert_eq!(tui.app.state, RunState::Confirming { calls: 9 });
        assert!(!tui.unseen);
        tui.unseen = true;
        tui.discard_approval(&mut waiting(typed("yn"))).unwrap();
        assert_eq!(tui.app.state, RunState::Stopping);
        tui.until_idle();
        assert!(!tui.logged("Started"));
    }

    #[test]
    fn stopping_ends_the_running_job() {
        let mut tui = runtime(hanging);
        tui.enter("Why?\n");
        tui.until_asked();
        tui.enter("y");
        tui.until(|app| app.running.is_some());
        tui.enter("/stop\n");
        assert_eq!(tui.app.question, Some(Question::Stop { quit: false }));
        tui.enter("y");
        tui.until_idle();
        assert!(tui.logged("Failed: claude draft: interrupted"));
        assert!(tui.logged("The run was stopped"));
        let status = tui.stored().status(tui.project()).unwrap();
        assert_eq!(status.agents[0].draft, Slot::Failed);
        assert!(tui.lock().is_some());
    }

    #[test]
    fn a_panic_of_the_worker_ends_the_run() {
        let mut tui = runtime(broken);
        tui.enter("Why?\n");
        tui.until_idle();
        assert!(tui.logged("internal error"), "{:?}", tui.app.log);
        assert!(tui.lock().is_some());

        let mut tui = runtime(panicking);
        tui.enter("Why?\n");
        tui.until_asked();
        tui.enter("y");
        tui.until_idle();
        assert!(tui.logged("Provider panicked"), "{:?}", tui.app.log);
        assert_eq!(tui.app.running, None);
    }

    #[test]
    fn looking_around_creates_nothing() {
        let mut tui = runtime(broken);
        let unknown = Uuid::new_v4();
        tui.enter(&format!("/projects\n/open {unknown}\n/run\n/status\n"));
        tui.until(|app| app.log.len() == 4);
        assert!(tui.logged("No projects"));
        assert!(tui.logged("Unknown project"));
        assert!(!tui.executor.settings.db.parent().unwrap().exists());
    }

    #[test]
    fn projects_are_listed_opened_verified_and_cancelled() {
        let mut tui = runtime(broken);
        let c = Coordinator::open(&tui.executor.settings.db).unwrap();
        let project = c.init("Why?", false).unwrap();
        tui.enter("/projects\n");
        tui.until(|app| app.picker.is_some());
        tui.enter("\n");
        tui.until(|app| app.status.is_some());
        assert_eq!(tui.project(), project);
        tui.enter("/open nonsense\n");
        tui.until(|app| !app.log.is_empty());
        assert_eq!(tui.project(), project, "a failed open changes nothing");
        tui.enter("/verify\n/cancel\ny");
        tui.until(|app| app.status.as_ref().unwrap().cancelled);
        assert!(tui.logged("Verified"));
        assert!(tui.logged("The project is cancelled for good"));
    }

    #[test]
    fn doctor_reports_and_counts_as_busy() {
        let mut tui = runtime(broken);
        tui.enter("/doctor\n");
        assert_eq!(tui.app.state, RunState::Checking);
        tui.enter("/doctor\n");
        assert!(tui.logged("Not now"));
        tui.until_idle();
        assert!(tui.logged("checked"));
    }

    #[test]
    fn the_loop_draws_before_it_reads_and_ends_on_quit() {
        let mut tui = runtime(broken);
        let mut frames = 0;
        let draw = |_: &mut App| {
            frames += 1;
            Ok(())
        };
        tui.run(draw, &mut waiting(typed("/quit\n"))).unwrap();
        assert_eq!(frames, 1);
    }

    #[test]
    fn errors_do_not_quote_a_damaged_event() {
        let quoted = serde_json::from_str::<u8>("\"secret\"").unwrap_err();
        let error = anyhow::Error::new(quoted).context("Unreadable event at seq 2");
        assert_eq!(reason(&error), "Unreadable event at seq 2");
        let error = anyhow::anyhow!("denied").context("Cannot open x");
        assert_eq!(reason(&error), "Cannot open x: denied");
    }
}
