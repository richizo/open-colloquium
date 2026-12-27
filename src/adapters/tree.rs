//! Deletion of directories that a child wrote, while something may still be changing them.
//!
//! Every step works on an open directory and a plain name in it, so replacing a directory with a
//! link cannot redirect it: a link is only ever removed itself.

use super::home::Keep;
use std::{
    ffi::{CStr, CString, OsStr},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// A tree that takes longer is refused, so a hostile one cannot stop the program for good.
const PATIENCE: Duration = Duration::from_secs(60);
const SQLITE_HEADER: &[u8] = b"SQLite format 3\0";
const DIRECTORY: libc::c_int = libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    match result {
        -1 => Err(io::Error::last_os_error()),
        value => Ok(value),
    }
}

fn open_at(dir: &File, name: &CStr, flags: libc::c_int) -> io::Result<File> {
    // SAFETY: the descriptor is open and the name is a C string. The result is owned only here.
    unsafe {
        let descriptor = check(libc::openat(dir.as_raw_fd(), name.as_ptr(), flags))?;
        Ok(File::from_raw_fd(descriptor))
    }
}

fn unlink_at(dir: &File, name: &CStr, flags: libc::c_int) -> io::Result<()> {
    // SAFETY: as in `open_at`.
    check(unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) }).map(drop)
}

fn move_up(from: &File, name: &CStr, to: &File) -> io::Result<()> {
    let new = c_name(Uuid::new_v4().to_string().as_ref())?;
    // SAFETY: as in `open_at`, for both directories.
    let result = unsafe {
        libc::renameat(
            from.as_raw_fd(),
            name.as_ptr(),
            to.as_raw_fd(),
            new.as_ptr(),
        )
    };
    check(result).map(drop)
}

fn c_name(name: &OsStr) -> io::Result<CString> {
    Ok(CString::new(name.as_bytes())?)
}

/// This process's own link to an open file. It leads to that file, whatever its path is now.
fn by_descriptor(file: &File) -> PathBuf {
    format!("/proc/self/fd/{}", file.as_raw_fd()).into()
}

/// Opens a directory after giving it mode 0700. With `device`, one on another device is refused.
fn open_directory(parent: &File, name: &CStr, device: Option<u64>) -> io::Result<File> {
    // O_PATH needs no permission on the directory itself, which may have mode 0.
    let handle = open_at(parent, name, DIRECTORY | libc::O_PATH)?;
    let metadata = handle.metadata()?;
    if device.is_some_and(|device| device != metadata.dev()) {
        return Err(io::ErrorKind::CrossesDevices.into());
    }
    if metadata.mode() & 0o7777 != 0o700 {
        // fchmod does not accept an O_PATH descriptor.
        fs::set_permissions(by_descriptor(&handle), fs::Permissions::from_mode(0o700))?;
    }
    open_at(&handle, c".", DIRECTORY)
}

fn open_with_parent(path: &Path) -> io::Result<(File, CString, File)> {
    let invalid = || io::Error::from(io::ErrorKind::InvalidInput);
    let parent = path.parent().ok_or_else(invalid)?;
    let name = c_name(path.file_name().ok_or_else(invalid)?)?;
    let parent = OpenOptions::new()
        .read(true)
        .custom_flags(DIRECTORY | libc::O_PATH)
        .open(parent)?;
    let directory = open_directory(&parent, &name, None)?;
    Ok((parent, name, directory))
}

/// Deletes what is in `path`, except a regular file with the name in `keep`, and gives `path`
/// mode 0700. Neither `path` nor its parent may be a link.
pub fn empty(path: &Path, keep: Keep) -> io::Result<()> {
    let (_, _, root) = open_with_parent(path)?;
    empty_directory(&root, keep)
}

pub fn remove_tree(path: &Path) -> io::Result<()> {
    let (parent, name, root) = open_with_parent(path)?;
    empty_directory(&root, None)?;
    unlink_at(&parent, &name, libc::AT_REMOVEDIR)
}

/// Works in passes, each moving nested directories one level up. Recursion would let a deep tree
/// overflow the stack.
fn empty_directory(root: &File, keep: Keep) -> io::Result<()> {
    let device = root.metadata()?.dev();
    let started = Instant::now();
    let in_time = || match started.elapsed() < PATIENCE {
        true => Ok(()),
        false => Err(io::Error::from(io::ErrorKind::TimedOut)),
    };
    let mut again = true;
    while again {
        again = false;
        for entry in fs::read_dir(by_descriptor(root))? {
            in_time()?;
            let name = entry?.file_name();
            let is_kept = keep.is_some_and(|keep| name == keep);
            let name = c_name(&name)?;
            if is_kept && is_regular_file(root, &name)? {
                continue;
            }
            if !is_directory_left(root, &name)? {
                continue;
            }
            let dir = open_directory(root, &name, Some(device))?;
            for entry in fs::read_dir(by_descriptor(&dir))? {
                in_time()?;
                let nested = c_name(&entry?.file_name())?;
                if is_directory_left(&dir, &nested)? {
                    // Moving a directory needs write permission on it, which this restores.
                    open_directory(&dir, &nested, Some(device))?;
                    move_up(&dir, &nested, root)?;
                    again = true;
                }
            }
            unlink_at(root, &name, libc::AT_REMOVEDIR)?;
        }
    }
    Ok(())
}

fn is_regular_file(dir: &File, name: &CStr) -> io::Result<bool> {
    let flags = libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    Ok(open_at(dir, name, flags)?.metadata()?.is_file())
}

