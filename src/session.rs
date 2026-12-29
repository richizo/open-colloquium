//! Run setup shared by the interfaces.

use crate::{
    adapters::{
        cli::{diagnose, private_home, provider, CliSpec, Diagnosis, SPECS},
        sandbox, FakeBehavior, FakeProvider, Provider,
    },
    artifacts::MAX_ARTIFACT_BYTES,
    coordinator::sanitize,
    protocol::{AGENTS, MAX_ATTEMPTS},
};
use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeMap,
    env,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

pub const DEFAULT_DB: &str = ".council/state.sqlite";
const FAKE_TIMEOUT: u64 = 30;
const REAL_TIMEOUT: u64 = 600;

pub type Providers = BTreeMap<String, Box<dyn Provider>>;

/// What the user chose when starting an interface.
pub struct Settings {
    pub db: PathBuf,
    pub allow_unverified_version: bool,
    /// Limit for each job in seconds.
    pub timeout: Option<u64>,
}

fn fake_providers() -> Providers {
    AGENTS
        .iter()
        .zip(1..)
        .map(|(agent, variant)| {
            let provider: Box<dyn Provider> =
                Box::new(FakeProvider::new(variant, FakeBehavior::Succeed));
            (agent.to_string(), provider)
        })
        .collect()
}

/// Checks every agent CLI. This empties their private homes.
pub fn diagnose_all() -> Result<Vec<Diagnosis>> {
    let path = env::var_os("PATH").unwrap_or_default();
    let diagnose = |spec: &CliSpec| {
        let home = private_home(spec.agent).context("HOME is not an absolute path")?;
        Ok(diagnose(spec, &path, &home))
    };
    SPECS.iter().map(diagnose).collect()
}

/// Paths come from the environment and could rewrite what the terminal shows.
pub fn one_line(text: &str) -> String {
    sanitize(text).replace(['\n', '\t'], " ")
}

/// Whether the sandbox works here.
pub fn sandbox_text() -> String {
    match sandbox::supported() {
        Ok(()) => "Sandbox: available".into(),
        Err(error) => format!("Sandbox: unavailable: {error:#}"),
    }
}

/// What `doctor` says about one CLI, after an empty line.
pub fn diagnosis_text(diagnosis: &Diagnosis) -> String {
    let verified = diagnosis.verified_version;
    let binary = diagnosis.binary.as_ref();
    let binary = binary.map_or("not found".into(), |path| {
        one_line(&path.display().to_string())
    });
    let version = match &diagnosis.version {
        Some(version) if diagnosis.is_verified_version() => format!("{version} (verified)"),
        Some(version) => format!("{version} (not verified; the verified version is {verified})"),
        None => format!("unknown (the verified version is {verified})"),
    };
    let login = match diagnosis.subscription_login {
        true => "subscription",
        false => "not confirmed",
    };
    let status = match &diagnosis.problem {
        Some(problem) => &one_line(problem),
        None if diagnosis.is_verified_version() => "ready",
        None => "not usable by default: the version is not verified",
    };
    format!(
        "\n{}\n  binary: {binary}\n  version: {version}\n  private home: {}\n  login: {login}\n  status: {status}",
        diagnosis.agent,
        one_line(&diagnosis.home.display().to_string())
    )
}

/// Reads a draft or review that is as large as an artifact may be.
pub fn read_input(path: &Path) -> Result<String> {
    let mut bytes = Vec::new();
    File::open(path)
        .with_context(|| format!("Cannot open {}", path.display()))?
        .take(MAX_ARTIFACT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= MAX_ARTIFACT_BYTES,
        "{} is larger than {MAX_ARTIFACT_BYTES} bytes",
        path.display()
    );
    String::from_utf8(bytes).with_context(|| format!("{} is not UTF-8", path.display()))
}

/// The providers of a fake project, or the CLIs that are usable right now together with the reason
/// why each of the others is not. The reasons hold paths from the environment, so sanitize them
/// before showing them.
pub fn providers(fake: bool, allow_unverified: bool) -> Result<(Providers, Vec<String>)> {
    if fake {
        return Ok((fake_providers(), Vec::new()));
    }
    let mut providers = Providers::new();
    let mut skipped = Vec::new();
    for (spec, diagnosis) in SPECS.iter().zip(diagnose_all()?) {
        match provider(spec, &diagnosis, allow_unverified) {
            Ok(provider) => {
                providers.insert(spec.agent.to_owned(), provider);
            }
            Err(problem) => skipped.push(problem),
        }
    }
    Ok((providers, skipped))
}

/// The limit for each job and how often one run tries it. A real call costs money, so a run makes
/// only one attempt.
pub fn timeout_and_attempts(fake: bool, timeout: Option<u64>) -> (Duration, u32) {
    let (default, attempts) = match fake {
        true => (FAKE_TIMEOUT, MAX_ATTEMPTS),
        false => (REAL_TIMEOUT, 1),
    };
    (Duration::from_secs(timeout.unwrap_or(default)), attempts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_setup_has_three_providers_and_no_skips() {
        let (providers, skipped) = providers(true, false).unwrap();
        let mut agents = AGENTS.to_vec();
        agents.sort_unstable();
        assert_eq!(providers.keys().collect::<Vec<_>>(), agents);
        assert!(skipped.is_empty());
    }
}
