//! Runs `/bin/sh` stubs through the confined process runner. No model is called.
#![cfg(target_os = "linux")]

use open_colloquium::{
    adapters::{
        process::{execute, install_interrupt_handler, interrupted, Spawn},
        sandbox::{supported, Sandbox},
        CancelToken, ProviderError,
    },
    artifacts::MAX_ARTIFACT_BYTES,
};
use std::{
    collections::BTreeSet,
    env,
    fs::{self, File},
    io::{self, Read, Write},
    net::{TcpListener, TcpStream, UdpSocket},
    ops::{Deref, DerefMut},
    os::{
        fd::AsRawFd,
        unix::net::{UnixDatagram, UnixListener, UnixStream},
    },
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
        if let Err(error) = supported() {
            eprintln!("skipped: Landlock unavailable ({error:#})");
            return;
        }
    };
}

/// Removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = env::temp_dir().join(format!("open-colloquium-sandbox-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A shell script with its own scratch directory.
struct Stub {
    spawn: Spawn,
    _dir: TempDir,
}

impl Deref for Stub {
    type Target = Spawn;

    fn deref(&self) -> &Spawn {
        &self.spawn
    }
}

impl DerefMut for Stub {
    fn deref_mut(&mut self) -> &mut Spawn {
        &mut self.spawn
    }
}

fn stub(script: &str) -> Stub {
    let dir = TempDir::new();
    Stub {
        spawn: spawn_in(&dir, script),
        _dir: dir,
    }
}

fn spawn_in(scratch: &Path, script: &str) -> Spawn {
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

/// Runs the ignored test `name` of this binary as the confined child, for system calls that a
/// shell cannot make. A failed assertion becomes exit code 101.
fn probe(name: &str, input: &str) -> Stub {
    let mut stub = stub("");
    let exe = env::current_exe().unwrap();
    stub.program = exe.clone();
    stub.args = ["--exact", name, "--ignored"].map(String::from).into();
    stub.stdin = input.into();
    stub.sandbox.read.push(exe);
    stub
}

/// The input given to `probe`, or nothing when all ignored tests are run by hand.
fn probe_input() -> Option<String> {
    env::args().find(|arg| arg == "--exact")?;
    let mut input = String::new();
    io::stdin().read_to_string(&mut input).unwrap();
    Some(input)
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
    let mut spawn = stub("cat");
    spawn.stdin = "What is known?\n".into();
    assert_eq!(run(&spawn), Ok("What is known?\n".into()));
}

#[test]
fn large_prompt_does_not_deadlock() {
    require_landlock!();
    let mut spawn = stub("cat");
    spawn.stdin = "p".repeat(MAX_ARTIFACT_BYTES);
    assert_eq!(run(&spawn).unwrap().len(), MAX_ARTIFACT_BYTES);
    spawn.args[1] = "echo done".into();
    assert_eq!(run(&spawn), Ok("done\n".into()));
}

#[test]
fn environment_is_filtered() {
    require_landlock!();
    env::set_var("ANTHROPIC_API_KEY", "x");
    let mut stub = stub("env");
    let output = run(&stub).unwrap();
    let names: BTreeSet<&str> = output
        .lines()
        .filter_map(|line| Some(line.split_once('=')?.0))
        .collect();
    let allowed = BTreeSet::from([
        "HOME",
        "PATH",
        "USER",
        "LANG",
        "TERM",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "no_proxy",
        "TMPDIR",
        // Added by the shell itself.
        "PWD",
        "OLDPWD",
        "SHLVL",
        "_",
    ]);
    let unexpected: Vec<_> = names.difference(&allowed).collect();
    assert!(unexpected.is_empty(), "{unexpected:?}");
    assert!(names.contains("HOME"));

    stub.args[1] = "echo \"$TMPDIR\"; pwd".into();
    let scratch = stub.scratch.canonicalize().unwrap();
    let scratch = scratch.display();
    assert_eq!(run(&stub), Ok(format!("{scratch}\n{scratch}\n")));
}

#[test]
fn decoy_outside_sandbox_is_unreadable() {
    require_landlock!();
    let dir = TempDir::new();
    let decoy = dir.join("decoy");
    fs::write(&decoy, "identity map").unwrap();
    let mut spawn = stub(&format!("cat '{}'", decoy.display()));
    assert_eq!(run(&spawn), failed("exit code 1"));
    spawn.sandbox.read.push(decoy);
    assert_eq!(run(&spawn), Ok("identity map".into()));
}

#[test]
fn write_outside_scratch_fails() {
    require_landlock!();
    let outside = TempDir::new();
    let kept = outside.join("kept");
    fs::write(&kept, "original").unwrap();
    let dir = outside.display();
    let mut spawn = stub(&format!(
        "echo x > ok; (echo x > '{dir}/f'); (: > '{dir}/kept'); rm -f '{dir}/kept'; :"
    ));
    spawn.sandbox.read.push(outside.to_path_buf());
    assert_eq!(run(&spawn), Ok(String::new()));
    assert!(spawn.scratch.join("ok").exists());
    assert!(!outside.join("f").exists());
    assert_eq!(fs::read_to_string(kept).unwrap(), "original");
}

#[test]
fn missing_sandbox_path_refuses_to_run() {
    require_landlock!();
    let mut spawn = stub("touch ran");
    let missing = spawn.scratch.join("missing");
    spawn.sandbox.read.push(missing);
    assert_eq!(run(&spawn), failed("sandbox unavailable"));
    assert!(!spawn.scratch.join("ran").exists());
}

#[test]
fn inherited_descriptors_are_closed() {
    require_landlock!();
    let file = File::open("/dev/null").unwrap();
    // F_DUPFD leaves close-on-exec unset, like a descriptor leaked by the parent shell.
    let leaked = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, 100) };
    assert!(leaked >= 100);
    let mut spawn = stub("ls /proc/self/fd");
    spawn.sandbox.read.push("/proc".into());
    let output = run(&spawn).unwrap();
    unsafe { libc::close(leaked) };
    assert!(output.lines().any(|line| line == "0"));
    assert!(output.lines().all(|line| line != leaked.to_string()));
}

