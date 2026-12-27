//! Draft and review files, verified by their hash.
//!
//! A confined agent cannot read these files, but it can ask when any path changed. It knows the
//! text that it reviews, so a name derived from the text alone would tell it when that text was
//! stored, and with that who wrote it. The names therefore also depend on a secret.

use crate::protocol::ArtifactRef;
use crate::store::{create_private_dir, private_file};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, ErrorKind, Read, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub const MAX_ARTIFACT_BYTES: usize = 1_048_576;

pub struct ArtifactStore {
    root: PathBuf,
    secret: Option<String>,
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn hash_of(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn is_hash(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

fn read_bounded(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_ARTIFACT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

impl ArtifactStore {
    /// `secret` must be the same for all uses of the same files. Without one, new files are
    /// named after their hash, as in earlier versions.
    pub fn new(root: PathBuf, secret: Option<String>) -> Self {
        Self { root, secret }
    }

    fn file_name(&self, hash: &str) -> String {
        match &self.secret {
            Some(secret) => hash_of(format!("{secret}:{hash}").as_bytes()) + ".artifact",
            None => hash.to_owned(),
        }
    }

    /// Renames files that an earlier version named after their hash. Fails if any is left.
    pub fn hide_names(&self, project: &str) -> Result<()> {
        let directory = self.directory(project)?;
        let entries = match fs::read_dir(&directory) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            entries => entries?,
        };
        let mut outcome = Ok(());
        for entry in entries {
            let entry = entry?;
            let Some(hash) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if is_hash(&hash) {
                if let Err(error) = self.hide_name(&directory, &hash) {
                    outcome = Err(error);
                }
            }
        }
        outcome
    }

    fn hide_name(&self, directory: &Path, hash: &str) -> Result<()> {
        let old = directory.join(hash);
        let shown = old.display();
        ensure!(
            self.secret.is_some(),
            "Agents could date {shown} by its name, and the database cannot be changed to hide it"
        );
        let new = directory.join(self.file_name(hash));
        // It must not replace a valid file.
        ensure!(
            !new.exists() || read_bounded(&old).is_ok_and(|bytes| hash_of(&bytes) == hash),
            "{shown} was changed and a valid copy exists; move it to another directory"
        );
        match fs::rename(&old, new) {
            // Another process was faster.
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            result => result.with_context(|| {
                format!("Agents could date {shown} by its name, and it cannot be renamed")
            }),
        }
    }

    /// Finds an artifact by its content. Its name depends on another secret if the database was
    /// replaced by a copy from before the secret was created.
    fn search(directory: &Path, artifact: &ArtifactRef) -> Option<Vec<u8>> {
        let entries = fs::read_dir(directory).ok()?;
        entries.filter_map(Result::ok).find_map(|entry| {
            let metadata = entry.metadata().ok()?;
            if !metadata.is_file() || metadata.len() != artifact.size {
                return None;
            }
            let bytes = read_bounded(&entry.path()).ok()?;
            (hash_of(&bytes) == artifact.hash).then_some(bytes)
        })
    }

    // The project ID becomes a path component, so only canonical UUIDs are accepted.
    fn directory(&self, project: &str) -> Result<PathBuf> {
        ensure!(
            Uuid::parse_str(project).is_ok_and(|id| id.to_string() == project),
            "Unknown project"
        );
        Ok(self.root.join(project))
    }

    pub fn put(&self, project: &str, body: &str) -> Result<ArtifactRef> {
        let directory = self.directory(project)?;
        ensure!(
            body.len() <= MAX_ARTIFACT_BYTES,
            "Artifact is larger than {MAX_ARTIFACT_BYTES} bytes"
        );
        create_private_dir(&directory)?;
        let hash = hash_of(body.as_bytes());
        let temporary = directory.join(format!(".{}.tmp", Uuid::new_v4()));
        let mut file = private_file().open(&temporary)?;
        file.write_all(body.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temporary, directory.join(self.file_name(&hash)))?;
        #[cfg(unix)]
        fs::File::open(&directory)?.sync_all()?;
        Ok(ArtifactRef {
            hash,
            size: body.len() as u64,
        })
    }

    pub fn get(&self, project: &str, artifact: &ArtifactRef) -> Result<String> {
        let directory = self.directory(project)?;
        ensure!(is_hash(&artifact.hash), "Invalid artifact hash");
        let missing = || format!("Missing artifact {}", artifact.hash);
        let bytes = match read_bounded(&directory.join(self.file_name(&artifact.hash))) {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                Self::search(&directory, artifact).with_context(missing)?
            }
            bytes => bytes.with_context(missing)?,
        };
        ensure!(
            hash_of(&bytes) == artifact.hash,
            "Artifact {} does not match its hash",
            artifact.hash
        );
        Ok(String::from_utf8(bytes)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::temp_dir;
    use std::fs;
    use uuid::Uuid;

    #[test]
    fn hash_is_lowercase_hex_sha256() {
        assert_eq!(
            hash_of(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    fn store() -> (ArtifactStore, PathBuf, String) {
        let root = temp_dir();
        (
            ArtifactStore::new(root.clone(), Some("secret".into())),
            root,
            Uuid::new_v4().to_string(),
        )
    }

    #[test]
    fn put_then_get_round_trips() {
        let (store, _, project) = store();
        let artifact = store.put(&project, "body").unwrap();
        assert_eq!(artifact.size, 4);
        assert_eq!(store.get(&project, &artifact).unwrap(), "body");
    }

    #[test]
    fn same_body_same_hash() {
        let (store, _, project) = store();
        assert_eq!(
            store.put(&project, "body").unwrap(),
            store.put(&project, "body").unwrap()
        );
    }

    #[test]
    fn names_depend_on_the_secret() {
        let (store, root, project) = store();
        let artifact = store.put(&project, "body").unwrap();
        let name = |dir: &PathBuf| {
            let entry = fs::read_dir(dir).unwrap().next().unwrap().unwrap();
            entry.file_name().into_string().unwrap()
        };
        let other = temp_dir();
        let second = ArtifactStore::new(other.clone(), Some("another".into()));
        second.put(&project, "body").unwrap();
        let (a, b) = (name(&root.join(&project)), name(&other.join(&project)));
        assert_ne!(a, b);
        assert!(!a.contains(&artifact.hash) && !b.contains(&artifact.hash));
    }

    #[test]
    fn oversized_body_rejected() {
        let (store, root, project) = store();
        assert!(store
            .put(&project, &"x".repeat(MAX_ARTIFACT_BYTES + 1))
            .is_err());
        assert!(!root.join(&project).exists());
    }

    #[test]
    fn tampered_file_rejected() {
        let (store, root, project) = store();
        let artifact = store.put(&project, "body").unwrap();
        fs::write(
            root.join(&project).join(store.file_name(&artifact.hash)),
            "evil",
        )
        .unwrap();
        assert!(store.get(&project, &artifact).is_err());
    }

    #[test]
    fn other_project_cannot_read() {
        let (store, _, project) = store();
        let artifact = store.put(&project, "body").unwrap();
        assert!(store.get(&Uuid::new_v4().to_string(), &artifact).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let (store, root, project) = store();
        let artifact = store.put(&project, "body").unwrap();
        let mode = |p: PathBuf| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(root.clone()), 0o700);
        assert_eq!(mode(root.join(&project)), 0o700);
        assert_eq!(
            mode(root.join(&project).join(store.file_name(&artifact.hash))),
            0o600
        );
    }

    #[test]
    fn non_uuid_project_rejected() {
        let (store, root, _) = store();
        assert!(store.put("../x", "body").is_err());
        assert!(!root.exists());
        assert!(!root.parent().unwrap().join("x").is_dir());
    }
}
