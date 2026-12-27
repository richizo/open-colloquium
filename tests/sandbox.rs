//! Runs `/bin/sh` stubs through the confined process runner. No model is called.
#![cfg(target_os = "linux")]

#[path = "support/requirement.rs"]
mod requirement;

use open_colloquium::{
    adapters::{
        process::{execute, inspect, install_interrupt_handler, interrupted, Spawn},
        sandbox::Sandbox,
        CancelToken, ProviderError,
    },
    artifacts::MAX_ARTIFACT_BYTES,
    coordinator::Coordinator,
};
use std::{
    collections::BTreeSet,
    env,
    ffi::CString,
    fs::{self, File},
    io::{self, Read, Write},
    mem,
    net::{TcpListener, TcpStream, UdpSocket},
    ops::{Deref, DerefMut},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            fs::PermissionsExt,
            net::{UnixDatagram, UnixListener, UnixStream},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{self, Child, Command, Stdio},
    ptr, thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

const LONG: Duration = Duration::from_secs(20);
const HELPER_DIR: &str = "OC_SANDBOX_HELPER_DIR";

macro_rules! require_sandbox {
    () => {
        if !requirement::sandbox_available() {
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

fn existing(paths: &[&str]) -> Vec<PathBuf> {
    let paths = paths.iter().map(PathBuf::from);
    paths.filter(|path| path.exists()).collect()
}

/// The dynamic loader, which the kernel executes together with the program.
fn loader() -> Vec<PathBuf> {
    existing(&[
        "/lib64/ld-linux-x86-64.so.2",
        "/lib/ld-linux-aarch64.so.1",
        "/lib/ld-musl-x86_64.so.1",
        "/lib/ld-musl-aarch64.so.1",
    ])
}

fn spawn_in(scratch: &Path, script: &str) -> Spawn {
    let read = ["/usr", "/lib", "/lib64", "/etc/ld.so.cache", "/dev/null"];
    Spawn {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
        stdin: String::new(),
        scratch: scratch.into(),
        env: vec![],
        sandbox: Sandbox {
            read: existing(&read),
            write: vec![],
            // Ubuntu 26.04 links its basic commands to a directory outside /bin.
            execute: loader()
                .into_iter()
                .chain(existing(&["/bin", "/usr/lib/cargo/bin"]))
                .collect(),
            port: None,
        },
        group_file: None,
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
    stub.sandbox.execute.push(exe);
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
    require_sandbox!();
    let mut spawn = stub("cat");
    spawn.stdin = "What is known?\n".into();
    assert_eq!(run(&spawn), Ok("What is known?\n".into()));
}

#[test]
fn extra_environment_replaces_inherited_values() {
    require_sandbox!();
    let mut spawn = stub("echo \"$HOME $EXTRA\"");
    spawn.env = vec![
        ("HOME".into(), "/nowhere".into()),
        ("EXTRA".into(), "yes".into()),
    ];
    assert_eq!(run(&spawn), Ok("/nowhere yes\n".into()));
}

#[test]
fn large_prompt_does_not_deadlock() {
    require_sandbox!();
    let mut spawn = stub("cat");
    spawn.stdin = "p".repeat(MAX_ARTIFACT_BYTES);
    assert_eq!(run(&spawn).unwrap().len(), MAX_ARTIFACT_BYTES);
    spawn.args[1] = "echo done".into();
    assert_eq!(run(&spawn), Ok("done\n".into()));
}

#[test]
fn environment_is_filtered() {
    require_sandbox!();
    env::set_var("ANTHROPIC_API_KEY", "x");
    for name in ["HTTP_PROXY", "https_proxy", "NO_PROXY", "no_proxy"] {
        env::set_var(name, "owner.invalid");
    }
    let mut stub = stub("env");
    let output = run(&stub).unwrap();
    let names: BTreeSet<&str> = output
        .lines()
        .filter_map(|line| Some(line.split_once('=')?.0))
        .collect();
    let allowed = BTreeSet::from([
        "HOME", "PATH", "USER", "LANG", "TERM", "TMPDIR", // Added by the shell itself.
        "PWD", "OLDPWD", "SHLVL", "_",
    ]);
    let unexpected: Vec<_> = names.difference(&allowed).collect();
    assert!(unexpected.is_empty(), "{unexpected:?}");
    assert!(names.contains("HOME"));

    stub.sandbox.port = Some(4321);
    let output = run(&stub).unwrap();
    let mut proxies: Vec<_> = output
        .lines()
        .filter(|line| line.to_lowercase().contains("proxy"))
        .collect();
    proxies.sort();
    let proxy = "http://127.0.0.1:4321";
    let expected = ["HTTPS_PROXY", "HTTP_PROXY", "http_proxy", "https_proxy"];
    assert_eq!(proxies, expected.map(|name| format!("{name}={proxy}")));

    stub.args[1] = "echo \"$TMPDIR\"; pwd".into();
    let scratch = stub.scratch.canonicalize().unwrap();
    let scratch = scratch.display();
    assert_eq!(run(&stub), Ok(format!("{scratch}\n{scratch}\n")));
}

#[test]
fn decoy_outside_sandbox_is_unreadable() {
    require_sandbox!();
    let dir = TempDir::new();
    let decoy = dir.join("decoy");
    fs::write(&decoy, "identity map").unwrap();
    let mut spawn = stub(&format!("cat '{}'", decoy.display()));
    assert_eq!(run(&spawn), failed("exit code 1"));
    spawn.sandbox.read.push(decoy);
    assert_eq!(run(&spawn), Ok("identity map".into()));
}

/// The child knows the text it reviews, and the sandbox cannot stop it from asking whether a
/// path exists and when it changed. That time would tell which agent wrote the text.
#[test]
fn artifact_cannot_be_located_from_its_body() {
    require_sandbox!();
    let dir = TempDir::new();
    let c = Coordinator::open(&dir.join("state.sqlite")).unwrap();
    let project = c.init("Q", false).unwrap();
    c.submit(&project, "claude", "the draft").unwrap();
    let artifacts = dir.join("artifacts").join(&project);
    let known = fs::read_dir(&artifacts).unwrap().next().unwrap().unwrap();
    let mut spawn = stub(&format!(
        "cd '{}' || exit 7; ls 2>&- && exit 8; name=$(printf %s 'the draft' | sha256sum)
         stat -c found \"${{name%% *}}\" 2>&-; stat -c known '{}'",
        artifacts.display(),
        known.path().display()
    ));
    assert_eq!(run(&spawn), Ok("known\n".into()));
    // The same guess finds a file with the predictable name.
    spawn.args[1] = spawn.args[1].replace("the draft", "abc");
    let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    fs::write(artifacts.join(abc), "abc").unwrap();
    assert_eq!(run(&spawn), Ok("found\nknown\n".into()));
}

#[test]
fn write_outside_scratch_fails() {
    require_sandbox!();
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
    require_sandbox!();
    let mut spawn = stub("touch ran");
    let missing = spawn.scratch.join("missing");
    spawn.sandbox.read.push(missing);
    assert_eq!(run(&spawn), failed("sandbox unavailable"));
    assert!(!spawn.scratch.join("ran").exists());
}

#[test]
fn inherited_descriptors_are_closed() {
    require_sandbox!();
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
    require_sandbox!();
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
    require_sandbox!();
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
    require_sandbox!();
    let spawn = stub("touch ran");
    let token = CancelToken::default();
    token.cancel();
    let result = execute(&spawn, LONG, &token);
    assert_eq!(result, Err(ProviderError::Cancelled));
    assert!(!spawn.scratch.join("ran").exists());
}

#[test]
fn background_process_does_not_outlive_success() {
    require_sandbox!();
    let spawn = stub("sleep 30 & echo $! > pid; echo answer");
    let started = Instant::now();
    assert_eq!(run(&spawn), Ok("answer\n".into()));
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_gone(read_pid(&spawn.scratch.join("pid")));
}

#[test]
fn descendant_cannot_leave_the_group() {
    require_sandbox!();
    let spawn = stub("setsid echo escaped; echo answer");
    assert_eq!(run(&spawn), Ok("answer\n".into()));
}

fn assert_denied<T>(result: io::Result<T>) {
    let error = result.err().expect("the call was allowed");
    assert_eq!(error.raw_os_error(), Some(libc::EPERM));
}

#[test]
#[ignore = "confined child for the test below"]
fn unix_socket_probe() {
    let Some(dir) = probe_input() else { return };
    env::set_current_dir(dir).unwrap();
    fs::write("written", "").unwrap();
    assert_denied(UnixStream::connect("stream"));
    assert_denied(UnixDatagram::unbound());
    assert_denied(UnixDatagram::pair());

    for kind in [libc::SOCK_RAW, libc::SOCK_SEQPACKET] {
        let mut pair = [0; 2];
        let kind = kind | libc::SOCK_CLOEXEC;
        assert_denied(check(unsafe {
            libc::socketpair(libc::AF_UNIX, kind, 0, pair.as_mut_ptr())
        }));
    }

    let mut params = [0_u32; 30];
    let ring = unsafe { libc::syscall(libc::SYS_io_uring_setup, 1, params.as_mut_ptr()) };
    assert_denied(check(ring));

    let (mut left, mut right) = UnixStream::pair().unwrap();
    left.write_all(b"x").unwrap();
    right.read_exact(&mut [0]).unwrap();
}

#[test]
fn unix_sockets_are_unreachable() {
    require_sandbox!();
    let dir = TempDir::new();
    // Socket addresses hold about 100 bytes, which a long TMPDIR would exceed.
    let handle = File::open(&*dir).unwrap();
    let short = PathBuf::from(format!("/proc/self/fd/{}", handle.as_raw_fd()));
    let _stream = UnixListener::bind(short.join("stream")).unwrap();
    let datagram = UnixDatagram::bind(short.join("datagram")).unwrap();
    UnixStream::connect(short.join("stream")).unwrap();
    // An end of a datagram pair can address any other socket, so pairs of that type are denied.
    let (pair, _other) = UnixDatagram::pair().unwrap();
    pair.send_to(b"x", short.join("datagram")).unwrap();
    assert_eq!(datagram.recv(&mut [0]).unwrap(), 1);

    let mut spawn = probe("unix_socket_probe", dir.to_str().unwrap());
    spawn.sandbox.write.push(dir.to_path_buf());
    run(&spawn).unwrap();
    assert!(dir.join("written").exists());
}

fn check(result: impl Into<i64>) -> io::Result<()> {
    if result.into() < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Makes a system call whose arguments are all plain integers.
fn raw(number: libc::c_long, args: [libc::c_long; 4]) -> io::Result<()> {
    let [a, b, c, d] = args;
    check(unsafe { libc::syscall(number, a, b, c, d, 0, 0) })
}

/// Runs `action` in a fork, where a success cannot disturb this process.
fn in_fork(action: fn() -> io::Result<()>) -> io::Result<()> {
    unsafe {
        let pid = libc::fork();
        check(pid)?;
        if pid == 0 {
            let error = action().err().and_then(|error| error.raw_os_error());
            libc::_exit(error.unwrap_or(0));
        }
        exit_result(pid)
    }
}

/// Reads the exit code of a fork as an error number.
fn exit_result(pid: libc::pid_t) -> io::Result<()> {
    let mut status = 0;
    check(unsafe { libc::waitpid(pid, &mut status, 0) })?;
    assert!(libc::WIFEXITED(status));
    match libc::WEXITSTATUS(status) {
        0 => Ok(()),
        error => Err(io::Error::from_raw_os_error(error)),
    }
}

fn socket(domain: i32, kind: i32, protocol: i32) -> io::Result<OwnedFd> {
    let fd = unsafe { libc::socket(domain, kind | libc::SOCK_CLOEXEC, protocol) };
    check(fd)?;
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Connects by sending with TCP Fast Open, which Landlock does not check.
fn fast_open(call: &str, port: u16) -> io::Result<()> {
    let socket = socket(libc::AF_INET, libc::SOCK_STREAM, 0)?;
    let fd = socket.as_raw_fd();
    let flags = libc::MSG_FASTOPEN;
    let mut data = *b"x";
    unsafe {
        let mut address: libc::sockaddr_in = mem::zeroed();
        address.sin_family = libc::AF_INET as libc::sa_family_t;
        address.sin_port = port.to_be();
        address.sin_addr.s_addr = libc::INADDR_LOOPBACK.to_be();
        let length = mem::size_of_val(&address) as libc::socklen_t;
        let mut part = libc::iovec {
            iov_base: data.as_mut_ptr().cast(),
            iov_len: data.len(),
        };
        let mut message: libc::mmsghdr = mem::zeroed();
        message.msg_hdr.msg_name = (&raw mut address).cast();
        message.msg_hdr.msg_namelen = length;
        message.msg_hdr.msg_iov = &mut part;
        message.msg_hdr.msg_iovlen = 1;
        match call {
            "fastopen_sendto" => {
                let address = (&raw const address).cast();
                check(libc::sendto(fd, data.as_ptr().cast(), 1, flags, address, length) as i64)
            }
            "fastopen_sendmsg" => check(libc::sendmsg(fd, &message.msg_hdr, flags) as i64),
            _ => check(libc::sendmmsg(fd, &mut message, 1, flags)),
        }
    }
}

/// Changes attributes of a new file through a read-only descriptor, except for its content.
fn change_flags(call: &str) -> io::Result<()> {
    const FS_IOC_GETFLAGS: libc::Ioctl = 0x8008_6601_u32 as libc::Ioctl;
    const FS_IOC_SETFLAGS: libc::Ioctl = 0x4008_6602;
    const FS_IOC_FSGETXATTR: libc::Ioctl = 0x801C_581F_u32 as libc::Ioctl;
    const FS_IOC_FSSETXATTR: libc::Ioctl = 0x401C_5820;
    const FS_IOC_ENABLE_VERITY: libc::Ioctl = 0x4080_6685;

    fs::write("flags", "")?;
    let file = File::open("flags")?;
    let fd = file.as_raw_fd();
    // Large enough for the argument of every call. The current values are written back.
    let mut argument = [0_u64; 16];
    let argument = argument.as_mut_ptr();
    let (get, set) = match call {
        "fs_setflags" => (FS_IOC_GETFLAGS, FS_IOC_SETFLAGS),
        "fs_setxattr" => (FS_IOC_FSGETXATTR, FS_IOC_FSSETXATTR),
        _ => return check(unsafe { libc::ioctl(fd, FS_IOC_ENABLE_VERITY, argument) }),
    };
    check(unsafe { libc::ioctl(fd, get, argument) })?;
    check(unsafe { libc::ioctl(fd, set, argument) })
}

/// Gives one end of a connected pair an abstract name that other processes can address.
fn bind_abstract(fd: i32) -> io::Result<()> {
    let name = format!("\0open-colloquium-{}", Uuid::new_v4());
    unsafe {
        let mut address: libc::sockaddr_un = mem::zeroed();
        address.sun_family = libc::AF_UNIX as libc::sa_family_t;
        for (to, from) in address.sun_path.iter_mut().zip(name.bytes()) {
            *to = from as libc::c_char;
        }
        let length = mem::offset_of!(libc::sockaddr_un, sun_path) + name.len();
        let length = length as libc::socklen_t;
        check(libc::bind(fd, (&raw const address).cast(), length))
    }
}

/// Creates a System V object and removes it at once.
fn system_v(get: libc::c_long, args: [libc::c_long; 3], control: libc::c_long) -> io::Result<()> {
    let id = unsafe { libc::syscall(get, args[0], args[1], args[2]) };
    check(id)?;
    let remove = libc::c_long::from(libc::IPC_RMID);
    if control == libc::SYS_semctl {
        return raw(control, [id, 0, remove, 0]);
    }
    raw(control, [id, remove, 0, 0])
}

/// Makes the forbidden `call`. The meaning of `target` depends on it: a port, a PID or a path.
fn attempt(call: &str, target: &str) -> io::Result<()> {
    const F_SETOWN_EX: i32 = 15;
    const F_OWNER_PID: i32 = 1;
    const FIOSETOWN: libc::Ioctl = 0x8901;
    const SIOCSPGRP: libc::Ioctl = 0x8902;
    const KEYCTL_GET_KEYRING_ID: libc::c_long = 0;
    const KEY_SPEC_PROCESS_KEYRING: libc::c_long = -2;
    const NUMBERED: &str = "syscall_";

    let port = || target.parse::<u16>().unwrap();
    let pid = || target.parse::<i32>().unwrap();
    let id = || libc::c_long::from(pid());
    let path = CString::new(target).unwrap();
    let path_arg = path.as_ptr() as libc::c_long;
    let here = libc::c_long::from(libc::AT_FDCWD);
    let me = unsafe { (libc::getuid(), libc::getgid()) };
    let pair = UnixStream::pair()?.0;
    let fd = pair.as_raw_fd();
    let attribute = c"user.open-colloquium".as_ptr();

    if let Some(number) = call.strip_prefix(NUMBERED) {
        // Invalid arguments, so that a call that gets through has no effect.
        let result = unsafe { libc::syscall(number.parse().unwrap(), -1, -1, -1, -1, -1, -1) };
        return check(result);
    }
    match call {
        "connect" => TcpStream::connect(("127.0.0.1", port())).map(drop),
        "bind" => TcpListener::bind("127.0.0.1:0").map(drop),
        "bind_abstract" => bind_abstract(fd),
        "listen_unbound" => {
            let socket = socket(libc::AF_INET, libc::SOCK_STREAM, 0)?;
            check(unsafe { libc::listen(socket.as_raw_fd(), 1) })
        }
        "udp" => UdpSocket::bind("127.0.0.1:0")?
            .send_to(b"x", ("127.0.0.1", port()))
            .map(drop),
        "fastopen_sendto" | "fastopen_sendmsg" | "fastopen_sendmmsg" => fast_open(call, port()),
        "mptcp" => socket(libc::AF_INET, libc::SOCK_STREAM, libc::IPPROTO_MPTCP).map(drop),
        "netlink" => socket(libc::AF_NETLINK, libc::SOCK_RAW, 0).map(drop),
        "vsock" => socket(libc::AF_VSOCK, libc::SOCK_STREAM, 0).map(drop),

        // Signal 0 only checks permission.
        "kill" => check(unsafe { libc::kill(pid(), 0) }),
        "kill_group" => check(unsafe { libc::kill(-pid(), 0) }),
        "tkill" => raw(libc::SYS_tkill, [id(), 0, 0, 0]),
        "tgkill" => raw(libc::SYS_tgkill, [id(), id(), 0, 0]),
        "pidfd_open" => raw(libc::SYS_pidfd_open, [id(), 0, 0, 0]),
        "f_setown" => check(unsafe { libc::fcntl(fd, libc::F_SETOWN, pid()) }),
        "f_setown_ex" => {
            let owner = [F_OWNER_PID, pid()];
            check(unsafe { libc::fcntl(fd, F_SETOWN_EX, owner.as_ptr()) })
        }
        "fiosetown" => check(unsafe { libc::ioctl(fd, FIOSETOWN, &pid()) }),
        "siocspgrp" => check(unsafe { libc::ioctl(fd, SIOCSPGRP, &pid()) }),
        "tiocsti" => check(unsafe { libc::ioctl(fd, libc::TIOCSTI, c"x".as_ptr()) }),
        "tioclinux" => check(unsafe { libc::ioctl(fd, libc::TIOCLINUX, c"".as_ptr()) }),

        "prlimit" => {
            let mut limit: libc::rlimit = unsafe { mem::zeroed() };
            let core = libc::RLIMIT_CORE;
            check(unsafe { libc::prlimit(pid(), core, ptr::null(), &mut limit) })
        }
        "setpriority" => check(unsafe { libc::setpriority(libc::PRIO_PROCESS, id() as u32, 5) }),
        "ioprio_set" => {
            const WHO_PROCESS: libc::c_long = 1;
            const LOWEST_BEST_EFFORT: libc::c_long = 2 << 13 | 7;
            raw(
                libc::SYS_ioprio_set,
                [WHO_PROCESS, id(), LOWEST_BEST_EFFORT, 0],
            )
        }
        "sched_setscheduler" => unsafe {
            let parameters: libc::sched_param = mem::zeroed();
            // Musl refuses to make this call.
            check(libc::syscall(
                libc::SYS_sched_setscheduler,
                pid(),
                libc::SCHED_OTHER,
                &parameters,
            ))
        },
        "sched_setaffinity" => unsafe {
            let mut cpus: libc::cpu_set_t = mem::zeroed();
            let size = mem::size_of_val(&cpus);
            check(libc::sched_getaffinity(pid(), size, &mut cpus))?;
            check(libc::sched_setaffinity(pid(), size, &cpus))
        },

        "shared_memory" => {
            let private = libc::c_long::from(libc::IPC_PRIVATE);
            system_v(libc::SYS_shmget, [private, 4096, 0o600], libc::SYS_shmctl)
        }
        "semaphore" => {
            let private = libc::c_long::from(libc::IPC_PRIVATE);
            system_v(libc::SYS_semget, [private, 1, 0o600], libc::SYS_semctl)
        }
        "message_queue" => {
            let private = libc::c_long::from(libc::IPC_PRIVATE);
            system_v(libc::SYS_msgget, [private, 0o600, 0], libc::SYS_msgctl)
        }
        "posix_queue" => unsafe {
            let name = CString::new(format!("open-colloquium-{}", Uuid::new_v4())).unwrap();
            let flags = libc::O_CREAT | libc::O_EXCL | libc::O_RDWR;
            let attributes = ptr::null::<libc::mq_attr>();
            check(libc::syscall(
                libc::SYS_mq_open,
                name.as_ptr(),
                flags,
                0o600,
                attributes,
            ))?;
            check(libc::syscall(libc::SYS_mq_unlink, name.as_ptr()))
        },
        // The process keyring belongs to this process alone and ends with it.
        "keyctl" => raw(
            libc::SYS_keyctl,
            [KEYCTL_GET_KEYRING_ID, KEY_SPEC_PROCESS_KEYRING, 1, 0],
        ),
        "add_key" => check(unsafe {
            let (kind, name) = (c"user".as_ptr(), c"open-colloquium".as_ptr());
            let ring = KEY_SPEC_PROCESS_KEYRING;
            libc::syscall(libc::SYS_add_key, kind, name, c"x".as_ptr(), 1_usize, ring)
        }),

        "chmod" => check(unsafe { libc::chmod(path.as_ptr(), 0o644) }),
        "fchmodat" => raw(libc::SYS_fchmodat, [here, path_arg, 0o644, 0]),
        "fchmodat2" => raw(libc::SYS_fchmodat2, [here, path_arg, 0o644, 0]),
        "chown" => check(unsafe { libc::chown(path.as_ptr(), me.0, me.1) }),
        "lchown" => check(unsafe { libc::lchown(path.as_ptr(), me.0, me.1) }),
        "utimensat" => raw(libc::SYS_utimensat, [here, path_arg, 0, 0]),
        // Invalid pointers of which one half is zero.
        "utimensat_low" => raw(libc::SYS_utimensat, [here, 1, 0, 0]),
        "utimensat_high" => raw(libc::SYS_utimensat, [here, 1 << 32, 0, 0]),
        "fs_setflags" | "fs_setxattr" | "fs_verity" => change_flags(call),
        "setxattr" => {
            check(unsafe { libc::setxattr(path.as_ptr(), attribute, c"x".as_ptr().cast(), 1, 0) })
        }
        "lsetxattr" => {
            check(unsafe { libc::lsetxattr(path.as_ptr(), attribute, c"x".as_ptr().cast(), 1, 0) })
        }
        "removexattr" => check(unsafe { libc::removexattr(path.as_ptr(), attribute) }),

        "setsid" => in_fork(|| check(unsafe { libc::setsid() })),
        "setpgid" => in_fork(|| check(unsafe { libc::setpgid(0, 0) })),
        // Succeeds only if the call moved the process into its own group.
        "own_group" => in_fork(|| unsafe {
            check(libc::setpgid(0, 0))?;
            if libc::getpgrp() == libc::getpid() {
                Ok(())
            } else {
                Err(io::Error::from_raw_os_error(libc::EXDEV))
            }
        }),
        "unshare" => in_fork(|| check(unsafe { libc::unshare(libc::CLONE_NEWUSER) })),
        "clone_namespace" => unsafe {
            let flags = libc::c_long::from(libc::CLONE_NEWUSER | libc::SIGCHLD);
            let child = libc::syscall(libc::SYS_clone, flags, 0, 0, 0, 0);
            check(child)?;
            if child == 0 {
                libc::_exit(0);
            }
            exit_result(child as libc::pid_t)
        },
        // The new process becomes a child of this one instead of the fork, and ends with it.
        "clone_parent" => in_fork(|| unsafe {
            let flags = libc::c_long::from(libc::CLONE_PARENT | libc::SIGCHLD);
            let sibling = libc::syscall(libc::SYS_clone, flags, 0, 0, 0, 0);
            if sibling == 0 {
                libc::_exit(0);
            }
            check(sibling)
        }),
        "clone3" => raw(libc::SYS_clone3, [0, 0, 0, 0]),
        _ => panic!("unknown call {call}"),
    }
}

/// Expects a target on the first line and calls on the second, and writes one error number for
/// each call. Zero means that the call succeeded.
#[test]
#[ignore = "child process for the tests below"]
fn attempt_probe() {
    let Some(input) = probe_input() else { return };
    let (target, calls) = input.split_once('\n').unwrap();
    let mut results = String::new();
    for call in calls.split(' ') {
        let error = match attempt(call, target) {
            Ok(()) => 0,
            Err(error) => error.raw_os_error().unwrap(),
        };
        results += &format!("{error}\n");
    }
    fs::write("results", results).unwrap();
}

fn read_results(dir: &Path) -> Vec<i32> {
    let results = fs::read_to_string(dir.join("results")).unwrap();
    results.lines().map(|line| line.parse().unwrap()).collect()
}

fn attempt_unconfined(target: &str, calls: &[&str]) -> Vec<i32> {
    let dir = TempDir::new();
    let mut child = Command::new(env::current_exe().unwrap())
        .args(["--exact", "attempt_probe", "--ignored"])
        .current_dir(&*dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let input = format!("{target}\n{}", calls.join(" "));
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(input.as_bytes()).unwrap();
    drop(stdin);
    assert!(child.wait().unwrap().success());
    read_results(&dir)
}

fn attempt_confined(target: &str, calls: &[&str]) -> Vec<i32> {
    let input = format!("{target}\n{}", calls.join(" "));
    let spawn = probe("attempt_probe", &input);
    run(&spawn).unwrap();
    read_results(&spawn.scratch)
}

/// Asserts that every call works without the sandbox and gives `error` inside it.
fn assert_blocked(error: i32, target: &str, calls: &[&str]) {
    let unconfined = attempt_unconfined(target, calls);
    assert_eq!(unconfined, vec![0; calls.len()], "unconfined {calls:?}");
    let confined = attempt_confined(target, calls);
    assert_eq!(confined, vec![error; calls.len()], "confined {calls:?}");
}

/// Like `assert_blocked`, for calls that some hosts refuse or that fail for another reason.
fn assert_blocked_if_possible(error: i32, target: &str, calls: &[&str]) {
    let unconfined = attempt_unconfined(target, calls);
    for (call, result) in calls.iter().zip(unconfined) {
        if result == error {
            eprintln!("no positive control: this host itself refuses {call}");
        }
    }
    let confined = attempt_confined(target, calls);
    assert_eq!(confined, vec![error; calls.len()], "confined {calls:?}");
}

fn local_listener() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    (listener, port)
}

/// A process outside the group of any confined child. Killed when dropped.
struct Bystander(Child);

impl Bystander {
    fn new() -> Self {
        let mut command = Command::new("/bin/sleep");
        Self(command.arg("60").process_group(0).spawn().unwrap())
    }

    fn pid(&self) -> String {
        self.0.id().to_string()
    }
}

impl Drop for Bystander {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn unlisted_tcp_port_is_unreachable() {
    require_sandbox!();
    let (_listener, port) = local_listener();
    assert_blocked(libc::EACCES, &port, &["connect"]);
}

#[test]
#[ignore = "confined child for the test below"]
fn allowed_port_probe() {
    let Some(ports) = probe_input() else { return };
    let (allowed, other) = ports.split_once(' ').unwrap();
    let connect = |port: &str| TcpStream::connect(("127.0.0.1", port.parse().unwrap()));
    let mut answer = String::new();
    let mut stream = connect(allowed).unwrap();
    stream.read_to_string(&mut answer).unwrap();
    assert_eq!(answer, "hello");
    let error = connect(other).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(libc::EACCES));
}

#[test]
fn only_the_allowed_port_is_reachable() {
    require_sandbox!();
    let (listener, port) = local_listener();
    let (_other, other_port) = local_listener();
    // Not joined: it would block forever if the child never connected.
    thread::spawn(move || listener.accept().unwrap().0.write_all(b"hello"));
    let mut spawn = probe("allowed_port_probe", &format!("{port} {other_port}"));
    spawn.sandbox.port = Some(port.parse().unwrap());
    run(&spawn).unwrap();
}

#[test]
fn child_cannot_listen() {
    require_sandbox!();
    assert_blocked(
        libc::EPERM,
        "",
        &["bind", "bind_abstract", "listen_unbound"],
    );
}

#[test]
fn udp_is_denied() {
    require_sandbox!();
    let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = receiver.local_addr().unwrap().port().to_string();
    assert_blocked(libc::EPERM, &port, &["udp"]);
}

#[test]
fn tcp_fast_open_is_denied() {
    require_sandbox!();
    let (_listener, port) = local_listener();
    let calls = ["fastopen_sendto", "fastopen_sendmsg", "fastopen_sendmmsg"];
    assert_blocked_if_possible(libc::EPERM, &port, &calls);
}

#[test]
fn other_socket_types_are_denied() {
    require_sandbox!();
    assert_blocked(libc::EPERM, "", &["netlink"]);
    assert_blocked_if_possible(libc::EPERM, "", &["mptcp", "vsock"]);
}

#[test]
fn other_processes_cannot_be_signalled() {
    require_sandbox!();
    let calls = [
        "kill",
        "kill_group",
        "tkill",
        "tgkill",
        "pidfd_open",
        "f_setown",
        "f_setown_ex",
        "fiosetown",
        "siocspgrp",
    ];
    assert_blocked(libc::EPERM, &Bystander::new().pid(), &calls);
}

#[test]
fn terminal_input_cannot_be_injected() {
    require_sandbox!();
    assert_blocked_if_possible(libc::EPERM, "", &["tiocsti", "tioclinux"]);
}

#[test]
fn limits_and_priority_of_other_processes_are_protected() {
    require_sandbox!();
    let calls = [
        "prlimit",
        "setpriority",
        "ioprio_set",
        "sched_setscheduler",
        "sched_setaffinity",
    ];
    assert_blocked(libc::EPERM, &Bystander::new().pid(), &calls);
}

#[test]
fn system_v_ipc_is_denied() {
    require_sandbox!();
    let calls = ["shared_memory", "semaphore", "message_queue"];
    assert_blocked(libc::EPERM, "", &calls);
}

#[test]
fn posix_message_queues_are_denied() {
    require_sandbox!();
    assert_blocked_if_possible(libc::EPERM, "", &["posix_queue"]);
}

#[test]
fn keyring_is_denied() {
    require_sandbox!();
    assert_blocked_if_possible(libc::EPERM, "", &["keyctl", "add_key"]);
}

#[test]
fn file_metadata_cannot_be_changed_by_path() {
    require_sandbox!();
    let dir = TempDir::new();
    let file = dir.join("file");
    fs::write(&file, "").unwrap();
    let file = file.to_str().unwrap();
    let calls = ["chmod", "fchmodat", "chown", "lchown", "utimensat"];
    assert_blocked(libc::EPERM, file, &calls);
    // Old kernels lack the first call and some file systems lack attributes.
    let calls = ["fchmodat2", "setxattr", "lsetxattr", "removexattr"];
    assert_blocked_if_possible(libc::EPERM, file, &calls);
}

#[test]
fn file_flags_cannot_be_changed() {
    require_sandbox!();
    let calls = ["fs_setflags", "fs_setxattr", "fs_verity"];
    assert_blocked_if_possible(libc::EPERM, "", &calls);
}

#[test]
fn times_can_be_changed_only_without_a_path() {
    require_sandbox!();
    let calls = ["utimensat_low", "utimensat_high"];
    assert_blocked_if_possible(libc::EPERM, "", &calls);
    // normal_work_probe covers the allowed call.
}

#[test]
fn child_cannot_add_children_to_the_coordinator() {
    require_sandbox!();
    assert_blocked(libc::EPERM, "", &["clone_parent"]);
}

fn core_limit() -> libc::rlimit {
    unsafe {
        let mut limit = mem::zeroed();
        check(libc::getrlimit(libc::RLIMIT_CORE, &mut limit)).unwrap();
        limit
    }
}

#[test]
#[ignore = "confined child for the test below"]
fn core_limit_probe() {
    let Some(expected) = probe_input() else {
        return;
    };
    let limit = core_limit();
    let expected: libc::rlim_t = expected.parse().unwrap();
    assert_eq!((limit.rlim_cur, limit.rlim_max), (expected, expected));
}

#[test]
fn crash_dumps_are_off() {
    require_sandbox!();
    // A hard limit that is already zero cannot be raised.
    let expected = core_limit().rlim_max.min(1);
    run(&probe("core_limit_probe", &expected.to_string())).unwrap();
}

#[test]
fn child_cannot_leave_its_session_or_group() {
    require_sandbox!();
    assert_blocked(libc::EPERM, "", &["setsid"]);
}

/// Runtimes put helpers in their own group and give up if that fails, so the call reports
/// success without doing anything.
#[test]
fn setpgid_succeeds_without_leaving_the_group() {
    require_sandbox!();
    assert_eq!(attempt_unconfined("", &["own_group"]), [0]);
    assert_eq!(
        attempt_confined("", &["setpgid", "own_group"]),
        [0, libc::EXDEV]
    );
}

#[test]
fn namespaces_are_denied() {
    require_sandbox!();
    assert_blocked_if_possible(libc::EPERM, "", &["unshare", "clone_namespace"]);
    // The C library falls back to clone, whose flags the filter can read.
    assert_blocked_if_possible(libc::ENOSYS, "", &["clone3"]);
}

/// Covers the denied calls that have no test of their own.
#[test]
fn remaining_calls_are_denied() {
    require_sandbox!();
    let numbers = [
        libc::SYS_io_uring_enter,
        libc::SYS_io_uring_register,
        libc::SYS_ptrace,
        libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev,
        libc::SYS_pidfd_getfd,
        libc::SYS_pidfd_send_signal,
        libc::SYS_kcmp,
        libc::SYS_rt_sigqueueinfo,
        libc::SYS_rt_tgsigqueueinfo,
        libc::SYS_shmat,
        libc::SYS_shmctl,
        libc::SYS_shmdt,
        libc::SYS_semop,
        libc::SYS_semtimedop,
        libc::SYS_semctl,
        libc::SYS_msgsnd,
        libc::SYS_msgrcv,
        libc::SYS_msgctl,
        libc::SYS_mq_unlink,
        libc::SYS_mq_timedsend,
        libc::SYS_mq_timedreceive,
        libc::SYS_mq_notify,
        libc::SYS_mq_getsetattr,
        libc::SYS_request_key,
        libc::SYS_bpf,
        libc::SYS_perf_event_open,
        libc::SYS_userfaultfd,
        libc::SYS_setns,
        libc::SYS_mount,
        libc::SYS_umount2,
        libc::SYS_pivot_root,
        libc::SYS_open_tree,
        libc::SYS_move_mount,
        libc::SYS_fsopen,
        libc::SYS_fsconfig,
        libc::SYS_fsmount,
        libc::SYS_fspick,
        libc::SYS_mount_setattr,
        libc::SYS_sched_setparam,
        libc::SYS_sched_setattr,
        libc::SYS_fchown,
        libc::SYS_fchownat,
        libc::SYS_fsetxattr,
        libc::SYS_lremovexattr,
        libc::SYS_fremovexattr,
        #[cfg(target_arch = "x86_64")]
        libc::SYS_utime,
        #[cfg(target_arch = "x86_64")]
        libc::SYS_utimes,
        #[cfg(target_arch = "x86_64")]
        libc::SYS_futimesat,
    ];
    for number in numbers {
        let result = attempt_confined("", &[&format!("syscall_{number}")]);
        assert_eq!(result, [libc::EPERM], "{number}");
    }
}

#[test]
fn calls_newer_than_the_filter_do_not_exist() {
    require_sandbox!();
    const SETXATTRAT: i32 = 463;
    const FILE_SETATTR: i32 = 469;
    for number in [SETXATTRAT, FILE_SETATTR, 1000] {
        let result = attempt_confined("", &[&format!("syscall_{number}")]);
        assert_eq!(result, [libc::ENOSYS], "{number}");
    }
}

#[test]
#[ignore = "confined child for the test below"]
fn normal_work_probe() {
    if probe_input().is_none() {
        return;
    }
    let pid = process::id() as libc::pid_t;
    let id = libc::c_long::from(pid);
    thread::spawn(|| ()).join().unwrap();
    assert!(Command::new("/bin/true").status().unwrap().success());

    for target in [pid, -pid, 0] {
        check(unsafe { libc::kill(target, 0) }).unwrap();
    }
    raw(libc::SYS_tgkill, [id, id, 0, 0]).unwrap();
    for target in [pid, 0] {
        attempt("prlimit", &target.to_string()).unwrap();
        attempt("sched_setaffinity", &target.to_string()).unwrap();
    }
    let file = File::create("file").unwrap();
    file.set_permissions(fs::Permissions::from_mode(0o700))
        .unwrap();
    file.set_modified(std::time::UNIX_EPOCH).unwrap();
    assert_eq!(
        file.metadata().unwrap().modified().unwrap(),
        std::time::UNIX_EPOCH
    );
}

#[test]
fn normal_work_is_possible() {
    require_sandbox!();
    run(&probe("normal_work_probe", "")).unwrap();
}

#[test]
fn unlisted_program_cannot_be_executed() {
    require_sandbox!();
    let mut spawn = stub("/bin/cat /dev/null && echo ran");
    assert_eq!(run(&spawn), Ok("ran\n".into()));
    spawn.sandbox.execute = loader();
    spawn.sandbox.execute.push("/bin/sh".into());
    assert_eq!(run(&spawn), failed("exit code 126"));
    spawn.sandbox.execute = loader();
    assert_eq!(run(&spawn), failed("could not start"));
}

#[test]
fn written_file_cannot_be_executed() {
    require_sandbox!();
    let script = "cat /bin/true > copy && chmod 700 copy; ./copy";
    let dir = TempDir::new();
    let mut unconfined = Command::new("/bin/sh");
    unconfined.args(["-c", script]).current_dir(&*dir);
    assert!(unconfined.status().unwrap().success());

    // The child cannot use chmod, so the file is already executable.
    let spawn = stub("cat /bin/true > copy; ./copy");
    let copy = spawn.scratch.join("copy");
    fs::write(&copy, "").unwrap();
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(run(&spawn), failed("exit code 126"));
    assert!(fs::metadata(copy).unwrap().len() > 0);
}

#[test]
fn writable_path_cannot_also_be_executable() {
    require_sandbox!();
    let dir = TempDir::new();
    let inner = dir.join("inner");
    fs::create_dir(&inner).unwrap();
    for (execute, write) in [(&*dir, &*inner), (&*inner, &*dir), (&*dir, &*dir)] {
        let mut spawn = stub("echo ran");
        spawn.sandbox.execute.push(execute.into());
        assert_eq!(run(&spawn), Ok("ran\n".into()));
        spawn.sandbox.write.push(write.into());
        assert_eq!(run(&spawn), failed("sandbox unavailable"));
    }
}

#[test]
fn new_files_are_private() {
    require_sandbox!();
    let spawn = stub("umask; echo x > file");
    assert_eq!(run(&spawn), Ok("0077\n".into()));
    let file = fs::metadata(spawn.scratch.join("file")).unwrap();
    assert_eq!(file.permissions().mode() & 0o777, 0o600);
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
    require_sandbox!();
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
    require_sandbox!();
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
    require_sandbox!();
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
    require_sandbox!();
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
    require_sandbox!();
    let spawn = stub("echo secret >&2; echo partial; exit 3");
    assert_eq!(run(&spawn), failed("exit code 3"));
    let spawn = stub("kill -TERM $$");
    assert_eq!(run(&spawn), failed("killed by signal 15"));
}

#[test]
fn inspect_returns_both_streams_and_success() {
    require_sandbox!();
    let stub = stub("echo out; echo err >&2; head -c 200000 /dev/zero >&2; exit 1");
    let finished = inspect(&stub, LONG, &CancelToken::default()).unwrap();
    assert!(!finished.success);
    assert_eq!(finished.stdout, "out\n");
    assert!(finished.stderr.starts_with("err\n"));
    assert!(finished.stderr.len() < 100_000);
}

#[test]
fn missing_program_is_reported_without_details() {
    require_sandbox!();
    let mut spawn = stub("");
    spawn.program = "/nonexistent/secret".into();
    assert_eq!(run(&spawn), failed("could not start"));
}

#[test]
fn non_utf8_output_is_rejected() {
    require_sandbox!();
    let spawn = stub("printf '\\377'");
    assert_eq!(run(&spawn), failed("output is not UTF-8"));
}
