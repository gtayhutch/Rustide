use super::*;
mod board;
mod diagram;
mod keyboard;
mod review;
mod verification;
mod workspace;

#[test]
fn workspace_shortcuts_are_explicit_and_do_not_consume_altgr() {
    let ctrl = ModifiersState::CONTROL;
    for name in ["o", "O"] {
        let key = Logical::Character(name.into());
        assert_eq!(shortcut(&key, ctrl, false), Some(Key::Explorer));
        assert_eq!(shortcut(&key, ctrl | ModifiersState::ALT, false), None);
        assert_eq!(shortcut(&key, ctrl | ModifiersState::SHIFT, false), None);
        assert_eq!(shortcut(&key, ctrl, true), None);
    }
    let keys = ModifiersState::CONTROL | ModifiersState::SHIFT;
    for (name, command) in [
        ("e", Key::Explorer),
        ("f", Key::FindInFiles),
        (
            "d",
            Key::Board(rustide_editor::workbench::board::Control::Diagram),
        ),
    ] {
        let key = Logical::Character(name.into());
        assert_eq!(shortcut(&key, keys, false), Some(command));
        assert_eq!(shortcut(&key, keys | ModifiersState::ALT, false), None);
        assert_eq!(shortcut(&key, keys, true), None);
    }
}

#[test]
fn project_find_is_available_from_the_keyboard() {
    let find = Logical::Character("f".into());
    let ctrl = ModifiersState::CONTROL;
    assert!(shortcut(&find, ctrl, false).is_some());
    assert_eq!(shortcut(&find, ctrl, true), None);
    assert_eq!(shortcut(&find, ctrl | ModifiersState::ALT, false), None);
    let f3 = Logical::Named(NamedKey::F3);
    let next = shortcut(&f3, ModifiersState::empty(), false);
    assert!(next.is_some());
    assert_ne!(next, shortcut(&f3, ModifiersState::SHIFT, false));
    assert_eq!(shortcut(&f3, ctrl, false), None);
}

#[test]
fn file_shortcuts_do_not_consume_altgr_or_repeats() {
    let ctrl = ModifiersState::CONTROL;
    let s = Logical::Character("s".into());
    assert_eq!(shortcut(&s, ctrl, false), Some(Key::Save));
    assert_eq!(
        shortcut(&s, ctrl | ModifiersState::SHIFT, false),
        Some(Key::SaveCopy)
    );
    assert_eq!(shortcut(&s, ctrl, true), None);
    assert_eq!(shortcut(&s, ctrl | ModifiersState::ALT, false), None);
    assert_eq!(modal(&Logical::Named(NamedKey::Enter), false, true), None);
}

use crate::{
    Text, preview,
    typing::{Profile, worker::PracticeFiles},
};
use rustide_editor::{
    workbench::{FileControl, RecoveryDecision, SourceNotice, TabDecision, Typing},
    workspace::FileHost,
};
use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

struct View {
    ui: Workbench<'static>,
    text: Text,
    worker: RecoveryWorker,
    commands: Commands,
}

impl View {
    fn input_text(&mut self, text: &str) {
        for c in text.chars() {
            assert!(!self.dispatch(Input::Text(c)));
        }
    }

    fn command(&mut self, key: Key) {
        assert!(!self.dispatch(Input::Activate(Target::Command(key))));
    }

