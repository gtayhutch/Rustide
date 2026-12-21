use super::http::setup::{Exit, MAX_PENDING, MAX_WORKERS, Status, Supervisor};
use super::*;
use std::sync::mpsc::{Receiver, SyncSender};

// All hosts deliberately disclose identical labels.
struct Client {
    host: CredentialHost,
    now: Arc<AtomicU64>,
    sink: Receiver<Response>,
    send: SyncSender<Response>,
    closed: Arc<AtomicU64>,
    base: Snapshot,
}

impl Client {
    fn new() -> Self {
        Self::with_clock_action(|| {})
    }

    fn with_clock_action(action: impl Fn() + Send + Sync + 'static) -> Self {
        let now = Arc::new(AtomicU64::new(0));
        let clock = now.clone();
        let (send, sink) = sync_channel(1);
        let mut client = Self {
            host: CredentialHost::with_clock(move || {
                action();
                Duration::from_secs(clock.load(Ordering::Acquire))
            }),
            now,
            send,
            sink,
            closed: Arc::new(AtomicU64::new(0)),
            base: Document::new(TEXT).snapshot(),
        };
        client.select(120);
        client
    }

    fn select(&mut self, seconds: u64) {
        let send = self.send.clone();
        let closed = self.closed.clone();
        self.host
            .select(
                Account::new("user", "org", "project", "service").unwrap(),
                Duration::from_secs(seconds),
                move |_| {
                    let send = send.clone();
                    let closed = closed.clone();
                    Permit::http(
                        Settings::STRICT,
                        move || {
                            closed.fetch_add(1, Ordering::AcqRel);
                        },
                        move |_, response| send.try_send(response).map_err(|_| Access::Unavailable),
                    )
                },
            )
            .unwrap();
    }

    fn request(&mut self) -> (Stream, Response) {
        let disclosure = self.prompt(Limits::default());
        let stream = disclosure.confirm(&self.base, 13..28).unwrap();
        (stream, self.sink.try_recv().unwrap())
    }

    fn prompt(
        &mut self,
        limits: Limits,
    ) -> Disclosure<rustide_editor::agent::responses::credentials::CredentialBroker> {
        Disclosure::with_clock(
            &self.base,
            13..28,
            GOAL,
            &[],
            limits,
            self.host.broker().unwrap(),
            || Duration::ZERO,
        )
        .unwrap()
    }

    fn interrupted(&self, stream: &mut Stream) {
        assert_eq!(stream.poll(&self.base), Err(Failure::Interrupted));
        assert!(stream.preview().is_none());
        assert_eq!(stream.poll(&self.base), Err(Failure::NotRunning));
    }
}

#[test]
fn revocation_inside_the_final_clock_check_wins_over_clean_exit() {
    let armed = Arc::new(Mutex::new(
        None::<rustide_editor::agent::responses::Revocation>,
    ));
    let clock = armed.clone();
    let mut client = Client::with_clock_action(move || {
        if let Some(stop) = clock.lock().unwrap().take() {
            assert!(stop.revoke());
        }
    });
    let mut pool = Supervisor::default();
    let prompt = client.prompt(Limits::default());
    let signal = prompt.revocation();
    let mut stream = prompt.confirm(&client.base, 13..28).unwrap();
    let ticket = pool.enqueue(client.sink.try_recv().unwrap()).unwrap();
    assert!(pool.start_next().unwrap() == ticket);
    assert!(pool.ready(&ticket));
    *armed.lock().unwrap() = Some(signal);
    assert!(pool.reaped(&ticket, Exit::Clean).is_none());
    assert_eq!(pool.running(), 0);
    assert_eq!(stream.poll(&client.base), Err(Failure::PermissionRevoked));
    assert_eq!(client.closed.load(Ordering::Acquire), 1);
}

#[test]
fn shorter_run_limit_starts_at_dispatch_even_if_the_host_delays_admission() {
    let mut client = Client::new();
    let prompt = client.prompt(Limits {
        elapsed: Duration::from_secs(2),
        ..Limits::default()
    });
    let mut stream = prompt.confirm(&client.base, 13..28).unwrap();
    let input = client.sink.try_recv().unwrap();
    client.now.store(2, Ordering::Release);
    let mut pool = Supervisor::default();
    assert_eq!(pool.enqueue(input).err(), Some(Access::Unavailable));
    assert!(pool.start_next().is_none());
    client.interrupted(&mut stream);
    assert_eq!(client.closed.load(Ordering::Acquire), 1);
}

