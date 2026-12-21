//! Compare two ways to own an unresponsive setup call. No credentials,
//! addresses or workspace bytes enter either simulated native operation.
use super::*;
#[path = "../../../support/setup_child.rs"]
mod fixture_process;
use fixture_process::Helper;
use std::thread::{self, JoinHandle};
use std::time::Instant;

const TIMEOUT: Duration = Duration::from_secs(10);

// Cancellation never returns the worker slot. A supervisor observes exit
// separately, even if the review has already gone away.
#[derive(Default)]
struct Slot(Option<JoinHandle<()>>);

impl Slot {
    fn start(&mut self, work: impl FnOnce() + Send + 'static) -> bool {
        if self.0.is_some() {
            return false;
        }
        self.0 = Some(thread::spawn(work));
        true
    }

    fn join(&mut self) {
        self.0.take().unwrap().join().unwrap();
    }
}

#[test]
fn blocked_lookup_holds_its_slot_until_the_call_returns() {
    let (wake, stop) = sync_channel(1);
    let Replay {
        mut stream,
        input,
        closed,
        _host,
        ..
    } = with_wake(Settings::STRICT, move || wake.try_send(()).unwrap());
    let (ready, entered) = sync_channel(1);
    let (resume, blocked) = sync_channel(1);
    let mut slot = Slot::default();
    assert!(slot.start(move || {
        ready.try_send(()).unwrap();
        blocked.recv_timeout(TIMEOUT).unwrap();
        stop.try_recv().unwrap();
        assert_eq!(input.begin(head(&[TYPE])).err(), Some(Failure::NotRunning));
    }));
    entered.recv_timeout(TIMEOUT).unwrap();
    stream.cancel();
    assert_eq!(closed.load(Ordering::Acquire), 1);
    assert!(!slot.0.as_ref().unwrap().is_finished());
    for _ in 0..64 {
        assert!(!slot.start(|| panic!("concurrency limit bypassed")));
    }
    assert!(stream.preview().is_none());
    resume.try_send(()).unwrap();
    slot.join();
    assert!(slot.start(|| {}));
    slot.join();
    assert_eq!(closed.load(Ordering::Acquire), 1);
}

#[test]
fn supervised_setup_can_be_stopped_and_reaped() {
    if Helper::serve() {
        return;
    }

    let (wake, stop) = sync_channel(1);
    let Replay {
        mut stream,
        input,
        closed,
        mut _host,
        base,
        ..
    } = with_wake(Settings::STRICT, move || wake.try_send(()).unwrap());
    let (started, ready) = sync_channel(1);
    let (exited, done) = sync_channel(1);
    let mut slot = Slot::default();
    assert!(slot.start(move || {
        let child = Helper::spawn(
            "http::h2::isolation::supervised_setup_can_be_stopped_and_reaped",
            "ready",
        )
        .unwrap();
        assert!(child.ready());
        started.try_send(()).unwrap();
        stop.recv_timeout(TIMEOUT).unwrap();
        assert!(!child.finish(true));
        assert_eq!(input.begin(head(&[TYPE])).err(), Some(Failure::NotRunning));
        exited.try_send(Instant::now()).unwrap();
    }));
    ready.recv_timeout(TIMEOUT).unwrap();
    let start = Instant::now();
    _host.sign_out();
    let returned = Instant::now();
    assert_eq!(stream.poll(&base), Err(Failure::PermissionRevoked));
    assert!(!slot.start(|| panic!("reused before join")));
    let exit = done.recv_timeout(TIMEOUT).unwrap();
    slot.join();
    assert!(stream.preview().is_none());
    assert_eq!(closed.load(Ordering::Acquire), 1);
    eprintln!(
        "setup_isolation signal_us={} reaped_us={}",
        (returned - start).as_micros(),
        (exit - start).as_micros()
    );
}
