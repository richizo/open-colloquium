//! Deterministic provider for fake projects and tests. No model is called.

use super::{CancelToken, Capabilities, Provider, ProviderError, Request};
use crate::{
    artifacts::{hex, MAX_ARTIFACT_BYTES},
    protocol::ProviderInfo,
};
use sha2::{Digest, Sha256};
use std::{
    sync::atomic::{AtomicU32, Ordering},
    thread,
    time::{Duration, Instant},
};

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

    fn info(&self) -> ProviderInfo {
        ProviderInfo {
            name: "fake".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        }
    }

    fn is_fake(&self) -> bool {
        true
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
        let digest = hex(&Sha256::digest(request.prompt.as_bytes()));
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
    use crate::protocol::Phase;
    use std::thread;

    fn call(provider: &FakeProvider, prompt: &str, timeout: u64) -> Result<String, ProviderError> {
        provider.run(
            &Request {
                prompt: prompt.into(),
                phase: Phase::Draft,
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
        let request = Request {
            prompt: "p".into(),
            phase: Phase::Draft,
        };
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
