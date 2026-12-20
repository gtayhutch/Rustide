//! Offline, single-use response delivery. The fixture producer never owns a
//! workspace command sender, a file handle or a copy of the disclosed text.
use super::{Access, Broker, Dispatch, Event, Failure, TurnId, framing};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub const QUEUE_CAPACITY: usize = 4;
pub const CHUNK_BYTES: usize = 4096;
pub const IDLE_LIMIT: Duration = Duration::from_secs(15);

/// A host may supply its own validated events with a nonblocking close
/// callback. Simulated input instead stays in a private, per-turn queue.
pub struct Delivery {
    pub(super) close: Option<Box<dyn FnOnce() + Send>>,
    pub(super) queue: Option<Queue>,
}

impl Delivery {
    pub fn direct(close: impl FnOnce() + Send + 'static) -> Self {
        Self {
            close: Some(Box::new(close)),
            queue: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeliveryStep {
    Waiting,
    Event(Event),
    Cancelled,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Ending {
    Clean,
    Disconnect,
    Stall,
}

const PENDING: u8 = 0;
const ACTIVE: u8 = 1;
const CANCELLED: u8 = 2;
const FINISHED: u8 = 3;

struct Control {
    phase: AtomicU8,
    wake: SyncSender<()>,
    dispatch: OnceLock<(TurnId, usize)>,
    sent: AtomicUsize,
    waiting: AtomicBool,
}

impl Control {
    fn phase(&self) -> u8 {
        self.phase.load(Ordering::Acquire)
    }

    fn change(&self, from: u8, to: u8) -> bool {
        self.phase
            .compare_exchange(from, to, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    // A wake is a hint to recheck state. One pending wake suffices even
    // when cancellation coincides with the consumer freeing several slots.
    fn notify(&self) {
        let _ = self.wake.try_send(());
    }

    fn stop(&self) -> bool {
        let won = self.change(PENDING, CANCELLED) || self.change(ACTIVE, CANCELLED);
        if won {
            self.notify();
        }
        won
    }
}

enum Input {
    Bytes(Box<[u8]>, usize),
    Eof,
}

struct Producer {
    control: Arc<Control>,
    wake: Receiver<()>,
    send: SyncSender<Input>,
}

impl Producer {
    fn enqueue(&self, mut input: Input) -> bool {
        while self.control.phase() == ACTIVE {
            let data = matches!(input, Input::Bytes(..));
            match self.send.try_send(input) {
                Ok(()) => {
                    if data {
                        self.control.sent.fetch_add(1, Ordering::Release);
                    }
                    return true;
                }
                Err(TrySendError::Disconnected(_)) => return false,
                Err(TrySendError::Full(unsent)) => {
                    input = unsent;
                    self.control.waiting.store(true, Ordering::Release);
                    let _ = self.wake.recv();
                    self.control.waiting.store(false, Ordering::Release);
                }
            }
        }
        false
    }

    fn run(self, fixture: &[u8], size: usize, end: Ending) {
        while self.control.phase() == PENDING {
            let _ = self.wake.recv();
        }
        for bytes in fixture.chunks(size) {
            if !self.enqueue(Input::Bytes(bytes.into(), 0)) {
                return;
            }
        }
        match end {
            Ending::Clean => {
                self.enqueue(Input::Eof);
            }
            Ending::Disconnect => {}
            Ending::Stall => {
                while self.control.phase() == ACTIVE {
                    let _ = self.wake.recv();
                }
            }
        }
    }
}

/// The trusted host starts and joins this isolated fixture worker off the
/// editor thread. Dropping the handle signals cancellation without joining.
#[must_use]
pub struct Simulation {
    control: Arc<Control>,
    worker: Option<JoinHandle<()>>,
}

impl Simulation {
    /// The producer sleeps until the single-use broker accepts a dispatch.
    /// The simulated destination receives only a turn and the request length.
    pub fn spawn(
        bytes: &[u8],
        size: usize,
        end: Ending,
    ) -> Result<(SimulatedBroker, Self), Access> {
        if bytes.len() > framing::MAX_STREAM_BYTES || !(1..=CHUNK_BYTES).contains(&size) {
            return Err(Access::Unavailable);
        }
        let (send, receive) = mpsc::sync_channel(QUEUE_CAPACITY);
        let (notify, wake) = mpsc::sync_channel(1);
        let control = Arc::new(Control {
            phase: AtomicU8::new(PENDING),
            wake: notify,
            dispatch: OnceLock::new(),
            sent: AtomicUsize::new(0),
            waiting: AtomicBool::new(false),
        });
        let producer = Producer {
            control: control.clone(),
            wake,
            send,
        };
        let fixture = Box::<[u8]>::from(bytes);
        let worker = thread::Builder::new()
            .name("rustide-replay".into())
            .spawn(move || producer.run(&fixture, size, end))
            .map_err(|_| Access::Unavailable)?;
        let broker = SimulatedBroker(Queue {
            control: control.clone(),
            receive,
            pending: None,
            progress: Duration::ZERO,
        });
        Ok((
            broker,
            Self {
                control,
                worker: Some(worker),
            },
        ))
    }

    /// This signal bypasses both queues. The next poll or timer tick retires
    /// the attempt. Once EOF wins, use the ordinary review decision instead.
    pub fn cancel(&self) -> bool {
        self.control.stop()
    }

    pub fn dispatched(&self) -> Option<(TurnId, usize)> {
        self.control.dispatch.get().copied()
    }

    pub fn chunks_sent(&self) -> usize {
        self.control.sent.load(Ordering::Acquire)
    }

    pub fn backpressured(&self) -> bool {
        self.control.waiting.load(Ordering::Acquire)
    }

    pub fn is_finished(&self) -> bool {
        self.worker.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Cancel outstanding delivery, then join. Never call on the UI or
    /// workspace worker. Producer exit alone does not imply a clean EOF.
    pub fn join(mut self) -> Result<(), Access> {
        self.cancel();
        self.worker
            .take()
            .ok_or(Access::Unavailable)?
            .join()
            .map_err(|_| Access::Unavailable)
    }
}

impl Drop for Simulation {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub struct SimulatedBroker(Queue);

impl Broker for SimulatedBroker {
    fn stop_signal(&self) -> Option<Box<dyn Fn() + Send + Sync>> {
        let producer = Arc::downgrade(&self.0.control);
        Some(Box::new(move || {
            if let Some(control) = producer.upgrade() {
                control.stop();
            }
        }))
    }

    fn account(&self) -> &str {
        "offline-simulation"
    }

    fn authorize(&mut self) -> Result<(), Access> {
        (self.0.control.phase() == PENDING)
            .then_some(())
            .ok_or(Access::Denied)
    }

    fn start(self, dispatch: Dispatch<'_>) -> Result<Delivery, Access> {
        let control = &self.0.control;
        if !control.change(PENDING, ACTIVE) {
            return Err(Access::Denied);
        }
        let _ = control
            .dispatch
            .set((dispatch.turn(), dispatch.body().len()));
        control.notify();
        Ok(Delivery {
            close: None,
            queue: Some(self.0),
        })
    }
}

pub(super) struct Queue {
    control: Arc<Control>,
    receive: Receiver<Input>,
    pending: Option<Input>,
    pub(super) progress: Duration,
}

impl Drop for Queue {
    fn drop(&mut self) {
        self.control.stop();
    }
}

impl Queue {
    // Claim a terminal outcome unless the host cancelled first. In
    // particular, the sender exiting on cancellation is not a disconnect.
    pub(super) fn finish(&self) {
        if self.control.change(ACTIVE, FINISHED) {
            self.control.notify();
        }
    }

    pub(super) fn cancelled(&self) -> bool {
        self.control.phase() == CANCELLED
    }

    fn fill(&mut self) -> Result<(), Failure> {
        if self.pending.is_none() {
            match self.receive.try_recv() {
                Ok(input) => {
                    self.pending = Some(input);
                    self.control.notify();
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => return Err(Failure::Interrupted),
            }
        }
        Ok(())
    }

    // Delayed polling is not evidence of a stalled sender when input is
    // already available. The absolute request deadline applies regardless.
    pub(super) fn check_idle(&mut self, elapsed: Duration) -> Result<(), Failure> {
        if elapsed.saturating_sub(self.progress) >= IDLE_LIMIT {
            self.fill()?;
            if self.pending.is_none() {
                return Err(Failure::Interrupted);
            }
        }
        Ok(())
    }

    pub(super) fn step(
        &mut self,
        elapsed: Duration,
        mut consume: impl FnMut(Option<&mut &[u8]>) -> Result<Event, Failure>,
    ) -> Result<DeliveryStep, Failure> {
        self.fill()?;
        if self.cancelled() {
            return Ok(DeliveryStep::Cancelled);
        }
        let Some(input) = &mut self.pending else {
            return Ok(DeliveryStep::Waiting);
        };
        let event = match input {
            Input::Bytes(bytes, from) => {
                let mut rest = &bytes[*from..];
                let event = consume(Some(&mut rest))?;
                *from = bytes.len() - rest.len();
                if rest.is_empty() {
                    self.pending = None;
                }
                self.progress = elapsed;
                event
            }
            Input::Eof => {
                // Linearize cancellation against promotion of the result.
                self.finish();
                if self.cancelled() {
                    return Ok(DeliveryStep::Cancelled);
                }
                consume(None)?
            }
        };
        Ok(DeliveryStep::Event(event))
    }
}
