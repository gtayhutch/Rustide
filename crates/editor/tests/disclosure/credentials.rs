use super::transport::wait_for;
use super::*;
use rustide_editor::agent::responses::{
    Error,
    credentials::{Account, CredentialBroker, CredentialHost, Permit},
    transport::{Ending, Simulation},
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const TTL: Duration = Duration::from_secs(30);

fn account() -> Account {
    Account::new("visible-user", "local-org", "one-project", "host-service").unwrap()
}

fn selected(broker: CredentialBroker) -> ResponseOptions<CredentialBroker> {
    ResponseOptions::new(broker, CardContext::Selection, Limits::default(), |_| true)
        .with_clock(|| Duration::ZERO)
}

fn direct(log: Host, time: &Arc<AtomicU64>) -> CredentialHost {
    let now = time.clone();
    let mut host =
        CredentialHost::with_clock(move || Duration::from_secs(now.load(Ordering::Acquire)));
    host.select(account(), TTL, move |_| {
        let sender = log.clone();
        Ok(Permit::new(move |request| sender.start(request)))
    })
    .unwrap();
    host
}

#[test]
fn expiry_after_the_journal_sync_discards_the_permit_without_a_send() {
    let dir = fixture();
    let mut worker = dir.worker();
    run(&worker, |s| {
        open(s);
        let time = Arc::new(AtomicU64::new(0));
        let log = Host::default();
        let mut host = direct(log.clone(), &time);
        let calls = std::cell::Cell::new(0);
        let opts = ResponseOptions::new(
            host.broker().unwrap(),
            CardContext::Selection,
            Limits::default(),
            move |_| {
                calls.set(calls.get() + 1);
                if calls.get() == 3 {
                    time.store(TTL.as_secs(), Ordering::Release);
                }
                true
            },
        );
        let prompt = s
            .prepare_tab_response(&current(s), "local-goal", &[], opts)
            .unwrap();
        assert!(matches!(
            prompt.confirm(s, None),
            Err(ReviewError::Response(Error::Access(Access::Expired)))
        ));
        assert!(log.log.lock().unwrap().sent.is_empty());
        assert!(s.interrupted_reviews().unwrap().is_empty());
        assert!(s.tab_review(current(s).id()).unwrap().is_none());
        close(s);
    });
    worker.shutdown().unwrap();
}

#[test]
fn sign_out_stops_a_full_producer_without_disturbing_an_identically_named_host() {
    let dir = fixture();
    std::fs::write(dir.project.join("other"), TEXT).unwrap();
    let mut worker = dir.worker();
    let (sim, control) = Simulation::spawn(b"backpressure", 1, Ending::Stall).unwrap();
    let once = Mutex::new(Some(sim));
    let mut first = CredentialHost::new();
    first
        .select(account(), TTL, move |_| {
            Permit::simulated(once.try_lock().unwrap().take().unwrap())
        })
        .unwrap();
    let log = Host::default();
    let mut second = direct(log.clone(), &Arc::new(AtomicU64::new(0)));
    let a = first.broker().unwrap();
    let b = second.broker().unwrap();
    let (a, b) = run(&worker, move |s| {
        open(s);
        let a = s
            .prepare_tab_response(&current(s), "first", &[], selected(a))
            .unwrap()
            .confirm(s, None)
            .unwrap();
        let view = current(s).view();
        s.open_tab("other").unwrap();
        s.set_view(&current(s), view).unwrap();
        let b = s
            .prepare_tab_response(&current(s), "second", &[], selected(b))
            .unwrap()
            .confirm(s, None)
            .unwrap();
        (a, b)
    });
    wait_for(|| control.backpressured());
    first.sign_out();
    wait_for(|| control.is_finished());
    control.join().unwrap();
    let turn = log.log.lock().unwrap().sent[0].0;
    run(&worker, move |s| {
        let step = s.step_responses().unwrap();
        assert_eq!(step.review, a);
        assert!(matches!(
            step.result,
            Err(ReviewError::Agent(Failure::PermissionRevoked))
        ));
        assert_eq!(s.review_panel(b).unwrap().state, State::Running);
        let Event::Reviewing(p) = deliver(s, b, turn).unwrap() else {
            panic!()
        };
        s.focus_review(s.review_panel(b).unwrap().focus_target())
            .unwrap();
        s.accept_review(&current(s), b, p).unwrap();
        assert_eq!(s.file(a.document).unwrap().document().text(), TEXT);
        assert_eq!(s.file(b.document).unwrap().document().undo_depth(), 1);
        assert!(s.undo(b.document).unwrap());
        assert!(s.interrupted_reviews().unwrap().is_empty());
        close(s);
    });
    assert_eq!(log.log.lock().unwrap().closed, 1);
    worker.shutdown().unwrap();
}

#[test]
fn a_card_approval_cannot_survive_expiry_rotation_or_host_drop() {
    for (reason, abandon) in [
        (Failure::CredentialExpired, false),
        (Failure::PermissionRevoked, false),
        (Failure::PermissionRevoked, true),
    ] {
        let dir = fixture();
        let mut worker = dir.worker();
        let now = Arc::new(AtomicU64::new(0));
        let log = Host::default();
        let mut host = direct(log.clone(), &now);
        let broker = host.broker().unwrap();
        let (task, id, p) = run(&worker, move |s| {
            open(s);
            let mut plan = s.plan().unwrap();
            let task = plan.create("local task", "change").unwrap();
            s.save_plan(&mut plan).unwrap();
            let focus = plan.focus_card(task).unwrap();
            let prompt = s
                .prepare_card_response(&plan, focus, &current(s), selected(broker))
                .unwrap();
            assert_eq!(
                prompt.disclosure().recipients().unwrap().project(),
                "one-project"
            );
            let id = prompt.confirm(s, Some(&plan)).unwrap();
            let turn = log.log.lock().unwrap().sent[0].0;
            let Event::Reviewing(p) = deliver(s, id, turn).unwrap() else {
                panic!()
            };
            assert_eq!(log.log.lock().unwrap().closed, 1);
            s.focus_review(s.review_panel(id).unwrap().focus_target())
                .unwrap();
            (task, id, p)
        });
        if reason == Failure::CredentialExpired {
            now.store(TTL.as_secs(), Ordering::Release);
        } else if abandon {
            drop(host);
        } else {
            host.select(account(), TTL, |_| panic!("replacement issuer"))
                .unwrap();
        }
        run(&worker, move |s| {
            assert!(
                matches!(s.accept_review(&current(s),id,p),Err(ReviewError::Agent(f)) if f==reason)
            );
            let panel = s.review_panel(id).unwrap();
            assert!(panel.diff.is_none());
            assert_eq!(panel.state, State::Failed(reason));
            assert_eq!(panel.meter.output_tokens, Some(10));
            assert_eq!(s.file(id.document).unwrap().document().undo_depth(), 0);
            assert!(!s.request_close(id.document).unwrap().has_recovery());
            for slot in 0..rustide_editor::workspace::RECOVERY_SLOTS {
                assert!(s.inspect(slot).unwrap().is_none());
            }
            assert!(s.interrupted_reviews().unwrap().is_empty());
            let mut plan = s.plan().unwrap();
            s.save_plan(&mut plan).unwrap();
            assert_eq!(
                plan.task(task).unwrap().attempts()[0].outcome(),
                Outcome::Failed
            );
            close(s);
        });
        worker.shutdown().unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.project.join("file")).unwrap(),
            TEXT
        );
    }
}

