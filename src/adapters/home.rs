//! A CLI's private home: locked while in use and emptied except for the login.
//!
//! A CLI can write to its home, so without this a hijacked one could pass text or instructions
//! to later jobs, phases and projects. The login file can still carry them.
//!
//! The lock ends with this program, but a process that the CLI started may not. The lock file
//! therefore names the CLI's process group, which the sandbox does not let its members leave,
//! and the home stays locked while that group exists.

#[cfg(target_os = "linux")]
use super::tree::{empty, find_database, group_exists, touch};
use std::{
    fs::{self, File, TryLockError},
    io::{self, Read, Seek, Write},
    path::{Component, Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

const PROGRAM: &str = "open-colloquium";
const POLL: Duration = Duration::from_millis(20);
/// Recorded while a home is emptied after its CLI is gone. No group has this number.
const NO_GROUP: i32 = 0;
/// How long killed processes may take to disappear.
const EXIT_PATIENCE: Duration = Duration::from_secs(2);

/// The name of the only file to leave in a directory that is emptied.
pub type Keep<'a> = Option<&'a str>;

/// `$config/open-colloquium/<agent>`.
pub fn in_config(config: &Path, agent: &str) -> PathBuf {
    config.join(PROGRAM).join(agent)
}

fn lock_name(agent: &str) -> String {
    format!("{agent}.lock")
}

/// Exclusive use of one private home. Emptied when entered and again when dropped.
pub struct PrivateHome {
    path: PathBuf,
    login_file: &'static str,
    lock: Arc<File>,
}

impl PrivateHome {
    /// Deletes everything in `path` except `login_file`. To protect other directories, `path` must
    /// be `.../open-colloquium/<agent>` without links in those two parts. While another process
    /// uses the home, this waits for as long as `keep_waiting` says so.
    pub fn enter(
        path: &Path,
        agent: &str,
        login_file: &'static str,
        keep_waiting: impl Fn() -> bool,
    ) -> Result<Self, String> {
        let shown = path.display();
        let parent = program_directory(path, agent)
            .ok_or_else(|| format!("{shown} is not a private home of this program"))?;
        check_directory(parent)?;
        // Next to the home, where the CLI cannot replace or read it.
        let lock = crate::store::private_file()
            .read(true)
            .open(parent.join(lock_name(agent)))
            .map_err(|_| format!("the private home {shown} cannot be locked"))?;
        let in_use = || format!("the private home {shown} is in use");
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if keep_waiting() => thread::sleep(POLL),
                Err(TryLockError::WouldBlock) => return Err(in_use()),
                Err(_) => return Err(format!("the private home {shown} cannot be locked")),
            }
        }
        // Without a record, no CLI has been here since the home was last emptied.
        let used = recorded_group(&lock).is_some();
        while let Some(group) = recorded_group(&lock) {
            if !group_exists(group) {
                break;
            }
            if !keep_waiting() {
                return Err(format!("{} by process group {group}", in_use()));
            }
            thread::sleep(POLL);
        }
        check_directory(path)?;
        if !used {
            let database = find_database(path)
                .map_err(|_| format!("the private home {shown} could not be checked"))?;
            if let Some(database) = database {
                return Err(format!(
                    "the private home {shown} holds a SQLite database, {}, which would be \
                     deleted. Move it to another directory, or delete it if a CLI created it",
                    database.display()
                ));
            }
        }
        let home = Self {
            path: path.to_path_buf(),
            login_file,
            lock: Arc::new(lock),
        };
        home.clean()
            .map_err(|_| format!("the private home {shown} could not be emptied"))?;
        Ok(home)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Where a child that uses this home must record its process group before it starts.
    pub fn group_file(&self) -> Arc<File> {
        self.lock.clone()
    }

    /// Makes all private homes look as if they were used just now. A child can see the times of
    /// files that it cannot read, which would tell it when each other agent worked last.
    pub fn hide_last_uses(&self, logins: impl Iterator<Item = (&'static str, &'static str)>) {
        for (agent, login_file) in logins {
            let home = self.path.with_file_name(agent);
            let lock = home.with_file_name(lock_name(agent));
            for path in [lock, home.join(login_file), home] {
                // An agent that was never set up has none of these.
                let _ = touch(&path);
            }
        }
    }

    /// Empties the home once the last child's process group is gone.
    pub fn clean(&self) -> io::Result<()> {
        let started = Instant::now();
        while recorded_group(&self.lock).is_some_and(group_exists) {
            if started.elapsed() >= EXIT_PATIENCE {
                return Err(io::ErrorKind::ResourceBusy.into());
            }
            thread::sleep(POLL);
        }
        if recorded_group(&self.lock).is_some() {
            // An unrelated process that gets the old number later must not block the home, but
            // the record must say until the end that a CLI left files here.
            let mut lock = &*self.lock;
            lock.rewind()?;
            lock.write_all(&NO_GROUP.to_ne_bytes())?;
        }
        empty(&self.path, Some(self.login_file))?;
        self.lock.set_len(0)
    }
}

impl Drop for PrivateHome {
    fn drop(&mut self) {
        // A failure is not lost: the next use cleans again and refuses the home if it cannot.
        let _ = self.clean();
        let _ = self.lock.unlock();
    }
}

fn recorded_group(mut lock: &File) -> Option<i32> {
    let mut bytes = [0; 4];
    lock.rewind().ok()?;
    lock.read_exact(&mut bytes).ok()?;
    Some(i32::from_ne_bytes(bytes))
}

fn program_directory<'a>(path: &'a Path, agent: &str) -> Option<&'a Path> {
    let parent = path.parent()?;
    let plain = !path.components().any(|part| part == Component::ParentDir);
    (path.is_absolute() && plain && path.file_name()? == agent && parent.file_name()? == PROGRAM)
        .then_some(parent)
}

fn check_directory(path: &Path) -> Result<(), String> {
    let shown = path.display();
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_symlink() => {
            Err(format!("the private home {shown} is a symbolic link"))
        }
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(format!("the private home {shown} is not a directory")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Err(format!("the private home {shown} is missing"))
        }
        Err(_) => Err(format!("the private home {shown} cannot be checked")),
    }
}

/// No child ever runs here, so there is nothing to clean.
#[cfg(not(target_os = "linux"))]
fn empty(_: &Path, _: Keep) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(target_os = "linux"))]
fn find_database(_: &Path) -> io::Result<Option<PathBuf>> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(target_os = "linux"))]
fn touch(_: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(not(target_os = "linux"))]
fn group_exists(_: i32) -> bool {
    false
}
