//! Confinement of a child process. There is no unconfined fallback.
//!
//! Landlock limits which files the child can open, create, change or remove. A seccomp filter
//! keeps it from Unix sockets, named or abstract, so it cannot ask a local daemon such as D-Bus,
//! systemd or Docker to act for it. Inherited descriptors are closed, except the standard ones.
//!
//! What stays open:
//! - the network, including services that listen on localhost
//! - signals to other processes of the same user
//! - metadata: the child can test whether a path exists, and read or change the mode, owner,
//!   times and extended attributes of any file as far as the user's own permissions allow

use std::path::PathBuf;

/// Paths a child may use, each including everything beneath it. Anything not listed is denied.
#[derive(Clone)]
pub struct Sandbox {
    /// Readable and executable.
    pub read: Vec<PathBuf>,
    /// Readable, executable and writable.
    pub write: Vec<PathBuf>,
}

#[cfg(target_os = "linux")]
pub use linux::{confine, supported};

#[cfg(target_os = "linux")]
mod linux {
    use super::{super::seccomp::Filter, Sandbox};
    use anyhow::{Context, Result};
    use landlock::{
        Access, AccessFs, CompatLevel, Compatible, PathBeneath, PathFd, Ruleset, RulesetAttr,
        RulesetCreated, RulesetCreatedAttr, RulesetStatus, ABI,
    };
    use std::{
        io,
        os::unix::process::CommandExt,
        path::Path,
        process::{self, Command},
    };

    // V3 is the first version that covers truncation, so older kernels are refused.
    const REQUIRED_ABI: ABI = ABI::V3;

    fn ruleset() -> Result<RulesetCreated> {
        Ruleset::default()
            .set_compatibility(CompatLevel::HardRequirement)
            .handle_access(AccessFs::from_all(REQUIRED_ABI))
            .and_then(Ruleset::create)
            .context("This kernel cannot enforce the Landlock sandbox")
    }

    /// Checks that the kernel can enforce the whole sandbox.
    pub fn supported() -> Result<()> {
        ruleset()?;
        Filter::new()?;
        Ok(())
    }

    fn allow(ruleset: RulesetCreated, path: &Path, write: bool) -> Result<RulesetCreated> {
        let mut access = AccessFs::from_read(REQUIRED_ABI);
        if write {
            access |= AccessFs::from_write(REQUIRED_ABI);
        }
        let context = || format!("Cannot allow {} in the sandbox", path.display());
        if !path.metadata().with_context(context)?.is_dir() {
            access &= AccessFs::from_file(REQUIRED_ABI);
        }
        let parent = PathFd::new(path).with_context(context)?;
        ruleset
            .add_rule(PathBeneath::new(parent, access))
            .with_context(context)
    }

    /// Restricts `command` to `sandbox` and ties its life to the thread that spawns it: that
    /// thread must stay alive until the child is reaped.
    pub fn confine(command: &mut Command, sandbox: &Sandbox) -> Result<()> {
        let filter = Filter::new()?;
        let mut ruleset = ruleset()?;
        for path in &sandbox.read {
            ruleset = allow(ruleset, path, false)?;
        }
        for path in &sandbox.write {
            ruleset = allow(ruleset, path, true)?;
        }
        let mut ruleset = Some(ruleset);
        let parent = process::id();
        // SAFETY: the hook runs between fork and exec, where other threads may have held the
        // allocator lock. It only makes system calls and builds errors that do not allocate.
        unsafe {
            command.pre_exec(move || {
                die_with(parent)?;
                close_inherited_on_exec()?;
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
