//! Provider interface, the deterministic fake and the confined agent CLIs.

pub mod cli;
mod fake;
mod home;
pub mod process;
pub mod proxy;
pub mod sandbox;
#[cfg(target_os = "linux")]
mod seccomp;
#[cfg(target_os = "linux")]
mod tree;

pub use fake::{FakeBehavior, FakeProvider};

use crate::protocol::{Egress, Phase, ProviderInfo};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

pub struct Capabilities {
    pub max_output_bytes: usize,
}

/// Everything a provider may see. It must hold only the current phase's inputs.
pub struct Request {
    pub prompt: String,
    pub phase: Phase,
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

    fn info(&self) -> ProviderInfo;

    /// Fake projects take only fake providers, and real projects only real ones.
    fn is_fake(&self) -> bool;

    /// Implementations must return once `timeout` elapses or `cancel` is set.
    fn run(
        &self,
        request: &Request,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> Result<String, ProviderError>;

    /// Like `run`, and also says where the call connected to, if that is known.
    fn run_recorded(
        &self,
        request: &Request,
        timeout: Duration,
        cancel: &CancelToken,
    ) -> (Result<String, ProviderError>, Option<Egress>) {
        (self.run(request, timeout, cancel), None)
    }
}
