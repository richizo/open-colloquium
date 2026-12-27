//! Runs `/bin/sh` stubs through the confined process runner. No model is called.
#![cfg(target_os = "linux")]

use open_colloquium::{
    adapters::{
        process::{execute, install_interrupt_handler, Spawn},
        sandbox::{supported, Sandbox},
        CancelToken, ProviderError,
    },
    artifacts::MAX_ARTIFACT_BYTES,
};
use std::{
    fs::{self, File},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

const LONG: Duration = Duration::from_secs(20);
const HELPER_DIR: &str = "OC_SANDBOX_HELPER_DIR";

macro_rules! require_landlock {
    () => {
        if supported().is_err() {
            eprintln!("skipped: Landlock unavailable");
            return;
        }
    };
}

fn temp_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("open-colloquium-sandbox-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn stub(scratch: &Path, script: &str) -> Spawn {
    let system = ["/usr", "/bin", "/lib", "/lib64", "/etc/ld.so.cache"];
    Spawn {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
        stdin: String::new(),
        scratch: scratch.into(),
        sandbox: Sandbox {
            read: system
                .iter()
                .map(PathBuf::from)
                .chain(["/dev/null".into()])
                .filter(|path| path.exists())
                .collect(),
            write: vec![],
        },
    }
}

fn run(spawn: &Spawn) -> Result<String, ProviderError> {
    execute(spawn, LONG, &CancelToken::default())
}

fn failed(message: &str) -> Result<String, ProviderError> {
    Err(ProviderError::Failed(message.into()))
}

fn wait_until(what: &str, condition: impl Fn() -> bool) {
    let started = Instant::now();
    while !condition() {
        assert!(started.elapsed() < Duration::from_secs(5), "{what}");
        thread::sleep(Duration::from_millis(10));
    }
}

/// Waits for a stub to write a PID file, terminated by a newline.
fn read_pid(path: &Path) -> i32 {
    let read = || fs::read_to_string(path).unwrap_or_default();
    wait_until("PID file was not written", || read().ends_with('\n'));
    read().trim().parse().unwrap()
}

fn is_running(pid: i32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        let state = stat.rsplit(") ").next().unwrap();
        !state.starts_with('Z')
    })
}

fn assert_gone(pid: i32) {
    wait_until("process is still running", || !is_running(pid));
}

#[test]
fn prompt_arrives_on_stdin() {
    require_landlock!();
    let mut spawn = stub(&temp_dir(), "cat");
    spawn.stdin = "What is known?\n".into();
    assert_eq!(run(&spawn), Ok("What is known?\n".into()));
}

#[test]
fn large_prompt_does_not_deadlock() {
    require_landlock!();
    let mut spawn = stub(&temp_dir(), "cat");
    spawn.stdin = "p".repeat(MAX_ARTIFACT_BYTES);
    assert_eq!(run(&spawn).unwrap().len(), MAX_ARTIFACT_BYTES);
    spawn.args[1] = "echo done".into();
    assert_eq!(run(&spawn), Ok("done\n".into()));
}

#[test]
fn environment_is_filtered() {
    require_landlock!();
    std::env::set_var("ANTHROPIC_API_KEY", "x");
    let scratch = temp_dir();
    let output = run(&stub(&scratch, "env; pwd")).unwrap();
    assert!(!output.contains("ANTHROPIC_API_KEY"));
    assert!(output.lines().any(|line| line.starts_with("HOME=")));
    let scratch = scratch.canonicalize().unwrap().display().to_string();
    assert!(output
        .lines()
        .any(|line| line == format!("TMPDIR={scratch}")));
    assert_eq!(output.lines().last(), Some(scratch.as_str()));
}

#[test]
fn decoy_outside_sandbox_is_unreadable() {
    require_landlock!();
    let decoy = temp_dir().join("decoy");
    fs::write(&decoy, "identity map").unwrap();
    let mut spawn = stub(&temp_dir(), &format!("cat '{}'", decoy.display()));
    assert_eq!(run(&spawn), failed("exit code 1"));
    spawn.sandbox.read.push(decoy);
    assert_eq!(run(&spawn), Ok("identity map".into()));
}

#[test]
fn write_outside_scratch_fails() {
    require_landlock!();
    let outside = temp_dir();
    let kept = outside.join("kept");
    fs::write(&kept, "original").unwrap();
    let scratch = temp_dir();
    let dir = outside.display();
    let mut spawn = stub(
        &scratch,
        &format!("echo x > ok; (echo x > '{dir}/f'); (: > '{dir}/kept'); rm -f '{dir}/kept'; :"),
    );
    spawn.sandbox.read.push(outside.clone());
    assert_eq!(run(&spawn), Ok(String::new()));
    assert!(scratch.join("ok").exists());
    assert!(!outside.join("f").exists());
    assert_eq!(fs::read_to_string(kept).unwrap(), "original");
}

#[test]
fn missing_sandbox_path_refuses_to_run() {
    require_landlock!();
    let scratch = temp_dir();
    let mut spawn = stub(&scratch, "touch ran");
    spawn.sandbox.read.push(scratch.join("missing"));
    assert_eq!(run(&spawn), failed("sandbox unavailable"));
    assert!(!scratch.join("ran").exists());
}

#[test]
fn inherited_descriptors_are_closed() {
    require_landlock!();
    let file = File::open("/dev/null").unwrap();
    // F_DUPFD leaves close-on-exec unset, like a descriptor leaked by the parent shell.
    let leaked = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, 100) };
    assert!(leaked >= 100);
    let mut spawn = stub(&temp_dir(), "ls /proc/self/fd");
    spawn.sandbox.read.push("/proc".into());
    let output = run(&spawn).unwrap();
    unsafe { libc::close(leaked) };
    assert!(output.lines().any(|line| line == "0"));
    assert!(output.lines().all(|line| line != leaked.to_string()));
}

