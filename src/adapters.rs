//! Provider interface and the deterministic fake used until real adapters exist.

use crate::artifacts::MAX_ARTIFACT_BYTES;
use sha2::{Digest, Sha256};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

pub struct Capabilities {
    pub max_output_bytes: usize,
}

/// Everything a provider may see. It must hold only the current phase's inputs.
pub struct Request {
    pub prompt: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ProviderError {
    Failed(String),
    Timeout,
    Cancelled,
}

#[derive(Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

pub trait Provider: Send + Sync {
    fn capabilities(&self) -> Capabilities;

    /// Implementations must return once `timeout` elapses or `cancel` is set.
    fn run(
        &self,
        request: &Request,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> Result<String, ProviderError>;
}

pub enum FakeBehavior {
    Succeed,
    Fail,
    FailTimes(u32),
    Hang,
    Oversized,
}

pub struct FakeProvider {
    variant: u8,
    behavior: FakeBehavior,
    calls: AtomicU32,
}

impl FakeProvider {
    pub fn new(variant: u8, behavior: FakeBehavior) -> Self {
        Self {
            variant,
            behavior,
            calls: AtomicU32::new(0),
        }
    }
}

impl Provider for FakeProvider {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            max_output_bytes: MAX_ARTIFACT_BYTES,
        }
    }

    fn run(
        &self,
        request: &Request,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> Result<String, ProviderError> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let failed = || Err(ProviderError::Failed("fake failure".into()));
        match self.behavior {
            FakeBehavior::Fail => return failed(),
            FakeBehavior::FailTimes(times) if call < times => return failed(),
            FakeBehavior::Oversized => return Ok("x".repeat(MAX_ARTIFACT_BYTES + 1)),
            FakeBehavior::Hang => {
                let started = Instant::now();
                while !cancel.is_cancelled() {
                    if started.elapsed() >= timeout {
                        return Err(ProviderError::Timeout);
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                return Err(ProviderError::Cancelled);
            }
            FakeBehavior::Succeed | FakeBehavior::FailTimes(_) => {}
        }
        let digest = format!("{:x}", Sha256::digest(request.prompt.as_bytes()));
        Ok(format!(
            "Fake output, variant {}. Reference: {}",
            self.variant,
            &digest[..12]
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn call(provider: &FakeProvider, prompt: &str, timeout: u64) -> Result<String, ProviderError> {
        provider.run(
            &Request {
                prompt: prompt.into(),
            },
            Duration::from_millis(timeout),
            &CancelToken::default(),
        )
    }

    #[test]
    fn success_is_deterministic() {
        let provider = FakeProvider::new(1, FakeBehavior::Succeed);
        assert_eq!(call(&provider, "p", 10), call(&provider, "p", 10));
    }

    #[test]
    fn output_depends_on_prompt() {
        let provider = FakeProvider::new(1, FakeBehavior::Succeed);
        assert_ne!(call(&provider, "p", 10), call(&provider, "q", 10));
    }

    #[test]
    fn fail_times_recovers() {
        let provider = FakeProvider::new(1, FakeBehavior::FailTimes(2));
        assert!(matches!(
            call(&provider, "p", 10),
            Err(ProviderError::Failed(_))
        ));
        assert!(matches!(
            call(&provider, "p", 10),
            Err(ProviderError::Failed(_))
        ));
        assert!(call(&provider, "p", 10).is_ok());
    }

    #[test]
    fn hang_times_out() {
        let provider = FakeProvider::new(1, FakeBehavior::Hang);
        assert_eq!(call(&provider, "p", 10), Err(ProviderError::Timeout));
    }

    #[test]
    fn hang_honours_cancel() {
        let provider = FakeProvider::new(1, FakeBehavior::Hang);
        let token = CancelToken::default();
        let remote = token.clone();
        let canceller = thread::spawn(move || remote.cancel());
        let request = Request { prompt: "p".into() };
        let result = provider.run(&request, Duration::from_secs(30), &token);
        canceller.join().unwrap();
        assert_eq!(result, Err(ProviderError::Cancelled));
    }

    #[test]
    fn oversized_exceeds_limit() {
        let provider = FakeProvider::new(1, FakeBehavior::Oversized);
        let output = call(&provider, "p", 10).unwrap();
        assert!(output.len() > provider.capabilities().max_output_bytes);
    }
}
