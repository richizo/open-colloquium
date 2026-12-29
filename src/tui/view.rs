//! Drawing of the terminal interface.

use crate::{
    adapters::cli::SPECS,
    coordinator::{sanitize, AgentStatus, Slot, Status},
    tui::{
        app::{project_line, App, Document, Overlay, PasteArea, Picker, RunState, Targets},
        command::matching,
        document::Position,
    },
};
use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    Frame,
};

/// The bronze of `site/brand`, the one brand colour readable on light and dark backgrounds. It is
/// only an accent: text keeps the colours of the terminal.
const ACCENT: Color = Color::Rgb(0xaa, 0x79, 0x46);

/// The columns of a question quoted in the log or in the run confirmation.
const QUOTED: usize = 40;

/// How the rows of the screen are shared out.
pub(super) struct Layout {
    question: Vec<String>,
    question_rows: usize,
    header: usize,
    status: Vec<String>,
    status_rows: usize,
    rule: usize,
    /// The rows of the log or of what covers it, which is also the size of a page.
    pub(super) body: usize,
    input: usize,
    hint: usize,
}

pub(super) fn layout(app: &App, width: usize, height: usize) -> Layout {
    let mut question = app.prompt().map_or_else(Vec::new, |prompt| {
        wrap(&format!("? {}", clean(&prompt)), width)
    });
    if question.len() > height {
        let short = app.short_prompt().unwrap_or_default();
        question = wrap(&clean(&short), width);
    }
    let status = app
        .status
        .as_ref()
        .map_or_else(Vec::new, |status| status_rows(status, &app.manual));

    // On a small screen the parts that are listed first win.
    let mut free = height;
    let mut take = |wanted: usize| {
        let taken = wanted.min(free);
        free -= taken;
        taken
    };
    let question_rows = take(question.len());
    let input = take(1);
    let header = take(1);
    let status_rows = take(status.len());
    let body_min = take(1);
    let hint = take(1);
    let rule = usize::from(free >= 2);
    free -= rule;
    Layout {
        question,
        question_rows,
        header,
        status,
        status_rows,
        rule,
        body: body_min + free,
        input,
        hint,
    }
}

pub fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    if area.is_empty() {
        return;
    }
    let width = area.width.into();
    let parts = layout(app, width, area.height.into());
    let mut y = area.y;
    let mut put = |line: Line, rows: usize| {
        if rows > 0 {
            frame.render_widget(line, Rect::new(area.x, y, area.width, 1));
            y += 1;
        }
    };
    put(header(app, width), parts.header);
    for line in parts.status.iter().take(parts.status_rows) {
        put(Line::raw(truncate(line, width)), 1);
    }
    put(rule(app, width), parts.rule);
    let mut body = match (&app.overlay, &app.picker) {
        (
            Some(Overlay::Document(Document { text, .. }) | Overlay::Paste(PasteArea { text, .. })),
            _,
        ) => text_rows(text.lines(), text.scroll, width, parts.body),
        (Some(Overlay::Targets(list)), _) => target_rows(list, width, parts.body),
        (None, Some(picker)) => picker_rows(picker, width, parts.body),
        (None, None) => text_rows(&app.log, app.scroll, width, parts.body),
    };
    body.resize_with(parts.body, Line::default);
    for line in body {
        put(line, 1);
    }
    // The end of the question holds the choices, so it is what stays.
    let style = Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED);
    for line in &parts.question[parts.question.len() - parts.question_rows..] {
        put(Line::styled(format!("{line:width$}"), style), 1);
    }
    let input = tail(&clean(&app.input), width.saturating_sub(3));
    let column = (2 + Span::raw(&input).width()).min(width - 1);
    let prompt = Span::styled("> ", Style::new().fg(ACCENT).add_modifier(Modifier::BOLD));
    let cursor = parts.header + parts.status_rows + parts.rule + parts.body + parts.question_rows;
    put(Line::from(vec![prompt, Span::raw(input)]), parts.input);
    put(hint(app, width), parts.hint);
    if parts.input > 0 {
        frame.set_cursor_position((area.x + column as u16, area.y + cursor as u16));
    }
}