#[test]
fn timeout_kills_the_group() {
    require_landlock!();
    let scratch = temp_dir();
    let spawn = stub(&scratch, "sleep 30 & echo $! > pid; wait");
    let started = Instant::now();
    let result = execute(&spawn, Duration::from_millis(200), &CancelToken::default());
    assert_eq!(result, Err(ProviderError::Timeout));
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_gone(read_pid(&scratch.join("pid")));
}

#[test]
fn cancel_kills_the_group() {
    require_landlock!();
    let scratch = temp_dir();
    let spawn = stub(&scratch, "sleep 30 & echo $! > pid; wait");
    let token = CancelToken::default();
    let remote = token.clone();
    let pid_file = scratch.join("pid");
    let canceller = thread::spawn(move || {
        let pid = read_pid(&pid_file);
        remote.cancel();
        pid
    });
    assert_eq!(execute(&spawn, LONG, &token), Err(ProviderError::Cancelled));
    assert_gone(canceller.join().unwrap());
}

#[test]
fn cancelled_token_starts_nothing() {
    require_landlock!();
    let scratch = temp_dir();
    let token = CancelToken::default();
    token.cancel();
    let result = execute(&stub(&scratch, "touch ran"), LONG, &token);
    assert_eq!(result, Err(ProviderError::Cancelled));
    assert!(!scratch.join("ran").exists());
}

#[test]
fn background_process_does_not_outlive_success() {
    require_landlock!();
    let scratch = temp_dir();
    let spawn = stub(&scratch, "sleep 30 & echo $! > pid; echo answer");
    let started = Instant::now();
    assert_eq!(run(&spawn), Ok("answer\n".into()));
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_gone(read_pid(&scratch.join("pid")));
}

#[test]
fn descendant_outside_the_group_cannot_block_the_runner() {
    require_landlock!();
    let spawn = stub(&temp_dir(), "setsid sleep 6 & sleep 0.2; echo answer");
    let started = Instant::now();
    assert_eq!(run(&spawn), failed("output was not closed"));
    assert!(started.elapsed() < Duration::from_secs(4));
}

/// Runs the ignored test `runner_helper` in its own process, so that it can be killed.
fn start_helper(scratch: &Path) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "runner_helper", "--ignored"])
        .env(HELPER_DIR, scratch)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

#[test]
#[ignore = "helper process for the tests below"]
fn runner_helper() {
    let Some(scratch) = std::env::var_os(HELPER_DIR) else {
        return;
    };
    install_interrupt_handler();
    let script = "sleep 30 & echo $! > grandchild; echo $$ > child; wait";
    let spawn = stub(Path::new(&scratch), script);
    assert_eq!(run(&spawn), Err(ProviderError::Cancelled));
    assert_eq!(run(&spawn), Err(ProviderError::Cancelled));
}

#[test]
fn child_dies_with_parent() {
    require_landlock!();
    let scratch = temp_dir();
    let mut helper = start_helper(&scratch);
    let child = read_pid(&scratch.join("child"));
    let grandchild = read_pid(&scratch.join("grandchild"));
    assert!(is_running(child));
    helper.kill().unwrap();
    helper.wait().unwrap();
    assert_gone(child);
    // SIGKILL leaves the runner no chance to kill the group, so the test cleans up.
    unsafe { libc::kill(grandchild, libc::SIGKILL) };
}

#[test]
fn interrupt_kills_the_group() {
    require_landlock!();
    for signal in [libc::SIGINT, libc::SIGTERM] {
        let scratch = temp_dir();
        let mut helper = start_helper(&scratch);
        let child = read_pid(&scratch.join("child"));
        let grandchild = read_pid(&scratch.join("grandchild"));
        assert!(is_running(child) && is_running(grandchild));
        unsafe { libc::kill(helper.id() as i32, signal) };
        assert!(helper.wait().unwrap().success());
        assert_gone(child);
        assert_gone(grandchild);
    }
}

#[test]
fn oversized_output_is_rejected() {
    require_landlock!();
    let script = |bytes: usize| format!("head -c {bytes} /dev/zero");
    let mut spawn = stub(&temp_dir(), &script(MAX_ARTIFACT_BYTES + 1));
    spawn.sandbox.read.push("/dev/zero".into());
    assert_eq!(run(&spawn), failed("output too large"));
    spawn.args[1] = "cat /dev/zero".into();
    assert_eq!(run(&spawn), failed("output too large"));
    spawn.args[1] = script(MAX_ARTIFACT_BYTES);
    assert_eq!(run(&spawn).unwrap().len(), MAX_ARTIFACT_BYTES);
}

#[test]
fn failure_reports_exit_code_only() {
    require_landlock!();
    let spawn = stub(&temp_dir(), "echo secret >&2; echo partial; exit 3");
    assert_eq!(run(&spawn), failed("exit code 3"));
    let spawn = stub(&temp_dir(), "kill -TERM $$");
    assert_eq!(run(&spawn), failed("killed by signal 15"));
}

#[test]
fn missing_program_is_reported_without_details() {
    require_landlock!();
    let mut spawn = stub(&temp_dir(), "");
    spawn.program = "/nonexistent/secret".into();
    assert_eq!(run(&spawn), failed("could not start"));
}

#[test]
fn non_utf8_output_is_rejected() {
    require_landlock!();
    let spawn = stub(&temp_dir(), "printf '\\377'");
    assert_eq!(run(&spawn), failed("output is not UTF-8"));
}
