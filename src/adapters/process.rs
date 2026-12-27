//! Runs one confined child process with bounded time and output.

use super::{sandbox::Sandbox, CancelToken, ProviderError};
use std::{fs::File, path::PathBuf, sync::Arc, time::Duration};

pub struct Spawn {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub stdin: String,
    /// Existing directory used as working directory and `TMPDIR`. Always writable.
    pub scratch: PathBuf,
    /// Set after the inherited variables, so it can replace `HOME`. The proxy variables win.
    pub env: Vec<(String, String)>,
    pub sandbox: Sandbox,
    /// Gets the child's process group, as a native `i32`, before the program starts. It outlives
    /// this process, so a later one can tell whether descendants are left.
    pub group_file: Option<Arc<File>>,
}

/// What a finished process printed. It may name the owner's account: never show or record it.
pub struct Finished {
    /// It exited with code 0.
    pub success: bool,
    pub stdout: String,
    /// Only the first 64 KiB.
    pub stderr: String,
}

#[cfg(target_os = "linux")]
pub use linux::{execute, inspect, install_interrupt_handler, interrupted};

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::{adapters::sandbox::confine, artifacts::MAX_ARTIFACT_BYTES};
    use std::{
        env,
        io::{self, Read, Write},
        os::{
            fd::AsRawFd,
            unix::process::{CommandExt, ExitStatusExt},
        },
        process::{Child, Command, ExitStatus, Stdio},
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc::{self, RecvTimeoutError},
        },
        thread,
        time::Instant,
    };

    const POLL: Duration = Duration::from_millis(10);
    const DRAIN: Duration = Duration::from_secs(2);
    const MAX_ERROR_BYTES: u64 = 64 * 1024;
    const ENVIRONMENT: [&str; 5] = ["HOME", "PATH", "USER", "LANG", "TERM"];
    const PROXY_VARIABLES: [&str; 4] = ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"];

    static INTERRUPTED: AtomicBool = AtomicBool::new(false);

    extern "C" fn on_interrupt(_: libc::c_int) {
        INTERRUPTED.store(true, Ordering::SeqCst);
    }

    /// Makes SIGINT, SIGTERM and SIGHUP stop the running child instead of this process. Children
    /// have their own process group, so the terminal does not deliver Ctrl-C to them.
    pub fn install_interrupt_handler() {
        let handler = on_interrupt as extern "C" fn(libc::c_int) as libc::sighandler_t;
        // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
        unsafe {
            libc::signal(libc::SIGINT, handler);
            libc::signal(libc::SIGTERM, handler);
            // A hangup that was already ignored means that the owner used nohup.
            if libc::signal(libc::SIGHUP, handler) == libc::SIG_IGN {
                libc::signal(libc::SIGHUP, libc::SIG_IGN);
            }
        }
    }

    pub fn interrupted() -> bool {
        INTERRUPTED.load(Ordering::SeqCst)
    }

    /// Kills the whole process group when stopped or dropped.
    struct Group {
        leader: Child,
        status: Option<ExitStatus>,
    }

    impl Group {
        /// Leaves the leader unreaped, so that its PID still names the group.
        fn leader_exited(&self) -> io::Result<bool> {
            // SAFETY: `info` is a valid siginfo_t for the call to fill. With WNOHANG its PID
            // stays zero while the child runs.
            unsafe {
                let mut info: libc::siginfo_t = std::mem::zeroed();
                let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
                match libc::waitid(libc::P_PID, self.leader.id(), &mut info, flags) {
                    0 => Ok(info.si_pid() != 0),
                    _ => Err(io::Error::last_os_error()),
                }
            }
        }

        fn stop(&mut self) -> io::Result<ExitStatus> {
            if let Some(status) = self.status {
                return Ok(status);
            }
            let pid = self.leader.id() as libc::pid_t;
            // SAFETY: the leader is not reaped yet, so neither its PID nor the group ID can have
            // been reused. The sandbox keeps the leader in its group; its own signal is a safeguard.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
                libc::kill(pid, libc::SIGKILL);
            }
            let status = self.leader.wait()?;
            self.status = Some(status);
            Ok(status)
        }
    }

    impl Drop for Group {
        fn drop(&mut self) {
            let _ = self.stop();
        }
    }

    struct Output {
        status: ExitStatus,
        stdout: Vec<u8>,
        /// Delivers standard error once it closes.
        stderr: mpsc::Receiver<Vec<u8>>,
    }

    fn failed(category: &str) -> ProviderError {
        ProviderError::Failed(category.into())
    }

    fn command(spawn: &Spawn) -> Result<Command, ProviderError> {
        let scratch = spawn
            .scratch
            .canonicalize()
            .map_err(|_| failed("scratch directory unavailable"))?;
        let mut sandbox = spawn.sandbox.clone();
        sandbox.write.push(scratch.clone());
        let mut command = Command::new(&spawn.program);
        command
            .args(&spawn.args)
            .env_clear()
            .envs(
                ENVIRONMENT
                    .iter()
                    .filter_map(|name| Some((name, env::var_os(name)?))),
            )
            .env("TMPDIR", &scratch)
            .envs(spawn.env.iter().map(|(name, value)| (name, value)))
            .current_dir(&scratch)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        if let Some(port) = sandbox.port {
            let proxy = format!("http://127.0.0.1:{port}");
            command.envs(PROXY_VARIABLES.map(|name| (name, &proxy)));
        }
        if let Some(file) = spawn.group_file.clone() {
            // SAFETY: runs between fork and exec, and only makes system calls. The buffer is valid
            // for its length. The child leads its own group, so its PID names the group.
            unsafe {
                command.pre_exec(move || {
                    let group = libc::getpid().to_ne_bytes();
                    let length = group.len();
                    match libc::pwrite(file.as_raw_fd(), group.as_ptr().cast(), length, 0) {
                        written if written == length as isize => Ok(()),
                        _ => Err(io::Error::last_os_error()),
                    }
                });
            }
        }
        confine(&mut command, &sandbox).map_err(|_| failed("sandbox unavailable"))?;
        Ok(command)
    }

    /// Runs `spawn` and returns its standard output. Errors carry only a category and an exit
    /// code. On return, every process left in the child's process group has been killed.
    pub fn execute(
        spawn: &Spawn,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> Result<String, ProviderError> {
        let Output { status, stdout, .. } = finish(spawn, timeout, cancel)?;
        match (status.code(), status.signal()) {
            (Some(0), _) => {}
            (Some(code), _) => return Err(failed(&format!("exit code {code}"))),
            (None, Some(signal)) => return Err(failed(&format!("killed by signal {signal}"))),
            (None, None) => return Err(failed("unknown exit status")),
        }
        String::from_utf8(stdout).map_err(|_| failed("output is not UTF-8"))
    }

    /// Like `execute`, for status commands: a failure exit is a result, and standard error is kept.
    pub fn inspect(
        spawn: &Spawn,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> Result<Finished, ProviderError> {
        let output = finish(spawn, timeout, cancel)?;
        let stderr = output
            .stderr
            .recv_timeout(DRAIN)
            .map_err(|_| failed("output was not closed"))?;
        Ok(Finished {
            success: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        })
    }

    fn finish(
        spawn: &Spawn,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> Result<Output, ProviderError> {
        let started = Instant::now();
        let stopped = || cancel.is_cancelled() || interrupted();
        if stopped() {
            return Err(ProviderError::Cancelled);
        }
        let leader = command(spawn)?
            .spawn()
            .map_err(|_| failed("could not start"))?;
        let mut group = Group {
            leader,
            status: None,
        };
        let (output, errors) = start_pipes(&mut group.leader, spawn.stdin.clone());

        // A process that survived the group could hold the pipes open, so the threads serving
        // them are never joined.
        let mut received = None;
        while !group
            .leader_exited()
            .map_err(|_| failed("could not wait for the process"))?
        {
            if stopped() {
                return Err(ProviderError::Cancelled);
            }
            if started.elapsed() >= timeout {
                return Err(ProviderError::Timeout);
            }
            if received.is_some() {
                thread::sleep(POLL);
                continue;
            }
            match output.recv_timeout(POLL) {
                Ok(result) => received = Some(checked(result)?),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(failed("output was lost")),
            }
        }
        let status = group
            .stop()
            .map_err(|_| failed("could not wait for the process"))?;
        let bytes = match received {
            Some(bytes) => bytes,
            None => checked(
                output
                    .recv_timeout(DRAIN)
                    .map_err(|_| failed("output was not closed"))?,
            )?,
        };
        Ok(Output {
            status,
            stdout: bytes,
            stderr: errors,
        })
    }

    fn checked(output: io::Result<Vec<u8>>) -> Result<Vec<u8>, ProviderError> {
        let bytes = output.map_err(|_| failed("output could not be read"))?;
        if bytes.len() > MAX_ARTIFACT_BYTES {
            return Err(failed("output too large"));
        }
        Ok(bytes)
    }

    /// Feeds the prompt and drains both outputs on separate threads. Standard output arrives on
    /// the first channel once it closes or exceeds the limit, standard error on the second.
    fn start_pipes(
        child: &mut Child,
        prompt: String,
    ) -> (mpsc::Receiver<io::Result<Vec<u8>>>, mpsc::Receiver<Vec<u8>>) {
        let (sender, output) = mpsc::channel();
        let (error_sender, errors) = mpsc::channel();
        if let Some(mut stdin) = child.stdin.take() {
            // A child may exit without reading its prompt; its exit code tells whether it failed.
            thread::spawn(move || stdin.write_all(prompt.as_bytes()));
        }
        if let Some(mut stderr) = child.stderr.take() {
            thread::spawn(move || {
                let mut bytes = Vec::new();
                let _ = (&mut stderr).take(MAX_ERROR_BYTES).read_to_end(&mut bytes);
                let _ = io::copy(&mut stderr, &mut io::sink());
                let _ = error_sender.send(bytes);
            });
        }
        if let Some(stdout) = child.stdout.take() {
            thread::spawn(move || {
                let mut bytes = Vec::new();
                let result = stdout
                    .take(MAX_ARTIFACT_BYTES as u64 + 1)
                    .read_to_end(&mut bytes);
                let _ = sender.send(result.map(|_| bytes));
            });
        }
        (output, errors)
    }
}

/// Always fails: a child is never run without the sandbox.
#[cfg(not(target_os = "linux"))]
pub fn execute(_: &Spawn, _: Duration, _: &CancelToken) -> Result<String, ProviderError> {
    Err(ProviderError::Failed("sandbox unavailable".into()))
}

/// Always fails, like `execute`.
#[cfg(not(target_os = "linux"))]
pub fn inspect(_: &Spawn, _: Duration, _: &CancelToken) -> Result<Finished, ProviderError> {
    Err(ProviderError::Failed("sandbox unavailable".into()))
}

/// Does nothing: no child is ever started here, so the default signal action is enough.
#[cfg(not(target_os = "linux"))]
pub fn install_interrupt_handler() {}

#[cfg(not(target_os = "linux"))]
pub fn interrupted() -> bool {
    false
}