    fn new(worker: RecoveryWorker) -> Self {
        let Reply::Page(page) = open(&worker, true).unwrap() else {
            panic!()
        };
        let mut view = Self {
            ui: Workbench::from_source(*page, 1040, 610).unwrap(),
            text: Text::load().unwrap(),
            worker,
            commands: Commands::default(),
        };
        view.paint();
        view
    }
    fn paint(&mut self) {
        let pixels = vec![0; 1040 * 610];
        assert!(
            preview::paint(&mut self.ui, &mut self.text, pixels, |_| Ok((
                crate::INITIAL,
                1.
            )))
            .unwrap()
        );
    }
    fn shows(&self, message: &str) -> bool {
        self.ui
            .frame()
            .labels()
            .iter()
            .any(|label| label.text.contains(message))
    }
    fn send(&mut self, request: Request) -> bool {
        let reply = self
            .commands
            .complete_search(resolve(&self.worker, request).unwrap());
        self.commands.received();
        match reply {
            Reply::Board(plan, failed, sample) => self.ui.board_reply(plan, failed, sample),
            Reply::Diagram(scene) => self.ui.diagram_reply(scene),
            Reply::Agent(report) => self.commands.review.receive(*report, &mut self.ui, false),
            Reply::Page(page) => self.ui.set_source(*page),
            Reply::Closed => {
                self.worker.shutdown().unwrap();
                return true;
            }
            Reply::ReviewClose(page) => {
                // Mirror the host's fresh prompt. A checkpoint changed the
                // available choices, so the previous Enter has no authority.
                self.ui.set_source(*page);
                assert_eq!(self.ui.source_notice(), Some(SourceNotice::Stale));
                self.paint();
                self.ui.request_editor_close().unwrap();
                self.commands.collect(&mut self.ui);
                assert!(!self.commands.ready());
                assert_eq!(
                    self.ui.frame().focus(),
                    Some(Target::Decision(TabDecision::Cancel))
                );
            }
            _ => panic!("worker refused request"),
        }
        self.paint();
        false
    }
    fn insert(&mut self, text: &str) {
        let request = self
            .ui
            .typing_request(&Typing::Insert(text.into()), Duration::ZERO, &mut self.text)
            .unwrap();
        assert!(!self.send(Request::Type(Box::new(request))));
    }
    fn dispatch(&mut self, input: Input) -> bool {
        self.commands.dispatch(&mut self.ui, input).unwrap();
        self.complete()
    }
    fn complete(&mut self) -> bool {
        if let Some(request) = self.commands.request.take() {
            return self.send(request);
        }
        self.paint();
        false
    }
    fn key(&mut self, key: Key) {
        assert!(!self.dispatch(Input::Key(key)))
    }
    fn choose(&mut self, decision: RecoveryDecision) {
        let id = Target::Recovery(RecoveryControl::Choose(decision));
        assert!(!self.dispatch(Input::Activate(id)));
    }
    fn restore(&mut self) {
        self.choose(RecoveryDecision::Restore);
        for c in NAME.chars() {
            assert!(!self.dispatch(Input::Text(c)));
        }
        self.key(Key::BackTab);
        assert_eq!(
            self.ui.frame().focus(),
            Some(Target::Recovery(RecoveryControl::Confirm))
        );
        self.key(Key::Enter);
        assert!(self.ui.is_typing_view());
    }
    fn close(&mut self) {
        self.ui.request_editor_close().unwrap();
        self.commands.collect(&mut self.ui);
        assert!(!self.complete());
        assert_eq!(
            self.ui.frame().focus(),
            Some(Target::Decision(TabDecision::Cancel))
        );
    }
    fn discard(&mut self) {
        self.close();
        if !self.choose_discard() {
            assert_eq!(self.ui.source_notice(), Some(SourceNotice::Stale));
            assert!(self.choose_discard());
        }
    }
    fn choose_discard(&mut self) -> bool {
        assert_eq!(
            self.ui.frame().focus(),
            Some(Target::Decision(TabDecision::Cancel))
        );
        self.key(Key::Up);
        assert_eq!(
            self.ui.frame().focus(),
            Some(Target::Decision(TabDecision::Discard))
        );
        self.dispatch(Input::Key(Key::Enter))
    }
}

