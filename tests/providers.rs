//! Runs stub CLIs through the real providers. No model is called.
#![cfg(target_os = "linux")]

mod support;

use open_colloquium::{
    adapters::{
        cli::{diagnose, provider, CliSpec, Diagnosis, SPECS},
        sandbox::supported,
        CancelToken, Provider, ProviderError, Request,
    },
    protocol::Phase,
};
use std::{
    env,
    ffi::OsString,
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::Path,
    time::Duration,
};
use support::{Lab, CLAUDE_OK, CODEX_OK};

macro_rules! require_sandbox {
    () => {
        if let Err(error) = supported() {
            eprintln!("skipped: {error:#}");
            return;
        }
    };
}

fn spec(agent: &str) -> &'static CliSpec {
    SPECS.iter().find(|spec| spec.agent == agent).unwrap()
}

fn check(lab: &Lab, agent: &str) -> Diagnosis {
    diagnose(spec(agent), lab.path().as_os_str(), &lab.home(agent))
}

fn problem(lab: &Lab, agent: &str) -> String {
    let diagnosis = check(lab, agent);
    assert!(provider(spec(agent), &diagnosis, true).is_err());
    diagnosis.problem.unwrap()
}

fn ready(lab: &Lab, agent: &str) -> Box<dyn Provider> {
    provider(spec(agent), &check(lab, agent), false).unwrap()
}

fn call(provider: &dyn Provider, phase: Phase) -> Result<String, ProviderError> {
    let request = Request {
        prompt: "What is known?".into(),
        phase,
    };
    provider.run(&request, Duration::from_secs(20), &CancelToken::default())
}

fn values<'a>(answer: &'a str, key: &str) -> Vec<&'a str> {
    let line = |line: &'a str| line.strip_prefix(key)?.strip_prefix(' ');
    answer.lines().filter_map(line).collect()
}

fn with<'a>(base: &[(&'a str, &'a str)], extra: (&'a str, &'a str)) -> Vec<(&'a str, &'a str)> {
    let kept = base.iter().filter(|(key, _)| *key != extra.0).copied();
    kept.chain([extra]).collect()
}

#[test]
fn missing_binary_is_reported() {
    let lab = Lab::new();
    for agent in ["claude", "codex"] {
        assert_eq!(check(&lab, agent).binary, None);
        assert!(problem(&lab, agent).contains("not found"));
    }
}

#[test]
fn only_absolute_path_entries_and_executable_files_count() {
    let lab = Lab::new();
    lab.install("claude", &CLAUDE_OK);
    let up = "../".repeat(env::current_dir().unwrap().components().count());
    let relative = format!("{up}{}", lab.path().strip_prefix("/").unwrap().display());
    assert!(Path::new(&relative).join("claude").exists());
    for path in [relative, String::new()] {
        let diagnosis = diagnose(spec("claude"), path.as_ref(), &lab.home("claude"));
        assert_eq!(diagnosis.binary, None);
    }

    let plain = lab.root.join("plain");
    support::private_dir(&plain);
    fs::write(plain.join("claude"), "text").unwrap();
    let path: OsString = env::join_paths([plain, lab.path()]).unwrap();
    let binary = diagnose(spec("claude"), &path, &lab.home("claude")).binary;
    let installed = lab.root.join("claude-package/bin/claude");
    assert_eq!(binary, Some(installed.canonicalize().unwrap()));
}

#[test]
fn subscription_login_is_accepted() {
    require_sandbox!();
    let lab = Lab::new();
    lab.install("claude", &CLAUDE_OK);
    let on_stdout = [CODEX_OK[0], ("login_out", CODEX_OK[1].1)];
    for (codex, warning) in [(CODEX_OK, ""), (on_stdout, "WARNING: PATH alias")] {
        lab.install("codex", &with(&codex, ("warning", warning)));
        for (agent, version) in [("claude", "2.1.358"), ("codex", "0.180.0")] {
            let diagnosis = check(&lab, agent);
            assert_eq!(diagnosis.problem, None);
            assert!(diagnosis.subscription_login);
            assert_eq!(diagnosis.version.as_deref(), Some(version));
            let info = provider(spec(agent), &diagnosis, false).unwrap().info();
            assert_eq!(
                (info.name.as_str(), info.version.as_str()),
                (agent, version)
            );
        }
    }
}