/// The start of a project's question, in quotes and safe to draw.
pub(super) fn quoted(question: &str) -> String {
    format!("\"{}\"", truncate(&clean(question), QUOTED))
}

/// One line of clean text, safe to draw.
fn clean(text: &str) -> String {
    sanitize(&text.replace(['\r', '\n', '\t', '\u{2028}', '\u{2029}'], " "))
}

fn header(app: &App, width: usize) -> Line<'static> {
    let title = "Open Colloquium";
    let mut rest = String::new();
    // Markers come first: a long question must not push them off the screen.
    match app.state {
        RunState::Idle => {}
        RunState::Checking => rest.push_str(" [checking]"),
        RunState::Confirming { .. } => rest.push_str(" [confirm]"),
        RunState::Running => rest.push_str(" [running]"),
        RunState::Stopping => rest.push_str(" [stopping]"),
    }
    match &app.status {
        Some(status) => {
            if status.fake {
                rest.push_str(" [fake agents]");
            }
            if status.cancelled {
                rest.push_str(" [cancelled]");
            }
            rest.push(' ');
            rest.push_str(&clean(&status.question));
        }
        None => rest.push_str(" No project open"),
    }
    let style = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
    Line::from(vec![
        Span::styled(title, style),
        Span::raw(truncate(&rest, width.saturating_sub(title.len()))),
    ])
}

fn status_rows(status: &Status, manual: &[String]) -> Vec<String> {
    let mut rows: Vec<String> = status
        .agents
        .iter()
        .map(|agent| agent_row(agent, status.fake, manual))
        .collect();
    rows.push(match status.synthesis_ready {
        true => "Synthesis packet: ready".into(),
        false => "Synthesis packet: not ready, drafts or reviews are missing".into(),
    });
    rows
}

fn agent_row(agent: &AgentStatus, fake: bool, manual: &[String]) -> String {
    // An agent without a driver, or whose CLI the last run could not use, waits for the owner.
    let disabled = SPECS
        .iter()
        .any(|spec| spec.agent == agent.agent && spec.disabled.is_some());
    let manual = !fake && (disabled || manual.iter().any(|name| name == agent.agent));
    let word = |slot| match slot {
        Slot::Open if manual => "manual",
        Slot::Open => "waiting",
        Slot::Running => "running",
        Slot::Failed => "failed",
        Slot::Exhausted => "no attempts left",
        Slot::Done => "done",
    };
    let [first, second] = agent.reviews;
    let done = agent.reviews.iter().filter(|&&s| s == Slot::Done).count();
    let mut reviews = word(first).to_owned();
    if first != second {
        reviews = format!("{reviews}, {}", word(second));
    }
    format!(
        "{:<12} draft: {:<16} reviews {done}/2: {reviews}",
        agent.agent,
        word(agent.draft),
    )
}

/// A separator that names what is under it.
fn rule(app: &App, width: usize) -> Line<'static> {
    let more = |title: &str, scroll: Option<Position>| match scroll {
        Some(_) => format!("{title}, more below"),
        None => title.to_owned(),
    };
    let title = match (&app.overlay, &app.picker) {
        (Some(Overlay::Document(Document { title, text, .. })), _) => more(title, text.scroll),
        (Some(Overlay::Targets(list)), _) => format!("Which draft does {} review?", list.agent),
        (Some(Overlay::Paste(PasteArea { agent, alias, text })), _) => {
            let what = match alias {
                Some(alias) => format!("{agent} review of draft {alias}"),
                None => format!("{agent} draft"),
            };
            more(&what, text.scroll)
        }
        (None, Some(_)) => "Projects".into(),
        (None, None) => more("Log", app.scroll),
    };
    let line = format!("── {title} {}", "─".repeat(width));
    Line::styled(cut(&line, width).0.to_owned(), Style::new().fg(ACCENT))
}

pub(super) fn log_line(line: &str, width: usize) -> Vec<String> {
    wrap(&clean(line), width)
}

