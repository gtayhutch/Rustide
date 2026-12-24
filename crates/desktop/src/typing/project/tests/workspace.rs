use super::*;

#[test]
fn window_loss_retains_edits_to_both_files_without_saving() {
    let (files, mut v) = fixture();
    let project = files.0.join("project");
    let original = fs::read(project.join(NAME)).unwrap();
    v.insert("one");
    v.key(Key::Explorer);
    v.input_text("other");
    v.key(Key::Enter);
    v.insert("two");
    retain_drafts(&v.worker).unwrap();
    v.worker.shutdown().unwrap();
    drop(v);
    let mut restarted = RecoveryWorker::start(&project, files.0.join("home")).unwrap();
    let mut drafts = restarted
        .submit(|s| {
            (0..4)
                .filter_map(|i| s.inspect(i).unwrap().map(|r| r.text().to_owned()))
                .collect::<Vec<_>>()
        })
        .unwrap()
        .recv()
        .unwrap();
    restarted.shutdown().unwrap();
    drafts.sort();
    assert_eq!(drafts, ["one", "twoextra file\n"]);
    assert_eq!(fs::read(project.join(NAME)).unwrap(), original);
    assert_eq!(
        fs::read(project.join("other.txt")).unwrap(),
        b"extra file\n"
    );
}

#[test]
fn quit_rechecks_each_tab_and_cancel_stops_the_sequence() {
    let (_files, mut v) = fixture();
    v.insert("retained");
    v.key(Key::Explorer);
    v.input_text("toml");
    v.key(Key::Enter);
    v.insert("second");
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let mut host = Host::new(Profile::Project, tx, None);
    host.busy = false;
    assert!(host.begin_close(&mut v.ui));
    assert!(host.drive_files(&mut v.ui).unwrap());
    v.paint();
    assert_eq!(
        v.ui.frame().focus(),
        Some(Target::Decision(TabDecision::Cancel))
    );
    host.files
        .dispatch(
            &mut v.ui,
            Input::Activate(Target::Decision(TabDecision::KeepRecovery)),
        )
        .unwrap();
    assert!(host.drive_files(&mut v.ui).unwrap());
    let reply = resolve(&v.worker, rx.try_recv().unwrap()).unwrap();
    host.receive(reply, &mut v.ui, &mut v.text).unwrap();
    v.paint();
    assert!(host.closing && host.drive_files(&mut v.ui).unwrap());
    v.paint();
    assert_eq!(
        v.ui.frame().focus(),
        Some(Target::Decision(TabDecision::Cancel))
    );
    host.files
        .dispatch(&mut v.ui, Input::Key(Key::Escape))
        .unwrap();
    v.paint();
    assert!(!host.closing && !host.files.quit && !host.drive_files(&mut v.ui).unwrap());
    assert_eq!(v.ui.source_row(0).unwrap().text, Some("retained"));
    v.discard();
}