#[test]
fn early_exit_and_late_failure_never_promote_or_replay_the_exchange() {
    for (ready, exit) in [
        (false, Exit::Clean),
        (false, Exit::Failed),
        (true, Exit::Failed),
    ] {
        let mut pool = Supervisor::default();
        let mut client = Client::new();
        let (mut stream, input) = client.request();
        let ticket = pool.enqueue(input).unwrap();
        assert!(!pool.ready(&ticket));
        assert!(pool.start_next().unwrap() == ticket);
        if ready {
            assert!(pool.ready(&ticket));
            assert!(!pool.ready(&ticket));
        }
        assert!(pool.reaped(&ticket, exit).is_none());
        assert!(!pool.ready(&ticket));
        assert!(pool.reaped(&ticket, Exit::Clean).is_none());
        assert!(pool.start_next().is_none());
        client.interrupted(&mut stream);
        assert_eq!(client.closed.load(Ordering::Acquire), 1);
    }
}

#[test]
fn a_lost_exit_cannot_be_replaced_by_sign_out_reselection_or_another_hosts_signal() {
    let mut pool = Supervisor::default();
    let mut a = Client::new();
    let mut b = Client::new();
    let (mut old, input) = a.request();
    let blocked = pool.enqueue(input).unwrap();
    assert!(pool.start_next().unwrap() == blocked);
    assert!(pool.ready(&blocked));
    let (mut waiting, input) = a.request();
    let stale = pool.enqueue(input).unwrap();
    a.select(120);
    assert_eq!(a.closed.load(Ordering::Acquire), 2);
    assert_eq!(old.poll(&a.base), Err(Failure::PermissionRevoked));
    assert_eq!(waiting.poll(&a.base), Err(Failure::PermissionRevoked));
    let (_fresh, input) = a.request();
    let fresh = pool.enqueue(input).unwrap();
    assert_eq!(pool.status(&blocked), Some(Status::Stopping));
    assert_eq!(pool.status(&stale), None);
    assert!(pool.start_next().is_none());

    let (mut live, input) = b.request();
    let other = pool.enqueue(input).unwrap();
    assert!(pool.start_next().unwrap() == other);
    assert!(!pool.ready(&blocked));
    assert!(pool.ready(&other));
    assert!(Supervisor::default().reaped(&other, Exit::Clean).is_none());
    let input = pool.reaped(&other, Exit::Clean).unwrap();
    let mut body = input.begin(head(&[TYPE])).unwrap();
    assert_eq!(body.write(&data()).unwrap(), http::Flow::Ready);
    drain(&mut live, &b.base);
    assert!(live.preview().is_none());
    body.finish(http::End::Complete).unwrap();
    assert!(matches!(
        live.poll(&b.base),
        Ok(DeliveryStep::Event(Event::Reviewing(_)))
    ));
    assert_eq!(b.closed.load(Ordering::Acquire), 1);

    assert!(pool.start_next().is_none());
    assert!(pool.reaped(&blocked, Exit::Clean).is_none());
    assert!(pool.start_next().unwrap() == fresh);
    assert!(pool.reaped(&blocked, Exit::Failed).is_none());
    assert_eq!(pool.status(&fresh), Some(Status::Starting));
}

#[test]
fn stop_failure_and_shutdown_never_free_unconfirmed_workers() {
    let mut pool = Supervisor::default();
    let mut a = Client::new();
    let mut b = Client::new();
    let mut c = Client::new();
    let (mut cancelled, input) = a.request();
    let first = pool.enqueue(input).unwrap();
    let (mut failed, input) = b.request();
    let second = pool.enqueue(input).unwrap();
    let (mut pending, input) = c.request();
    let third = pool.enqueue(input).unwrap();
    assert!(pool.start_next().unwrap() == first);
    assert!(pool.start_next().unwrap() == second);
    assert_eq!(pool.running(), MAX_WORKERS);
    cancelled.cancel();
    pool.interrupt(&second);
    pool.interrupt(&second);
    b.interrupted(&mut failed);
    for _ in 0..10 {
        assert!(pool.start_next().is_none());
        assert_eq!(pool.status(&first), Some(Status::Stopping));
        assert_eq!(pool.status(&second), Some(Status::Stopping));
        assert_eq!(pool.status(&third), Some(Status::Pending));
    }
    pool.shutdown();
    c.interrupted(&mut pending);
    assert_eq!(pool.running(), MAX_WORKERS);
    for ticket in [&second, &first] {
        assert!(pool.reaped(ticket, Exit::Clean).is_none());
    }
    assert_eq!(pool.running(), 0);
    let (mut late, input) = c.request();
    assert_eq!(pool.enqueue(input).err(), Some(Access::Unavailable));
    c.interrupted(&mut late);
    assert_eq!(a.closed.load(Ordering::Acquire), 1);
    assert_eq!(b.closed.load(Ordering::Acquire), 1);
    assert_eq!(c.closed.load(Ordering::Acquire), 2);
}