#[test]
fn find_uses_live_caret_and_same_selection_from_menu_palette_and_keys() {
    use rustide_editor::workbench::CaretCommand;
    let files = PracticeFiles::create(Profile::Burst).unwrap();
    let project = files.0.join("project");
    let disk = project.join(NAME);
    fs::write(&disk, "one one\r\ncafe\u{301}").unwrap();
    let mut view = View::new(RecoveryWorker::start(&project, files.0.join("home")).unwrap());
    view.ui
        .navigate_source(CaretCommand::Right, false, &mut view.text)
        .unwrap();
    view.paint();
    view.command(Key::FindMenu);
    assert!(view.shows("Find Next"));
    assert!(
        !view
            .ui
            .frame()
            .items()
            .iter()
            .any(|i| i.target == Target::Command(Key::FindNext))
    );
    view.command(Key::Find);
    assert!(!view.ui.is_typing_view());
    view.input_text("one");
    view.command(Key::Find);
    let selection = |v: &View| v.ui.source_position().unwrap().selection();
    assert_eq!(selection(&view), 4..7);
    view.key(Key::FindNext);
    assert!(view.shows("Wrapped"));
    assert_eq!(selection(&view), 0..3);
    view.key(Key::ShowPalette);
    view.input_text("previous");
    view.key(Key::Enter);
    assert_eq!(selection(&view), 4..7);
    view.key(Key::Find);
    view.input_text("ONE");
    view.key(Key::Enter);
    assert!(view.shows("No match"));
    assert_eq!(selection(&view), 4..7);
    view.key(Key::Find);
    view.input_text("cafe");
    view.key(Key::Enter);
    assert!(view.shows("Cannot select"));
    assert_eq!(selection(&view), 4..7);
    view.key(Key::Find);
    view.input_text("cafe\u{301}");
    view.key(Key::Enter);
    assert_eq!(selection(&view), 9..15);
    view.key(Key::Escape);
    view.key(Key::Escape);
    view.key(Key::FindMenu);
    assert!(
        !view
            .ui
            .frame()
            .items()
            .iter()
            .any(|i| i.target == Target::Command(Key::FindNext))
    );
    view.key(Key::Escape);
    view.insert("two");
    assert_eq!(view.ui.source_row(1).unwrap().text, Some("two"));
    view.command(Key::EditMenu);
    view.command(Key::Undo);
    assert_eq!(view.ui.source_row(1).unwrap().text, Some("cafe\u{301}"));
    view.command(Key::FileMenu);
    assert!(view.shows("Save a Copy"));
    view.key(Key::Escape);
    assert!(view.dispatch(Input::Key(Key::CloseTab)));
    assert_eq!(fs::read_to_string(disk).unwrap(), "one one\r\ncafe\u{301}");
}

#[test]
fn pending_find_cannot_override_newer_worker_selection() {
    use rustide_editor::workspace::Command;
    let files = PracticeFiles::create(Profile::Burst).unwrap();
    let project = files.0.join("project");
    let mut view = View::new(RecoveryWorker::start(&project, files.0.join("home")).unwrap());
    view.insert("draft");
    view.key(Key::Find);
    view.input_text("raf");
    view.commands
        .dispatch(&mut view.ui, Input::Key(Key::Enter))
        .unwrap();
    view.worker
        .submit(|s| {
            let tab = s.tab(s.active_tab().unwrap()).unwrap();
            let _ = s.dispatch(&tab, Command::SelectAll).unwrap();
        })
        .unwrap()
        .recv()
        .unwrap();
    assert!(!view.complete());
    assert!(view.shows("View changed"));
    assert_eq!(view.ui.source_position().unwrap().selection(), 0..5);
    view.discard();
}

