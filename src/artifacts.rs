//! Content-addressed artifact files.

use crate::protocol::ArtifactRef;
use crate::store::{create_private_dir, private_file};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    path::PathBuf,
};
use uuid::Uuid;

pub const MAX_ARTIFACT_BYTES: usize = 1_048_576;

pub struct ArtifactStore {
    root: PathBuf,
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn hash_of(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

impl ArtifactStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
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
        fs::rename(&temporary, directory.join(&hash))?;
        #[cfg(unix)]
        fs::File::open(&directory)?.sync_all()?;
        Ok(ArtifactRef {
            hash,
            size: body.len() as u64,
        })
    }

    pub fn get(&self, project: &str, artifact: &ArtifactRef) -> Result<String> {
        let directory = self.directory(project)?;
        ensure!(
            artifact.hash.len() == 64 && artifact.hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid artifact hash"
        );
        let mut bytes = Vec::new();
        fs::File::open(directory.join(&artifact.hash))
            .with_context(|| format!("Missing artifact {}", artifact.hash))?
            .take(MAX_ARTIFACT_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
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
            ArtifactStore::new(root.clone()),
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
        fs::write(root.join(&project).join(&artifact.hash), "evil").unwrap();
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
        assert_eq!(mode(root.join(&project).join(&artifact.hash)), 0o600);
    }

    #[test]
    fn non_uuid_project_rejected() {
        let (store, root, _) = store();
        assert!(store.put("../x", "body").is_err());
        assert!(!root.exists());
        assert!(!root.parent().unwrap().join("x").is_dir());
    }
}