#[test]
fn queue_limits_reserve_space_for_peers_and_skip_retired_requests() {
    let mut pool = Supervisor::default();
    let mut a = Client::new();
    let mut b = Client::new();
    let mut c = Client::new();
    let mut turns = Vec::new();
    for owner in [&mut a, &mut b] {
        for _ in 0..2 {
            let (stream, input) = owner.request();
            turns.push((stream, pool.enqueue(input).unwrap()));
        }
        let (mut refused, input) = owner.request();
        assert_eq!(pool.enqueue(input).err(), Some(Access::Unavailable));
        owner.interrupted(&mut refused);
    }
    assert_eq!(turns.len(), MAX_PENDING);
    let (mut refused, input) = c.request();
    assert_eq!(pool.enqueue(input).err(), Some(Access::Unavailable));
    c.interrupted(&mut refused);
    turns[2].0.cancel();
    let (_live, input) = c.request();
    let third = pool.enqueue(input).unwrap();
    assert!(pool.start_next().unwrap() == turns[0].1);
    assert!(pool.start_next().unwrap() == turns[3].1);
    assert!(pool.reaped(&turns[0].1, Exit::Failed).is_none());
    assert!(pool.start_next().unwrap() == third);
    assert!(pool.reaped(&turns[3].1, Exit::Failed).is_none());
    assert!(pool.start_next().unwrap() == turns[1].1);
}

#[test]
fn a_reaped_response_cannot_start_another_setup_or_outlive_its_login() {
    for expire in [false, true] {
        let mut client = Client::new();
        client.select(3);
        let (mut stream, input) = client.request();
        let mut pool = Supervisor::default();
        let ticket = pool.enqueue(input).unwrap();
        assert!(pool.start_next().unwrap() == ticket);
        assert!(pool.ready(&ticket));
        let input = pool.reaped(&ticket, Exit::Clean).unwrap();
        if expire {
            client.now.store(3, Ordering::Release);
            assert_eq!(input.begin(head(&[TYPE])).err(), Some(Failure::NotRunning));
            assert_eq!(stream.poll(&client.base), Err(Failure::CredentialExpired));
        } else {
            let mut other = Supervisor::default();
            assert_eq!(other.enqueue(input).err(), Some(Access::Denied));
            assert!(other.start_next().is_none());
            client.interrupted(&mut stream);
        }
        assert_eq!(client.closed.load(Ordering::Acquire), 1);
    }
}

#[test]
fn setup_deadline_includes_queue_and_ready_time_even_without_editor_polling() {
    for lifetime in [5, 120] {
        let mut pool = Supervisor::default();
        let mut a = Client::new();
        a.select(lifetime);
        let (mut stream, input) = a.request();
        let active = pool.enqueue(input).unwrap();
        let (mut queued, input) = a.request();
        let pending = pool.enqueue(input).unwrap();
        a.now.store(4, Ordering::Release);
        assert!(pool.start_next().unwrap() == active);
        assert!(pool.ready(&active));
        a.now.store(lifetime.min(15), Ordering::Release);
        assert!(pool.reaped(&active, Exit::Clean).is_none());
        assert!(pool.start_next().is_none());
        assert_eq!(pool.status(&pending), None);
        for stream in [&mut stream, &mut queued] {
            let failure = if lifetime == 5 {
                Failure::CredentialExpired
            } else {
                Failure::Interrupted
            };
            assert_eq!(stream.poll(&a.base), Err(failure));
        }
        assert_eq!(a.closed.load(Ordering::Acquire), 2);
    }
}