#[test]
fn project_menus_fit_minimum_window_and_hold_no_authority_after_resize() {
    let files = PracticeFiles::create(Profile::Burst).unwrap();
    let project = files.0.join("project");
    let mut view = View::new(RecoveryWorker::start(&project, files.0.join("home")).unwrap());
    view.ui.resize(480, 320).unwrap();
    for key in [
        Key::FileMenu,
        Key::EditMenu,
        Key::FindMenu,
        Key::Agent(rustide_editor::workbench::review::Choice::Open),
    ] {
        assert!(
            view.ui
                .frame()
                .items()
                .iter()
                .any(|i| i.target == Target::Command(key))
        );
    }
    view.ui.resize(1040, 610).unwrap();
    view.paint();
    view.key(Key::Find);
    view.input_text("x");
    let old = view.ui.capture(Input::Key(Key::Enter)).unwrap();
    view.ui.resize(480, 320).unwrap();
    assert_eq!(view.ui.dispatch(old).err(), Some(Error::Stale));
    assert!(view.ui.is_typing_view());
    view.ui.resize(1040, 610).unwrap();
    view.paint();
    assert!(view.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn find_rejects_partial_emoji_and_summary_rows() {
    use crate::text::selectable;
    let family = "👨‍👩‍👧";
    assert!(!selectable(family, 0..4));
    assert!(!selectable(family, 7..family.len()));
    assert!(selectable(family, 0..family.len()));
    assert!(!selectable(&"x".repeat(1025), 0..1));
    assert!(selectable(
        &format!("{}\r\nx", "x".repeat(1025)),
        1027..1028
    ));
}

#[test]
fn invalid_find_and_close_cannot_turn_search_text_into_an_edit() {
    let files = PracticeFiles::create(Profile::Burst).unwrap();
    let project = files.0.join("project");
    let mut view = View::new(RecoveryWorker::start(&project, files.0.join("home")).unwrap());
    view.insert("draft");
    view.key(Key::Find);
    view.key(Key::Enter);
    assert!(!view.ui.is_typing_view());
    view.input_text(&"界".repeat(43));
    view.key(Key::Enter);
    assert!(view.shows("128 bytes"));
    view.key(Key::Backspace);
    view.input_text("draft");
    let old = view.ui.capture(Input::Key(Key::Enter)).unwrap();
    view.ui.set_active(false);
    view.ui.set_active(true);
    view.paint();
    assert_eq!(view.ui.dispatch(old).err(), Some(Error::Stale));
    assert!(view.ui.is_typing_view());
    view.key(Key::Find);
    view.input_text("cancel");
    view.close();
    view.key(Key::Escape);
    assert_eq!(view.ui.source_row(0).unwrap().text, Some("draft"));
    view.discard();
}

#[test]
fn first_checkpoint_during_close_requires_a_new_discard_choice() {
    let files = PracticeFiles::create(Profile::Burst).unwrap();
    let project = files.0.join("project");
    let mut view = View::new(RecoveryWorker::start(&project, files.0.join("home")).unwrap());
    view.insert("draft");
    view.close();
    // Wait for the worker's actual checkpoint, independent of drawing speed.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !view
        .worker
        .submit(|s| {
            s.request_close(s.active_tab().unwrap())
                .unwrap()
                .has_recovery()
        })
        .unwrap()
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .unwrap()
    {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!view.choose_discard());
    assert_eq!(
        view.ui.frame().focus(),
        Some(Target::Decision(TabDecision::Cancel))
    );
    assert!(
        view.worker
            .submit(|s| {
                s.active_tab().is_some()
                    && s.inspect(0)
                        .unwrap()
                        .is_some_and(|draft| draft.text() == "draft")
            })
            .unwrap()
            .recv()
            .unwrap()
    );
    assert!(view.choose_discard());
    assert_eq!(fs::read(project.join(NAME)).unwrap(), b"");
}

#[test]
fn changed_file_is_compared_and_copied_without_overwrite() {
    let files = PracticeFiles::create(Profile::Burst).unwrap();
    let project = files.0.join("project");
    let disk = project.join(NAME);
    let mut view = View::new(RecoveryWorker::start(&project, files.0.join("home")).unwrap());
    view.insert("local café");
    fs::write(&disk, "external").unwrap();
    view.key(Key::Save);
    assert!(view.shows("Save conflict"));
    view.key(Key::Compare);
    assert!(view.shows("external") && view.shows("local café"));
    view.key(Key::SaveCopy);
    assert_eq!(
        view.ui.frame().focus(),
        Some(Target::File(FileControl::Cancel))
    );
    let copy = project.join("practice.txt.copy");
    assert!(!copy.exists());
    fs::write(&copy, "taken").unwrap();
    view.key(Key::Tab);
    view.key(Key::Enter);
    assert_eq!(fs::read(&copy).unwrap(), b"taken");
    assert!(view.shows("Name already in use"));
    view.key(Key::SaveCopy);
    view.key(Key::Tab);
    view.key(Key::Enter);
    assert!(view.shows("Copy created"));
    assert_eq!(
        fs::read(project.join("practice.txt.copy-2")).unwrap(),
        "local café".as_bytes()
    );
    view.close();
    view.key(Key::Down);
    // A repeated window close cannot approve a selected save.
    view.close();
    view.key(Key::Escape);
    assert!(view.ui.is_typing_view());
    view.close();
    view.key(Key::Down);
    view.key(Key::Enter);
    assert!(view.shows("Save conflict"));
    assert_eq!(view.ui.source_row(0).unwrap().text, Some("local café"));
    view.discard();
    assert_eq!(fs::read(&disk).unwrap(), b"external");
}

#[test]
fn restore_click_survives_only_on_the_presented_frame() {
    let files = PracticeFiles::create(Profile::Small).unwrap();
    let folder = files.0.join("project");
    fs::write(folder.join(NAME), BEFORE).unwrap();
    let start = || RecoveryWorker::start(&folder, files.0.join("home")).unwrap();
    let mut view = View::new(start());
    view.insert("new ");
    view.close();
    view.key(Key::Down);
    view.key(Key::Down);
    assert!(view.dispatch(Input::Key(Key::Enter)));
    drop(view);
    let mut view = View::new(start());
    assert!(view.shows("new first") && !view.shows("�"));
    let restore = Target::Recovery(RecoveryControl::Choose(RecoveryDecision::Restore));
    let b = view
        .ui
        .frame()
        .items()
        .iter()
        .find(|item| item.target == restore)
        .unwrap()
        .bounds;
    let (x, y) = (b.x + b.width / 2, b.y + b.height / 2);
    for repaint in [true, false] {
        view.commands
            .dispatch(&mut view.ui, Input::Press { x, y })
            .unwrap();
        assert!(view.ui.awaiting_release());
        if repaint {
            view.paint();
        }
        assert_eq!(view.ui.awaiting_release(), !repaint);
        assert!(!view.dispatch(Input::Release { x, y }));
        assert_eq!(
            view.ui.frame().focus() == Some(Target::Recovery(RecoveryControl::Path)),
            !repaint
        );
    }
    assert!(view.send(Request::Finish));
}

#[test]
fn keep_recovery_dismiss_and_explicit_restore() {
    let files = PracticeFiles::create(Profile::Burst).unwrap();
    let project = files.0.join("project");
    let open = || View::new(RecoveryWorker::start(&project, files.0.join("home")).unwrap());
    let mut view = open();
    view.insert("keep me");
    view.close();
    view.key(Key::Down);
    view.key(Key::Down);
    assert!(view.dispatch(Input::Key(Key::Enter)));
    drop(view);
    let mut view = open();
    assert!(view.ui.source_position().is_none());
    view.key(Key::Escape);
    assert_eq!(view.ui.source_row(0).unwrap().text, Some(""));
    assert!(view.dispatch(Input::Key(Key::CloseTab)));
    drop(view);
    let mut view = open();
    view.choose(RecoveryDecision::Restore);
    view.key(Key::Tab);
    view.key(Key::Enter); // Cancel before entering a path.
    assert!(view.ui.source_position().is_none());
    view.restore();
    assert_eq!(view.ui.source_row(0).unwrap().text, Some("keep me"));
    assert_eq!(fs::read(project.join(NAME)).unwrap(), b"");
    view.discard();
}

const BEFORE: &str = "first\r\nsecond\r\n";
const EDIT: &str = "café 日本 👨‍👩‍👧‍👦 ";
const SHARING_VIOLATION: i32 = 32;
pub(super) struct Fixture(pub(super) PathBuf);
impl Fixture {
    pub(super) fn new() -> Self {
        let n = worker::nonce().unwrap();
        let root = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap())
            .join(format!("rustide-b6-{n:032x}"));
        fs::create_dir(&root).unwrap();
        let project = root.join("project");
        fs::create_dir(&project).unwrap();
        fs::write(project.join(NAME), BEFORE).unwrap();
        fs::write(root.join("fixture"), "Rustide synthetic project v1").unwrap();
        Self(project)
    }

    fn cleanup(&self, deadline: Instant) -> std::io::Result<()> {
        use std::io::{Error, ErrorKind};
        let refused = || Error::from(ErrorKind::PermissionDenied);
        let root = self.0.parent().ok_or_else(refused)?;
        let local =
            PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or_else(refused)?).canonicalize()?;
        let target = root.canonicalize()?;
        if target.parent() != Some(local.as_path()) || target.file_name() != root.file_name() {
            return Err(refused());
        }
        // On unwind the disconnected worker can still be draining checkpoints.
        // Retire the exclusive marker first, before touching any project files.
        let marker = target.join("fixture");
        loop {
            match fs::remove_file(&marker) {
                Err(e)
                    if e.raw_os_error() == Some(SHARING_VIOLATION) && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
                result => break result?,
            }
        }
        fs::remove_dir_all(target)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = self.cleanup(Instant::now() + Duration::from_secs(5)) {
            if !std::thread::panicking() {
                panic!("synthetic project cleanup failed: {error}");
            }
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "synthetic project cleanup failed during unwind: {error}"
            );
        }
    }
}