#[test]
fn only_an_uncertain_handoff_leaves_a_notice_and_no_private_fields_are_recorded() {
    use std::error::Error as _;
    let dir = fixture();
    let mut worker = dir.worker();
    let calls = Arc::new(AtomicU64::new(0));
    let issued = calls.clone();
    let marker = "private-service-diagnostic";
    let private = [
        "local-goal",
        "visible-user",
        "local-org",
        "one-project",
        "host-service",
        "service_started",
        marker,
    ];
    run(&worker, move |s| {
        open(s);
        for sent in [false, true] {
            let mut host = CredentialHost::new();
            let counter = issued.clone();
            host.select(account(), TTL, move |_| {
                if !sent {
                    return Err(Access::Uncertain);
                }
                let count = counter.clone();
                Ok(Permit::new(move |request| {
                    assert!(request.body().contains("service_started"));
                    count.fetch_add(1, Ordering::AcqRel);
                    Err::<Delivery, _>(marker).map_err(|_| Access::Uncertain)
                }))
            })
            .unwrap();
            let prompt = s
                .prepare_tab_response(
                    &current(s),
                    "local-goal",
                    &[],
                    selected(host.broker().unwrap()),
                )
                .unwrap();
            let error = prompt.confirm(s, None).unwrap_err();
            let expected = if sent {
                Access::Uncertain
            } else {
                Access::Unavailable
            };
            assert!(
                matches!(error,ReviewError::Response(Error::Access(actual)) if actual==expected)
            );
            assert!(error.source().is_none());
            let display = format!("{error} {error:?}");
            assert!(private.iter().all(|field| !display.contains(field)));
            assert_eq!(s.interrupted_reviews().unwrap().len(), usize::from(sent));
        }
        close(s);
    });
    worker.shutdown().unwrap();
    let folder = std::fs::read_dir(&dir.home)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let log = std::fs::read(folder.join("attempts")).unwrap();
    for field in private {
        assert!(
            !log.windows(field.len())
                .any(|bytes| bytes == field.as_bytes())
        );
    }
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let notices = s.interrupted_reviews().unwrap();
        assert_eq!(notices.len(), 1);
        assert!(s.step_responses().is_none());
        s.acknowledge_interruption(&notices[0]).unwrap();
    });
    worker.shutdown().unwrap();
    assert_eq!(calls.load(Ordering::Acquire), 1);
}

#[test]
fn the_last_credential_clock_cannot_bypass_a_changed_file_policy() {
    use std::sync::atomic::AtomicBool;
    let dir = fixture();
    let mut worker = dir.worker();
    run(&worker, |s| {
        open(s);
        let armed = Arc::new(AtomicBool::new(false));
        let allowed = Arc::new(AtomicBool::new(true));
        let (clock, policy) = (armed.clone(), allowed.clone());
        let mut host = CredentialHost::with_clock(move || {
            if clock.swap(false, Ordering::AcqRel) {
                policy.store(false, Ordering::Release);
            }
            Duration::ZERO
        });
        host.select(account(), TTL, |_| {
            Ok(Permit::new(|_| panic!("scope changed")))
        })
        .unwrap();
        let count = std::cell::Cell::new(0);
        let options = ResponseOptions::new(
            host.broker().unwrap(),
            CardContext::Selection,
            Limits::default(),
            move |_| {
                count.set(count.get() + 1);
                if count.get() == 3 {
                    armed.store(true, Ordering::Release);
                }
                allowed.load(Ordering::Acquire)
            },
        );
        let prompt = s
            .prepare_tab_response(&current(s), "edit", &[], options)
            .unwrap();
        assert!(matches!(
            prompt.confirm(s, None),
            Err(ReviewError::Response(Error::Agent(
                Failure::PermissionRevoked
            )))
        ));
        assert!(s.interrupted_reviews().unwrap().is_empty());
        close(s);
    });
    worker.shutdown().unwrap();
}
