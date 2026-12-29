//! What the owner typed on the input line.

use crate::protocol::AGENTS;
use std::path::PathBuf;

#[derive(Debug, PartialEq, Eq)]
pub enum Input {
    Question(String),
    New(String),
    Fake(String),
    Projects,
    Open(String),
    Run,
    Stop,
    Status,
    Prompt,
    Packet(String),
    Submit(String, Option<PathBuf>),
    Review(String),
    Synthesis,
    Verify,
    Cancel,
    Doctor,
    Help,
    Quit,
}

/// Names for completion, and whether an argument follows.
const COMMANDS: [(&str, bool); 17] = [
    ("/new", true),
    ("/fake", true),
    ("/projects", false),
    ("/open", true),
    ("/run", false),
    ("/stop", false),
    ("/status", false),
    ("/prompt", false),
    ("/packet", true),
    ("/submit", true),
    ("/review", true),
    ("/synthesis", false),
    ("/verify", false),
    ("/cancel", false),
    ("/doctor", false),
    ("/help", false),
    ("/quit", false),
];

/// Only text without a leading `/` is a question, so a mistyped command never becomes one. Nor
/// does an answer to a yes-or-no question that is not open.
pub fn parse(line: &str) -> Result<Input, String> {
    let line = line.trim();
    if line.is_empty() {
        return Err("Type a question or a command; /help lists them".into());
    }
    if ["y", "yes", "n", "no"].contains(&line.to_lowercase().as_str()) {
        return Err(format!(
            "Nothing is asked now; /new {line} makes it a research question"
        ));
    }
    if !line.starts_with('/') {
        return Ok(Input::Question(line.to_owned()));
    }
    let (name, rest) = split(line);
    let text = || match rest.is_empty() {
        true => Err(format!("{name} needs an argument")),
        false => Ok(rest.to_owned()),
    };
    let bare = |input| match rest.is_empty() {
        true => Ok(input),
        false => Err(format!("{name} takes no argument")),
    };
    match name {
        "/new" => text().map(Input::New),
        "/fake" => text().map(Input::Fake),
        "/open" => text().map(Input::Open),
        "/packet" => agent(name, rest).map(Input::Packet),
        "/review" => agent(name, rest).map(Input::Review),
        "/submit" => {
            let (first, file) = split(rest);
            let file = (!file.is_empty()).then(|| file.into());
            Ok(Input::Submit(agent(name, first)?, file))
        }
        "/projects" => bare(Input::Projects),
        "/run" => bare(Input::Run),
        "/stop" => bare(Input::Stop),
        "/status" => bare(Input::Status),
        "/prompt" => bare(Input::Prompt),
        "/synthesis" => bare(Input::Synthesis),
        "/verify" => bare(Input::Verify),
        "/cancel" => bare(Input::Cancel),
        "/doctor" => bare(Input::Doctor),
        "/help" => bare(Input::Help),
        "/quit" => bare(Input::Quit),
        _ => Err(format!("Unknown command: {name}; /help lists them")),
    }
}

/// The first word and the trimmed rest.
fn split(text: &str) -> (&str, &str) {
    text.split_once(char::is_whitespace)
        .map_or((text, ""), |(first, rest)| (first, rest.trim()))
}

fn agent(command: &str, name: &str) -> Result<String, String> {
    match AGENTS.contains(&name) {
        true => Ok(name.to_owned()),
        false => Err(format!("{command} needs an agent: {}", AGENTS.join(", "))),
    }
}

/// The commands whose name starts with what is typed.
pub fn matching(line: &str) -> impl Iterator<Item = &'static str> + '_ {
    let names = COMMANDS.iter().map(|&(name, _)| name);
    names.filter(move |name| name.starts_with(line))
}

/// The input line after Tab, if Tab adds something.
pub fn complete(line: &str) -> Option<String> {
    if !line.starts_with('/') {
        return None;
    }
    let mut matches = COMMANDS.iter().filter(|(name, _)| name.starts_with(line));
    let &(first, argument) = matches.next()?;
    let mut common = first;
    let mut unique = true;
    for (name, _) in matches {
        unique = false;
        let same = common.bytes().zip(name.bytes()).take_while(|(a, b)| a == b);
        common = &common[..same.count()];
    }
    let mut completed = common.to_owned();
    if unique && argument {
        completed.push(' ');
    }
    (completed != line).then_some(completed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_is_a_question() {
        assert_eq!(
            parse("  Is P = NP? "),
            Ok(Input::Question("Is P = NP?".into()))
        );
    }

    #[test]
    fn mistakes_are_errors_and_never_questions() {
        for line in [
            "/rnu",
            "/",
            "/submit",
            "/submit nobody",
            "/review",
            "/packet nobody",
            "/review claude codex",
            "/new",
            "/fake   ",
            "/open",
            "/run now",
            "/quit!",
            "",
            "   ",
        ] {
            assert!(parse(line).is_err(), "{line:?}");
        }
    }

    #[test]
    fn arguments_are_trimmed() {
        assert_eq!(parse("/new  padded "), Ok(Input::New("padded".into())));
        assert_eq!(parse(" /fake a  b "), Ok(Input::Fake("a  b".into())));
        assert_eq!(parse("/open  abc "), Ok(Input::Open("abc".into())));
        assert_eq!(parse("/packet codex"), Ok(Input::Packet("codex".into())));
        assert_eq!(parse("/review claude"), Ok(Input::Review("claude".into())));
        assert_eq!(
            parse("/submit antigravity"),
            Ok(Input::Submit("antigravity".into(), None))
        );
        assert_eq!(
            parse("/submit codex  my answer.md "),
            Ok(Input::Submit("codex".into(), Some("my answer.md".into())))
        );
    }

    #[test]
    fn commands_without_arguments() {
        for (line, input) in [
            ("/projects", Input::Projects),
            ("/run", Input::Run),
            ("/stop", Input::Stop),
            ("/status", Input::Status),
            ("/prompt", Input::Prompt),
            ("/synthesis", Input::Synthesis),
            ("/verify", Input::Verify),
            ("/cancel", Input::Cancel),
            ("/doctor", Input::Doctor),
            ("/help", Input::Help),
            ("/quit ", Input::Quit),
        ] {
            assert_eq!(parse(line), Ok(input), "{line:?}");
        }
    }

    #[test]
    fn completion_extends_as_far_as_the_commands_agree() {
        assert_eq!(complete("/do").as_deref(), Some("/doctor"));
        assert_eq!(complete("/sub").as_deref(), Some("/submit "));
        assert_eq!(complete("/s").as_deref(), None);
        assert_eq!(complete("/pr").as_deref(), Some("/pro"));
        assert_eq!(complete("/zz"), None);
        assert_eq!(complete("question"), None);
        assert_eq!(complete("/submit c"), None);
    }
}