fn assert_login_refused(agent: &str, ok: &[(&str, &str)], extra: (&str, &str)) {
    let lab = Lab::new();
    lab.install(agent, &with(ok, extra));
    let diagnosis = check(&lab, agent);
    assert!(!diagnosis.subscription_login, "{extra:?}");
    let problem = problem(&lab, agent);
    assert!(problem.contains("no subscription login"), "{problem}");
    // The status output holds the owner's address and may hold part of a key.
    assert!(!problem.contains("owner@example.com") && !problem.contains("sk-"));
}

#[test]
fn api_key_login_disables() {
    require_sandbox!();
    let key = r#"{"loggedIn":true,"authMethod":"api_key","email":"owner@example.com"}"#;
    assert_login_refused("claude", &CLAUDE_OK, ("login_out", key));
    let key = "Logged in using an API key - sk-proj";
    assert_login_refused("codex", &CODEX_OK, ("login_err", key));
    // Contradictory streams are not a confirmation.
    assert_login_refused("codex", &CODEX_OK, ("login_out", key));
}

#[test]
fn unknown_login_disables() {
    require_sandbox!();
    for status in [
        "",
        "Logged in",
        "[]",
        r#"{"authMethod":"claude.ai"}"#,
        r#"{"loggedIn":"true","authMethod":"claude.ai"}"#,
        r#"{"loggedIn":false,"authMethod":"claude.ai"}"#,
        r#"{"loggedIn":true}"#,
        r#"{"loggedIn":true,"authMethod":"claude.ai-console"}"#,
    ] {
        assert_login_refused("claude", &CLAUDE_OK, ("login_out", status));
    }
    for status in [
        "",
        "Not logged in",
        "Logged in using ChatGPT Enterprise key",
    ] {
        assert_login_refused("codex", &CODEX_OK, ("login_err", status));
    }
    assert_login_refused("codex", &CODEX_OK, ("login_out", "Not logged in"));
    for (agent, ok) in [("claude", CLAUDE_OK), ("codex", CODEX_OK)] {
        assert_login_refused(agent, &ok, ("login_exit", "1"));
    }
}

#[test]
fn unverified_version_disables_unless_allowed() {
    require_sandbox!();
    let lab = Lab::new();
    lab.install("codex", &with(&CODEX_OK, ("version", "codex-cli 0.180.1")));
    let diagnosis = check(&lab, "codex");
    assert_eq!(diagnosis.version.as_deref(), Some("0.180.1"));
    let error = provider(spec("codex"), &diagnosis, false).err().unwrap();
    assert!(error.contains("0.180.1") && error.contains("0.180.0"));
    let allowed = provider(spec("codex"), &diagnosis, true).unwrap();
    assert_eq!(allowed.info().version, "0.180.1");
}

#[test]
fn unreadable_version_is_never_allowed() {
    require_sandbox!();
    let long = format!("1{}", "0".repeat(100));
    for version in ["", "codex-cli", "codex-cli 1\u{1b}[2J", &long] {
        let lab = Lab::new();
        lab.install("codex", &with(&CODEX_OK, ("version", version)));
        assert!(problem(&lab, "codex").contains("version"), "{version:?}");
    }
}

#[test]
fn draft_and_review_use_their_args() {
    require_sandbox!();
    let lab = Lab::new();
    lab.install("claude", &CLAUDE_OK);
    lab.install("codex", &CODEX_OK);
    for agent in ["claude", "codex"] {
        let provider = ready(&lab, agent);
        assert!(!provider.is_fake());
        let spec = spec(agent);
        assert_ne!(spec.draft_args, spec.review_args);
        for (phase, args) in [
            (Phase::Draft, spec.draft_args),
            (Phase::Review, spec.review_args),
        ] {
            let answer = call(provider.as_ref(), phase).unwrap();
            assert_eq!(values(&answer, "arg"), args);
            assert_eq!(values(&answer, "prompt"), ["What is known?"]);
        }
    }
}

#[test]
fn child_gets_only_its_own_environment() {
    require_sandbox!();
    let lab = Lab::new();
    lab.install("claude", &CLAUDE_OK);
    lab.install("codex", &CODEX_OK);
    for (agent, extra) in [("claude", "CLAUDE_CONFIG_DIR"), ("codex", "CODEX_HOME")] {
        let answer = call(ready(&lab, agent).as_ref(), Phase::Draft).unwrap();
        let env = values(&answer, "env");
        for name in ["HOME", extra] {
            let expected = format!("{name}={}", lab.home(agent).display());
            assert!(env.contains(&expected.as_str()), "{expected}");
        }
        assert!(env
            .iter()
            .any(|v| v.starts_with("HTTPS_PROXY=http://127.0.0.1:")));
        assert!(!answer.contains("owner-key"));
        assert!(!env.iter().any(|v| v.to_lowercase().starts_with("no_proxy")));
        if agent == "claude" {
            assert!(env.contains(&"DISABLE_TELEMETRY=1"));
            assert!(env.contains(&"CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1"));
        }
    }
}