#[test]
fn timeout_kills_the_group() {
    require_landlock!();
    let spawn = stub("sleep 30 & echo $! > pid; wait");
    let pid_file = spawn.scratch.join("pid");
    let mut timeout = Duration::from_millis(200);
    // On a busy machine the stub may not have started its grandchild yet: allow it more time.
    while !fs::read_to_string(&pid_file).is_ok_and(|pid| pid.ends_with('\n')) {
        assert!(timeout < LONG, "the stub never started its grandchild");
        let started = Instant::now();
        let result = execute(&spawn, timeout, &CancelToken::default());
        assert_eq!(result, Err(ProviderError::Timeout));
        assert!(started.elapsed() < timeout + Duration::from_secs(2));
        timeout *= 2;
    }
    assert_gone(read_pid(&pid_file));
}

#[test]
fn cancel_kills_the_group() {
    require_landlock!();
    let spawn = stub("sleep 30 & echo $! > pid; wait");
    let token = CancelToken::default();
    let remote = token.clone();
    let pid_file = spawn.scratch.join("pid");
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
    let spawn = stub("touch ran");
    let token = CancelToken::default();
    token.cancel();
    let result = execute(&spawn, LONG, &token);
    assert_eq!(result, Err(ProviderError::Cancelled));
    assert!(!spawn.scratch.join("ran").exists());
}

#[test]
fn background_process_does_not_outlive_success() {
    require_landlock!();
    let spawn = stub("sleep 30 & echo $! > pid; echo answer");
    let started = Instant::now();
    assert_eq!(run(&spawn), Ok("answer\n".into()));
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_gone(read_pid(&spawn.scratch.join("pid")));
}

