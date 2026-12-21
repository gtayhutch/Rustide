#![forbid(unsafe_code)]
#![cfg(feature = "local-files")]

#[path = "disclosure/credentials.rs"]
mod credentials;
#[path = "support/envelopes.rs"]
mod envelopes;
#[path = "disclosure/http.rs"]
mod http;
#[path = "disclosure/scheduler.rs"]
mod scheduler;
mod support;
#[path = "disclosure/transport.rs"]
mod transport;
use rustide_editor::agent::responses::{Decoder, framing};
use rustide_editor::agent::{
    Event, Failure, Limits, State, TurnId,
    responses::{Access, Broker, Delivery, Dispatch, Packet},
};
use rustide_editor::planning::Outcome;
use rustide_editor::workspace::{
    CardContext, ResponseOptions, ReviewError, ReviewId, Session, Tab, ViewState,
};
use rustide_editor::workspace::{CloseChoice, ResponsePrompt, TabClose};
use std::path::Path;
use std::sync::{Arc, Mutex};
use support::{Fixture, run};

const TEXT: &str = "private service_started other";
const EDIT: &str = r#"{"replacement":"service_healthy"}"#;

#[derive(Default)]
struct Log {
    auth: usize,
    sent: Vec<(TurnId, String)>,
    closed: usize,
}
#[derive(Default, Clone)]
struct Host {
    log: Arc<Mutex<Log>>,
    denied: Option<Access>,
    after_auth: Option<Arc<dyn Fn() + Send + Sync>>,
    uncertain: bool,
}
impl Broker for Host {
    fn account(&self) -> &str {
        "fixture"
    }
    fn authorize(&mut self) -> Result<(), Access> {
        self.log.lock().unwrap().auth += 1;
        if let Some(callback) = &self.after_auth {
            callback();
        }
        self.denied.map_or(Ok(()), Err)
    }
    fn start(self, d: Dispatch<'_>) -> Result<Delivery, Access> {
        self.log
            .lock()
            .unwrap()
            .sent
            .push((d.turn(), d.body().to_owned()));
        if self.uncertain {
            return Err(Access::Uncertain);
        }
        Ok(Delivery::direct(move || {
            self.log.lock().unwrap().closed += 1
        }))
    }
}

fn options(host: &Host) -> ResponseOptions<Host> {
    ResponseOptions::new(
        host.clone(),
        CardContext::Selection,
        Limits::default(),
        |path| path == Path::new("file"),
    )
}
fn current(s: &Session) -> Tab {
    s.tab(s.active_tab().unwrap()).unwrap()
}
fn open(s: &mut Session) {
    s.open_tab("file").unwrap();
    s.set_view(
        &current(s),
        ViewState {
            anchor: 23,
            cursor: 8,
            ..ViewState::default()
        },
    )
    .unwrap();
}
fn fixture() -> Fixture {
    let dir = Fixture::new();
    std::fs::write(dir.project.join("file"), TEXT).unwrap();
    dir
}
fn deliver(s: &mut Session, id: ReviewId, turn: TurnId) -> Result<Event, ReviewError> {
    s.receive_response(id, turn, 0, Packet::Delta(EDIT))?;
    s.receive_response(id, turn, 1, Packet::TextDone(EDIT))?;
    s.receive_response(
        id,
        turn,
        2,
        Packet::Completed {
            text: EDIT,
            input_tokens: 60,
            output_tokens: 10,
            cached_tokens: None,
        },
    )
}

