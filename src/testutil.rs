use std::path::PathBuf;
use uuid::Uuid;

/// A fresh directory path under the system temp dir. It is not created.
pub fn temp_dir() -> PathBuf {
    std::env::temp_dir().join(format!("open-colloquium-test-{}", Uuid::new_v4()))
}

/// A path that agents can read. It is not in a private home, and only root can create it, so a
/// test writes nothing there even if the check it is about is broken.
pub fn agent_readable_dir() -> PathBuf {
    format!("/usr/lib/open-colloquium-test-{}", Uuid::new_v4()).into()
}
