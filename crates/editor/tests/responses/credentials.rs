use super::*;
use rustide_editor::agent::responses::credentials::{
    Account, CredentialBroker, CredentialHost, Permit,
};

fn account(project: &str) -> Account {
    Account::new("local-user", "team", project, "review-service").unwrap()
}

fn with_time(clock: &Arc<AtomicU64>) -> CredentialHost {
    let elapsed = clock.clone();
    CredentialHost::with_clock(move || Duration::from_secs(elapsed.load(Ordering::Acquire)))
}

fn request(host: &mut CredentialHost, base: &Snapshot) -> Disclosure<CredentialBroker> {
    Disclosure::prepare(
        base,
        13..28,
        GOAL,
        &[],
        Limits::default(),
        host.broker().unwrap(),
    )
    .unwrap()
}

#[test]
fn same_labels_after_rotation_never_resurrect_a_pending_send() {
    let base = Document::new(TEXT).snapshot();
    let mut host = CredentialHost::new();
    host.select(account("project"), Duration::from_secs(30), |_| {
        panic!("stale authorization")
    })
    .unwrap();
    let old = request(&mut host, &base);
    let previous = old.revocation();
    host.select(account("other"), Duration::from_secs(30), |_| {
        panic!("wrong project")
    })
    .unwrap();
    host.select(account("project"), Duration::from_secs(30), ready)
        .unwrap();
    let mut fresh = request(&mut host, &base).confirm(&base, 13..28).unwrap();
    assert!(matches!(
        old.confirm(&base, 13..28),
        Err(Error::Agent(Failure::PermissionRevoked))
    ));
    assert!(!previous.revoke());
    assert_eq!(fresh.tick(&base), Ok(State::Running));
}

#[test]
fn expiry_during_host_authorization_prevents_a_body_handoff() {
    let base = Document::new(TEXT).snapshot();
    let time = Arc::new(AtomicU64::new(10));
    let mut host = with_time(&time);
    host.select(account("project"), Duration::from_secs(5), move |_| {
        time.store(15, Ordering::Release);
        Ok(Permit::new(|_| panic!("expired request")))
    })
    .unwrap();
    let prompt = request(&mut host, &base);
    assert!(matches!(
        prompt.confirm(&base, 13..28),
        Err(Error::Access(Access::Expired))
    ));
}

fn ready(_: &Account) -> Result<Permit, Access> {
    Ok(Permit::new(|_| Ok(Delivery::direct(|| {}))))
}

#[test]
fn revoking_inside_the_authorization_clock_never_contacts_the_issuer() {
    let armed = Arc::new(Mutex::new(
        None::<rustide_editor::agent::responses::Revocation>,
    ));
    let clock = armed.clone();
    let mut host = CredentialHost::with_clock(move || {
        if let Some(signal) = clock.lock().unwrap().take() {
            assert!(signal.revoke());
        }
        Duration::ZERO
    });
    host.select(account("project"), Duration::from_secs(5), |_| {
        panic!("issuer contacted")
    })
    .unwrap();
    let base = Document::new(TEXT).snapshot();
    let pending = request(&mut host, &base);
    *armed.lock().unwrap() = Some(pending.revocation());
    assert!(pending.confirm(&base, 13..28).is_err());
}

#[test]
fn overlapping_clock_reads_do_not_revoke_a_newer_sample() {
    use std::sync::mpsc::sync_channel;
    let (entered, sampled) = sync_channel(1);
    let (resume, gate) = sync_channel(1);
    let gate = Mutex::new(gate);
    let ticks = Arc::new(AtomicU64::new(0));
    let clock = ticks.clone();
    let guard = Duration::from_secs(10);
    let mut host = CredentialHost::with_clock(move || {
        let now = clock.fetch_add(1, Ordering::Relaxed);
        if now == 2 {
            entered.try_send(()).unwrap();
            gate.lock().unwrap().recv_timeout(guard).unwrap();
        }
        Duration::from_secs(now)
    });
    host.select(account("project"), Duration::from_secs(100), ready)
        .unwrap();
    let base = Document::new(TEXT).snapshot();
    let pending = request(&mut host, &base);
    let first = std::thread::spawn(move || pending.confirm(&base, 13..28).map(|_| ()));
    sampled.recv_timeout(guard).unwrap();
    drop(host.broker().unwrap());
    resume.send(()).unwrap();
    first.join().unwrap().unwrap();
    assert!(host.broker().is_ok());
}