#[test]
fn disclosed_card_uses_the_durable_review_and_normal_undo_path() {
    let dir = fixture();
    let mut worker = dir.worker();
    run(&worker, |s| {
        open(s);
        let mut plan = s.plan().unwrap();
        let task = plan.create("Local title", "Wait for db").unwrap();
        plan.task_mut(task)
            .unwrap()
            .add_check("Require health")
            .unwrap();
        plan.task_mut(task)
            .unwrap()
            .add_check("private check")
            .unwrap();
        s.save_plan(&mut plan).unwrap();
        let host = Host::default();
        let mut opts = options(&host);
        opts.include_check(0).unwrap();
        let focus = plan.focus_card(task).unwrap();
        let prompt = s
            .prepare_card_response(&plan, focus, &current(s), opts)
            .unwrap();
        assert_eq!(prompt.task(), Some(task));
        assert_eq!(prompt.title(), Some("Local title"));
        assert_eq!(prompt.path(), Path::new("file"));
        let request = prompt.disclosure();
        assert_eq!(request.selection(), "service_started");
        assert_eq!(
            request.goal(),
            "Wait for db\n\nAcceptance check\nRequire health"
        );
        assert_eq!(request.account(), "fixture");
        let body = request.body().to_owned();
        assert!(
            !body.contains("private") && !body.contains("Local title") && !body.contains("other")
        );
        assert_eq!(host.log.lock().unwrap().auth, 0);
        let id = prompt.confirm(s, Some(&plan)).unwrap();
        let (turn, wire) = host.log.lock().unwrap().sent[0].clone();
        assert!(body == wire);
        assert_eq!(turn.run, id.run);
        assert!(id.run.attempt_number().is_some());
        assert_eq!(s.review_panel(id).unwrap().task, Some(task));
        assert!(s.advance_review(id).is_err());
        assert!(s.instruct_review(id, "Change context").is_err());
        let Event::Reviewing(proposal) = deliver(s, id, turn).unwrap() else {
            panic!()
        };
        let panel = s.review_panel(id).unwrap();
        assert_eq!(panel.diff.as_ref().unwrap().after(), "service_healthy");
        assert!(s.accept_review(&current(s), id, proposal).is_err());
        s.focus_review(panel.focus_target()).unwrap();
        s.accept_review(&current(s), id, proposal).unwrap();
        assert_eq!(
            s.file(id.document).unwrap().document().text(),
            "private service_healthy other"
        );
        assert!(s.undo(id.document).unwrap());
        assert_eq!(s.file(id.document).unwrap().document().text(), TEXT);
        s.save_plan(&mut plan).unwrap();
        assert_eq!(
            plan.task(task).unwrap().attempts()[0].outcome(),
            Outcome::Accepted
        );
        assert_eq!(host.log.lock().unwrap().closed, 1);
        let TabClose::NeedsDecision(request) = s.close_tab(id.document).unwrap() else {
            panic!("the protected draft remains after undo")
        };
        assert!(!request.is_dirty() && request.has_recovery());
        assert_eq!(
            s.inspect(0).unwrap().unwrap().text(),
            "private service_healthy other"
        );
        assert!(s.close(request, CloseChoice::Discard).unwrap());
    });
    worker.shutdown().unwrap();
}

#[test]
fn full_recovery_refuses_approval_without_applying_or_publishing_success() {
    use rustide_editor::workspace::{FileError, RECOVERY_SLOTS};
    let dir = fixture();
    let mut worker = dir.worker();
    run(&worker, |s| {
        for slot in 0..RECOVERY_SLOTS {
            let id = s.open_tab("file").unwrap();
            s.replace(id, 0..0, &slot.to_string()).unwrap();
            s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
                .unwrap();
        }
        open(s);
        let doc = current(s).id();
        s.replace(doc, 0..0, "redo ").unwrap();
        assert!(s.undo(doc).unwrap());
        let mut plan = s.plan().unwrap();
        let task = plan.create("Local title", "Wait for db").unwrap();
        s.save_plan(&mut plan).unwrap();
        let host = Host::default();
        let focus = plan.focus_card(task).unwrap();
        let prompt = s
            .prepare_card_response(&plan, focus, &current(s), options(&host))
            .unwrap();
        let id = prompt.confirm(s, Some(&plan)).unwrap();
        let turn = host.log.lock().unwrap().sent[0].0;
        let Event::Reviewing(proposal) = deliver(s, id, turn).unwrap() else {
            panic!()
        };
        s.focus_review(s.review_panel(id).unwrap().focus_target())
            .unwrap();
        let before = current(s);
        assert!(matches!(
            s.accept_review(&before, id, proposal),
            Err(ReviewError::File(FileError::JournalFull))
        ));
        assert!(s.accept_review(&before, id, proposal).is_err());
        assert!(s.accept_review(&current(s), id, proposal).is_err());
        assert_eq!(
            s.review_panel(id).unwrap().state,
            State::Failed(Failure::RecoveryFailed)
        );
        assert!(s.interrupted_reviews().unwrap().is_empty());
        assert_eq!(current(s).view(), before.view());
        let file = s.file(doc).unwrap().document();
        assert_eq!(file.text(), TEXT);
        assert_eq!(file.revision(), before.revision());
        assert_eq!((file.undo_depth(), file.redo_depth()), (0, 1));
        for slot in 0..RECOVERY_SLOTS {
            assert_eq!(
                s.inspect(slot).unwrap().unwrap().text(),
                format!("{slot}{TEXT}")
            );
        }
        s.save_plan(&mut plan).unwrap();
        assert_eq!(
            plan.task(task).unwrap().attempts()[0].outcome(),
            Outcome::Failed
        );
        assert!(s.redo(doc).unwrap());
        assert_eq!(
            s.file(doc).unwrap().document().text(),
            format!("redo {TEXT}")
        );
        close(s);
    });
    worker.shutdown().unwrap();
    assert_eq!(
        std::fs::read(dir.project.join("file")).unwrap(),
        TEXT.as_bytes()
    );
}

