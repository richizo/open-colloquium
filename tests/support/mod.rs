//! Temporary `PATH` and private homes with stub CLIs. Nothing of the owner's is used.

pub mod requirement;

use std::{
    env, fs,
    os::unix::fs::{symlink, DirBuilderExt},
    path::{Path, PathBuf},
    process::Command,
    sync::{Once, OnceLock},
};
use uuid::Uuid;

pub const PROXY_VARIABLES: [&str; 6] = [
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
];

pub const CLAUDE_OK: [(&str, &str); 2] = [
    ("version", "2.1.358 (Claude Code)"),
    (
        "login_out",
        r#"{"loggedIn":true,"authMethod":"claude.ai","email":"owner@example.com"}"#,
    ),
];
pub const CODEX_OK: [(&str, &str); 2] = [
    ("version", "codex-cli 0.180.0"),
    ("login_err", "Logged in using ChatGPT"),
];

fn stub() -> &'static Path {
    static STUB: OnceLock<PathBuf> = OnceLock::new();
    STUB.get_or_init(|| {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
        let built = dir.join(format!("stub-cli-{}", Uuid::new_v4()));
        let status = Command::new(env::var_os("RUSTC").unwrap_or("rustc".into()))
            .args(["--edition", "2021", "-C", "strip=symbols", "-o"])
            .arg(&built)
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/stub_cli.rs"))
            .status()
            .unwrap();
        assert!(status.success(), "the stub CLI did not compile");
        // Another test binary may be using the previous build.
        let stub = dir.join("stub-cli");
        fs::rename(built, &stub).unwrap();
        stub
    })
}

pub fn private_dir(path: &Path) {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700).create(path).unwrap();
}

/// Removed when dropped.
pub struct Lab {
    pub root: PathBuf,
}

impl Lab {
    pub fn new() -> Self {
        static ENVIRONMENT: Once = Once::new();
        ENVIRONMENT.call_once(|| {
            for name in PROXY_VARIABLES {
                env::remove_var(name);
            }
            env::set_var("ANTHROPIC_API_KEY", "owner-key");
            env::set_var("OPENAI_API_KEY", "owner-key");
            env::set_var("NO_PROXY", "*");
        });
        let root = env::temp_dir().join(format!("open-colloquium-lab-{}", Uuid::new_v4()));
        private_dir(&root.join("bin"));
        let lab = Self { root };
        for agent in ["claude", "codex", "antigravity"] {
            private_dir(&lab.home(agent));
        }
        fs::write(lab.home("claude").join(".credentials.json"), "login").unwrap();
        fs::write(lab.home("codex").join("auth.json"), "login").unwrap();
        lab
    }

    pub fn path(&self) -> PathBuf {
        self.root.join("bin")
    }

    pub fn home(&self, agent: &str) -> PathBuf {
        self.root.join("config/open-colloquium").join(agent)
    }

    /// Installs a stub in the layout that the real CLI has: a link on `PATH` to a file elsewhere.
    pub fn install(&self, binary: &str, config: &[(&str, &str)]) -> PathBuf {
        let package = self.root.join(format!("{binary}-package"));
        private_dir(&package.join("bin"));
        fs::write(package.join("codex-package.json"), "{}").unwrap();
        let mut bytes = fs::read(stub()).unwrap();
        bytes.extend(b"\n#stub-config\n");
        for (key, value) in config {
            bytes.extend(format!("{key}={value}\n").as_bytes());
        }
        let source = package.join("source");
        fs::write(&source, bytes).unwrap();
        fs::set_permissions(&source, fs::metadata(stub()).unwrap().permissions()).unwrap();
        let program = package.join("bin").join(binary);
        // A separate process writes the file: a child forked by another test meanwhile would
        // inherit a descriptor open for writing, and the program could not be executed.
        let copied = Command::new("cp").arg(&source).arg(&program).status();
        assert!(copied.unwrap().success());
        let link = self.path().join(binary);
        let _ = fs::remove_file(&link);
        symlink(&program, link).unwrap();
        program
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