#[test]
fn scratch_is_fresh_and_home_persists() {
    require_sandbox!();
    let lab = Lab::new();
    lab.install("claude", &CLAUDE_OK);
    let provider = ready(&lab, "claude");
    let mut directories = Vec::new();
    for previous in ["0", "1"] {
        let answer = call(provider.as_ref(), Phase::Draft).unwrap();
        assert_eq!(values(&answer, "scratch files"), ["0"]);
        assert_eq!(values(&answer, "previous calls"), [previous]);
        let scratch = values(&answer, "cwd")[0].to_string();
        assert!(!Path::new(&scratch).exists());
        directories.push(scratch);
    }
    assert_ne!(directories[0], directories[1]);
}

#[test]
fn other_files_are_unreadable() {
    require_sandbox!();
    let lab = Lab::new();
    let decoy = lab.home("codex").join("auth.json");
    fs::write(&decoy, "other login").unwrap();
    let path = decoy.to_str().unwrap();
    lab.install("claude", &with(&CLAUDE_OK, ("read", path)));
    let answer = call(ready(&lab, "claude").as_ref(), Phase::Draft).unwrap();
    assert_eq!(values(&answer, "read"), ["denied"]);
    // The same stub can read it when it is allowed to.
    lab.install("codex", &with(&CODEX_OK, ("read", path)));
    let answer = call(ready(&lab, "codex").as_ref(), Phase::Draft).unwrap();
    assert_eq!(values(&answer, "read"), ["other login"]);
}

#[test]
fn reviews_reach_only_provider_hosts() {
    require_sandbox!();
    let lab = Lab::new();
    // The reserved name never resolves, so an accepted request ends in a failed lookup.
    for (agent, ok) in [("claude", CLAUDE_OK), ("codex", CODEX_OK)] {
        lab.install(agent, &with(&ok, ("connect", "example.invalid:443")));
        let provider = ready(&lab, agent);
        let status = |phase| {
            let answer = call(provider.as_ref(), phase).unwrap();
            values(&answer, "proxy")[0].to_string()
        };
        assert_eq!(status(Phase::Review), "HTTP/1.1 403");
        assert_eq!(status(Phase::Draft), "HTTP/1.1 502");
    }
}

#[test]
fn unsafe_private_home_is_refused() {
    require_sandbox!();
    let lab = Lab::new();
    lab.install("claude", &CLAUDE_OK);
    let home = lab.home("claude");
    let provider = ready(&lab, "claude");
    let unsafe_home = Err(ProviderError::Failed("private home is not safe".into()));

    fs::set_permissions(&home, fs::Permissions::from_mode(0o750)).unwrap();
    assert!(problem(&lab, "claude").contains("0700"));
    // A child can loosen its own home after the check.
    assert_eq!(call(provider.as_ref(), Phase::Draft), unsafe_home);

    fs::remove_dir(&home).unwrap();
    assert!(problem(&lab, "claude").contains("missing"));

    let elsewhere = lab.root.join("elsewhere");
    support::private_dir(&elsewhere);
    symlink(&elsewhere, &home).unwrap();
    assert!(problem(&lab, "claude").contains("symbolic link"));
    assert_eq!(call(provider.as_ref(), Phase::Draft), unsafe_home);
    assert!(fs::read_dir(elsewhere).unwrap().next().is_none());
}

#[test]
fn codex_outside_its_package_is_refused() {
    require_sandbox!();
    let lab = Lab::new();
    lab.install("codex", &CODEX_OK);
    fs::remove_file(lab.root.join("codex-package/codex-package.json")).unwrap();
    // Otherwise a copy in ~/bin would open the whole home directory to the child.
    assert!(problem(&lab, "codex").contains("package"));
}

#[test]
fn disabled_cli_is_never_started() {
    let lab = Lab::new();
    lab.install("agy", &[("version", "1.6.3")]);
    let diagnosis = check(&lab, "antigravity");
    assert!(diagnosis.binary.is_some());
    assert_eq!(diagnosis.version, None);
    assert!(problem(&lab, "antigravity").contains("issues/4"));
}