fn tab_prompt(s: &mut Session, host: &Host) -> ResponsePrompt<Host> {
    s.prepare_tab_response(
        &current(s),
        "change startup",
        &["limit to selection"],
        options(host),
    )
    .unwrap()
}

fn close(s: &mut Session) {
    while let Some(id) = s.active_tab() {
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
    }
}

#[test]
fn a_new_prompt_focus_transfer_selection_change_or_undo_requires_new_consent() {
    let dir = fixture();
    let mut worker = dir.worker();
    run(&worker, |s| {
        open(s);
        let host = Host::default();
        let old = tab_prompt(s, &host);
        let next = tab_prompt(s, &host);
        assert!(old.confirm(s, None).is_err());
        s.leave_review();
        assert!(next.confirm(s, None).is_err());
        let old = tab_prompt(s, &host);
        let tab = current(s);
        s.set_view(&tab, ViewState::default()).unwrap();
        s.set_view(&current(s), tab.view()).unwrap();
        assert!(old.confirm(s, None).is_err());
        let old = tab_prompt(s, &host);
        s.replace(tab.id(), 0..0, "x").unwrap();
        s.undo(tab.id()).unwrap();
        assert!(old.confirm(s, None).is_err());
        assert_eq!(host.log.lock().unwrap().auth, 0);
        assert!(s.interrupted_reviews().unwrap().is_empty());
        close(s);
    });
    worker.shutdown().unwrap();
}

#[test]
fn different_or_edited_card_cannot_release_an_old_request() {
    let dir = fixture();
    let mut worker = dir.worker();
    run(&worker, |s| {
        open(s);
        let mut p = s.plan().unwrap();
        let task = p.create("title", "old goal").unwrap();
        s.save_plan(&mut p).unwrap();
        let host = Host::default();
        let focus = p.focus_card(task).unwrap();
        let prompt = s
            .prepare_card_response(&p, focus, &current(s), options(&host))
            .unwrap();
        p.task_mut(task).unwrap().rename("new title").unwrap();
        assert!(prompt.confirm(s, Some(&p)).is_err());
        let focus = p.focus_card(task).unwrap();
        assert!(matches!(
            s.prepare_card_response(&p, focus, &current(s), options(&host)),
            Err(ReviewError::SaveCardFirst)
        ));
        s.save_plan(&mut p).unwrap();
        let focus = p.focus_card(task).unwrap();
        let prompt = s
            .prepare_card_response(&p, focus, &current(s), options(&host))
            .unwrap();
        assert!(prompt.confirm(s, None).is_err());
        assert_eq!(host.log.lock().unwrap().auth, 0);
        close(s);
    });
    worker.shutdown().unwrap();
}

#[test]
fn hard_links_hidden_files_and_host_exclusions_are_denied() {
    let dir = fixture();
    for name in [".env", "id_rsa", "cert.PEM", "normal"] {
        std::fs::write(dir.project.join(name), TEXT).unwrap();
    }
    std::fs::hard_link(dir.project.join("file"), dir.project.join("alias")).unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let host = Host::default();
        for name in [".env", "id_rsa", "cert.PEM", "normal", "file"] {
            s.open_tab(name).unwrap();
            let opts =
                ResponseOptions::new(host.clone(), CardContext::Caret, Limits::default(), |p| {
                    p != Path::new("normal")
                });
            assert!(
                s.prepare_tab_response(&current(s), "insert", &[], opts)
                    .is_err()
            );
            close(s);
        }
        assert_eq!(host.log.lock().unwrap().auth, 0);
    });
    worker.shutdown().unwrap();
}