#[test]
fn recipients_are_local_and_the_permit_is_issued_only_for_a_confirmed_body() {
    let mut host = CredentialHost::new();
    let base = Document::new(TEXT).snapshot();
    assert!(matches!(host.broker(), Err(Access::Missing)));
    let calls = Arc::new(AtomicU64::new(0));
    let count = calls.clone();
    let sent = Arc::new(Mutex::new(None));
    let destination = sent.clone();
    host.select(
        account("work-project"),
        Duration::from_secs(30),
        move |scope| {
            assert_eq!(scope.project(), "work-project");
            count.fetch_add(1, Ordering::Relaxed);
            let destination = destination.clone();
            Ok(Permit::new(move |dispatch| {
                assert_eq!(dispatch.endpoint(), ENDPOINT);
                assert_eq!(dispatch.model(), MODEL);
                *destination.lock().unwrap() = Some((dispatch.turn(), dispatch.body().to_owned()));
                Ok(Delivery::direct(|| {}))
            }))
        },
    )
    .unwrap();
    assert_eq!(host.broker().unwrap().authorize(), Err(Access::Denied));
    drop(request(&mut host, &base));
    let prompt = request(&mut host, &base);
    let recipients = prompt.recipients().unwrap();
    assert_eq!(prompt.account(), "local-user");
    for label in [
        recipients.user(),
        recipients.organization(),
        recipients.project(),
        recipients.service(),
    ] {
        assert!(!prompt.body().contains(label));
    }
    assert_eq!(recipients.organization(), "team");
    assert_eq!(recipients.service(), "review-service");
    let body = prompt.body().to_owned();
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    let stream = prompt.confirm(&base, 13..28).unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    let (turn, wire) = sent.lock().unwrap().take().unwrap();
    assert_eq!(stream.turn(), turn);
    assert!(body == wire);
}

#[test]
fn invalid_labels_lifetimes_and_full_hosts_fail_closed() {
    use rustide_editor::agent::responses::credentials::{MAX_LIFETIME, MAX_REQUESTS};
    for bad in [
        "",
        "has spaces",
        "line\nbreak",
        &"x".repeat(65),
        &format!("sk-{}", "x".repeat(24)),
    ] {
        for i in 0..4 {
            let mut labels = ["name", "org", "project", "service"];
            labels[i] = bad;
            assert!(Account::new(labels[0], labels[1], labels[2], labels[3]).is_err());
        }
    }
    let base = Document::new(TEXT).snapshot();
    let mut host = CredentialHost::new();
    for invalid in [Duration::ZERO, MAX_LIFETIME + Duration::from_nanos(1)] {
        host.select(account("first"), MAX_LIFETIME, ready).unwrap();
        let old = request(&mut host, &base);
        assert_eq!(
            host.select(account("next"), invalid, ready),
            Err(Access::Expired)
        );
        assert!(matches!(host.broker(), Err(Access::Missing)));
        assert!(old.confirm(&base, 13..28).is_err());
    }
    host.select(account("first"), MAX_LIFETIME, ready).unwrap();
    let mut slots: Vec<_> = (0..MAX_REQUESTS)
        .map(|_| request(&mut host, &base))
        .collect();
    let mut stream = slots.pop().unwrap().confirm(&base, 13..28).unwrap();
    let handle = slots[0].revocation();
    assert!(matches!(host.broker(), Err(Access::Unavailable)));
    stream.cancel();
    slots.push(request(&mut host, &base));
    drop(slots);
    assert!(!handle.revoke());
    assert!(host.broker().is_ok());
}

#[test]
fn expired_or_regressed_authority_never_recovers_until_reselected() {
    for sample in [4, 10, 11, u64::MAX] {
        let now = Arc::new(AtomicU64::new(5));
        let mut host = with_time(&now);
        let base = Document::new(TEXT).snapshot();
        host.select(account("a"), Duration::from_secs(5), |_| {
            panic!("expired issuer")
        })
        .unwrap();
        let pending = request(&mut host, &base);
        now.store(sample, Ordering::Release);
        assert!(matches!(
            pending.confirm(&base, 13..28),
            Err(Error::Access(Access::Expired))
        ));
        now.store(6, Ordering::Release);
        assert!(matches!(host.broker(), Err(Access::Expired)));
        host.select(account("a"), Duration::from_secs(5), ready)
            .unwrap();
        let mut stream = request(&mut host, &base).confirm(&base, 13..28).unwrap();
        now.store(11, Ordering::Release);
        assert_eq!(stream.tick(&base), Err(Failure::CredentialExpired));
        assert_eq!(stream.state(), State::Failed(Failure::CredentialExpired));
    }
}

#[test]
fn an_untrusted_diagnostic_never_crosses_the_host_error_boundary() {
    use std::error::Error as _;
    let base = Document::new(TEXT).snapshot();
    for reason in [
        Access::Missing,
        Access::Denied,
        Access::Expired,
        Access::Unavailable,
        Access::RateLimited,
        Access::Uncertain,
    ] {
        for sent in [false, true] {
            let mut host = CredentialHost::new();
            host.select(
                account("work-project"),
                Duration::from_secs(20),
                move |_| {
                    let private = String::from("sensitive-issuer-detail");
                    if sent {
                        Ok(Permit::new(move |d| {
                            let raw = format!("{private} {}", d.body());
                            Err::<Delivery, _>(raw).map_err(|_| reason)
                        }))
                    } else {
                        Err(private).map_err(|_| reason)
                    }
                },
            )
            .unwrap();
            let error = request(&mut host, &base)
                .confirm(&base, 13..28)
                .err()
                .unwrap();
            let expected = if reason == Access::Uncertain && !sent {
                Access::Unavailable
            } else {
                reason
            };
            assert_eq!(error, Error::Access(expected));
            let public = format!("{error} {error:?}");
            for marker in [
                "sensitive-issuer-detail",
                "work-project",
                "local-user",
                "review-service",
                "service_started",
                GOAL,
            ] {
                assert!(!public.contains(marker));
            }
            assert!(error.source().is_none());
        }
    }
}
