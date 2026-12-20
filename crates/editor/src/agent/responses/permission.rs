//! Single disclosure, single dispatch and at most one approved edit.
//! The transport can end before the developer decides on the proposal.
use super::{
    Access, Broker, Error,
    credentials::{Account, Lease},
};
use crate::agent::Failure;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};

const PENDING: u8 = 0;
const AUTHORIZING: u8 = 1;
const ACTIVE: u8 = 2;
const REVOKED: u8 = 3;
const CLOSED: u8 = 4;

struct Shared {
    phase: AtomicU8,
    stop: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

/// A host-only stop signal for one disclosure. Cannot start, resume or
/// approve anything. Retain through review, even after joining the producer.
#[derive(Clone)]
pub struct Revocation(Arc<Shared>);

impl Revocation {
    pub(super) fn new(stop: Option<Box<dyn Fn() + Send + Sync>>) -> Self {
        let signal = Self(Arc::new(Shared {
            phase: AtomicU8::new(PENDING),
            stop: OnceLock::new(),
        }));
        if let Some(stop) = stop {
            signal.install(stop);
        }
        signal
    }

    pub(super) fn install(&self, stop: Box<dyn Fn() + Send + Sync>) {
        // Before ACTIVE the unspent permit owns cleanup. Dispatch publishes
        // the installed wake signal before the producer can be started.
        let _ = self.0.stop.set(stop);
    }

    pub(super) fn authorizing(&self) -> bool {
        self.0.phase.load(Ordering::Acquire) == AUTHORIZING
    }

    pub(super) fn owns(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0) && self.0.phase.load(Ordering::Acquire) == ACTIVE
    }

    /// Bypasses the editor queue. A winning revocation prevents any later
    /// dispatch or edit claim. It cannot recall an already claimed send.
    pub fn revoke(&self) -> bool {
        // Phases only increase. A completed edit or earlier revocation wins.
        let changed = self.0.phase.fetch_max(REVOKED, Ordering::AcqRel) < REVOKED;
        if changed && let Some(stop) = self.0.stop.get() {
            stop();
        }
        changed
    }
}

pub(super) struct Grant {
    shared: Arc<Shared>,
    lease: Option<Arc<Lease>>,
    policy: Option<Box<dyn Fn() -> bool + Send>>,
}

impl Grant {
    pub(super) fn new(broker: &impl Broker) -> Self {
        let lease = broker.credentials().map(|host| host.lease.clone());
        let signal = lease.as_ref().map_or_else(
            || Revocation::new(broker.stop_signal()),
            |l| l.signal.clone(),
        );
        Self {
            shared: signal.0,
            lease,
            policy: None,
        }
    }

    pub(super) fn recipients(&self) -> Option<&Account> {
        self.lease.as_ref().map(|lease| lease.account())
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
        if let Some(lease) = &self.lease
            && self.shared.phase.load(Ordering::Acquire) == ACTIVE
            && let Err(reason) = lease.check()
        {
            self.handle().revoke();
            return Err(match reason {
                Access::Expired => Failure::CredentialExpired,
                _ => Failure::PermissionRevoked,
            });
        }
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

    pub(super) fn authorize(&self) -> Result<(), Failure> {
        self.claim(PENDING, AUTHORIZING)
    }

    pub(super) fn check_before_send(&self) -> Result<(), Error> {
        // The host clock can change file eligibility. Sample expiry first,
        // then file policy and the account before claiming the send.
        if !self.revoked()
            && let Some(lease) = &self.lease
        {
            lease.check().map_err(Error::Access)?;
        }
        Ok(self.check()?)
    }

    pub(super) fn dispatch(&self) -> Result<(), Failure> {
        self.claim(AUTHORIZING, ACTIVE)
    }

    pub(super) fn approve(&self) -> Result<(), Failure> {
        self.check()?;
        self.claim(ACTIVE, CLOSED)
    }

    pub(super) fn close(&mut self) {
        self.lease = None;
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