#[test]
fn changed_permissions_or_disk_during_authorization_cannot_disclose_content() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = fixture();
    let path = dir.project.join("file");
    let mut worker = dir.worker();
    run(&worker, move |s| {
        open(s);
        let permitted = Arc::new(AtomicBool::new(true));
        let switch = permitted.clone();
        let host = Host {
            after_auth: Some(Arc::new(move || switch.store(false, Ordering::SeqCst))),
            ..Host::default()
        };
        let opts = ResponseOptions::new(
            host.clone(),
            CardContext::Selection,
            Limits::default(),
            move |_| permitted.load(Ordering::SeqCst),
        );
        let prompt = s
            .prepare_tab_response(&current(s), "replace", &[], opts)
            .unwrap();
        assert!(matches!(
            prompt.confirm(s, None),
            Err(ReviewError::Ineligible)
        ));
        assert_eq!(host.log.lock().unwrap().sent.len(), 0);
        let host = Host {
            after_auth: Some(Arc::new(move || std::fs::write(&path, "external").unwrap())),
            ..Host::default()
        };
        assert!(tab_prompt(s, &host).confirm(s, None).is_err());
        let record = host.log.lock().unwrap();
        assert_eq!(record.auth, 1);
        assert!(record.sent.is_empty());
        assert!(s.interrupted_reviews().unwrap().is_empty());
        assert!(s.tab_review(current(s).id()).unwrap().is_none());
        close(s);
    });
    worker.shutdown().unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.project.join("file")).unwrap(),
        "external"
    );
}

#[test]
fn unsaved_tab_shares_only_the_current_selection_and_manual_edits_cancel_the_stream() {
    let dir = fixture();
    let mut worker = dir.worker();
    run(&worker, |s| {
        open(s);
        let host = Host::default();
        let doc = current(s).id();
        s.replace(doc, 8..23, "unsaved").unwrap();
        s.set_view(
            &current(s),
            ViewState {
                anchor: 8,
                cursor: 15,
                ..ViewState::default()
            },
        )
        .unwrap();
        let prompt = tab_prompt(s, &host);
        assert_eq!(prompt.disclosure().selection(), "unsaved");
        assert!(prompt.disclosure().body().contains("limit to selection"));
        let id = prompt.confirm(s, None).unwrap();
        let turn = host.log.lock().unwrap().sent[0].0;
        assert_eq!(s.tick_response(id).unwrap(), State::Running);
        s.receive_response(id, turn, 0, Packet::Delta("half"))
            .unwrap();
        s.replace(doc, 0..0, "manual ").unwrap();
        assert_eq!(
            s.review_panel(id).unwrap().state,
            State::Failed(Failure::StaleDocument)
        );
        assert!(
            s.receive_response(id, turn, 1, Packet::TextDone("half"))
                .is_err()
        );
        let log = host.log.lock().unwrap();
        assert_eq!(log.closed, 1);
        assert!(log.sent[0].1.contains("unsaved"));
        assert!(!log.sent[0].1.contains("service_started"));
        assert!(
            s.file(doc)
                .unwrap()
                .document()
                .text()
                .starts_with("manual ")
        );
        close(s);
    });
    worker.shutdown().unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.project.join("file")).unwrap(),
        TEXT
    );
}

// A fixed fixture vocabulary, never a decoder for production JSON.
struct FixtureDecoder;
impl Decoder for FixtureDecoder {
    fn decode<'a>(&'a mut self, e: framing::Event<'a>) -> Result<Option<Packet<'a>>, Failure> {
        match (e.name, e.data) {
            (Some("response.created"), "fixture") => Ok(None),
            (Some("response.output_text.delta"), EDIT) => Ok(Some(Packet::Delta(e.data))),
            (Some("response.output_text.done"), EDIT) => Ok(Some(Packet::TextDone(e.data))),
            (Some("response.completed"), EDIT) => Ok(Some(Packet::Completed {
                text: e.data,
                input_tokens: 45,
                output_tokens: 8,
                cached_tokens: None,
            })),
            _ => Err(Failure::UnexpectedFrame),
        }
    }
}

fn bytes() -> String {
    format!(
        ": fixture\r\nevent: response.created\r\ndata: fixture\r\n\r\nevent: response.output_text.delta\r\ndata: {EDIT}\r\n\r\nevent: response.output_text.done\r\ndata: {EDIT}\r\n\r\nevent: response.completed\r\ndata: {EDIT}\r\n\r\n"
    )
}

fn framed(s: &mut Session, host: &Host) -> (ReviewId, TurnId) {
    let opts = options(host).framed(FixtureDecoder);
    let id = s
        .prepare_tab_response(&current(s), "change", &[], opts)
        .unwrap()
        .confirm(s, None)
        .unwrap();
    let turn = host.log.lock().unwrap().sent.last().unwrap().0;
    (id, turn)
}

