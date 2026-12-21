//! In-memory host authorization for one fixed Responses destination.
//! A service issues a single send operation. No key, header, refresh token
//! or raw service error is part of the editor interface.
use super::{
    Access, Broker, Delivery, Dispatch, Error, Revocation, http, payload,
    transport::{self, SimulatedBroker},
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// Limit outstanding disclosures, including those still awaiting consent.
pub const MAX_REQUESTS: usize = 4;
/// Local admission policy, independent of the run's elapsed-time budget.
pub const MAX_LIFETIME: Duration = Duration::from_secs(300);

/// Display labels only. Include the host intermediary that sees the body.
pub struct Account {
    user: String,
    organization: String,
    project: String,
    service: String,
}

impl Account {
    pub fn new(
        user: &str,
        organization: &str,
        project: &str,
        service: &str,
    ) -> Result<Self, Error> {
        for label in [user, organization, project, service] {
            super::check_label(label)?;
            if payload::apparent_credential(label) {
                return Err(Error::Sensitive);
            }
        }
        Ok(Self {
            user: user.to_owned(),
            organization: organization.to_owned(),
            project: project.to_owned(),
            service: service.to_owned(),
        })
    }

    pub fn user(&self) -> &str {
        &self.user
    }
    pub fn organization(&self) -> &str {
        &self.organization
    }
    pub fn project(&self) -> &str {
        &self.project
    }
    pub fn service(&self) -> &str {
        &self.service
    }
}

type SendOnce = Box<dyn FnOnce(Dispatch<'_>, SetupGuard) -> Result<Delivery, Access> + Send>;

/// Trusted, nonblocking handoff for exactly one approved request. Capture
/// only a scoped handle to a host operation, never a bearer credential.
/// Dropping an unused permit must release all reservations.
pub struct Permit {
    send: SendOnce,
    stop: Option<Box<dyn Fn() + Send + Sync>>,
}

impl Permit {
    /// Reserve one strict HTTP exchange. Submit the approved request and
    /// response sink without blocking. Close must wake pending host I/O
    /// without waiting or joining, including on cancellation before submit.
    pub fn http(
        settings: http::Settings,
        close: impl Fn() + Send + Sync + 'static,
        submit: impl FnOnce(Dispatch<'_>, http::Response) -> Result<(), Access> + Send + 'static,
    ) -> Result<Self, Access> {
        settings.check()?;
        let (queue, output) = transport::http_channel(Box::new(close));
        let stop = Some(queue.stop_signal());
        Ok(Self {
            send: Box::new(move |dispatch, setup| {
                let delivery = queue.activate(&dispatch)?;
                submit(
                    dispatch,
                    http::Response::new(output, settings.header_limit, setup),
                )?;
                Ok(delivery)
            }),
            stop,
        })
    }

    pub fn new(
        send: impl FnOnce(Dispatch<'_>) -> Result<Delivery, Access> + Send + 'static,
    ) -> Self {
        Self {
            send: Box::new(move |dispatch, _| send(dispatch)),
            stop: None,
        }
    }

    /// Preserve the simulator's independent wake path under queue pressure.
    pub fn simulated(mut broker: SimulatedBroker) -> Result<Self, Access> {
        broker.authorize()?;
        let stop = broker.stop_signal();
        Ok(Self {
            send: Box::new(move |dispatch, _| broker.start(dispatch)),
            stop,
        })
    }
}

type Clock = Arc<dyn Fn() -> Duration + Send + Sync>;
type Issue = Box<dyn Fn(&Account) -> Result<Permit, Access> + Send + Sync>;

struct Login {
    owner: Arc<()>,
    clock: Clock,
    last: AtomicU64,
    expires: u64,
    issue: Issue,
}

// Account selections expire independently, but reselecting an account cannot
// recover the same host's worker slot while an earlier setup is unaccounted for.
pub(super) struct SetupGuard {
    pub(super) owner: Option<Arc<()>>,
    login: Weak<Login>,
    deadline: u64,
}

impl SetupGuard {
    fn new(login: &Arc<Login>, start: u64, remaining: Duration) -> Result<Self, Access> {
        let duration = nanos(remaining.min(transport::IDLE_LIMIT))?;
        if duration == 0 {
            return Err(Access::Expired);
        }
        Ok(Self {
            owner: Some(login.owner.clone()),
            login: Arc::downgrade(login),
            deadline: start.saturating_add(duration).min(login.expires),
        })
    }

    pub(super) fn valid(&self) -> bool {
        self.login.upgrade().is_some_and(|login| {
            login.check().is_ok() && login.last.load(Ordering::Acquire) < self.deadline
        })
    }
}

fn nanos(elapsed: Duration) -> Result<u64, Access> {
    elapsed.as_nanos().try_into().map_err(|_| Access::Expired)
}

impl Login {
    fn check(&self) -> Result<(), Access> {
        // Compare only with samples published before this read began. A
        // simultaneous caller may finish first with a later valid reading.
        let previous = self.last.load(Ordering::Acquire);
        let now = nanos((self.clock)()).unwrap_or(u64::MAX);
        if now >= self.expires || now < previous {
            // A regressing clock cannot restore a previous selection.
            self.last.store(u64::MAX, Ordering::Release);
            return Err(Access::Expired);
        }
        if self.last.fetch_max(now, Ordering::AcqRel) >= self.expires {
            return Err(Access::Expired);
        }
        Ok(())
    }
}

/// The trusted host owns one explicit selection. Replacing it, even with
/// identical labels, withdraws every outstanding request of that selection.
pub struct CredentialHost {
    owner: Arc<()>,
    clock: Clock,
    current: Option<(Arc<Account>, Arc<Login>)>,
    requests: Vec<Weak<Lease>>,
}

impl Default for CredentialHost {
    fn default() -> Self {
        Self::new()
    }
}

impl CredentialHost {
    pub fn new() -> Self {
        let start = Instant::now();
        Self::with_clock(move || start.elapsed())
    }

    /// Supply a bounded, monotonic host clock for deterministic replay.
    pub fn with_clock(clock: impl Fn() -> Duration + Send + Sync + 'static) -> Self {
        Self {
            owner: Arc::new(()),
            clock: Arc::new(clock),
            current: None,
            requests: Vec::new(),
        }
    }

    /// A new selection starts by signing out, even if its lifetime is invalid.
    /// The issuer must be nonblocking and bound to these exact recipients.
    /// It sees no request data and must map private diagnostics to Access.
    pub fn select(
        &mut self,
        account: Account,
        lifetime: Duration,
        issue: impl Fn(&Account) -> Result<Permit, Access> + Send + Sync + 'static,
    ) -> Result<(), Access> {
        self.sign_out();
        if lifetime.is_zero() || lifetime > MAX_LIFETIME {
            return Err(Access::Expired);
        }
        let now = nanos((self.clock)())?;
        let expires = now.checked_add(nanos(lifetime)?).ok_or(Access::Expired)?;
        let login = Login {
            owner: self.owner.clone(),
            clock: self.clock.clone(),
            last: AtomicU64::new(now),
            expires,
            issue: Box::new(issue),
        };
        self.current = Some((Arc::new(account), Arc::new(login)));
        Ok(())
    }

    /// Reserve a disclosure slot without consulting the credential issuer.
    pub fn broker(&mut self) -> Result<CredentialBroker, Access> {
        let (account, login) = self.current.as_ref().ok_or(Access::Missing)?;
        login.check()?;
        let requests = &mut self.requests;
        requests.retain(|request| request.strong_count() != 0);
        if requests.len() >= MAX_REQUESTS {
            return Err(Access::Unavailable);
        }
        let lease = Arc::new(Lease {
            account: account.clone(),
            login: Arc::downgrade(login),
            signal: Revocation::new(None),
        });
        requests.push(Arc::downgrade(&lease));
        Ok(CredentialBroker {
            lease,
            permit: None,
        })
    }

    pub fn sign_out(&mut self) {
        for lease in self
            .requests
            .drain(..)
            .filter_map(|request| request.upgrade())
        {
            lease.signal.revoke();
        }
        self.current = None;
    }
}

impl Drop for CredentialHost {
    fn drop(&mut self) {
        self.sign_out();
    }
}

/// An opaque link to the original selection. Neither a display label nor a
/// newly selected account can recreate its authority.
pub(super) struct Lease {
    account: Arc<Account>,
    login: Weak<Login>,
    pub(super) signal: Revocation,
}

impl Lease {
    pub(super) fn check(&self) -> Result<(), Access> {
        self.login.upgrade().ok_or(Access::Denied)?.check()
    }
    pub(super) fn account(&self) -> &Account {
        &self.account
    }
}

#[must_use]
pub struct CredentialBroker {
    pub(super) lease: Arc<Lease>,
    permit: Option<Permit>,
}

impl Broker for CredentialBroker {
    fn account(&self) -> &str {
        self.lease.account.user()
    }
    fn credentials(&self) -> Option<&Self> {
        Some(self)
    }

    fn authorize(&mut self) -> Result<(), Access> {
        if self.permit.is_some() || !self.lease.signal.authorizing() {
            return Err(Access::Denied);
        }
        let login = self.lease.login.upgrade().ok_or(Access::Denied)?;
        login.check()?;
        if !self.lease.signal.authorizing() {
            return Err(Access::Denied);
        }
        let mut permit = (login.issue)(&self.lease.account).map_err(|reason| match reason {
            // Issuance receives no body, so delivery cannot be uncertain.
            Access::Uncertain => Access::Unavailable,
            other => other,
        })?;
        login.check()?;
        if let Some(stop) = permit.stop.take() {
            self.lease.signal.install(stop);
        }
        if !self.lease.signal.authorizing() {
            return Err(Access::Denied);
        }
        self.permit = Some(permit);
        Ok(())
    }

    fn start(self, mut dispatch: Dispatch<'_>) -> Result<Delivery, Access> {
        let permit = self.permit.ok_or(Access::Denied)?;
        let login = self.lease.login.upgrade().ok_or(Access::Denied)?;
        // Anchor both limits to the same sample, even if another request
        // advances the shared clock during this handoff.
        let start = login.last.load(Ordering::Acquire);
        let remaining = login.expires.saturating_sub(start);
        dispatch.remaining = dispatch.remaining.min(Duration::from_nanos(remaining));
        let setup = SetupGuard::new(&login, start, dispatch.remaining)?;
        if !self.lease.signal.owns(dispatch.authority) {
            return Err(Access::Denied);
        }
        (permit.send)(dispatch, setup)
    }
}
