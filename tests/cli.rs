#[cfg(target_os = "linux")]
mod support;

#[cfg(target_os = "linux")]
use open_colloquium::{
    protocol::{Event, FailureReason, JobKey, Phase},
    store::EventStore,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
#[cfg(target_os = "linux")]
use std::{
    process::Stdio,
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

fn workspace() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("open-colloquium-cli-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Returns (success, stdout, stderr).
fn cli(dir: &Path, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_open-colloquium"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let (success, stdout, stderr) = cli(dir, args);
    assert!(success, "{args:?}: {stderr}");
    stdout
}

fn aliases(packet: &str) -> Vec<String> {
    packet
        .lines()
        .filter_map(|line| line.strip_prefix("## Draft "))
        .map(str::to_owned)
        .collect()
}

#[test]
fn full_manual_round() {
    let dir = workspace();
    let project = ok(&dir, &["init", "What?"]).trim().to_owned();
    let p = project.as_str();
    assert!(ok(&dir, &["prompt", p]).contains("Question: What?"));
    let agents = ["claude", "codex", "antigravity"];
    for (number, agent) in agents.iter().enumerate() {
        fs::write(dir.join("in.md"), format!("Finding {number}")).unwrap();
        ok(&dir, &["submit", p, agent, "in.md"]);
    }
    for agent in agents {
        for (number, alias) in aliases(&ok(&dir, &["review-packet", p, agent]))
            .iter()
            .enumerate()
        {
            fs::write(dir.join("in.md"), format!("Review {number}")).unwrap();
            ok(&dir, &["review", p, agent, alias, "in.md"]);
        }
    }
    assert_eq!(ok(&dir, &["status", p]), "Drafts: 3/3 | Reviews: 6/6\n");
    assert!(ok(&dir, &["synthesis-packet", p]).contains("Finding 2"));
    ok(&dir, &["verify", p]);
    ok(&dir, &["cancel", p]);
    let (success, _, stderr) = cli(&dir, &["submit", p, "claude", "in.md"]);
    assert!(!success && stderr.contains("cancelled"), "{stderr}");
}

#[test]
fn bad_input_files() {
    let dir = workspace();
    let project = ok(&dir, &["init", "What?"]).trim().to_owned();
    let p = project.as_str();
    fs::write(dir.join("big.md"), "x".repeat(1_048_577)).unwrap();
    fs::write(dir.join("binary.md"), [0xff, 0xfe, 0x00]).unwrap();
    for (file, message) in [("big.md", "larger than"), ("binary.md", "UTF-8")] {
        let (success, _, stderr) = cli(&dir, &["submit", p, "claude", file]);
        assert!(!success && stderr.contains(message), "{stderr}");
    }
    assert_eq!(ok(&dir, &["status", p]), "Drafts: 0/3 | Reviews: 0/6\n");
}

#[test]
fn fake_run() {
    let dir = workspace();
    let fake = ok(&dir, &["init", "--fake", "What?"]).trim().to_owned();
    let stdout = ok(&dir, &["run", &fake]);
    assert!(
        stdout.ends_with("\nJobs: 9 succeeded, 0 failed\n"),
        "{stdout}"
    );
    ok(&dir, &["verify", &fake]);
}

/// Finds only the stubs and private homes of `lab`.
#[cfg(target_os = "linux")]
fn lab_command(lab: &support::Lab, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_open-colloquium"));
    command
        .current_dir(&lab.root)
        .args(args)
        .env("PATH", lab.path())
        .env("HOME", &lab.root)
        .env("XDG_CONFIG_HOME", lab.root.join("config"));
    command
}

#[cfg(target_os = "linux")]
fn doctor(lab: &support::Lab, proxy: Option<&str>) -> String {
    let mut command = lab_command(lab, &["doctor"]);
    if let Some(name) = proxy {
        command.env(name, "http://proxy.invalid:3128");
    }
    let output = command.output().unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap()
}

#[cfg(target_os = "linux")]
#[test]
fn doctor_lists_all_three() {
    let lab = support::Lab::new();
    lab.install("claude", &support::CLAUDE_OK);
    lab.install("codex", &support::CODEX_OK);
    let output = doctor(&lab, None);
    for agent in ["claude", "codex", "antigravity"] {
        assert!(output.contains(&format!("\n{agent}\n")), "{output}");
    }
    assert!(output.contains("disabled"));
    assert!(!output.contains("owner@example.com"));
    assert!(!lab.root.join(".council").exists());
    if support::requirement::sandbox_available() {
        assert_eq!(output.matches("status: ready").count(), 2, "{output}");
        assert!(output.contains("version: 2.1.358 (verified)"), "{output}");
    } else {
        assert!(!output.contains("ready"));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn doctor_prints_no_control_characters() {
    let mut lab = support::Lab::new();
    let plain = lab.root.clone();
    lab.root = plain.join("a\u{1b}[2J\nstatus fake\u{202e}");
    support::private_dir(&lab.root);
    support::private_dir(&lab.path());
    lab.install("claude", &support::CLAUDE_OK);
    let output = doctor(&lab, None);
    lab.root = plain;
    assert!(!output.contains(['\u{1b}', '\u{202e}']), "{output:?}");
    assert!(!output.lines().any(|line| line.starts_with("status fake")));
}

#[cfg(target_os = "linux")]
#[test]
fn doctor_reports_an_upstream_proxy() {
    let lab = support::Lab::new();
    lab.install("claude", &support::CLAUDE_OK);
    for name in support::PROXY_VARIABLES {
        let output = doctor(&lab, Some(name));
        assert!(output.contains(&format!("{name} is set")), "{output}");
        assert!(!output.contains("ready") && !output.contains("proxy.invalid"));
    }
}

/// A real project next to usable stubs of both working CLIs, or nothing without a sandbox.
#[cfg(target_os = "linux")]
fn real_project(extra: &[(&str, &str)]) -> Option<(support::Lab, String)> {
    if !support::requirement::sandbox_available() {
        return None;
    }
    let lab = support::Lab::new();
    lab.install("claude", &[&support::CLAUDE_OK, extra].concat());
    lab.install("codex", &support::CODEX_OK);
    let project = ok(&lab.root, &["init", "What?"]).trim().to_owned();
    Some((lab, project))
}

#[cfg(target_os = "linux")]
fn lab_run(lab: &support::Lab, args: &[&str]) -> (bool, String, String) {
    let output = lab_command(lab, args).output().unwrap();
    (
        output.status.success(),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

#[cfg(target_os = "linux")]
fn events(lab: &support::Lab, project: &str) -> Vec<Event> {
    let store = EventStore::open(&lab.root.join(".council/state.sqlite")).unwrap();
    store.load(project).unwrap()
}

#[cfg(target_os = "linux")]
#[test]
fn real_run_needs_confirmation() {
    let Some((lab, p)) = real_project(&[]) else {
        return;
    };
    let (success, stdout, stderr) = lab_run(&lab, &["run", &p]);
    assert!(!success);
    assert!(stderr.contains("2 model calls"), "{stderr}");
    assert!(stderr.contains("--confirm-model-calls"), "{stderr}");
    assert!(stdout.contains("antigravity: disabled"), "{stdout}");
    assert_eq!(events(&lab, &p).len(), 1);
}

/// The commands printed for the owner, without the program.
#[cfg(target_os = "linux")]
fn printed_commands(stdout: &str) -> Vec<Vec<String>> {
    let program = format!("  {} ", env!("CARGO_BIN_EXE_open-colloquium"));
    stdout
        .lines()
        .filter_map(|line| line.strip_prefix(&program))
        .map(|line| line.split(' ').map(str::to_owned).collect())
        .collect()
}

#[cfg(target_os = "linux")]
#[test]
fn real_run_is_finished_with_the_printed_commands() {
    let Some((lab, p)) = real_project(&[]) else {
        return;
    };
    let real_temp = lab.root.join("real-temp");
    support::private_dir(&real_temp);
    let temp = lab.root.join("temp");
    std::os::unix::fs::symlink(&real_temp, &temp).unwrap();

    let run: Vec<String> = ["run", &p, "--confirm-model-calls"]
        .map(String::from)
        .into();
    let mut args = run.clone();
    for (calls, names) in [
        (2, vec!["prompt", "submit", "run"]),
        (4, vec!["review-packet", "review", "review", "run"]),
    ] {
        let args_now: Vec<&str> = args.iter().map(String::as_str).collect();
        let mut command = lab_command(&lab, &args_now);
        let output = command.env("TMPDIR", &temp).output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(!output.status.success());
        assert!(
            stdout.contains(&format!("up to {calls} model calls")),
            "{stdout}"
        );
        assert!(
            stdout.contains(&format!("{calls} succeeded, 0 failed")),
            "{stdout}"
        );
        assert!(fs::read_dir(&real_temp).unwrap().next().is_none());

        let commands = printed_commands(&stdout);
        let printed: Vec<_> = commands.iter().map(|command| command[0].as_str()).collect();
        assert_eq!(printed, names);
        for (number, command) in commands.iter().enumerate() {
            fs::write(lab.root.join("DRAFT_FILE"), "by hand").unwrap();
            fs::write(lab.root.join("REVIEW_FILE"), format!("by hand {number}")).unwrap();
            if command[0] != "run" {
                let command: Vec<&str> = command.iter().map(String::as_str).collect();
                ok(&lab.root, &command);
            }
        }
        args = commands.last().unwrap().clone();
        assert_eq!(args, run[..2]);
        args.push(run[2].clone());

        let starts: Vec<_> = stdout
            .lines()
            .filter(|line| line.starts_with("Started: "))
            .collect();
        let expected = match calls {
            2 => vec!["claude draft", "codex draft"],
            _ => vec![
                "claude review",
                "claude review",
                "codex review",
                "codex review",
            ],
        };
        assert_eq!(
            starts,
            expected
                .iter()
                .map(|job| format!("Started: {job}"))
                .collect::<Vec<_>>()
        );
    }
    // Nothing is left to confirm.
    let (success, _, stderr) = lab_run(&lab, &["run", &p]);
    assert!(success, "{stderr}");
    ok(&lab.root, &["verify", &p]);
}

#[cfg(target_os = "linux")]
#[test]
fn clis_are_checked_on_every_run() {
    let Some((lab, p)) = real_project(&[("answer_exit", "3")]) else {
        return;
    };
    let run = ["run", p.as_str(), "--confirm-model-calls"];
    let (_, stdout, _) = lab_run(&lab, &run);
    assert!(stdout.contains("1 succeeded, 1 failed"), "{stdout}");
    assert!(
        stdout.contains("Failed: claude draft: exit code 3\n"),
        "{stdout}"
    );

    // The owner logged out and updated in the meantime.
    lab.install("claude", &[("version", "9.9.9"), support::CLAUDE_OK[1]]);
    let (_, stdout, stderr) = lab_run(&lab, &run);
    assert!(stdout.contains("9.9.9 is not the verified"), "{stdout}");
    assert!(stdout.contains("makes no model calls"), "{stdout}");
    assert!(!stderr.contains("owner@example.com") && !stdout.contains("owner@example.com"));

    let allowed = [&run[..], &["--allow-unverified-version", "--timeout", "60"]].concat();
    let (_, stdout, _) = lab_run(&lab, &allowed);
    assert!(stdout.contains("1 succeeded, 0 failed"), "{stdout}");
    // The next run announces its own number of calls, so it is not confirmed in advance.
    let next = ["run", &p, "--allow-unverified-version", "--timeout", "60"];
    assert_eq!(printed_commands(&stdout).last().unwrap(), &next);
}

#[cfg(target_os = "linux")]
#[test]
fn interrupt_stops_the_run() {
    let Some((lab, p)) = real_project(&[("hang", "1")]) else {
        return;
    };
    let mut command = lab_command(&lab, &["run", &p, "--confirm-model-calls"]);
    let child = command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let child = child.spawn().unwrap();
    let started = Instant::now();
    while !lab.home("claude").join("started").exists() {
        assert!(started.elapsed() < Duration::from_secs(20));
        thread::sleep(Duration::from_millis(10));
    }
    unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(started.elapsed() < Duration::from_secs(30));
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Stopped"), "{stdout}");
    let events = events(&lab, &p);
    assert!(
        matches!(
            &events[1..],
            [
                Event::JobStarted { .. },
                Event::JobFailed {
                    reason: FailureReason::Interrupted,
                    ..
                }
            ]
        ),
        "{events:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn run_prints_no_control_characters() {
    let mut lab = support::Lab::new();
    let plain = lab.root.clone();
    lab.root = plain.join("a\u{1b}[2J\nstatus fake\u{202e}");
    support::private_dir(&lab.root);
    support::private_dir(&lab.path());
    lab.install("claude", &support::CLAUDE_OK);
    let db = lab.root.join("state.sqlite");
    let db = db.to_str().unwrap();
    let p = ok(&lab.root, &["--db", db, "init", "What?"])
        .trim()
        .to_owned();
    let (_, stdout, stderr) = lab_run(&lab, &["--db", db, "run", &p]);
    lab.root = plain;
    for output in [stdout, stderr] {
        assert!(!output.contains(['\u{1b}', '\u{202e}']), "{output:?}");
        assert!(!output.lines().any(|line| line.starts_with("status fake")));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn database_that_agents_can_read_is_refused() {
    let lab = support::Lab::new();
    lab.install("codex", &support::CODEX_OK);
    let link = |target: PathBuf, name: &str| {
        let link = lab.root.join(name);
        std::os::unix::fs::symlink(target, &link).unwrap();
        link
    };
    let package = lab.root.join("codex-package");
    let program = lab.home("claude").parent().unwrap().to_path_buf();
    support::private_dir(&lab.root.join("split"));
    link(package.clone(), "split/artifacts");
    for db in [
        package.join("new/state.sqlite"),
        package.join("bin/state.sqlite"),
        program.join("state.sqlite"),
        lab.home("claude").join("state.sqlite"),
        program.join("new/state.sqlite"),
        link(package.clone(), "directory-link").join("state.sqlite"),
        lab.root.join("split/state.sqlite"),
        "/usr/share/open-colloquium-test/state.sqlite".into(),
    ] {
        let shown = db.to_str().unwrap();
        let (success, _, stderr) = lab_run(&lab, &["--db", shown, "init", "What?"]);
        assert!(
            !success && stderr.contains("agents can"),
            "{shown}: {stderr}"
        );
        assert!(!db.exists() && !package.join("new").exists(), "{shown}");
    }
    // SQLite would create the target.
    let db = link(package.join("state.sqlite"), "file-link");
    let init = ["--db", db.to_str().unwrap(), "init", "What?"];
    let (success, _, stderr) = lab_run(&lab, &init);
    assert!(!success && stderr.contains("broken link"), "{stderr}");
    assert!(!package.join("state.sqlite").exists());
    fs::write(package.join("state.sqlite"), "").unwrap();
    let (success, _, stderr) = lab_run(&lab, &init);
    assert!(!success && stderr.contains("agents can"), "{stderr}");

    // An unrelated directory with the program's name is fine, for example this repository.
    let db = lab.root.join("open-colloquium/state.sqlite");
    let init = ["--db", db.to_str().unwrap(), "init", "What?"];
    let (success, _, stderr) = lab_run(&lab, &init);
    assert!(success, "{stderr}");

    // Written there by an earlier version, it must not be deleted.
    let db = lab.home("claude").join("state.sqlite");
    fs::write(&db, "kept").unwrap();
    let (success, _, stderr) = lab_run(&lab, &["--db", db.to_str().unwrap(), "doctor"]);
    assert!(!success && stderr.contains("agents can"), "{stderr}");
    assert!(db.exists());
}

#[cfg(target_os = "linux")]
#[test]
fn closed_output_does_not_stop_a_run() {
    let Some((lab, p)) = real_project(&[]) else {
        return;
    };
    let mut command = lab_command(&lab, &["run", &p, "--confirm-model-calls"]);
    let command = command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    drop(child.stdout.take());
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("some work is missing"), "{stderr}");
    let events = events(&lab, &p);
    let succeeded = events
        .iter()
        .filter(|event| matches!(event, Event::JobSucceeded { .. }));
    assert_eq!(succeeded.count(), 2, "{events:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn run_closes_the_stale_job_of_a_cancelled_project() {
    let lab = support::Lab::new();
    let p = ok(&lab.root, &["init", "What?"]).trim().to_owned();
    let stale = Event::JobStarted {
        job: JobKey {
            phase: Phase::Draft,
            agent: "claude".into(),
            target: None,
        },
        provider: None,
    };
    let store = EventStore::open(&lab.root.join(".council/state.sqlite")).unwrap();
    store.execute(&p, "test", |_| Ok(vec![stale])).unwrap();
    ok(&lab.root, &["cancel", &p]);
    let (success, _, stderr) = lab_run(&lab, &["run", &p]);
    assert!(!success && stderr.contains("cancelled"), "{stderr}");
    let events = events(&lab, &p);
    assert!(
        matches!(events.last(), Some(Event::JobCancelled { .. })),
        "{events:?}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn jobs_without_attempts_are_named() {
    let Some((lab, p)) = real_project(&[("answer_exit", "3")]) else {
        return;
    };
    let run = ["run", p.as_str(), "--confirm-model-calls"];
    for attempt in 1..=3 {
        let (_, stdout, _) = lab_run(&lab, &run);
        assert_eq!(
            stdout.contains("No attempts left: claude draft"),
            attempt == 3
        );
    }
    for args in [&run[..], &run[..2]] {
        let (success, stdout, _) = lab_run(&lab, args);
        assert!(!success);
        assert!(stdout.contains("makes no model calls"), "{stdout}");
        assert!(
            stdout.contains("No attempts left: claude draft."),
            "{stdout}"
        );
        assert!(!stdout.contains("up to 0") && !stdout.contains("are retried"));
        assert!(stdout.contains(&format!("submit {p} claude")), "{stdout}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn second_run_is_refused_before_any_cli_is_checked() {
    let lab = support::Lab::new();
    let p = ok(&lab.root, &["init", "What?"]).trim().to_owned();
    let lock = fs::File::create(lab.root.join(".council/state.sqlite.lock")).unwrap();
    lock.try_lock().unwrap();
    let (success, stdout, stderr) = lab_run(&lab, &["run", &p]);
    assert!(
        !success && stderr.contains("another run is active"),
        "{stderr}"
    );
    assert_eq!(stdout, "");
}

#[cfg(target_os = "linux")]
#[test]
fn refused_hosts_are_recorded_and_reported() {
    for (exit, kind) in [("", "JobSucceeded"), ("3", "JobFailed")] {
        // The reserved name never resolves.
        let extra = [("connect", "example.invalid:443"), ("answer_exit", exit)];
        let Some((lab, p)) = real_project(&extra) else {
            return;
        };
        let (_, stdout, _) = lab_run(&lab, &["run", &p, "--confirm-model-calls"]);
        let refused = "Refused: claude draft: example.invalid:443\n";
        assert!(stdout.contains(refused), "{stdout}");
        let ends: Vec<_> = events(&lab, &p)
            .iter()
            .map(|event| serde_json::to_value(event).unwrap())
            .filter(|event| event["egress"].is_object())
            .collect();
        assert_eq!(ends.len(), 2);
        assert_eq!(ends[0]["kind"], kind);
        assert_eq!(ends[0]["egress"]["refused"][0], "example.invalid:443");
        assert_eq!(ends[1]["egress"]["refused"], serde_json::json!([]));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn private_homes_behind_a_link_are_protected_before_they_exist() {
    let lab = support::Lab::new();
    let config = lab.root.join("config");
    fs::remove_dir_all(&config).unwrap();
    std::os::unix::fs::symlink("real-config", &config).unwrap();
    // Where the homes will be is unknown, so nothing is allowed.
    let (success, _, stderr) = lab_run(&lab, &["init", "What?"]);
    assert!(!success && stderr.contains("broken link"), "{stderr}");

    support::private_dir(&lab.root.join("real-config"));
    for config in ["config", "real-config"] {
        let db = lab
            .root
            .join(config)
            .join("open-colloquium/claude/state.sqlite");
        let (success, _, stderr) = lab_run(&lab, &["--db", db.to_str().unwrap(), "init", "Q"]);
        assert!(!success && stderr.contains("agents can"), "{stderr}");
    }
    let (success, _, stderr) = lab_run(&lab, &["init", "What?"]);
    assert!(success, "{stderr}");
}

#[test]
fn no_subcommand_without_terminal_prints_help() {
    let dir = workspace();
    for args in [&[][..], &["--timeout", "5"], &["--db", "x.sqlite"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_open-colloquium"))
            .current_dir(&dir)
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("Usage:"), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty());
    }
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
}

#[test]
fn run_flags_before_a_subcommand_are_refused() {
    let dir = workspace();
    for flags in [&["--timeout", "5"][..], &["--allow-unverified-version"]] {
        let (success, _, stderr) = cli(&dir, &[flags, &["init", "What?"]].concat());
        assert!(!success && stderr.contains("go after `run`"), "{stderr}");
    }
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
}

/// Starts the terminal interface on a new terminal and returns the other end of that terminal.
#[cfg(target_os = "linux")]
fn on_terminal(dir: &Path) -> (fs::File, std::process::Child) {
    use std::os::fd::{FromRawFd, OwnedFd};
    let (mut master, mut slave) = (0, 0);
    let size = libc::winsize {
        ws_row: 24,
        ws_col: 80,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: all pointers are valid or null, and both descriptors are owned only below.
    let (master, slave) = unsafe {
        let null = std::ptr::null_mut();
        let opened = libc::openpty(&mut master, &mut slave, null, null.cast(), &size);
        assert_eq!(opened, 0);
        // Held by a child, it would keep the terminal open.
        assert_eq!(libc::ioctl(master, libc::FIOCLEX), 0);
        (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave))
    };
    let child = Command::new(env!("CARGO_BIN_EXE_open-colloquium"))
        .current_dir(dir)
        // No installed CLI and no home of the owner can be found.
        .env("PATH", dir.join("bin"))
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(slave)
        .spawn()
        .unwrap();
    (master.into(), child)
}

/// Runs the terminal interface, calls `act` once it is drawn and returns what it wrote.
#[cfg(target_os = "linux")]
fn session(dir: &Path, act: impl Fn(&mut fs::File, u32)) -> String {
    use std::{io::Read, sync::mpsc};
    let (mut keys, mut child) = on_terminal(dir);
    let mut screen = keys.try_clone().unwrap();
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = [0; 4096];
        // Reading fails once the program has closed the terminal.
        while let Ok(count @ 1..) = screen.read(&mut bytes) {
            let _ = sender.send(bytes[..count].to_vec());
        }
    });
    let mut written = Vec::new();
    let started = Instant::now();
    let mut acted = false;
    while let Some(left) = Duration::from_secs(20).checked_sub(started.elapsed()) {
        match receiver.recv_timeout(left) {
            Ok(bytes) => written.extend(bytes),
            Err(_) => break,
        }
        if !acted && String::from_utf8_lossy(&written).contains("/help") {
            acted = true;
            act(&mut keys, child.id());
        }
    }
    if started.elapsed() >= Duration::from_secs(20) {
        let _ = child.kill();
    }
    let status = child.wait().unwrap();
    let written = String::from_utf8_lossy(&written).into_owned();
    assert!(status.success(), "{status}: {written:?}");
    written
}

#[cfg(target_os = "linux")]
#[test]
fn terminal_is_restored_and_nothing_is_written() {
    use std::io::Write;
    let dir = workspace();
    let quit = |keys: &mut fs::File, _: u32| keys.write_all(b"/quit\r").unwrap();
    let interrupt = |keys: &mut fs::File, _: u32| keys.write_all(b"\x03").unwrap();
    let terminate = |_: &mut fs::File, pid: u32| {
        // SAFETY: the child is not reaped yet, so the PID is still its own.
        assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGTERM) }, 0);
    };
    for act in [&quit as &dyn Fn(&mut fs::File, u32), &interrupt, &terminate] {
        let written = session(&dir, act);
        for (on, off) in [
            ("\x1b[?1049h", "\x1b[?1049l"),
            ("\x1b[?2004h", "\x1b[?2004l"),
        ] {
            assert!(written.contains(on), "{written:?}");
            assert!(written.rfind(off) > written.rfind(on), "{written:?}");
        }
    }
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn closing_the_terminal_ends_the_program() {
    use std::io::Read;
    let (mut screen, mut child) = on_terminal(&workspace());
    let mut written = Vec::new();
    while !String::from_utf8_lossy(&written).contains("/help") {
        let mut bytes = [0; 4096];
        let count = screen.read(&mut bytes).unwrap();
        written.extend(&bytes[..count]);
    }
    drop(screen);
    let started = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed() > Duration::from_secs(10) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("still running without a terminal");
        }
        thread::sleep(Duration::from_millis(10));
    }
}