fn feed(s: &mut Session, id: ReviewId, turn: TurnId, mut bytes: &[u8]) -> Result<(), ReviewError> {
    while !bytes.is_empty() {
        let before = bytes.len();
        s.receive_response_bytes(id, turn, Some(&mut bytes))?;
        assert!(bytes.len() < before);
        assert!(s.review_panel(id).unwrap().diff.is_none());
    }
    Ok(())
}

#[test]
fn json_response_reaches_a_focused_card_only_after_eof() {
    let dir = fixture();
    let mut worker = dir.worker();
    run(&worker, |s| {
        open(s);
        let host = Host::default();
        let mut plan = s.plan().unwrap();
        let task = plan.create("Review", "Wait for database").unwrap();
        s.save_plan(&mut plan).unwrap();
        let focus = plan.focus_card(task).unwrap();
        let opts = options(&host).framed(rustide_editor::agent::responses::JsonDecoder::default());
        let id = s
            .prepare_card_response(&plan, focus, &current(s), opts)
            .unwrap()
            .confirm(s, Some(&plan))
            .unwrap();
        let turn = host.log.lock().unwrap().sent[0].0;
        for chunk in envelopes::wire(&envelopes::records()).as_bytes().chunks(3) {
            feed(s, id, turn, chunk).unwrap();
        }
        let Event::Reviewing(proposal) = s.receive_response_bytes(id, turn, None).unwrap() else {
            panic!()
        };
        let panel = s.review_panel(id).unwrap();
        assert_eq!(panel.task, Some(task));
        assert_eq!(panel.diff.as_ref().unwrap().after(), "service_healthy");
        assert!(s.accept_review(&current(s), id, proposal).is_err());
        s.focus_review(panel.focus_target()).unwrap();
        s.accept_review(&current(s), id, proposal).unwrap();
        assert!(s.undo(id.document).unwrap());
        assert_eq!(s.file(id.document).unwrap().document().text(), TEXT);
        s.save_plan(&mut plan).unwrap();
        assert_eq!(
            plan.task(task).unwrap().attempts()[0].outcome(),
            Outcome::Accepted
        );
        assert_eq!(host.log.lock().unwrap().closed, 1);
        close(s);
    });
    worker.shutdown().unwrap();
}

#[test]
fn fragmented_events_require_matching_completion_and_clean_eof() {
    let dir = fixture();
    let mut worker = dir.worker();
    run(&worker, |s| {
        open(s);
        let host = Host::default();
        let (old, previous) = framed(s, &host);
        feed(s, old, previous, b"data: partial").unwrap();
        s.cancel_review(old).unwrap();
        assert!(s.receive_response_bytes(old, previous, None).is_err());
        let (id, turn) = framed(s, &host);
        assert!(s.receive_response(id, previous, 0, Packet::Failed).is_err());
        let mut stale = b"corrupt".as_slice();
        assert!(
            s.receive_response_bytes(id, previous, Some(&mut stale))
                .is_err()
        );
        assert_eq!(stale, b"corrupt");
        for piece in bytes().as_bytes().chunks(1) {
            feed(s, id, turn, piece).unwrap();
        }
        assert_eq!(s.review_panel(id).unwrap().state, State::Running);
        let Event::Reviewing(proposal) = s.receive_response_bytes(id, turn, None).unwrap() else {
            panic!()
        };
        assert_eq!(
            s.review_panel(id).unwrap().diff.unwrap().after(),
            "service_healthy"
        );
        assert!(s.receive_response_bytes(id, turn, None).is_err());
        s.reject_review(id, proposal).unwrap();
        assert_eq!(host.log.lock().unwrap().closed, 2);
        assert!(s.interrupted_reviews().unwrap().is_empty());
        close(s);
    });
    worker.shutdown().unwrap();
}

#[test]
fn truncation_bad_trailers_and_invalid_frames_leave_no_candidate() {
    let dir = fixture();
    let mut worker = dir.worker();
    run(&worker, |s| {
        open(s);
        let host = Host::default();
        for data in [
            bytes()
                .split("event: response.completed")
                .next()
                .unwrap()
                .to_string(),
            bytes() + "data: incomplete",
            bytes() + "event: second\ndata: extra\n\n",
            "data: wrong\n\n".to_owned(),
            "retry: 1000\n\n".to_owned(),
            "data: ".to_owned() + &"z".repeat(framing::MAX_LINE_BYTES),
        ] {
            let (id, turn) = framed(s, &host);
            let result = feed(s, id, turn, data.as_bytes())
                .and_then(|_| s.receive_response_bytes(id, turn, None));
            assert!(result.is_err());
            let panel = s.review_panel(id).unwrap();
            assert!(panel.diff.is_none());
            assert!(matches!(panel.state, State::Failed(_)));
            assert_eq!(s.file(id.document).unwrap().document().text(), TEXT);
            for notice in s.interrupted_reviews().unwrap() {
                s.acknowledge_interruption(&notice).unwrap();
            }
        }
        let log = host.log.lock().unwrap();
        assert_eq!((log.sent.len(), log.closed), (6, 6));
        close(s);
    });
    worker.shutdown().unwrap();
}

