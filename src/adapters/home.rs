//! A CLI's private home: locked while in use and emptied except for the login.
//!
//! A CLI can write to its home, so without this a hijacked one could pass text or instructions
//! to later jobs, phases and projects. The login file can still carry them.

use std::{
    fs::{self, File, TryLockError},
    io,
    path::{Component, Path, PathBuf},
    thread,
    time::Duration,
};
use uuid::Uuid;

const PROGRAM: &str = "open-colloquium";
const POLL: Duration = Duration::from_millis(20);

/// `$config/open-colloquium/<agent>`.
pub fn in_config(config: &Path, agent: &str) -> PathBuf {
    config.join(PROGRAM).join(agent)
}

/// Exclusive use of one private home. Emptied when entered and again when dropped.
pub struct PrivateHome {
    path: PathBuf,
    login_file: &'static str,
    lock: File,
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
        // Next to the home, where the CLI cannot replace it.
        let lock = crate::store::private_file()
            .open(parent.join(format!("{agent}.lock")))
            .map_err(|_| format!("the private home {shown} cannot be locked"))?;
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if keep_waiting() => thread::sleep(POLL),
                Err(TryLockError::WouldBlock) => {
                    return Err(format!("the private home {shown} is in use"));
                }
                Err(_) => return Err(format!("the private home {shown} cannot be locked")),
            }
        }
        check_directory(path)?;
        // A child can change the mode of its own home.
        #[cfg(unix)]
        if fs::metadata(path)
            .map(|metadata| std::os::unix::fs::MetadataExt::mode(&metadata) & 0o777)
            .ok()
            != Some(0o700)
        {
            return Err(format!("the private home {shown} must have mode 0700"));
        }
        let home = Self {
            path: path.to_path_buf(),
            login_file,
            lock,
        };
        home.clean()
            .map_err(|_| format!("the private home {shown} could not be emptied"))?;
        Ok(home)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn clean(&self) -> io::Result<()> {
        empty(&self.path, Some(self.login_file))
    }
}

impl Drop for PrivateHome {
    fn drop(&mut self) {
        // A failure is not lost: the next use cleans again and refuses the home if it cannot.
        let _ = self.clean();
        let _ = self.lock.unlock();
    }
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

/// Removes a directory that a child wrote. No process may still be writing to it.
pub fn remove_tree(path: &Path) -> io::Result<()> {
    empty(path, None)?;
    fs::remove_dir(path)
}

/// Deletes what is in `root` without following links, except a regular file named `keep`.
///
/// Nested directories are moved up to `root` first. `remove_dir_all` recurses, so a child could
/// overflow the stack with a deep tree, and it fails on directories that cannot be listed.
fn empty(root: &Path, keep: Option<&str>) -> io::Result<()> {
    let mut nested = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            nested.push(entry.path());
        } else if !kind.is_file() || keep.is_none_or(|name| entry.file_name() != name) {
            fs::remove_file(entry.path())?;
        }
    }
    while let Some(dir) = nested.pop() {
        make_accessible(&dir)?;
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                make_accessible(&entry.path())?;
                let moved = root.join(Uuid::new_v4().to_string());
                fs::rename(entry.path(), &moved)?;
                nested.push(moved);
            } else {
                fs::remove_file(entry.path())?;
            }
        }
        fs::remove_dir(dir)?;
    }
    Ok(())
}

fn make_accessible(_dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    fs::set_permissions(_dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::temp_dir;

    #[test]
    fn deep_tree_is_removed() {
        let root = temp_dir();
        fs::create_dir_all(root.join("tree")).unwrap();
        for _ in 0..20_000 {
            fs::create_dir(root.join("outer")).unwrap();
            fs::rename(root.join("tree"), root.join("outer/tree")).unwrap();
            fs::rename(root.join("outer"), root.join("tree")).unwrap();
        }
        remove_tree(&root).unwrap();
        assert!(!root.exists());
    }
}
