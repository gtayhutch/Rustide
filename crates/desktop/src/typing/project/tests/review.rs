use super::*;

#[test]
fn agent_review_is_an_explicit_project_command() {
    let ctrl_shift = ModifiersState::CONTROL | ModifiersState::SHIFT;
    let r = Logical::Character("R".into());
    assert!(shortcut(&r, ctrl_shift, false).is_some());
    assert!(shortcut(&r, ctrl_shift, true).is_none());
    assert!(shortcut(&r, ctrl_shift | ModifiersState::ALT, false).is_none());
}

use rustide_editor::workbench::review::{Choice, Phase};
const SAMPLE: &str =
    "services:\r\n  web:\r\n    depends_on:\r\n      db:\r\n        condition: service_started\r\n";

fn project(f: &Fixture) -> View {
    fs::write(f.0.join(NAME), SAMPLE).unwrap();
    View::new(start(&f.0).unwrap())
}

impl View {
    fn phase(&self, phase: Phase) {
        assert_eq!(self.ui.review_phase(), Some(phase));
        assert!(!self.ui.is_typing_view());
        assert!(self.ui.frame().focus().is_some());
    }
    fn pull(&mut self) -> Request {
        self.commands
            .review
            .poll(&self.ui, Instant::now() + Duration::from_secs(2))
            .unwrap()
    }
    fn turn(&mut self) {
        let op = self.pull();
        assert!(!self.send(op));
    }
    fn agent(&mut self, choice: Choice) {
        let target = Target::Command(Key::Agent(choice));
        let b = self
            .ui
            .frame()
            .items()
            .iter()
            .find(|item| item.target == target)
            .unwrap()
            .bounds;
        let (x, y) = (b.x + 8, b.y + 8);
        self.commands
            .dispatch(&mut self.ui, Input::Press { x, y })
            .unwrap();
        self.commands
            .dispatch(&mut self.ui, Input::Release { x, y })
            .unwrap();
        self.paint();
        if let Some(op) = self.commands.review.poll(&self.ui, Instant::now()) {
            assert!(!self.send(op));
        }
    }
    fn ready(&mut self) {
        self.phase(Phase::Disclosure);
        assert!(self.shows("service_started"));
        self.agent(Choice::Run);
        for _ in 0..13 {
            self.phase(Phase::Running);
            self.turn();
        }
        self.phase(Phase::Ready);
        assert!(self.shows("service_started") && self.shows("service_healthy"));
        assert!(self.shows("36 in / 15 out"));
    }
    fn contents(&self) -> String {
        self.session(|s| {
            s.file(s.active_tab().unwrap())
                .unwrap()
                .document()
                .text()
                .to_owned()
        })
    }
}

#[test]
fn graphical_review_discloses_cancels_rejects_refreshes_and_undoes_one_edit() {
    let f = Fixture::new();
    let mut v = project(&f);
    v.agent(Choice::Open);
    v.phase(Phase::Disclosure);
    v.key(Key::Escape);
    assert!(v.ui.is_typing_view());
    v.session(|s| assert!(s.tab_review(s.active_tab().unwrap()).unwrap().is_none()));
    v.key(Key::Agent(Choice::Open));
    v.turn();
    v.agent(Choice::Run);
    v.turn();
    v.agent(Choice::Cancel);
    v.phase(Phase::Cancelled);
    assert_eq!(v.contents(), SAMPLE);
    v.agent(Choice::Fresh);
    v.ready();
    v.agent(Choice::Reject);
    v.phase(Phase::Rejected);
    assert_eq!(v.contents(), SAMPLE);
    v.agent(Choice::Fresh);
    v.ready();
    v.agent(Choice::Back);
    v.ui.navigate_source(
        rustide_editor::workbench::CaretCommand::DocumentStart,
        false,
        &mut v.text,
    )
    .unwrap();
    v.paint();
    v.insert("  ");
    let edited = v.contents();
    assert_eq!(edited, format!("  {SAMPLE}"));
    v.agent(Choice::Open);
    v.phase(Phase::Outdated);
    assert!(!v.shows("Apply edit"));
    v.agent(Choice::Fresh);
    v.ready();
    v.agent(Choice::Accept);
    v.phase(Phase::Confirm);
    assert_eq!(
        v.ui.frame().focus(),
        Some(Target::Command(Key::Agent(Choice::Back)))
    );
    assert_eq!(v.contents(), edited);
    v.key(Key::Tab);
    v.key(Key::Enter);
    v.turn();
    v.phase(Phase::Applied);
    assert_eq!(
        v.contents(),
        edited.replace("service_started", "service_healthy")
    );
    assert_eq!(fs::read(f.0.join(NAME)).unwrap(), SAMPLE.as_bytes());
    v.agent(Choice::Back);
    v.key(Key::Undo);
    assert_eq!(v.contents(), edited);
    assert_eq!(fs::read(f.0.join(NAME)).unwrap(), SAMPLE.as_bytes());
    v.discard();
}