#[test]
fn credential_denial_never_sends_and_uncertain_delivery_survives_restart() {
    let dir = fixture();
    let mut worker = dir.worker();
    let host = run(&worker, |s| {
        open(s);
        let denied = Host {
            denied: Some(Access::Missing),
            ..Host::default()
        };
        assert!(tab_prompt(s, &denied).confirm(s, None).is_err());
        assert!(denied.log.lock().unwrap().sent.is_empty());
        assert!(s.interrupted_reviews().unwrap().is_empty());
        let uncertain = Host {
            uncertain: true,
            ..Host::default()
        };
        assert!(tab_prompt(s, &uncertain).confirm(s, None).is_err());
        assert_eq!(s.interrupted_reviews().unwrap().len(), 1);
        close(s);
        uncertain
    });
    worker.shutdown().unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        let notices = s.interrupted_reviews().unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(host.log.lock().unwrap().sent.len(), 1);
        assert!(s.active_tab().is_none());
        s.acknowledge_interruption(&notices[0]).unwrap();
    });
    worker.shutdown().unwrap();
}

#[test]
fn the_synced_attempt_is_protected_or_damage_blocks_dispatch() {
    let dir = fixture();
    let mut worker = dir.worker();
    let log = std::fs::read_dir(&dir.home)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("attempts");
    run(&worker, move |s| {
        open(s);
        let host = Host::default();
        let checks = std::cell::Cell::new(0);
        let opts = ResponseOptions::new(
            host.clone(),
            CardContext::Selection,
            Limits::default(),
            move |_| {
                checks.set(checks.get() + 1);
                if checks.get() == 3 {
                    // Attempt to truncate the record at the last scope check.
                    assert!(log.is_file());
                    let result = std::fs::write(&log, b"partial");
                    #[cfg(windows)]
                    assert_eq!(result.unwrap_err().raw_os_error(), Some(32));
                    #[cfg(unix)]
                    result.unwrap();
                }
                true
            },
        );
        let prompt = s
            .prepare_tab_response(&current(s), "edit", &[], opts)
            .unwrap();
        let result = prompt.confirm(s, None);
        #[cfg(unix)]
        {
            assert!(result.is_err());
            assert!(s.take_review_cleanup_error().is_some());
        }
        #[cfg(windows)]
        s.cancel_review(result.unwrap()).unwrap();
        let broker = host.log.lock().unwrap();
        assert_eq!(broker.auth, 1);
        assert_eq!(broker.sent.len(), usize::from(cfg!(windows)));
        close(s);
    });
    worker.shutdown().unwrap();
}

#[test]
fn start_crossing_the_deadline_still_records_the_attempt_on_the_card() {
    let dir = fixture();
    let mut worker = dir.worker();
    run(&worker, |s| {
        open(s);
        let host = Host::default();
        let log = host.log.clone();
        let opts = options(&host).with_clock(move || {
            if log.lock().unwrap().sent.is_empty() {
                std::time::Duration::ZERO
            } else {
                Limits::default().elapsed
            }
        });
        let mut plan = s.plan().unwrap();
        let task = plan.create("task", "goal").unwrap();
        s.save_plan(&mut plan).unwrap();
        let focus = plan.focus_card(task).unwrap();
        let prompt = s
            .prepare_card_response(&plan, focus, &current(s), opts)
            .unwrap();
        let id = prompt.confirm(s, Some(&plan)).unwrap();
        assert_eq!(
            s.review_panel(id).unwrap().state,
            State::Paused(rustide_editor::agent::Pause::TimeLimit)
        );
        assert_eq!(host.log.lock().unwrap().closed, 1);
        s.save_plan(&mut plan).unwrap();
        assert_eq!(
            plan.task(task).unwrap().attempts()[0].outcome(),
            Outcome::Paused
        );
        close(s);
    });
    worker.shutdown().unwrap();
}