#[test]
fn descendant_outside_the_group_cannot_block_the_runner() {
    require_landlock!();
    let spawn = stub("setsid sleep 6 & sleep 0.2; echo answer");
    let started = Instant::now();
    assert_eq!(run(&spawn), failed("output was not closed"));
    assert!(started.elapsed() < Duration::from_secs(4));
}

#[test]
#[ignore = "confined child for the test below"]
fn leader_changes_group_probe() {
    let Some(group) = probe_input() else { return };
    assert_eq!(unsafe { libc::setpgid(0, group.parse().unwrap()) }, 0);
    fs::write("pid", format!("{}\n", std::process::id())).unwrap();
    thread::sleep(Duration::from_secs(8));
}

#[test]
fn leader_that_changes_group_is_killed() {
    require_landlock!();
    let own_group = unsafe { libc::getpgrp() }.to_string();
    let spawn = probe("leader_changes_group_probe", &own_group);
    let token = CancelToken::default();
    let remote = token.clone();
    let pid_file = spawn.scratch.join("pid");
    let canceller = thread::spawn(move || {
        let pid = read_pid(&pid_file);
        remote.cancel();
        (pid, Instant::now())
    });
    assert_eq!(execute(&spawn, LONG, &token), Err(ProviderError::Cancelled));
    let (pid, cancelled) = canceller.join().unwrap();
    assert!(cancelled.elapsed() < Duration::from_secs(2));
    assert_gone(pid);
}

fn assert_denied<T>(result: io::Result<T>) {
    let error = result.err().expect("the call was allowed");
    assert_eq!(error.raw_os_error(), Some(libc::EACCES));
}

#[test]
#[ignore = "confined child for the test below"]
fn unix_socket_probe() {
    let Some(dir) = probe_input() else { return };
    let dir = Path::new(&dir);
    fs::write(dir.join("written"), "").unwrap();
    assert_denied(UnixStream::connect(dir.join("stream")));
    assert_denied(UnixDatagram::unbound());
    assert_denied(UnixDatagram::pair());

    let mut pair = [0; 2];
    let raw = libc::SOCK_RAW | libc::SOCK_CLOEXEC;
    let result = unsafe { libc::socketpair(libc::AF_UNIX, raw, 0, pair.as_mut_ptr()) };
    assert_eq!(result, -1);
    assert_denied(Err::<(), _>(io::Error::last_os_error()));

    let mut params = [0_u32; 30];
    let ring = unsafe { libc::syscall(libc::SYS_io_uring_setup, 1, params.as_mut_ptr()) };
    assert_eq!(ring, -1);
    assert_denied(Err::<(), _>(io::Error::last_os_error()));

    let (mut left, mut right) = UnixStream::pair().unwrap();
    left.write_all(b"x").unwrap();
    right.read_exact(&mut [0]).unwrap();
}

#[test]
fn unix_sockets_are_unreachable() {
    require_landlock!();
    let dir = TempDir::new();
    let _stream = UnixListener::bind(dir.join("stream")).unwrap();
    let datagram = UnixDatagram::bind(dir.join("datagram")).unwrap();
    UnixStream::connect(dir.join("stream")).unwrap();
    // An end of a datagram pair can address any other socket, so pairs of that type are denied.
    let (pair, _other) = UnixDatagram::pair().unwrap();
    pair.send_to(b"x", dir.join("datagram")).unwrap();
    assert_eq!(datagram.recv(&mut [0]).unwrap(), 1);

    let mut spawn = probe("unix_socket_probe", dir.to_str().unwrap());
    spawn.sandbox.write.push(dir.to_path_buf());
    run(&spawn).unwrap();
    assert!(dir.join("written").exists());
}

