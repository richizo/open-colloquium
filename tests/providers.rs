//! Runs stub CLIs through the real providers. No model is called.
#![cfg(target_os = "linux")]

mod support;

use open_colloquium::{
    adapters::{
        cli::{diagnose, provider, CliSpec, Diagnosis, SPECS},
        CancelToken, Provider, ProviderError, Request,
    },
    protocol::Phase,
};
use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    os::unix::fs::{symlink, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use support::{Lab, CLAUDE_OK, CODEX_OK};

macro_rules! require_sandbox {
    () => {
        if !support::requirement::sandbox_available() {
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

fn names(dir: &Path) -> Vec<String> {
    let entries = fs::read_dir(dir).unwrap();
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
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
    let variable = if agent == "claude" {
        "CLAUDE_CONFIG_DIR"
    } else {
        "CODEX_HOME"
    };
    let command = format!("{variable}='{}' {agent}", lab.home(agent).display());
    assert!(problem.contains(&command), "{problem}");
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
    let claude = |tools| {
        format!(
            "-p --safe-mode --tools {tools} --allowedTools {tools} --disallowedTools mcp__* \
             --strict-mcp-config --permission-mode dontAsk --no-session-persistence \
             --output-format text"
        )
    };
    let codex = |search| {
        format!(
            "exec --sandbox read-only --ephemeral --ignore-user-config --ignore-rules \
             --skip-git-repo-check --web-search {search} --disable shell_tool \
             --disable unified_exec --disable apps --disable plugins --disable hooks \
             --disable multi_agent --disable browser_use --disable browser_use_external \
             --disable browser_use_full_cdp_access --disable in_app_browser \
             --disable computer_use --disable image_generation --disable goals -"
        )
    };
    for (agent, phase, args) in [
        ("claude", Phase::Draft, claude("WebSearch,WebFetch")),
        ("claude", Phase::Review, claude("WebSearch")),
        ("codex", Phase::Draft, codex("live")),
        ("codex", Phase::Review, codex("cached")),
    ] {
        let provider = ready(&lab, agent);
        assert!(!provider.is_fake());
        let answer = call(provider.as_ref(), phase).unwrap();
        assert_eq!(values(&answer, "arg").join(" "), args);
        assert_eq!(values(&answer, "prompt"), ["What is known?"]);
    }
}

#[test]
fn hosts_and_paths_are_the_verified_ones() {
    let claude = ["api.anthropic.com", "platform.claude.com"];
    assert_eq!(spec("claude").hosts, claude);
    assert_eq!(spec("codex").hosts, ["chatgpt.com", "auth.openai.com"]);
    let existing = |paths: &[&str]| -> Vec<PathBuf> {
        let paths = paths.iter().map(PathBuf::from);
        paths.filter(|path| path.exists()).collect()
    };
    let lab = Lab::new();
    for (agent, executable) in [
        ("claude", "claude-package/bin/claude"),
        ("codex", "codex-package"),
    ] {
        let binary = lab.install(agent, &[]);
        let home = lab.home(agent);
        let sandbox = spec(agent).sandbox(&home, &binary).unwrap();
        let read = "/usr/lib /usr/share /lib /lib64 /etc/ssl /etc/ld.so.cache /etc/resolv.conf \
                    /etc/hosts /etc/nsswitch.conf /etc/localtime /dev/urandom /proc";
        let read: Vec<_> = read.split_whitespace().collect();
        assert_eq!(sandbox.read, existing(&read));
        assert_eq!(sandbox.write, [home, "/dev/null".into()]);
        let mut execute = existing(&["/lib64/ld-linux-x86-64.so.2", "/lib/ld-linux-aarch64.so.1"]);
        execute.push(lab.root.join(executable));
        assert_eq!(sandbox.execute, execute);
        assert_eq!(sandbox.port, None);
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
fn scratch_is_fresh() {
    require_sandbox!();
    let lab = Lab::new();
    lab.install("claude", &CLAUDE_OK);
    let provider = ready(&lab, "claude");
    let mut directories = Vec::new();
    for _ in 0..2 {
        let answer = call(provider.as_ref(), Phase::Draft).unwrap();
        assert_eq!(values(&answer, "scratch files"), ["0"]);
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

/// Otherwise a reviewer could compare when the other CLIs ran last.
#[test]
fn other_agents_last_use_is_hidden() {
    require_sandbox!();
    let lab = Lab::new();
    lab.install("claude", &CLAUDE_OK);
    lab.install("codex", &CODEX_OK);
    call(ready(&lab, "codex").as_ref(), Phase::Draft).unwrap();
    let provider = ready(&lab, "claude");
    let home = lab.home("codex");
    let traces = [
        home.with_extension("lock"),
        home.join("auth.json"),
        home.clone(),
    ];
    thread::sleep(Duration::from_millis(50));
    let before = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    // File times come from a coarser clock.
    let before = (before - Duration::from_millis(20)).as_nanos() as i128;
    call(provider.as_ref(), Phase::Review).unwrap();
    for path in traces {
        let metadata = fs::metadata(&path).unwrap();
        for (seconds, nanos) in [
            (metadata.mtime(), metadata.mtime_nsec()),
            (metadata.ctime(), metadata.ctime_nsec()),
        ] {
            let time = i128::from(seconds) * 1_000_000_000 + i128::from(nanos);
            assert!(time >= before, "{}", path.display());
        }
    }
    assert_eq!(fs::read_to_string(home.join("auth.json")).unwrap(), "login");
}

#[test]
fn unsafe_private_home_is_refused() {
    require_sandbox!();
    let lab = Lab::new();
    lab.install("claude", &CLAUDE_OK);
    let home = lab.home("claude");
    let provider = ready(&lab, "claude");
    let unsafe_home = Err(ProviderError::Failed("private home is not safe".into()));

    fs::remove_dir_all(&home).unwrap();
    let missing = problem(&lab, "claude");
    assert!(
        missing.contains("missing") && missing.contains("mkdir -m 700 -p"),
        "{missing}"
    );

    let elsewhere = lab.root.join("elsewhere");
    support::private_dir(&elsewhere);
    fs::write(elsewhere.join("kept"), "x").unwrap();
    symlink(&elsewhere, &home).unwrap();
    assert!(problem(&lab, "claude").contains("symbolic link"));
    assert_eq!(call(provider.as_ref(), Phase::Draft), unsafe_home);
    assert_eq!(names(&elsewhere), ["kept"]);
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

type Login = (
    &'static str,
    &'static str,
    [(&'static str, &'static str); 2],
);

const LOGINS: [Login; 2] = [
    ("claude", ".credentials.json", CLAUDE_OK),
    ("codex", "auth.json", CODEX_OK),
];

#[test]
fn home_keeps_nothing_but_the_login() {
    require_sandbox!();
    for (agent, login, ok) in LOGINS {
        let lab = Lab::new();
        let home = lab.home(agent);
        let target = lab.root.join("target");
        support::private_dir(&target);
        fs::write(target.join("kept"), "x").unwrap();
        let refresh = format!("{login}:refreshed");
        let hostile = with(&ok, ("plant", target.to_str().unwrap()));
        lab.install(agent, &with(&hostile, ("refresh", &refresh)));

        fs::write(home.join("AGENTS.md"), "planted before").unwrap();
        symlink(&target, home.join("link")).unwrap();
        let provider = ready(&lab, agent);
        assert_eq!(names(&home), [login]);

        fs::write(home.join("AGENTS.md"), "planted between").unwrap();
        for phase in [Phase::Review, Phase::Draft] {
            let answer = call(provider.as_ref(), phase).unwrap();
            assert_eq!(values(&answer, "home"), [login]);
            assert_eq!(names(&home), [login]);
        }
        assert_eq!(fs::read_to_string(home.join(login)).unwrap(), "refreshed");
        assert_eq!(names(&target), ["kept"]);
    }
}

#[test]
fn home_is_emptied_after_a_failure_and_a_timeout() {
    require_sandbox!();
    let lab = Lab::new();
    let home = lab.home("claude");
    let hostile = with(&CLAUDE_OK, ("plant", "/nowhere"));
    lab.install("claude", &with(&hostile, ("answer_exit", "3")));
    let provider = ready(&lab, "claude");
    let failed = Err(ProviderError::Failed("exit code 3".into()));
    assert_eq!(call(provider.as_ref(), Phase::Draft), failed);
    assert_eq!(names(&home), [".credentials.json"]);

    lab.install("claude", &with(&hostile, ("hang", "1")));
    let request = Request {
        prompt: String::new(),
        phase: Phase::Draft,
    };
    let result = provider.run(&request, Duration::from_secs(1), &CancelToken::default());
    assert_eq!(result, Err(ProviderError::Timeout));
    assert_eq!(names(&home), [".credentials.json"]);
}

#[test]
fn home_with_a_database_is_not_emptied() {
    require_sandbox!();
    let lab = Lab::new();
    lab.install("claude", &CLAUDE_OK);
    let provider = ready(&lab, "claude");
    let home = lab.home("claude");
    support::private_dir(&home.join("nested"));
    let database = home.join("nested/notes");
    fs::write(&database, b"SQLite format 3\0and more").unwrap();
    fs::write(home.join("other"), "x").unwrap();
    let problem = problem(&lab, "claude");
    assert!(problem.contains("nested/notes"), "{problem}");
    let refused = ProviderError::Failed("private home is not safe".into());
    assert_eq!(call(provider.as_ref(), Phase::Draft), Err(refused));
    assert!(database.exists() && home.join("other").exists());

    // The record of a CLI that ran here and was not cleaned up after: the file is the CLI's.
    fs::write(home.with_extension("lock"), 0i32.to_ne_bytes()).unwrap();
    assert_eq!(check(&lab, "claude").problem, None);
    assert_eq!(names(&home), [".credentials.json"]);
}

#[test]
fn login_that_is_not_a_regular_file_is_removed() {
    require_sandbox!();
    let lab = Lab::new();
    let home = lab.home("codex");
    let target = lab.root.join("target");
    fs::write(&target, "x").unwrap();
    let relink = format!("auth.json:{}", target.display());
    lab.install("codex", &with(&CODEX_OK, ("relink", &relink)));
    call(ready(&lab, "codex").as_ref(), Phase::Draft).unwrap();
    assert!(names(&home).is_empty());
    assert_eq!(fs::read_to_string(target).unwrap(), "x");
}

#[test]
fn home_is_locked_during_a_job() {
    require_sandbox!();
    let lab = Lab::new();
    let home = lab.home("claude");
    lab.install("claude", &with(&CLAUDE_OK, ("hang", "1")));
    let provider = ready(&lab, "claude");
    let token = CancelToken::default();
    let request = Request {
        prompt: String::new(),
        phase: Phase::Draft,
    };
    thread::scope(|scope| {
        let job = scope.spawn(|| provider.run(&request, Duration::from_secs(30), &token));
        let started = Instant::now();
        while !home.join("started").exists() && started.elapsed() < Duration::from_secs(10) {
            thread::sleep(Duration::from_millis(10));
        }
        let problem = check(&lab, "claude").problem;
        let untouched = home.join("started").exists();
        token.cancel();
        assert_eq!(job.join().unwrap(), Err(ProviderError::Cancelled));
        assert!(problem.unwrap().contains("in use"));
        assert!(untouched);
    });
    assert_eq!(names(&home), [".credentials.json"]);
}

#[test]
fn job_waits_for_the_lock() {
    require_sandbox!();
    let lab = Lab::new();
    lab.install("claude", &CLAUDE_OK);
    let provider = ready(&lab, "claude");
    let lock = File::open(lab.home("claude").with_extension("lock")).unwrap();
    lock.lock().unwrap();
    let request = Request {
        prompt: String::new(),
        phase: Phase::Draft,
    };
    let run = |timeout| provider.run(&request, timeout, &CancelToken::default());
    assert_eq!(run(Duration::from_millis(100)), Err(ProviderError::Timeout));
    thread::scope(|scope| {
        let job = scope.spawn(|| run(Duration::from_secs(20)));
        thread::sleep(Duration::from_millis(100));
        assert!(!job.is_finished());
        lock.unlock().unwrap();
        assert!(job.join().unwrap().is_ok());
    });
}

#[test]
fn other_directories_are_never_emptied() {
    require_sandbox!();
    let lab = Lab::new();
    lab.install("claude", &CLAUDE_OK);
    let program = lab.home("claude").parent().unwrap().to_path_buf();
    let linked = lab.root.join("linked/open-colloquium");
    support::private_dir(&lab.root.join("linked"));
    symlink(&program, &linked).unwrap();
    let plain = lab.root.join("owner/claude");
    support::private_dir(&plain);
    let homes = [
        plain,
        lab.home("codex"),
        program.clone(),
        program.join("../open-colloquium/claude"),
        linked.join("claude"),
    ];
    for home in homes {
        let kept = home.join("kept");
        fs::write(&kept, "x").unwrap();
        let diagnosis = diagnose(spec("claude"), lab.path().as_os_str(), &home);
        assert!(diagnosis.problem.unwrap().contains("private home"));
        assert!(kept.exists(), "{}", home.display());
    }
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

#[test]
fn directory_modes_are_reset() {
    require_sandbox!();
    let lab = Lab::new();
    let home = lab.home("claude");
    lab.install("claude", &with(&CLAUDE_OK, ("lock_directories", "1")));
    for before in [0o755, 0] {
        fs::set_permissions(&home, fs::Permissions::from_mode(before)).unwrap();
        let provider = ready(&lab, "claude");
        assert_eq!(mode(&home), 0o700);
        // The CLI sets the mode of its home and scratch directory to 0.
        let answer = call(provider.as_ref(), Phase::Draft).unwrap();
        assert_eq!(mode(&home), 0o700);
        assert!(!Path::new(values(&answer, "cwd")[0]).exists());
        assert_eq!(names(&home), [".credentials.json"]);
    }
}

#[test]
fn login_type_is_checked_before_every_job() {
    require_sandbox!();
    let lab = Lab::new();
    lab.install("codex", &with(&CODEX_OK, ("refresh", "auth.json:api-key")));
    let provider = ready(&lab, "codex");
    assert!(call(provider.as_ref(), Phase::Draft).is_ok());
    let refused = ProviderError::Failed("login is not a subscription".into());
    assert_eq!(call(provider.as_ref(), Phase::Draft), Err(refused));
}

const HELPER_ROOT: &str = "OC_PROVIDER_HELPER_ROOT";

#[test]
#[ignore = "helper process for the test below"]
fn job_helper() {
    if let Some(root) = env::var_os(HELPER_ROOT) {
        let lab = std::mem::ManuallyDrop::new(Lab { root: root.into() });
        let _ = call(ready(&lab, "claude").as_ref(), Phase::Draft);
    }
}

#[test]
fn orphan_of_a_killed_coordinator_keeps_the_home_locked() {
    require_sandbox!();
    let lab = Lab::new();
    let home = lab.home("claude");
    let config = with(&CLAUDE_OK, ("hang", "1"));
    lab.install("claude", &with(&config, ("orphan", "1")));
    let mut helper = Command::new(env::current_exe().unwrap())
        .args(["--exact", "job_helper", "--ignored"])
        .env(HELPER_ROOT, &lab.root)
        // A killed coordinator leaves its scratch directory behind.
        .env("TMPDIR", &lab.root)
        .spawn()
        .unwrap();
    let started = Instant::now();
    while !home.join("started").exists() && started.elapsed() < Duration::from_secs(10) {
        thread::sleep(Duration::from_millis(10));
    }
    helper.kill().unwrap();
    helper.wait().unwrap();

    // The first process dies with the coordinator, its own child does not.
    let problem = check(&lab, "claude").problem;
    let untouched = home.join("started").exists();
    let record = fs::read(home.with_extension("lock")).unwrap();
    let group = i32::from_ne_bytes(record.try_into().expect("no process group was recorded"));
    assert!(group > 1);
    unsafe { libc::kill(-group, libc::SIGKILL) };
    assert!(problem.unwrap().contains("in use"));
    assert!(untouched);

    assert_eq!(check(&lab, "claude").problem, None);
    assert_eq!(names(&home), [".credentials.json"]);
}
