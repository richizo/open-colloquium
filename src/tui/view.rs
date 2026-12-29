//! Drawing of the terminal interface.

use crate::{
    adapters::cli::SPECS,
    coordinator::{sanitize, AgentStatus, Slot, Status},
    tui::{
        app::{project_line, App, Picker, RunState},
        command::matching,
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

pub fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    if area.is_empty() {
        return;
    }
    let width = area.width.into();
    let question = app.prompt().map_or_else(Vec::new, |prompt| {
        wrap(&format!("? {}", clean(&prompt)), width)
    });
    let status = app.status.as_ref().map_or_else(Vec::new, status_rows);

    // On a small screen the parts that are listed first win.
    let mut free = usize::from(area.height);
    let mut take = |wanted: usize| {
        let taken = wanted.min(free);
        free -= taken;
        taken
    };
    let input_rows = take(1);
    let question_rows = take(question.len());
    let header_rows = take(1);
    let status_rows = take(status.len());
    let body_min = take(1);
    let hint_rows = take(1);
    let rule_rows = usize::from(free >= 2);
    free -= rule_rows;
    let body_rows = body_min + free;

    let mut y = area.y;
    let mut put = |line: Line, rows: usize| {
        if rows > 0 {
            frame.render_widget(line, Rect::new(area.x, y, area.width, 1));
            y += 1;
        }
    };
    put(header(app, width), header_rows);
    for line in status.into_iter().take(status_rows) {
        put(Line::raw(truncate(&line, width)), 1);
    }
    put(rule(app, width), rule_rows);
    let mut body = match &app.picker {
        Some(picker) => picker_rows(picker, width, body_rows),
        None => log_rows(app, width, body_rows),
    };
    body.resize_with(body_rows, Line::default);
    for line in body {
        put(line, 1);
    }
    // The end of the question holds the choices, so it is what stays.
    let style = Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED);
    for line in &question[question.len() - question_rows..] {
        put(Line::styled(format!("{line:width$}"), style), 1);
    }
    let input = tail(&clean(&app.input), width.saturating_sub(3));
    let column = (2 + Span::raw(&input).width()).min(width - 1);
    let prompt = Span::styled("> ", Style::new().fg(ACCENT).add_modifier(Modifier::BOLD));
    let cursor = header_rows + status_rows + rule_rows + body_rows + question_rows;
    put(Line::from(vec![prompt, Span::raw(input)]), input_rows);
    put(hint(app, width), hint_rows);
    if input_rows > 0 {
        frame.set_cursor_position((area.x + column as u16, area.y + cursor as u16));
    }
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

fn status_rows(status: &Status) -> Vec<String> {
    let mut rows: Vec<String> = status
        .agents
        .iter()
        .map(|agent| agent_row(agent, status.fake))
        .collect();
    rows.push(match status.synthesis_ready {
        true => "Synthesis packet: ready".into(),
        false => "Synthesis packet: not ready, drafts or reviews are missing".into(),
    });
    rows
}

fn agent_row(agent: &AgentStatus, fake: bool) -> String {
    // An agent without a driver waits for the owner, not for a run.
    let manual = !fake
        && SPECS
            .iter()
            .any(|spec| spec.agent == agent.agent && spec.disabled.is_some());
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
        "{:<12} draft: {:<8} reviews {done}/2: {reviews}",
        agent.agent,
        word(agent.draft),
    )
}

/// A separator that names what is under it.
fn rule(app: &App, width: usize) -> Line<'static> {
    let title = match &app.picker {
        Some(_) => "Projects".into(),
        None if app.scroll > 0 => format!("Log, {} newer lines below", app.scroll),
        None => "Log".into(),
    };
    let line = format!("── {title} {}", "─".repeat(width));
    Line::styled(cut(&line, width).0.to_owned(), Style::new().fg(ACCENT))
}

/// The wrapped log, ending `scroll` lines before the end. Only what fits is wrapped.
fn log_rows(app: &App, width: usize, height: usize) -> Vec<Line<'static>> {
    let end = app.log.len() - app.scroll.min(app.log.len().saturating_sub(1));
    let mut rows = Vec::new();
    for line in app.log[..end].iter().rev() {
        if rows.len() >= height {
            break;
        }
        rows.extend(wrap(&clean(line), width).into_iter().rev());
    }
    rows.truncate(height);
    rows.reverse();
    // Scrolled to the start, what follows fills the rest.
    for line in &app.log[end..] {
        if rows.len() >= height {
            break;
        }
        rows.extend(wrap(&clean(line), width));
    }
    rows.truncate(height);
    rows.into_iter().map(Line::raw).collect()
}

fn picker_rows(picker: &Picker, width: usize, height: usize) -> Vec<Line<'static>> {
    let first = (picker.selected + 1).saturating_sub(height);
    let projects = picker.projects.iter().enumerate().skip(first);
    projects
        .take(height)
        .map(|(index, project)| {
            let selected = index == picker.selected;
            let mark = if selected { "> " } else { "  " };
            let line = truncate(&format!("{mark}{}", clean(&project_line(project))), width);
            match selected {
                true => Line::styled(line, Style::new().add_modifier(Modifier::REVERSED)),
                false => Line::raw(line),
            }
        })
        .collect()
}

fn hint(app: &App, width: usize) -> Line<'static> {
    let commands = matching(&app.input).collect::<Vec<_>>().join("  ");
    let hint = if app.input.starts_with('/') && !commands.is_empty() {
        format!("Tab completes: {commands}")
    } else if app.picker.is_some() {
        "Up and Down select, Enter opens, Esc closes".into()
    } else if app.scroll > 0 {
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
            AgentStatus, Coordinator, ProjectSummary, RunEvent, RunOptions, Slot, Status,
        },
        protocol::AGENTS,
        session::{providers, timeout_and_attempts},
        testutil::temp_dir,
        tui::app::{update, Msg, Picker, Question, RunState},
    };
    use ratatui::{backend::TestBackend, Terminal};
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
    fn the_log_shows_its_end_and_scrolls() {
        let mut app = App::default();
        app.log = (0..50).map(|n| format!("line {n:02}")).collect();
        let bottom = text(&app);
        assert!(bottom.contains("line 49") && !bottom.contains("line 00"));
        app.scroll = 10;
        let scrolled = text(&app);
        assert!(scrolled.contains("line 39") && !scrolled.contains("line 40"));
        assert!(scrolled.contains("10 newer"), "{scrolled}");
        app.scroll = 49;
        let top = text(&app);
        assert!(top.contains("line 00") && top.contains("line 05"));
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
            for scroll in [0, 1, usize::MAX] {
                app.scroll = scroll;
                for (width, height) in [(20, 5), (300, 100), (1, 1), (0, 0), (2, 40)] {
                    screen(&app, width, height);
                }
            }
        }
    }
}
