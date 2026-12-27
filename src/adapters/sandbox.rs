//! Confinement of a child process. There is no unconfined fallback.
//!
//! Landlock limits which files the child can open, create, change, remove or execute, and which
//! TCP port it can connect to. A seccomp filter denies all other sockets except connected local
//! stream pairs, and access to other processes, shared kernel objects, namespaces and file
//! metadata by path. Inherited descriptors are closed, except the standard ones. New files are
//! private to the owner.
//!
//! What stays open:
//! - every address that listens on the allowed port, not only the local proxy
//! - running other code: a listed interpreter or dynamic loader runs any file the child can read,
//!   and an anonymous memory file can be executed. That code is confined in the same way.
//! - reading metadata of any path the user can reach: whether it exists, its size, mode, owner,
//!   times and extended attributes. Watching a directory also reveals the names of files that
//!   change in it.
//! - changing the mode and times of any file that the child can open, even if it is only listed
//!   as readable, as far as the user's own permissions allow. It can also take locks and leases
//!   on such a file, which can delay other programs that use it.
//! - learning which processes exist, and their priority and scheduling
//! - processor time, memory, disk space and the number of processes, which have no limit here
//! - outliving a coordinator that is killed before it can kill the group: only the first process
//!   gets a signal then, and it can turn that off
//! - crash dumps: they are off by default, but hostile code can lower its core size limit to 0,
//!   and then a system crash handler that reads from a pipe receives its memory. The same happens
//!   if the coordinator was started with a hard limit of 0.
//!
//! A side effect for honest programs: only the first process and the whole group can be signalled,
//! so a child cannot stop its own subprocesses one by one.

use std::path::PathBuf;

/// Paths a child may use, each including everything beneath it. Anything not listed is denied.
#[derive(Clone)]
pub struct Sandbox {
    /// Readable. Not executable.
    pub read: Vec<PathBuf>,
    /// Readable and writable. Not executable, and it must not overlap with `execute`.
    pub write: Vec<PathBuf>,
    /// Readable and executable. A dynamically linked program also needs its loader here, for
    /// example `/lib64/ld-linux-x86-64.so.2`; its libraries need only `read`. A script needs its
    /// interpreter.
    pub execute: Vec<PathBuf>,
    /// The only TCP port that the child may connect to, at any address.
    pub port: Option<u16>,
}

#[cfg(target_os = "linux")]
pub use linux::{confine, supported};

#[cfg(target_os = "linux")]
mod linux {
    use super::{super::seccomp::Filter, Sandbox};
    use anyhow::{ensure, Context, Result};
    use landlock::{
        Access, AccessFs, AccessNet, BitFlags, CompatLevel, Compatible, NetPort, PathBeneath,
        PathFd, Ruleset, RulesetAttr, RulesetCreated, RulesetCreatedAttr, RulesetStatus, ABI,
    };
    use std::{
        io,
        os::unix::process::CommandExt,
        path::{Path, PathBuf},
        process::{self, Command},
    };

    // V4 is the first version that covers TCP, so older kernels are refused.
    const REQUIRED_ABI: ABI = ABI::V4;

    fn ruleset() -> Result<RulesetCreated> {
        Ruleset::default()
            .set_compatibility(CompatLevel::HardRequirement)
            .handle_access(AccessFs::from_all(REQUIRED_ABI))
            .and_then(|ruleset| ruleset.handle_access(AccessNet::from_all(REQUIRED_ABI)))
            .and_then(Ruleset::create)
            .context("This kernel cannot enforce the Landlock sandbox")
    }

    /// Checks that the kernel can enforce the whole sandbox.
    pub fn supported() -> Result<()> {
        ruleset()?;
        Filter::new()?;
        Ok(())
    }

    fn allow(
        ruleset: RulesetCreated,
        path: &Path,
        mut access: BitFlags<AccessFs>,
    ) -> Result<RulesetCreated> {
        let context = || format!("Cannot allow {} in the sandbox", path.display());
        if !path.metadata().with_context(context)?.is_dir() {
            access &= AccessFs::from_file(REQUIRED_ABI);
        }
        let parent = PathFd::new(path).with_context(context)?;
        ruleset
            .add_rule(PathBeneath::new(parent, access))
            .with_context(context)
    }