#[test]
fn dirty_close_unwind_releases_fixture_without_a_second_panic() {
    let project = Fixture::new();
    let root = project.0.parent().unwrap().to_owned();
    let failure = std::panic::catch_unwind(move || {
        let fixture = project;
        let mut view = View::new(start(&fixture.0).unwrap());
        view.insert(EDIT);
        view.close();
        assert_eq!(
            view.ui.frame().focus(),
            Some(Target::Decision(TabDecision::Cancel))
        );
        let locked = fixture.cleanup(Instant::now()).unwrap_err();
        assert_eq!(locked.raw_os_error(), Some(SHARING_VIOLATION));
        assert_eq!(fs::read(fixture.0.join(NAME)).unwrap(), BEFORE.as_bytes());
        // Exercise the real test failure path without explicitly shutting down.
        panic!("failed close assertion");
    });
    assert_eq!(
        failure.unwrap_err().downcast_ref::<&str>(),
        Some(&"failed close assertion")
    );
    assert!(!root.try_exists().unwrap());
}

#[test]
fn ordinary_folders_aliases_and_duplicate_instances_are_rejected() {
    let Fixture(ref folder) = Fixture::new();
    assert!(storage::Storage::open(Path::new(".")).is_err());
    assert!(storage::Storage::open(&folder.join(".")).is_err());
    assert!(storage::Storage::open(&folder.join("..").join("project")).is_err());
    let one = storage::Storage::open(folder).unwrap();
    assert!(storage::Storage::open(folder).is_err());
    assert!(one.check_replacement(&folder.join("another.txt")).is_err());
    drop(one);
    fs::write(folder.parent().unwrap().join("fixture"), "wrong").unwrap();
    assert!(storage::Storage::open(folder).is_err());
}