/// Removes the entry unless it is a directory. Removing first leaves no time for a swap.
fn is_directory_left(dir: &File, name: &CStr) -> io::Result<bool> {
    match unlink_at(dir, name, 0) {
        Ok(()) => Ok(false),
        Err(error) if error.raw_os_error() == Some(libc::EISDIR) => Ok(true),
        Err(error) => Err(error),
    }
}

/// The first SQLite database in `path`, recognized by its header. Fails if anything cannot be
/// checked. For use while no child can change the tree.
pub fn find_database(path: &Path) -> io::Result<Option<PathBuf>> {
    // Also makes a directory with mode 0 readable.
    open_with_parent(path)?;
    let started = Instant::now();
    let mut directories = vec![path.to_path_buf()];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory)? {
            if started.elapsed() >= PATIENCE {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                directories.push(entry.path());
            } else if kind.is_file() && is_database(&entry.path())? {
                return Ok(Some(entry.path()));
            }
        }
    }
    Ok(None)
}

fn is_database(path: &Path) -> io::Result<bool> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let mut header = Vec::new();
    file.take(SQLITE_HEADER.len() as u64)
        .read_to_end(&mut header)?;
    Ok(header == SQLITE_HEADER)
}

/// Sets all times of `path` to now, without following a link.
pub fn touch(path: &Path) -> io::Result<()> {
    let path = c_name(path.as_os_str())?;
    let flags = libc::AT_SYMLINK_NOFOLLOW;
    // SAFETY: the path is a C string, and null means the current time.
    check(unsafe { libc::utimensat(libc::AT_FDCWD, path.as_ptr(), std::ptr::null(), flags) })
        .map(drop)
}

/// Whether a process of the group still exists. One that belongs to another user is not a child
/// of this program, but a later process with the same number.
pub fn group_exists(group: i32) -> bool {
    // SAFETY: signal 0 only checks. The group is a real one: 0 and 1 have other meanings.
    group > 1 && unsafe { libc::kill(-group, 0) } == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::temp_dir;
    use std::thread;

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

    /// Swaps two entries without a moment in which one is missing.
    fn exchange(a: &std::ffi::CStr, b: &std::ffi::CStr) {
        let at = libc::AT_FDCWD;
        // SAFETY: both paths are valid C strings.
        unsafe {
            let flags = libc::RENAME_EXCHANGE;
            libc::syscall(libc::SYS_renameat2, at, a.as_ptr(), at, b.as_ptr(), flags);
        }
    }

    #[test]
    fn directory_swapped_for_a_link_is_not_followed() {
        use std::{
            ffi::CString,
            os::unix::{ffi::OsStrExt, fs::symlink},
            sync::atomic::{AtomicBool, Ordering},
        };
        let base = temp_dir();
        let outside = base.join("outside");
        fs::create_dir_all(outside.join("sub")).unwrap();
        for round in 0..300 {
            for victim in ["a", "b", "sub/c"] {
                fs::write(outside.join(victim), "x").unwrap();
            }
            let root = base.join("root");
            // The links wait outside: inside, cleaning would mostly delete them before the swap.
            let mut pairs = Vec::new();
            for (dir, link) in [("real", "link-1"), ("nested/real", "link-2")] {
                let (dir, link) = (root.join(dir), base.join(link));
                fs::create_dir_all(dir.join("sub")).unwrap();
                fs::write(dir.join("a"), "x").unwrap();
                symlink(&outside, &link).unwrap();
                let path = |path: &Path| CString::new(path.as_os_str().as_bytes()).unwrap();
                pairs.push((path(&dir), path(&link)));
            }
            let (started, done) = (AtomicBool::new(false), AtomicBool::new(false));
            thread::scope(|scope| {
                scope.spawn(|| {
                    while !done.load(Ordering::Relaxed) {
                        pairs.iter().for_each(|(a, b)| exchange(a, b));
                        started.store(true, Ordering::Relaxed);
                    }
                });
                while !started.load(Ordering::Relaxed) {
                    thread::yield_now();
                }
                let _ = empty(&root, None);
                done.store(true, Ordering::Relaxed);
            });
            for victim in ["a", "b", "sub/c"] {
                assert!(outside.join(victim).exists(), "{victim} in round {round}");
            }
            // Either end of a swap may hold the link now.
            for path in [root, base.join("link-1"), base.join("link-2")] {
                let _ = fs::remove_file(&path).or_else(|_| fs::remove_dir_all(&path));
            }
        }
        fs::remove_dir_all(base).unwrap();
    }

    /// The swap above rarely hits the moment before a directory is opened, so this checks it.
    #[test]
    fn links_are_not_opened_as_directories() {
        let base = temp_dir();
        let outside = base.join("outside/dir");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("kept"), "x").unwrap();
        std::os::unix::fs::symlink(base.join("outside"), base.join("link")).unwrap();
        let parent = File::open(&base).unwrap();
        let error = open_directory(&parent, c"link", None).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ENOTDIR));
        for path in [base.join("link"), base.join("link/dir")] {
            assert!(empty(&path, None).is_err());
            assert!(remove_tree(&path).is_err());
        }
        assert!(outside.join("kept").exists());
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn other_devices_are_not_entered() {
        let base = temp_dir();
        fs::create_dir_all(base.join("dir")).unwrap();
        let parent = File::open(&base).unwrap();
        let device = parent.metadata().unwrap().dev();
        assert!(open_directory(&parent, c"dir", Some(device)).is_ok());
        let error = open_directory(&parent, c"dir", Some(device + 1)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::CrossesDevices);
        fs::remove_dir_all(base).unwrap();
    }
}