/// The wrapped lines, ending at the row `scroll`. Only what fits is wrapped.
fn text_rows(
    lines: &[String],
    scroll: Option<Position>,
    width: usize,
    height: usize,
) -> Vec<Line<'static>> {
    let Some(last) = lines.len().checked_sub(1) else {
        return Vec::new();
    };
    let (line, row) = scroll.unwrap_or((last, usize::MAX));
    let line = line.min(last);
    let mut first = log_line(&lines[line], width);
    let after = first.split_off(row.saturating_add(1).min(first.len()));
    let mut rows: Vec<String> = first.into_iter().rev().collect();
    for older in lines[..line].iter().rev() {
        if rows.len() >= height {
            break;
        }
        rows.extend(log_line(older, width).into_iter().rev());
    }
    rows.truncate(height);
    rows.reverse();
    // Scrolled to the start, what follows fills the rest.
    let newer = lines[line + 1..].iter();
    let mut newer = newer.flat_map(|line| log_line(line, width));
    rows.extend(after);
    while rows.len() < height {
        match newer.next() {
            Some(row) => rows.push(row),
            None => break,
        }
    }
    rows.truncate(height);
    rows.into_iter().map(Line::raw).collect()
}

fn picker_rows(picker: &Picker, width: usize, height: usize) -> Vec<Line<'static>> {
    let project = |index: usize| project_line(&picker.projects[index]);
    list_rows(
        picker.projects.len(),
        picker.selected,
        project,
        width,
        height,
    )
}

fn target_rows(list: &Targets, width: usize, height: usize) -> Vec<Line<'static>> {
    let target = |index: usize| {
        let target = &list.targets[index];
        let state = if target.done { "review is in" } else { "open" };
        format!("Draft {}  {state}", target.alias)
    };
    list_rows(list.targets.len(), list.selected, target, width, height)
}

/// The part of a list around the selected entry.
fn list_rows(
    count: usize,
    selected: usize,
    entry: impl Fn(usize) -> String,
    width: usize,
    height: usize,
) -> Vec<Line<'static>> {
    let first = (selected + 1).saturating_sub(height);
    (first..count)
        .take(height)
        .map(|index| {
            let mark = if index == selected { "> " } else { "  " };
            let line = truncate(&format!("{mark}{}", clean(&entry(index))), width);
            match index == selected {
                true => Line::styled(line, Style::new().add_modifier(Modifier::REVERSED)),
                false => Line::raw(line),
            }
        })
        .collect()
}

fn hint(app: &App, width: usize) -> Line<'static> {
    let commands = matching(&app.input).collect::<Vec<_>>().join("  ");
    let hint = if app.ignores_letters() {
        "Letters are ignored until Enter, Esc or /".into()
    } else if let (Some(_), Some(notice)) = (&app.overlay, &app.notice) {
        clean(notice)
    } else if let Some(Overlay::Document(_)) = app.overlay {
        "c copies, s saves, Esc closes, PageUp and PageDown scroll".into()
    } else if let Some(Overlay::Paste(_)) = app.overlay {
        "Paste the answer. Ctrl-D sends, Esc discards".into()
    } else if app.input.starts_with('/') && !commands.is_empty() {
        format!("Tab completes: {commands}")
    } else if app.overlay.is_some() || app.picker.is_some() {
        "Up and Down select, Enter opens, Esc closes".into()
    } else if app.scroll.is_some() {
        "PageDown shows newer lines".into()
    } else if app.input.is_empty() {
        "Type a research question, or /help".into()
    } else {
        String::new()
    };
    Line::styled(
        truncate(&hint, width),
        Style::new().add_modifier(Modifier::DIM),
    )
}

/// The symbols of a clean line, each with the number of columns it takes.
fn symbols(text: &str) -> Vec<(&str, usize)> {
    let start = text.as_ptr() as usize;
    let span = Span::raw(text);
    let symbols = span.styled_graphemes(Style::new()).map(|grapheme| {
        let at = grapheme.symbol.as_ptr() as usize - start;
        let symbol = &text[at..at + grapheme.symbol.len()];
        (symbol, Span::raw(symbol).width())
    });
    symbols.collect()
}