struct Pause {
    host: storage::Storage,
    checks: std::sync::atomic::AtomicUsize,
}
impl FileHost for Pause {
    fn private_home(&self) -> Result<PathBuf, FileError> {
        self.host.private_home()
    }
    fn check_replacement(&self, path: &Path) -> Result<(), FileError> {
        self.host.check_replacement(path)?;
        if self
            .checks
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            == 1
        {
            fs::File::create_new(path.with_file_name("staged")).unwrap();
            std::thread::sleep(Duration::from_secs(45));
            return Err(FileError::UnsupportedMetadata);
        }
        Ok(())
    }
}

#[test]
fn native_interruption_and_verified_save() {
    if std::env::var("RUSTIDE_TEST_PREFLIGHT").as_deref() != Ok("1") {
        return;
    }
    if let Some(path) = std::env::var_os("RUSTIDE_SYNTHETIC_CHILD") {
        let path = PathBuf::from(path);
        let host = Pause {
            host: storage::Storage::open(&path).unwrap(),
            checks: Default::default(),
        };
        let mut view = View::new(RecoveryWorker::start_with_host(&path, host).unwrap());
        view.insert(EDIT);
        view.key(Key::Save);
        panic!("did not interrupt a staged save");
    }
    let fixture = Fixture::new();
    let folder = &fixture.0;
    let disk = folder.join(NAME);
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "typing::project::tests::native_interruption_and_verified_save",
            "--nocapture",
        ])
        .env("RUSTIDE_SYNTHETIC_CHILD", folder)
        .spawn()
        .unwrap();
    let start_time = Instant::now();
    while !folder.join("staged").is_file() {
        assert!(
            child.try_wait().unwrap().is_none(),
            "child exited before staging"
        );
        if start_time.elapsed() > Duration::from_secs(50) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("staging deadline");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    assert_eq!(fs::read(&disk).unwrap(), BEFORE.as_bytes());
    let mut view = View::new(start(folder).unwrap());
    assert!(view.shows("completed checkpoints"));
    assert!(view.ui.source_position().is_none());
    view.restore();
    let expected = format!("{EDIT}{BEFORE}");
    let text = view
        .worker
        .submit(|s| {
            s.file(s.active_tab().unwrap())
                .unwrap()
                .document()
                .text()
                .to_owned()
        })
        .unwrap()
        .recv()
        .unwrap();
    assert_eq!(text, expected);
    let before = Instant::now();
    view.key(Key::Save);
    println!("verified save {:?}", before.elapsed());
    assert!(view.shows("File saved"));
    assert_eq!(fs::read(&disk).unwrap(), expected.as_bytes());
    view.insert("new ");
    view.close();
    view.key(Key::Down);
    assert!(view.dispatch(Input::Key(Key::Enter)));
    assert_eq!(
        fs::read(&disk).unwrap(),
        format!("new {expected}").as_bytes()
    );
    drop(view);
    let mut view = View::new(start(folder).unwrap());
    assert!(view.ui.is_typing_view());
    assert!(view.dispatch(Input::Key(Key::CloseTab)));
}