#[test]
fn native_nested_fixture_saves_only_permitted_paths() {
    if std::env::var("RUSTIDE_TEST_PREFLIGHT").as_deref() != Ok("1") {
        return;
    }
    let fixture = Fixture::new();
    let src = fixture.0.join("src");
    fs::create_dir(&src).unwrap();
    let path = src.join("main.rs");
    fs::write(&path, "fn main() {}").unwrap();
    let host = storage::Storage::open(&fixture.0).unwrap();
    assert!(host.check_replacement(&src.join("other.rs")).is_err());
    assert!(host.check_replacement(&src.join("..").join(NAME)).is_err());
    drop(host);
    let mut v = View::new(start(&fixture.0).unwrap());
    v.key(Key::Explorer);
    v.input_text("src");
    v.key(Key::Enter);
    v.input_text("main");
    v.key(Key::Enter);
    v.insert("pub ");
    v.key(Key::Save);
    assert!(v.shows("File saved"));
    assert_eq!(fs::read_to_string(path).unwrap(), "pub fn main() {}");
    v.close();
    v.key(Key::Down);
    v.key(Key::Enter);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

fn fixture() -> (PracticeFiles, View) {
    let files = PracticeFiles::create(Profile::Burst).unwrap();
    let root = files.0.join("project");
    fs::create_dir(root.join("src")).unwrap();
    fs::write(
        root.join("src/main.rs"),
        "fn main() {\r\n    let harbor = 12;\r\n}\r\n",
    )
    .unwrap();
    fs::write(root.join("demo.toml"), "[harbor]\nopen = true\n").unwrap();
    fs::write(root.join("extra.yaml"), "key: value\n").unwrap();
    fs::write(root.join("other.txt"), "extra file\n").unwrap();
    let view = View::new(RecoveryWorker::start(&root, files.0.join("home")).unwrap());
    (files, view)
}

fn search(view: &mut View, query: &str) {
    view.key(Key::FindInFiles);
    assert!(view.shows("Find in files"));
    view.input_text(query);
    view.key(Key::Enter);
    assert!(view.shows("Search results"));
}

#[test]
fn folder_lazily_opens_files_and_persists_live_positions_and_unsaved_tabs() {
    let (_files, mut v) = fixture();
    v.insert("unsaved");
    v.command(Key::Explorer);
    assert!(v.shows("Folder explorer") && v.shows("src") && !v.shows("main.rs"));
    v.command(Key::Entry(1));
    assert!(v.shows("1 entry") && v.shows("main.rs") && v.shows("Parent folder"));
    v.command(Key::Entry(0));
    v.input_text("src");
    v.key(Key::Enter);
    // Enter in a nonempty subfolder should descend, not bounce back up.
    v.key(Key::Enter);
    assert!(v.ui.source_name().unwrap().ends_with("main.rs"));
    v.ui.navigate_source(
        rustide_editor::workbench::CaretCommand::Right,
        false,
        &mut v.text,
    )
    .unwrap();
    v.paint();
    v.key(Key::PreviousTab);
    assert_eq!(v.ui.source_row(0).unwrap().text, Some("unsaved"));
    assert_eq!(v.ui.source_position().unwrap().cursor, 7);
    v.key(Key::NextTab);
    assert_eq!(v.ui.source_position().unwrap().cursor, 1);
    v.key(Key::CloseTab);
    v.discard();
}

#[test]
fn empty_folder_keeps_parent_navigation_available() {
    let (files, mut v) = fixture();
    fs::create_dir(files.0.join("project/empty")).unwrap();
    v.key(Key::Explorer);
    v.input_text("empty");
    v.key(Key::Enter);
    assert!(v.shows("0 entries") && v.shows("Parent folder"));
    v.key(Key::Enter);
    assert!(v.shows("Project root"));
    v.key(Key::Escape);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn stale_folder_identity_or_unsupported_contents_never_open() {
    let (files, mut v) = fixture();
    let root = files.0.join("project");
    v.key(Key::Explorer);
    v.input_text("toml");
    fs::rename(root.join("demo.toml"), root.join("old")).unwrap();
    fs::write(root.join("demo.toml"), "new").unwrap();
    v.key(Key::Enter);
    assert!(v.shows("Could not open entry") && v.ui.source_name() == Some(NAME));
    fs::write(root.join("bad.bin"), [0xff, 0xfe, 0xff]).unwrap();
    v.key(Key::Explorer);
    v.input_text("bad.bin");
    v.key(Key::Enter);
    assert!(v.shows("Could not open entry") && v.ui.source_name() == Some(NAME));
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn result_shortcuts_explain_invalidated_search_without_moving_the_caret() {
    let (_files, mut v) = fixture();
    v.insert("dock dock");
    search(&mut v, "dock");
    v.key(Key::Enter);
    v.insert("pier");
    let before = v.ui.source_position().unwrap();
    for key in [Key::NextResult, Key::PreviousResult] {
        v.key(key);
        assert!(v.shows("Search unavailable") && v.shows("Find in files"));
        assert_eq!(v.ui.source_position().unwrap(), before);
        v.key(Key::Escape);
    }
    search(&mut v, "dock");
    v.key(Key::Enter);
    assert_eq!(v.ui.source_position().unwrap().selection(), 5..9);
    v.discard();
}

#[test]
fn results_include_dirty_buffers_and_revalidate_before_selecting() {
    let (files, mut v) = fixture();
    v.insert("harbor in memory");
    search(&mut v, "harbor");
    assert!(v.shows("3 hits") && v.shows("BUFFER") && v.shows("DISK"));
    v.input_text("main");
    v.key(Key::Enter);
    assert!(v.shows("Workspace match"));
    assert!(v.ui.source_name().unwrap().ends_with("main.rs"));
    let index = v.ui.source_position().unwrap().selection();
    assert_eq!(index, 21..27);
    v.key(Key::NextResult);
    assert!(!v.ui.source_name().unwrap().ends_with("main.rs"));
    v.key(Key::PreviousResult);
    assert!(v.ui.source_name().unwrap().ends_with("main.rs"));
    v.key(Key::Results);
    v.input_text("toml");
    fs::write(
        files.0.join("project/demo.toml"),
        "[harbor]\nopen = false\n",
    )
    .unwrap();
    v.key(Key::Enter);
    assert!(v.shows("Results changed"));
    assert!(v.ui.source_name().unwrap().ends_with("main.rs"));
    assert_eq!(v.ui.source_position().unwrap().selection(), index);
    v.key(Key::CloseTab);
    if v.ui.source_name() != Some(NAME) {
        v.key(Key::CloseTab);
    }
    v.discard();
}

#[test]
fn workspace_search_refuses_partial_graphemes_and_reports_empty_results() {
    let (files, mut v) = fixture();
    fs::write(files.0.join("project/demo.toml"), "cafe\u{301}").unwrap();
    search(&mut v, "cafe");
    assert!(v.shows("1 hit"));
    v.key(Key::Enter);
    assert!(v.shows("Cannot select") && v.ui.source_name() == Some(NAME));
    search(&mut v, "absent");
    assert!(v.shows("0 hits"));
    v.key(Key::Escape);
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn cancelling_before_or_after_scan_prevents_late_publication() {
    let (_files, mut v) = fixture();
    for late in [false, true] {
        v.key(Key::FindInFiles);
        v.input_text("harbor");
        v.commands
            .dispatch(&mut v.ui, Input::Key(Key::Enter))
            .unwrap();
        v.paint();
        assert!(v.shows("Esc  Cancel") && v.ui.frame().items().is_empty());
        if !late {
            v.commands.cancel_scan();
        }
        let reply = resolve(&v.worker, v.commands.request.take().unwrap()).unwrap();
        if late {
            v.commands.cancel_scan();
        }
        let Reply::Page(page) = v.commands.complete_search(reply) else {
            panic!()
        };
        v.commands.received();
        v.ui.set_source(*page);
        v.paint();
        assert!(v.shows("Search cancelled") && v.ui.is_typing_view());
        v.key(Key::Results);
        assert!(v.shows("Search unavailable"));
    }
    assert!(v.dispatch(Input::Key(Key::CloseTab)));
}

#[test]
fn tab_limit_refuses_the_fifth_file_without_evicting_an_edit() {
    let (_files, mut v) = fixture();
    v.insert("work");
    for name in ["demo.toml", "other.txt", "extra.yaml"] {
        v.key(Key::Explorer);
        v.input_text(name);
        v.key(Key::Enter);
        assert_eq!(v.ui.source_name(), Some(name));
    }
    v.ui.resize(1040, 610).unwrap();
    v.paint();
    for key in [
        Key::FileMenu,
        Key::EditMenu,
        Key::FindMenu,
        Key::Agent(rustide_editor::workbench::review::Choice::Open),
    ] {
        assert!(
            v.ui.frame()
                .items()
                .iter()
                .any(|i| i.target == Target::Command(key))
        );
    }
    search(&mut v, "main()");
    v.key(Key::Enter);
    assert!(v.shows("Four tabs open"));
    for _ in 0..3 {
        v.key(Key::CloseTab);
    }
    assert_eq!(v.ui.source_row(0).unwrap().text, Some("work"));
    v.discard();
}