/// The longest start of `text` that fits, and whether that is all of it.
fn cut(text: &str, width: usize) -> (&str, bool) {
    let (mut end, mut used) = (0, 0);
    for (symbol, columns) in symbols(text) {
        if used + columns > width {
            return (&text[..end], false);
        }
        used += columns;
        end += symbol.len();
    }
    (text, true)
}

fn truncate(text: &str, width: usize) -> String {
    match cut(text, width) {
        (_, true) => text.to_owned(),
        _ if width == 0 => String::new(),
        _ => format!("{}…", cut(text, width - 1).0),
    }
}

/// The longest end of `text` that fits.
fn tail(text: &str, width: usize) -> String {
    let mut used = 0;
    let mut kept: Vec<&str> = symbols(text)
        .into_iter()
        .rev()
        .take_while(|&(_, columns)| {
            used += columns;
            used <= width
        })
        .map(|(symbol, _)| symbol)
        .collect();
    kept.reverse();
    kept.concat()
}

/// Breaks a clean line into rows, between words where it can.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut used = 0;
    for (mut symbol, mut columns) in symbols(text) {
        if columns > width {
            (symbol, columns) = ("?", 1);
        }
        if used + columns > width {
            let space = row.rfind(' ').filter(|&at| !row[..at].trim().is_empty());
            let rest = match space {
                _ if symbol == " " => String::new(),
                Some(at) => row.split_off(at + 1),
                None => String::new(),
            };
            rows.push(std::mem::replace(&mut row, rest));
            used = Span::raw(&row).width();
            if symbol == " " {
                continue;
            }
            if used + columns > width {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
        }
        row.push_str(symbol);
        used += columns;
    }
    rows.push(row);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        coordinator::{
            AgentStatus, Coordinator, ProjectSummary, ReviewTarget, RunEvent, RunOptions, Slot,
            Status,
        },
        protocol::AGENTS,
        session::{providers, timeout_and_attempts},
        testutil::temp_dir,
        tui::app::{update, Msg, Picker, Question, RunState},
    };
    use ratatui::{
        backend::TestBackend,
        crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
        Terminal,
    };
    use std::cell::RefCell;

    /// The screen as one string per row.
    fn screen(app: &App, width: u16, height: u16) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }

    fn text(app: &App) -> String {
        screen(app, 100, 30).join("\n")
    }

    fn row<'a>(rows: &'a [String], needle: &str) -> &'a str {
        rows.iter()
            .find(|row| row.contains(needle))
            .unwrap_or_else(|| panic!("no {needle} in {rows:#?}"))
    }

    fn status(question: &str) -> Status {
        let slots = [
            (Slot::Done, [Slot::Failed, Slot::Done]),
            (Slot::Running, [Slot::Open, Slot::Open]),
            (Slot::Open, [Slot::Done, Slot::Done]),
        ];
        let mut slots = slots.into_iter();
        Status {
            question: question.into(),
            fake: false,
            cancelled: false,
            agents: AGENTS.map(|agent| {
                let (draft, reviews) = slots.next().unwrap();
                AgentStatus {
                    agent,
                    draft,
                    reviews,
                }
            }),
            synthesis_ready: false,
        }
    }

    fn with_status(status: Status) -> App {
        let mut app = App::default();
        app.status = Some(status);
        app
    }

    fn summary(question: &str) -> ProjectSummary {
        ProjectSummary {
            id: "id-1".into(),
            question: question.into(),
            fake: false,
            cancelled: false,
            drafts: 1,
            reviews: 0,
            error: None,
        }
    }

    #[test]
    fn status_rows_show_each_agent_with_its_draft_and_reviews() {
        let mut app = with_status(status("Why?"));
        let rows = screen(&app, 80, 24);
        let claude = row(&rows, "claude");
        assert!(claude.contains("draft: done"), "{claude}");
        assert!(claude.contains("reviews 1/2: failed, done"), "{claude}");
        let codex = row(&rows, "codex");
        assert!(codex.contains("draft: running"), "{codex}");
        assert!(codex.contains("reviews 0/2: waiting"), "{codex}");
        let manual = row(&rows, "antigravity");
        assert!(manual.contains("draft: manual"), "{manual}");
        assert!(manual.contains("reviews 2/2: done"), "{manual}");
        row(&rows, "Synthesis packet: not ready");
        row(&rows, "Why?");
        assert!(!rows.join("").contains("fake"));

        let status = app.status.as_mut().unwrap();
        status.synthesis_ready = true;
        status.fake = true;
        status.cancelled = true;
        status.agents[2].draft = Slot::Exhausted;
        let rows = screen(&app, 80, 24);
        row(&rows, "Synthesis packet: ready");
        assert!(row(&rows, "[fake agents]").contains("[cancelled]"));
        assert!(row(&rows, "antigravity").contains("draft: no attempts left"));
    }

    #[test]
    fn a_fake_project_has_no_manual_agent() {
        let mut status = status("Why?");
        status.fake = true;
        let rows = screen(&with_status(status), 80, 24);
        assert!(row(&rows, "antigravity").contains("draft: waiting"));
    }

    #[test]
    fn an_agent_without_a_provider_is_manual() {
        let mut app = with_status(status("Why?"));
        app.manual = vec!["codex".into(), "claude".into()];
        let rows = screen(&app, 80, 24);
        assert!(row(&rows, "codex").contains("draft: running"));
        assert!(row(&rows, "codex").contains("reviews 0/2: manual"));
        assert!(row(&rows, "claude").contains("reviews 1/2: failed, done"));
        app.status.as_mut().unwrap().fake = true;
        assert!(row(&screen(&app, 80, 24), "codex").contains("reviews 0/2: waiting"));
    }

    #[test]
    fn a_long_question_is_shortened_after_the_markers() {
        let mut status = status(&"why ".repeat(100));
        status.fake = true;
        let rows = screen(&with_status(status), 60, 20);
        assert!(rows[0].contains("[fake agents]"), "{}", rows[0]);
        assert!(rows[0].ends_with('…'), "{}", rows[0]);
    }

    #[test]
    fn a_fake_run_never_shows_an_alias() {
        let dir = temp_dir();
        let coordinator = Coordinator::open(&dir.join("state.sqlite")).unwrap();
        let project = coordinator.init("Why?", true).unwrap();
        let (fakes, _) = providers(true, false).unwrap();
        let (timeout, max_attempts) = timeout_and_attempts(true, None);
        let mut app = App::default();
        app.state = RunState::Running;
        let app = RefCell::new(app);
        let show = |app: &mut App| {
            let status = coordinator.status(&project).unwrap();
            update(app, Msg::Refreshed(status));
        };
        let on_event = |event: RunEvent| {
            let msg = match event {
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
                    failure: failure.map(|reason| format!("{reason:?}")),
                },
            };
            update(&mut app.borrow_mut(), msg);
            show(&mut app.borrow_mut());
        };
        let options = RunOptions {
            timeout,
            attempts_per_run: max_attempts,
            max_calls: None,
            on_event: &on_event,
            cancel: Default::default(),
        };
        let lock = coordinator.lock_run(&project).unwrap();
        coordinator.run(&lock, &fakes, options).unwrap();
        let mut app = app.into_inner();
        app.picker = Some(Picker {
            projects: coordinator.projects().unwrap(),
            selected: 0,
        });
        let with_list = screen(&app, 300, 100).join("\n");
        app.picker = None;
        let with_log = screen(&app, 300, 100).join("\n");
        assert!(with_log.contains("Finished: codex review"));
        assert!(with_log.contains("Synthesis packet: ready"));

        for agent in AGENTS {
            let targets = coordinator.review_targets(&project, agent).unwrap();
            assert_eq!(targets.len(), 2);
            for target in targets {
                let start = &target.alias[..8];
                assert!(!with_log.contains(start) && !with_list.contains(start));
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn escapes_and_bidi_overrides_are_not_drawn() {
        const BAD: &str = "a\x1b[2J\u{202e}b\r\nc\td\u{2066}\u{9b}";
        let mut app = with_status(status(BAD));
        app.log = vec![format!("log {BAD}")];
        app.input = format!("input {BAD}");
        let mut screens = vec![text(&app)];
        let mut broken = summary("x");
        broken.id = BAD.into();
        broken.error = Some(BAD.into());
        app.picker = Some(Picker {
            projects: vec![summary(BAD), broken],
            selected: 0,
        });
        screens.push(text(&app));
        for screen in &screens {
            let bad =
                |c: char| c != '\n' && (c.is_control() || matches!(c, '\u{202e}' | '\u{2066}'));
            assert!(!screen.contains(bad), "{screen:?}");
        }
        assert!(screens[0].contains("log a[2Jb  c d"), "{}", screens[0]);
        assert!(screens[0].contains("input a[2Jb"));
        assert!(screens[1].contains("cannot be read: a[2Jb"));
    }

    #[test]
    fn questions_are_shown_in_full_even_on_a_small_screen() {
        let mut app = with_status(status("Why?"));
        app.state = RunState::Confirming { calls: 7 };
        let rows = screen(&app, 80, 24);
        let question = row(&rows, "[y/N]");
        assert!(question.starts_with("? "), "{question}");
        assert!(question.contains("up to 7 model calls"), "{question}");

        assert!(question.contains("\"Why?\""), "{question}");

        let long = format!("a\x1b[2J\u{202e}\n{}", "b".repeat(500));
        app.status = Some(status(&long));
        let rows = screen(&app, 80, 24).join(" ");
        let rows = rows.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(rows.contains("7 model calls for \"a[2J bbb"), "{rows}");
        assert!(rows.contains("bb…\"? [y/N]"), "{rows}");

        let small = screen(&app, 20, 5).join(" ");
        assert!(small.contains('7') && small.contains("[y/N]"), "{small}");

        app.state = RunState::Running;
        app.question = Some(Question::Stop { quit: true });
        let narrow = screen(&app, 40, 12).join(" ");
        assert!(
            narrow.contains("three") && narrow.contains("[y/N]"),
            "{narrow}"
        );
    }

    #[test]
    fn the_hint_says_when_letters_are_ignored() {
        let mut app = with_status(status("Why?"));
        app.question = Some(Question::CancelProject);
        press(&mut app, KeyCode::Char('n'));
        assert!(text(&app).contains("Letters are ignored"));
        press(&mut app, KeyCode::Enter);
        assert!(!text(&app).contains("Letters are ignored"));
    }

    fn resized(width: u16, height: u16) -> App {
        let mut app = App::default();
        update(&mut app, Msg::Resize { width, height });
        app
    }

    fn press(app: &mut App, code: KeyCode) {
        update(app, Msg::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    }

    /// The rows under the rule and above the input line.
    fn log_part(app: &App, width: u16, height: u16) -> Vec<String> {
        let rows = screen(app, width, height);
        let from = rows.iter().position(|row| row.starts_with("──")).unwrap();
        let to = rows.iter().position(|row| row.starts_with("> ")).unwrap();
        let rows = rows[from + 1..to].iter();
        rows.map(|row| row.trim_end().to_owned())
            .filter(|row| !row.is_empty())
            .collect()
    }

    #[test]
    fn the_log_shows_its_end_and_pages_back() {
        let mut app = resized(100, 30);
        app.log = (0..50).map(|n| format!("line {n:02}")).collect();
        let bottom = text(&app);
        assert!(bottom.contains("line 49") && !bottom.contains("line 00"));
        press(&mut app, KeyCode::PageUp);
        let scrolled = text(&app);
        assert!(!scrolled.contains("line 49"));
        assert!(scrolled.contains("more below"), "{scrolled}");
        for _ in 0..10 {
            press(&mut app, KeyCode::PageUp);
        }
        let top = log_part(&app, 100, 30);
        assert_eq!((top[0].as_str(), top.len()), ("line 00", 26));
    }

    #[test]
    fn paging_skips_no_row_and_reaches_the_middle_of_a_long_line() {
        let (width, height) = (30, 10);
        let long: Vec<String> = (0..60).map(|n| format!("w{n:02}")).collect();
        let mut app = resized(width, height);
        app.log = (0..10).map(|n| format!("before {n}")).collect();
        app.log.push(long.join(" "));
        app.log.extend((0..10).map(|n| format!("after {n}")));
        let every: Vec<String> = app
            .log
            .iter()
            .flat_map(|line| wrap(line, width.into()))
            .map(|row| row.trim_end().to_owned())
            .collect();
        assert!(every.len() > 25, "the long line takes several rows");

        // Pages may overlap, but each must continue where the last one began or before.
        let mut seen = log_part(&app, width, height);
        let mut start = every.len() - seen.len();
        assert_eq!(seen, every[start..]);
        while start > 0 {
            press(&mut app, KeyCode::PageUp);
            let page = log_part(&app, width, height);
            let at = every.windows(page.len()).position(|w| w == page).unwrap();
            assert!(at < start && at + page.len() >= start, "{page:?}");
            start = at;
        }
        let mut end = seen.len();
        while app.scroll.is_some() {
            press(&mut app, KeyCode::PageDown);
            seen = log_part(&app, width, height);
            let at = every.windows(seen.len()).position(|w| w == seen).unwrap();
            assert!(at + seen.len() >= end, "{seen:?}");
            if end < every.len() {
                assert!(at <= every.len() - seen.len());
            }
            end = at + seen.len();
        }
        assert_eq!(end, every.len());
    }

    #[test]
    fn every_question_is_readable_or_cannot_be_approved() {
        let questions: [(RunState, Option<Question>, &str); 6] = [
            (RunState::Confirming { calls: 7 }, None, "7"),
            (
                RunState::Confirming { calls: usize::MAX },
                None,
                "18446744073709551615",
            ),
            (
                RunState::Running,
                Some(Question::Stop { quit: true }),
                "quit",
            ),
            (
                RunState::Checking,
                Some(Question::Stop { quit: false }),
                "Stop",
            ),
            (RunState::Idle, Some(Question::CancelProject), "Cancel"),
            (RunState::Idle, Some(Question::DeleteSaved(12)), "Delete"),
        ];
        for (state, question, needle) in questions {
            for width in [1, 5, 10, 14, 19, 20, 21, 24, 33, 40, 80] {
                for height in [1, 2, 3, 4, 8, 24] {
                    for name in ["Why?", &"long ".repeat(99), &"\u{6f22}".repeat(99)] {
                        let mut app = with_status(status(name));
                        app.state = state;
                        app.question = question;
                        update(&mut app, Msg::Resize { width, height });
                        // Without spaces, a word or number broken over rows still matches.
                        let shown = screen(&app, width, height).concat().replace(' ', "");
                        let readable = shown.contains(needle) && shown.contains("[y/N]");
                        press(&mut app, KeyCode::Char('y'));
                        let approved = app.state != state || app.question != question;
                        assert_eq!(approved, width >= 20 && height >= 2, "{width}x{height}");
                        assert!(!approved || readable, "{width}x{height} {needle}: {shown}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_reviews_column_does_not_move() {
        let mut status = status("Why?");
        status.agents[2].draft = Slot::Exhausted;
        let rows = screen(&with_status(status), 80, 24);
        let column = |agent| row(&rows, agent).find("reviews");
        assert_eq!(column("claude"), column("antigravity"));
    }

    #[test]
    fn long_log_lines_wrap() {
        let mut app = App::default();
        app.log = vec![format!("start {}end", "word ".repeat(40))];
        let screen = screen(&app, 30, 20).join("\n");
        assert!(
            screen.contains("start") && screen.contains("end"),
            "{screen}"
        );
    }

    #[test]
    fn the_input_line_keeps_its_end_and_offers_commands() {
        let mut app = App::default();
        app.input = "/pr".into();
        let shown = text(&app);
        assert!(shown.contains("> /pr"));
        assert!(shown.contains("/projects  /prompt"), "{shown}");
        app.input = format!("{}tail", "x".repeat(200));
        let rows = screen(&app, 40, 10);
        assert!(row(&rows, "> ").contains("tail"), "{rows:#?}");
    }

    #[test]
    fn the_project_list_keeps_the_selection_in_view() {
        let projects = (0..50).map(|n| summary(&format!("question {n:02}")));
        let mut app = App::default();
        app.picker = Some(Picker {
            projects: projects.collect(),
            selected: 40,
        });
        let rows = screen(&app, 80, 12);
        assert!(row(&rows, "question 40").starts_with("> "), "{rows:#?}");
    }

    #[test]
    fn extreme_sizes_and_wide_text_do_not_panic() {
        let wide = "漢".repeat(10_000);
        let mut app = with_status(status(&wide));
        app.log = vec![wide.clone(), "e\u{301}👩‍👩‍👧".repeat(1_000)];
        app.input = wide.clone();
        app.state = RunState::Confirming { calls: usize::MAX };
        for picker in [false, true] {
            app.picker = picker.then(|| Picker {
                projects: vec![summary(&wide)],
                selected: 0,
            });
            for scroll in [None, Some((0, 0)), Some((usize::MAX, usize::MAX))] {
                app.scroll = scroll;
                for (width, height) in [(20, 5), (300, 100), (1, 1), (0, 0), (2, 40)] {
                    screen(&app, width, height);
                }
            }
        }
    }

    #[test]
    fn a_document_is_drawn_clean_with_its_keys() {
        let mut app = resized(80, 12);
        let mut lines: Vec<String> = (0..50).map(|n| format!("row {n:02}")).collect();
        lines[0] = "a\x1b[2J\u{202e}b\tc".into();
        let (title, body) = ("Synthesis packet".into(), lines.join("\n"));
        update(&mut app, Msg::Document { title, body });
        let rows = screen(&app, 80, 12);
        row(&rows, "── Synthesis packet, more below");
        row(&rows, "a[2Jb c");
        assert!(row(&rows, "c copies").contains("s saves"));
        assert!(!rows.concat().contains(['\x1b', '\u{202e}', '\t']));
        press(&mut app, KeyCode::PageDown);
        assert!(!screen(&app, 80, 12).concat().contains("a[2Jb c"));
        for _ in 0..9 {
            press(&mut app, KeyCode::PageDown);
        }
        let rows = screen(&app, 80, 12);
        row(&rows, "row 49");
        assert!(!row(&rows, "── Synthesis packet").contains("more below"));
        // The log is hidden, so its news are shown in place of the keys.
        update(&mut app, Msg::Log("Finished: codex draft".into()));
        row(&screen(&app, 80, 12), "Finished: codex draft");
        press(&mut app, KeyCode::PageUp);
        row(&screen(&app, 80, 12), "c copies");
    }

    #[test]
    fn the_paste_area_shows_the_end_of_the_text() {
        let mut app = with_status(status("Why?"));
        update(
            &mut app,
            Msg::Resize {
                width: 80,
                height: 14,
            },
        );
        let target = |alias: &str, done| ReviewTarget {
            alias: alias.into(),
            done,
        };
        let targets = vec![target("alias-one", true), target("alias-two", false)];
        let agent = "codex".into();
        update(&mut app, Msg::Targets { agent, targets });
        let rows = screen(&app, 80, 14);
        row(&rows, "Which draft does codex review?");
        assert!(row(&rows, "alias-one").contains("review is in"));
        assert!(row(&rows, "alias-two").starts_with("> "));
        press(&mut app, KeyCode::Enter);
        let text = "first\n".to_owned() + &"line\n".repeat(50) + "\x1b[2Jlast";
        update(&mut app, Msg::Paste(text));
        let rows = screen(&app, 80, 14);
        assert!(row(&rows, "── ").contains("codex review of draft alias-two"));
        row(&rows, "[2Jlast");
        row(&rows, "Ctrl-D sends");
        assert!(!rows.concat().contains("first"));
    }
}