fn rescue(folder: &Path, worker: RecoveryWorker, expected: &str) {
    let mut view = View::new(worker);
    assert!(view.shows("completed checkpoints"));
    let destination = folder.join("rescue.txt");
    let disk = fs::read(folder.join(NAME)).unwrap();
    view.choose(RecoveryDecision::Rescue);
    for c in "rescue.txt".chars() {
        assert!(!view.dispatch(Input::Text(c)));
    }
    view.key(Key::BackTab);
    assert_eq!(
        view.ui.frame().focus(),
        Some(Target::Recovery(RecoveryControl::ReviewPath))
    );
    view.key(Key::Enter);
    assert!(!destination.exists());
    assert_eq!(
        view.ui.frame().focus(),
        Some(Target::Recovery(RecoveryControl::Cancel))
    );
    view.key(Key::Tab);
    view.key(Key::Enter);
    assert_eq!(fs::read(destination).unwrap(), expected.as_bytes());
    assert_eq!(fs::read(folder.join(NAME)).unwrap(), disk);
    assert!(
        view.worker
            .submit(|s| s.inspect(0).unwrap().is_some())
            .unwrap()
            .recv()
            .unwrap()
    );
    assert!(view.send(Request::Finish));
}

#[test]
fn changed_original_allows_explicit_rescue_and_keeps_journal() {
    let files = PracticeFiles::create(Profile::Burst).unwrap();
    let folder = files.0.join("project");
    let open = || RecoveryWorker::start(&folder, files.0.join("home")).unwrap();
    let mut view = View::new(open());
    view.insert(EDIT);
    view.close();
    view.key(Key::Down);
    view.key(Key::Down);
    assert!(view.dispatch(Input::Key(Key::Enter)));
    drop(view);
    fs::write(folder.join(NAME), "changed").unwrap();
    rescue(&folder, open(), EDIT);
}