    /// Landlock adds up the rights of nested rules, so a writable path inside an executable one
    /// would let the child run what it wrote.
    fn check_overlap(sandbox: &Sandbox) -> Result<()> {
        let resolve = |paths: &[PathBuf]| -> Result<Vec<PathBuf>> {
            let resolve = |path: &PathBuf| {
                path.canonicalize()
                    .with_context(|| format!("Cannot allow {} in the sandbox", path.display()))
            };
            paths.iter().map(resolve).collect()
        };
        let writable = resolve(&sandbox.write)?;
        for execute in resolve(&sandbox.execute)? {
            for write in &writable {
                ensure!(
                    !write.starts_with(&execute) && !execute.starts_with(write),
                    "{} would be both writable and executable in the sandbox",
                    write.display()
                );
            }
        }
        Ok(())
    }

    /// Restricts `command` to `sandbox` and ties its life to the thread that spawns it: that
    /// thread must stay alive until the child is reaped. The command must start its own process
    /// group, because the child may signal its whole group.
    pub fn confine(command: &mut Command, sandbox: &Sandbox) -> Result<()> {
        check_overlap(sandbox)?;
        let mut filter = Filter::new()?;
        let mut ruleset = ruleset()?;
        let execute = AccessFs::from_read(REQUIRED_ABI);
        let read = execute & !AccessFs::Execute;
        let write = read | AccessFs::from_write(REQUIRED_ABI);
        for (paths, access) in [
            (&sandbox.read, read),
            (&sandbox.write, write),
            (&sandbox.execute, execute),
        ] {
            for path in paths {
                ruleset = allow(ruleset, path, access)?;
            }
        }
        if let Some(port) = sandbox.port {
            ruleset = ruleset
                .add_rule(NetPort::new(port, AccessNet::ConnectTcp))
                .with_context(|| format!("Cannot allow port {port} in the sandbox"))?;
        }
        let mut ruleset = Some(ruleset);
        let parent = process::id();
        // SAFETY: the hook runs between fork and exec, where other threads may have held the
        // allocator lock. It only makes system calls and builds errors that do not allocate.
        unsafe {
            command.pre_exec(move || {
                die_with(parent)?;
                close_inherited_on_exec()?;
                require_own_group()?;
                libc::umask(0o077);
                limit_core_dumps()?;
                let denied = || io::Error::from_raw_os_error(libc::EPERM);
                let status = ruleset
                    .take()
                    .ok_or_else(denied)?
                    .restrict_self()
                    .map_err(|_| denied())?;
                if status.ruleset != RulesetStatus::FullyEnforced || !status.no_new_privs {
                    return Err(denied());
                }
                filter.install()
            });
        }
        Ok(())
    }

    fn die_with(parent: u32) -> io::Result<()> {
        // SAFETY: plain system calls without pointers.
        unsafe {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) != 0 {
                return Err(io::Error::last_os_error());
            }
            // The parent may have died before the signal was armed.
            if libc::getppid() as u32 != parent {
                return Err(io::Error::from_raw_os_error(libc::ESRCH));
            }
        }
        Ok(())
    }

    /// A limit of 1 is the value for which the kernel skips a crash handler that reads dumps from
    /// a pipe. With 0 it would still start one, which would receive the child's memory.
    fn limit_core_dumps() -> io::Result<()> {
        // SAFETY: both calls get a valid rlimit.
        unsafe {
            let mut limit: libc::rlimit = std::mem::zeroed();
            if libc::getrlimit(libc::RLIMIT_CORE, &mut limit) != 0 {
                return Err(io::Error::last_os_error());
            }
            // A hard limit of 0 cannot be raised without privileges.
            limit.rlim_max = limit.rlim_max.min(1);
            limit.rlim_cur = limit.rlim_max;
            if libc::setrlimit(libc::RLIMIT_CORE, &limit) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    fn require_own_group() -> io::Result<()> {
        // SAFETY: plain system calls without pointers.
        if unsafe { libc::getpgrp() != libc::getpid() } {
            return Err(io::Error::from_raw_os_error(libc::EPERM));
        }
        Ok(())
    }

    /// Landlock does not restrict descriptors that are already open, and the owner's shell may
    /// have leaked some. Closing only on exec keeps the pipe that reports hook errors.
    fn close_inherited_on_exec() -> io::Result<()> {
        // SAFETY: plain system call without pointers.
        let result = unsafe {
            libc::syscall(
                libc::SYS_close_range,
                3 as libc::c_uint,
                libc::c_uint::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
pub fn supported() -> anyhow::Result<()> {
    anyhow::bail!("The sandbox needs Linux with Landlock")
}

#[cfg(not(target_os = "linux"))]
pub fn confine(_: &mut std::process::Command, _: &Sandbox) -> anyhow::Result<()> {
    supported()
}
