//! Run setup shared by the interfaces.

use crate::{
    adapters::{
        cli::{diagnose, private_home, provider, CliSpec, Diagnosis, SPECS},
        FakeBehavior, FakeProvider, Provider,
    },
    protocol::{AGENTS, MAX_ATTEMPTS},
};
use anyhow::{Context, Result};
use std::{collections::BTreeMap, env, path::PathBuf, time::Duration};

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