#[test]
fn delayed_save_keeps_early_find_text_out_of_the_source_queue() {
    let files = PracticeFiles::create(Profile::Burst).unwrap();
    let folder = files.0.join("project");
    let mut view = View::new(RecoveryWorker::start(&folder, files.0.join("home")).unwrap());
    view.insert("before");
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let mut host = Host::new(Profile::Project, tx, None);
    host.busy = false;
    host.queue.push(Typing::Save, Duration::ZERO).unwrap();
    assert!(host.drive_save(&mut view.ui).unwrap());
    view.paint();
    assert!(host.files.saving && view.ui.is_typing_view());
    let f = Logical::Character("f".into());
    let find = shortcut(&f, ModifiersState::CONTROL, false);
    assert!(host.files.filter_input(find, &f, false, None));
    for c in ["f", "o", "r"] {
        assert!(
            host.files
                .filter_input(None, &Logical::Character(c.into()), true, Some(c))
        );
    }
    assert!(
        host.files
            .filter_input(None, &Logical::Named(NamedKey::Enter), true, None)
    );
    let saved = resolve(&view.worker, rx.try_recv().unwrap()).unwrap();
    host.receive(saved, &mut view.ui, &mut view.text).unwrap();
    view.paint();
    assert!(host.drive_files(&mut view.ui).unwrap());
    view.paint();
    assert!(host.queue.front().is_none() && rx.try_recv().is_err());
    assert!(view.shows("Find in document") && view.shows("for"));
    view.key(Key::Enter);
    assert_eq!(view.ui.source_position().unwrap().selection(), 2..5);
    assert_eq!(view.ui.source_row(0).unwrap().text, Some("before"));
    assert_eq!(fs::read(folder.join(NAME)).unwrap(), b"before");
    // The verified pre-save checkpoint still needs an explicit decision.
    view.close();
    view.key(Key::Down);
    assert_eq!(
        view.ui.frame().focus(),
        Some(Target::Decision(TabDecision::KeepRecovery))
    );
    assert!(view.dispatch(Input::Key(Key::Enter)));
}

#[test]
fn save_in_the_input_queue_only_commits_earlier_keys() {
    let files = PracticeFiles::create(Profile::Burst).unwrap();
    let folder = files.0.join("project");
    let mut view = View::new(RecoveryWorker::start(&folder, files.0.join("home")).unwrap());
    view.insert("before");
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let mut host = Host::new(Profile::Project, tx, None);
    host.busy = false;
    for cmd in [Typing::Save, Typing::Insert("after".into())] {
        host.queue.push(cmd, Duration::ZERO).unwrap();
    }
    view.ui.set_active(false);
    assert!(!host.drive_save(&mut view.ui).unwrap());
    assert!(!host.busy && rx.try_recv().is_err());
    view.ui.set_active(true);
    view.paint();
    assert!(host.drive_save(&mut view.ui).unwrap());
    view.paint();
    assert!(host.busy && host.files.saving);
    assert!(view.shows("Saving…"));
    assert!(view.ui.frame().items().is_empty());
    assert_eq!(view.ui.source_row(0).unwrap().text, Some("before"));
    assert!(host.begin_close(&mut view.ui));
    let answer = resolve(&view.worker, rx.try_recv().unwrap()).unwrap();
    host.receive(answer, &mut view.ui, &mut view.text).unwrap();
    view.paint();
    let Some(Typing::Insert(next)) = host.queue.pop() else {
        panic!("lost later key")
    };
    view.insert(&next);
    assert_eq!(fs::read(folder.join(NAME)).unwrap(), b"before");
    assert_eq!(view.ui.source_row(0).unwrap().text, Some("beforeafter"));
    assert!(host.drive_files(&mut view.ui).unwrap());
    view.paint();
    assert_eq!(
        view.ui.frame().focus(),
        Some(Target::Decision(TabDecision::Cancel))
    );
    view.key(Key::Escape);
    view.discard();
}

#[test]
fn native_extra_stream_refuses_save_and_retains_recovery() {
    if std::env::var("RUSTIDE_TEST_PREFLIGHT").as_deref() != Ok("1") {
        return;
    }
    let fixture = Fixture::new();
    let folder = &fixture.0;
    let mut view = View::new(start(folder).unwrap());
    view.insert(EDIT);
    let stream = folder.join("practice.txt:metadata");
    fs::write(&stream, "private stream").unwrap();
    view.key(Key::Save);
    assert!(view.shows("Operation incomplete"));
    assert_eq!(fs::read(&stream).unwrap(), b"private stream");
    assert_eq!(fs::read(folder.join(NAME)).unwrap(), BEFORE.as_bytes());
    view.close();
    view.key(Key::Down);
    view.key(Key::Down);
    assert!(view.dispatch(Input::Key(Key::Enter)));
    drop(view);
    rescue(folder, start(folder).unwrap(), &format!("{EDIT}{BEFORE}"));
}
