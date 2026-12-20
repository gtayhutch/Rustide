//! Single disclosure, single dispatch and at most one approved edit.
//! The transport can end before the developer decides on the proposal.
use crate::agent::Failure;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

const PENDING: u8 = 0;
const ACTIVE: u8 = 1;
const REVOKED: u8 = 2;
const CLOSED: u8 = 3;

struct Shared {
    phase: AtomicU8,
    stop: Option<Box<dyn Fn() + Send + Sync>>,
}

/// A host-only stop signal for one disclosure. Cannot start, resume or
/// approve anything. Retain through review, even after joining the producer.
#[derive(Clone)]
pub struct Revocation(Arc<Shared>);

impl Revocation {
    /// Bypasses the editor queue. A winning revocation prevents any later
    /// dispatch or edit claim. It cannot recall an already claimed send.
    pub fn revoke(&self) -> bool {
        // Phases only increase. A completed edit or earlier revocation wins.
        let changed = self.0.phase.fetch_max(REVOKED, Ordering::AcqRel) < REVOKED;
        if changed && let Some(stop) = &self.0.stop {
            stop();
        }
        changed
    }
}

pub(super) struct Grant {
    shared: Arc<Shared>,
    policy: Option<Box<dyn Fn() -> bool + Send>>,
}

impl Grant {
    pub(super) fn new(stop: Option<Box<dyn Fn() + Send + Sync>>) -> Self {
        Self {
            shared: Arc::new(Shared {
                phase: AtomicU8::new(PENDING),
                stop,
            }),
            policy: None,
        }
    }

    pub(super) fn handle(&self) -> Revocation {
        Revocation(self.shared.clone())
    }

    #[cfg(feature = "local-files")]
    pub(super) fn restrict(&mut self, policy: impl Fn() -> bool + Send + 'static) {
        self.policy = Some(Box::new(policy));
    }

    pub(super) fn revoked(&self) -> bool {
        self.shared.phase.load(Ordering::Acquire) == REVOKED
    }

    pub(super) fn check(&self) -> Result<(), Failure> {
        if !self.revoked() && self.policy.as_ref().is_some_and(|check| !check()) {
            self.handle().revoke();
        }
        if self.revoked() {
            Err(Failure::PermissionRevoked)
        } else {
            Ok(())
        }
    }

    fn claim(&self, from: u8, to: u8) -> Result<(), Failure> {
        self.shared
            .phase
            .compare_exchange(from, to, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
            .map_err(|_| Failure::PermissionRevoked)
    }

    pub(super) fn dispatch(&self) -> Result<(), Failure> {
        self.claim(PENDING, ACTIVE)
    }

    pub(super) fn approve(&self) -> Result<(), Failure> {
        self.check()?;
        self.claim(ACTIVE, CLOSED)
    }

    pub(super) fn close(&mut self) {
        self.policy = None;
        let _ =
            self.shared
                .phase
                .compare_exchange(ACTIVE, CLOSED, Ordering::AcqRel, Ordering::Acquire);
    }
}

impl Drop for Grant {
    fn drop(&mut self) {
        self.shared.phase.store(CLOSED, Ordering::Release);
    }
}
