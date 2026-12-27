use std::path::PathBuf;
use uuid::Uuid;

/// A fresh directory path under the system temp dir. It is not created.
pub fn temp_dir() -> PathBuf {
    std::env::temp_dir().join(format!("open-colloquium-test-{}", Uuid::new_v4()))
}
