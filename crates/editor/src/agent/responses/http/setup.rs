//! Single-owner admission and cancellation for offline connection setup.
//!
//! The trusted parent retains approved requests and observes worker handles.
//! A worker receives no response sink, account, body or authority from here.
//! Use one supervisor across account hosts and keep it until shutdown drains.
//! Never infer exit from a notification, deadline or successful stop request.
use super::{Access, Response};
use std::collections::VecDeque;
use std::sync::Arc;

pub const MAX_PENDING: usize = 4;
pub const MAX_WORKERS: usize = 2;
const PER_HOST_PENDING: usize = 2;

/// Opaque correlation only. A new allocation on every enqueue prevents
/// delayed events from matching reused slots, even in a different supervisor.
#[derive(Clone)]
pub struct Ticket(Arc<()>);

impl PartialEq for Ticket {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Ticket {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Pending,
    Starting,
    Ready,
    Stopping,
}

/// Only after the trusted parent has independently confirmed termination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Clean,
    Failed,
}

struct Pending {
    ticket: Ticket,
    owner: Arc<()>,
    response: Response,
}

struct Worker {
    ticket: Ticket,
    owner: Arc<()>,
    response: Option<Response>,
    ready: bool,
}

fn live(response: &Response) -> bool {
    // The host clock can trigger revocation. Check the close latch last.
    response.setup.valid() && response.output.active()
}

impl Worker {
    fn refresh(&mut self) {
        if self.response.as_ref().is_some_and(|sink| !live(sink)) {
            self.response = None;
        }
    }

    fn status(&self) -> Status {
        match (&self.response, self.ready) {
            (None, _) => Status::Stopping,
            (Some(_), false) => Status::Starting,
            (Some(_), true) => Status::Ready,
        }
    }
}

/// All methods are bounded by the fixed slot counts. Clock and close hooks
/// must be nonblocking. Keep driving the editor timer and call `tick` while
/// workers are silent. On interruption, close wakes I/O once and the parent
/// must still arrange cleanup off the editor thread.
#[derive(Default)]
pub struct Supervisor {
    pending: VecDeque<Pending>,
    workers: Vec<Worker>,
    closed: bool,
}

impl Supervisor {
    pub fn tick(&mut self) {
        self.pending.retain(|entry| live(&entry.response));
        for worker in &mut self.workers {
            worker.refresh();
        }
    }

    /// Enqueue during the approved submit, before any wire send. Refusal
    /// drops the sink and closes the reservation. Never retry automatically.
    pub fn enqueue(&mut self, mut response: Response) -> Result<Ticket, Access> {
        let owner = response.setup.owner.take().ok_or(Access::Denied)?;
        self.tick();
        if self.closed
            || self.pending.len() >= MAX_PENDING
            || self
                .pending
                .iter()
                .filter(|entry| Arc::ptr_eq(&entry.owner, &owner))
                .count()
                >= PER_HOST_PENDING
            || !live(&response)
        {
            return Err(Access::Unavailable);
        }
        let ticket = Ticket(Arc::new(()));
        self.pending.push_back(Pending {
            ticket: ticket.clone(),
            owner,
            response,
        });
        Ok(ticket)
    }

    /// Start at most one setup per host. Rotate that host's other pending
    /// requests behind waiting peers, preserving order within each host.
    /// If spawn definitively failed, record `Exit::Failed` with `reaped`.
    #[must_use]
    pub fn start_next(&mut self) -> Option<Ticket> {
        self.tick();
        if self.workers.len() >= MAX_WORKERS {
            return None;
        }
        while let Some(index) = self.pending.iter().position(|entry| {
            !self
                .workers
                .iter()
                .any(|worker| Arc::ptr_eq(&worker.owner, &entry.owner))
        }) {
            let Pending {
                ticket,
                owner,
                response,
            } = self.pending.remove(index)?;
            if !live(&response) {
                continue;
            }
            self.pending
                .make_contiguous()
                .sort_by_key(|entry| Arc::ptr_eq(&entry.owner, &owner));
            self.workers.push(Worker {
                ticket: ticket.clone(),
                owner,
                response: Some(response),
                ready: false,
            });
            return Some(ticket);
        }
        None
    }

    pub fn running(&self) -> usize {
        self.workers.len()
    }

    /// Advisory only. Refresh the selected ticket without calling a peer's clock.
    pub fn status(&mut self, ticket: &Ticket) -> Option<Status> {
        if let Some(index) = self
            .pending
            .iter()
            .position(|entry| entry.ticket == *ticket)
        {
            if live(&self.pending[index].response) {
                return Some(Status::Pending);
            }
            self.pending.remove(index);
            return None;
        }
        let worker = self
            .workers
            .iter_mut()
            .find(|worker| worker.ticket == *ticket)?;
        worker.refresh();
        Some(worker.status())
    }

    /// A readiness signal alone never releases a sink or a slot.
    #[must_use]
    pub fn ready(&mut self, ticket: &Ticket) -> bool {
        let Some(worker) = self
            .workers
            .iter_mut()
            .find(|worker| worker.ticket == *ticket)
        else {
            return false;
        };
        worker.refresh();
        if worker.status() != Status::Starting {
            return false;
        }
        worker.ready = true;
        true
    }

    /// Setup failed, exit notification was lost or the worker would not
    /// stop. Interrupt delivery now, retaining any unconfirmed worker.
    pub fn interrupt(&mut self, ticket: &Ticket) {
        self.pending.retain(|entry| entry.ticket != *ticket);
        if let Some(worker) = self
            .workers
            .iter_mut()
            .find(|worker| worker.ticket == *ticket)
        {
            worker.response = None;
        }
    }

    /// Release exactly this slot. Only a live, ready, successfully reaped
    /// setup returns the original sink. This is not authority to send again.
    #[must_use]
    pub fn reaped(&mut self, ticket: &Ticket, exit: Exit) -> Option<Response> {
        let index = self
            .workers
            .iter()
            .position(|worker| worker.ticket == *ticket)?;
        let worker = self.workers.swap_remove(index);
        if exit == Exit::Clean && worker.ready {
            worker.response.filter(live)
        } else {
            None
        }
    }

    /// Stop admission and interrupt all delivery. Keep observing each
    /// owned handle until `running()` returns zero.
    pub fn shutdown(&mut self) {
        self.closed = true;
        self.pending.clear();
        for worker in &mut self.workers {
            worker.response = None;
        }
    }
}