#[test]
fn cancellation_wins_over_the_last_reply() {
    let f = Fixture::new();
    let mut v = project(&f);
    v.agent(Choice::Open);
    v.agent(Choice::Run);
    for _ in 0..12 {
        v.turn();
    }
    let op = v.pull();
    let Reply::Agent(late) = resolve(&v.worker, op).unwrap() else {
        panic!()
    };
    v.key(Key::Escape);
    v.commands.review.receive(*late, &mut v.ui, false);
    v.turn();
    v.phase(Phase::Cancelled);
    assert_eq!(v.contents(), SAMPLE);
    v.agent(Choice::Back);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn confirmation_requires_a_new_target_and_a_live_focus() {
    let f = Fixture::new();
    let mut v = project(&f);
    v.agent(Choice::Open);
    v.ready();
    let b =
        v.ui.frame()
            .items()
            .iter()
            .find(|i| i.target == Target::Command(Key::Agent(Choice::Accept)))
            .unwrap()
            .bounds;
    let at = Input::Press {
        x: b.x + 12,
        y: b.y + 12,
    };
    let old = v.ui.capture(at).unwrap();
    v.agent(Choice::Accept);
    v.phase(Phase::Confirm);
    assert!(v.ui.dispatch(old).is_err());
    assert_ne!(
        v.ui.frame().hit(b.x + 12, b.y + 12),
        Some(Target::Command(Key::Agent(Choice::Apply)))
    );
    let (tx, _) = std::sync::mpsc::sync_channel(1);
    let mut host = Host::new(Profile::Project, tx, None);
    host.busy = false;
    host.files = std::mem::take(&mut v.commands);
    assert!(!host.intercept(
        &WindowEvent::Focused(false),
        &mut Controls::default(),
        &mut v.ui,
        &mut v.text
    ));
    assert!(v.ui.review_phase().is_none());
    v.commands = host.files;
    v.turn();
    assert_eq!(v.contents(), SAMPLE);
    v.agent(Choice::Open);
    v.phase(Phase::Ready);
    v.agent(Choice::Reject);
    v.agent(Choice::Back);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn external_edit_between_prompt_and_confirmation_refuses_application() {
    let f = Fixture::new();
    let mut v = project(&f);
    v.agent(Choice::Open);
    v.ready();
    v.agent(Choice::Accept);
    v.phase(Phase::Confirm);
    fs::write(f.0.join(NAME), "changed outside").unwrap();
    v.agent(Choice::Apply);
    v.phase(Phase::Conflict);
    assert_eq!(v.contents(), SAMPLE);
    assert_eq!(fs::read(f.0.join(NAME)).unwrap(), b"changed outside");
    v.agent(Choice::Back);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn disclosure_requires_a_single_unambiguous_token() {
    let f = Fixture::new();
    fs::write(f.0.join(NAME), SAMPLE.repeat(2)).unwrap();
    let mut v = View::new(start(&f.0).unwrap());
    v.agent(Choice::Open);
    v.phase(Phase::NoMatch);
    v.agent(Choice::Back);
    v.session(|s| assert!(s.tab_review(s.active_tab().unwrap()).unwrap().is_none()));
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn review_keeps_the_latest_editor_selection_on_reopen_and_disk_conflict() {
    for reopen in [true, false] {
        let f = Fixture::new();
        let mut v = project(&f);
        if reopen {
            v.agent(Choice::Open);
            v.ready();
            v.agent(Choice::Back);
        }
        v.ui.navigate_source(
            rustide_editor::workbench::CaretCommand::DocumentEnd,
            reopen,
            &mut v.text,
        )
        .unwrap();
        v.paint();
        let desired = v.ui.source_position().unwrap();
        assert_eq!(desired.selection().is_empty(), !reopen);
        v.agent(Choice::Open);
        if reopen {
            v.phase(Phase::Ready);
            v.agent(Choice::Reject);
        } else {
            v.phase(Phase::Disclosure);
            fs::write(f.0.join(NAME), "changed outside").unwrap();
            v.agent(Choice::Run);
            v.phase(Phase::Conflict);
        }
        v.agent(Choice::Back);
        assert_eq!(v.ui.source_position(), Some(desired));
        assert!(v.dispatch(Input::Key(Key::CloseTab)));
    }
}

#[test]
fn closing_a_dirty_tab_from_confirmation_keeps_the_close_decision_visible() {
    let f = Fixture::new();
    let mut v = project(&f);
    v.insert(" ");
    v.agent(Choice::Open);
    v.ready();
    v.agent(Choice::Accept);
    v.phase(Phase::Confirm);
    abort_close(&mut v);
    v.discard();
}

#[test]
fn starting_close_during_a_run_cancels_it_even_when_the_editor_stays_open() {
    let f = Fixture::new();
    let mut v = project(&f);
    v.insert(" ");
    v.agent(Choice::Open);
    v.agent(Choice::Run);
    v.turn();
    v.phase(Phase::Running);
    abort_close(&mut v);
    v.session(|s| {
        let id = s.tab_review(s.active_tab().unwrap()).unwrap().unwrap();
        assert_eq!(
            s.review_status(id).unwrap().state,
            rustide_editor::agent::State::Cancelled
        );
    });
    v.agent(Choice::Open);
    v.phase(Phase::Disclosure);
    v.agent(Choice::Back);
    v.discard();
}

fn abort_close(v: &mut View) {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let mut host = Host::new(Profile::Project, tx, None);
    host.busy = false;
    host.files = std::mem::take(&mut v.commands);
    assert!(host.begin_close(&mut v.ui));
    v.paint();
    assert!(host.drive_files(&mut v.ui).unwrap());
    let reply = resolve(&v.worker, rx.try_recv().unwrap()).unwrap();
    host.receive(reply, &mut v.ui, &mut v.text).unwrap();
    v.paint();
    assert!(host.drive_files(&mut v.ui).unwrap());
    v.paint();
    assert_eq!(
        v.ui.frame().focus(),
        Some(Target::Decision(TabDecision::Cancel))
    );
    assert!(!host.waiting());
    v.commands = host.files;
    v.key(Key::Escape);
    assert!(v.ui.is_typing_view());
    assert_eq!(v.contents(), format!(" {SAMPLE}"));
}