#[test]
#[ignore = "confined child for the test below"]
fn network_probe() {
    let Some(address) = probe_input() else { return };
    let mut answer = String::new();
    TcpStream::connect(address)
        .unwrap()
        .read_to_string(&mut answer)
        .unwrap();
    assert_eq!(answer, "hello");
    let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    udp.send_to(b"x", udp.local_addr().unwrap()).unwrap();
    assert_eq!(udp.recv(&mut [0]).unwrap(), 1);
}

#[test]
fn network_stays_open() {
    require_landlock!();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    // Not joined: it would block forever if the child never connected.
    thread::spawn(move || listener.accept().unwrap().0.write_all(b"hello"));
    run(&probe("network_probe", &address)).unwrap();
}

#[cfg(target_arch = "x86_64")]
#[test]
#[ignore = "confined child for the test below"]
fn foreign_abi_probe() {
    let Some(abi) = probe_input() else { return };
    // Being killed must not leave a core dump behind.
    unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) };
    if abi == "x32" {
        const X32_BIT: libc::c_long = 0x4000_0000;
        unsafe { libc::syscall(X32_BIT + libc::SYS_getpid) };
    } else {
        const I386_GETPID: i32 = 20;
        unsafe { std::arch::asm!("int 0x80", inout("eax") I386_GETPID => _) };
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn foreign_syscall_abis_are_killed() {
    require_landlock!();
    for abi in ["x32", "i386"] {
        let killed = failed(&format!("killed by signal {}", libc::SIGSYS));
        assert_eq!(run(&probe("foreign_abi_probe", abi)), killed, "{abi}");
    }
}

#[test]
#[ignore = "helper process for the test below"]
fn nohup_helper() {
    if env::var_os(HELPER_DIR).is_none() {
        return;
    }
    unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };
    install_interrupt_handler();
    unsafe { libc::raise(libc::SIGHUP) };
    assert!(!interrupted());
}

#[test]
fn nohup_is_respected() {
    let dir = TempDir::new();
    assert!(start_helper("nohup_helper", &dir).wait().unwrap().success());
}

/// Runs the ignored test `name` in its own unconfined process, so that it can be killed.
fn start_helper(name: &str, scratch: &Path) -> Child {
    Command::new(env::current_exe().unwrap())
        .args(["--exact", name, "--ignored"])
        .env(HELPER_DIR, scratch)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

#[test]
#[ignore = "helper process for the tests below"]
fn runner_helper() {
    let Some(scratch) = env::var_os(HELPER_DIR) else {
        return;
    };
    // The test run itself may have been started with nohup.
    unsafe { libc::signal(libc::SIGHUP, libc::SIG_DFL) };
    install_interrupt_handler();
    let script = "sleep 30 & echo $! > grandchild; echo $$ > child; wait";
    let spawn = spawn_in(Path::new(&scratch), script);
    assert_eq!(run(&spawn), Err(ProviderError::Cancelled));
    assert_eq!(run(&spawn), Err(ProviderError::Cancelled));
}

#[test]
fn child_dies_with_parent() {
    require_landlock!();
    let scratch = TempDir::new();
    let mut helper = start_helper("runner_helper", &scratch);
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
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        let scratch = TempDir::new();
        let mut helper = start_helper("runner_helper", &scratch);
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
    let mut spawn = stub(&script(MAX_ARTIFACT_BYTES + 1));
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
    let spawn = stub("echo secret >&2; echo partial; exit 3");
    assert_eq!(run(&spawn), failed("exit code 3"));
    let spawn = stub("kill -TERM $$");
    assert_eq!(run(&spawn), failed("killed by signal 15"));
}

#[test]
fn missing_program_is_reported_without_details() {
    require_landlock!();
    let mut spawn = stub("");
    spawn.program = "/nonexistent/secret".into();
    assert_eq!(run(&spawn), failed("could not start"));
}

#[test]
fn non_utf8_output_is_rejected() {
    require_landlock!();
    let spawn = stub("printf '\\377'");
    assert_eq!(run(&spawn), failed("output is not UTF-8"));
}
