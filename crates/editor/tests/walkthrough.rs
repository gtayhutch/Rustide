//! M1 offline exit demonstration through the public, headless workbench.
#![forbid(unsafe_code)]
#![cfg(feature = "local-files")]

#[path = "support/search.rs"]
mod search;
mod support;

use rustide_editor::DocumentId;
use rustide_editor::workspace::{
    CloseChoice, Command, CommandResult, Explorer, FileError, Session, TabClose, controls::Platform,
};
use std::fs;
use support::{Fixture, run};

fn command(s: &mut Session, id: DocumentId, cmd: Command) -> Result<CommandResult, FileError> {
    s.dispatch(&s.tab(id)?, cmd)
}

fn edit_and_save(s: &mut Session, id: DocumentId, original: &str) -> String {
    let end = original.len();
    s.replace(id, end..end, " · offline").unwrap();
    assert!(matches!(
        command(s, id, Command::Undo),
        Ok(CommandResult::History(true))
    ));
    assert!(!s.tab(id).unwrap().is_dirty());
    assert!(s.file(id).unwrap().document().text() == original);
    assert!(matches!(
        command(s, id, Command::Redo),
        Ok(CommandResult::History(true))
    ));
    assert!(s.tab(id).unwrap().is_dirty());
    let saved = format!("{original} · offline");
    assert!(s.file(id).unwrap().document().text() == saved);
    assert!(matches!(
        command(s, id, Command::Save),
        Ok(CommandResult::Saved)
    ));
    assert!(!s.tab(id).unwrap().is_dirty());
    saved
}

#[test]
fn offline_exit_preserves_both_edits_across_restart() {
    for original in [
        "Review the current draft, verify changes and keep a recovery copy.\n".repeat(1_200),
        "\u{feff}e\u{301} 中文 العربية 🧭\r\nΕλληνικά\nא".to_owned(),
        "x".repeat(1024 * 1024),
        String::new(),
    ] {
        let dir = Fixture::new();
        let path = dir.project.join("file");
        fs::write(&path, &original).unwrap();
        // A valid package with a visible side effect if a host runs Cargo.
        fs::write(
            dir.project.join("Cargo.toml"),
            "[package]\nname='inert'\nversion='0.1.0'\n[lib]\npath='lib.rs'\n",
        )
        .unwrap();
        fs::write(dir.project.join("lib.rs"), "").unwrap();
        fs::write(
            dir.project.join("build.rs"),
            r#"#![forbid(unsafe_code)]
fn main() { std::fs::write("triggered", "unexpected").unwrap(); }"#,
        )
        .unwrap();
        let entries = Explorer::open(&dir.project).unwrap().list("").unwrap();
        assert_eq!(entries.len(), 4);
        assert!(entries.iter().any(|e| e.path.ends_with("file")));
        let mut worker = dir.worker();
        let (id, saved, local, ticket) = run(&worker, move |s| {
            let id = s.open_tab("file").unwrap();
            let saved = edit_and_save(s, id, &original);
            s.replace(id, 0..0, "local → ").unwrap();
            let local = format!("local → {saved}");
            (id, saved, local, s.search_workspace("local → ").unwrap())
        });
        let results = search::finish(&ticket).unwrap();
        run(&worker, move |s| {
            let model = s.controls(Platform::Windows).unwrap();
            assert!(matches!(s.open_search_result(&model,&results,0),
                Ok(CommandResult::SearchHit{id:hit,..}) if hit == id));
            let view = s.tab(id).unwrap().view();
            assert_eq!(view.anchor..view.cursor, 0.."local → ".len());
        });
        assert!(fs::read(&path).unwrap() == saved.as_bytes());
        let external = format!("{saved}\r\nexternal");
        fs::write(&path, &external).unwrap();
        let conflict = run(&worker, move |s| {
            let Err(FileError::Conflict(conflict)) = command(s, id, Command::Save) else {
                panic!("second save must surface the conflict");
            };
            let TabClose::NeedsDecision(request) = s.close_tab(id).unwrap() else {
                panic!("dirty tab closed without a decision");
            };
            assert!(s.close(request, CloseChoice::KeepRecovery).unwrap());
            conflict
        });
        assert!(conflict.base.text() == saved);
        assert!(conflict.local.text() == local);
        assert!(conflict.disk.as_deref() == Some(external.as_bytes()));
        worker.shutdown().unwrap();

        let mut worker = dir.worker();
        let copy = dir.project.join("rescue");
        let (local, external) = run(&worker, move |s| {
            let preview = s.inspect(0).unwrap().unwrap();
            assert!(preview.saved_text() == saved && preview.text() == local);
            assert!(matches!(
                s.restore(&preview, "file"),
                Err(FileError::RecoveryMismatch)
            ));
            assert_eq!(s.tabs().len(), 0);
            assert!(matches!(
                preview.save_as(&path),
                Err(FileError::DestinationExists)
            ));
            preview.save_as(&copy).unwrap();
            for (name, expected) in [("file", &external), ("rescue", &local)] {
                let reopened = s.open_tab(name).unwrap();
                assert!(s.file(reopened).unwrap().document().text() == expected);
                assert!(matches!(s.close_tab(reopened), Ok(TabClose::Closed)));
            }
            s.discard(&preview).unwrap();
            assert!(s.inspect(0).unwrap().is_none());
            let id = s.open_tab("rescue").unwrap();
            s.replace(id, 0..0, "confirmed ").unwrap();
            s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
                .unwrap();
            (local, external)
        });
        worker.shutdown().unwrap();
        // With an unchanged baseline the user can restore in place.
        let mut worker = dir.worker();
        let confirmed = run(&worker, move |s| {
            let preview = s.inspect(0).unwrap().unwrap();
            let id = s.restore(&preview, "rescue").unwrap();
            let confirmed = format!("confirmed {local}");
            assert!(s.file(id).unwrap().document().text() == confirmed);
            assert!(matches!(
                command(s, id, Command::Undo),
                Ok(CommandResult::History(true))
            ));
            assert!(!s.tab(id).unwrap().is_dirty());
            assert!(matches!(
                command(s, id, Command::Redo),
                Ok(CommandResult::History(true))
            ));
            s.close(
                s.request_close(id).unwrap(),
                CloseChoice::SaveAndDiscardRecovery,
            )
            .unwrap();
            assert!(s.inspect(0).unwrap().is_none());
            confirmed
        });
        worker.shutdown().unwrap();
        assert!(fs::read(dir.project.join("file")).unwrap() == external.as_bytes());
        assert!(fs::read(dir.project.join("rescue")).unwrap() == confirmed.as_bytes());
        for name in ["triggered", "Cargo.lock", "target"] {
            assert!(!dir.project.join(name).try_exists().unwrap());
        }
    }
}

#[test]
fn offline_exit_refuses_lossy_open_and_rescues_a_read_only_edit() {
    let dir = Fixture::new();
    let path = dir.project.join("file");
    let opaque = [
        ("binary", b"\xFF\xFEa".as_slice()),
        ("embedded-zero", b"x\0y".as_slice()),
    ];
    for (name, bytes) in opaque {
        fs::write(dir.project.join(name), bytes).unwrap();
    }
    let original = fs::metadata(&path).unwrap().permissions();
    let mut readonly = original.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&path, readonly).unwrap();
    let mut worker = dir.worker();
    let result = run(&worker, move |s| {
        for (name, _) in opaque {
            assert!(matches!(s.open_tab(name), Err(FileError::UnsupportedText)));
        }
        assert_eq!(s.tabs().len(), 0);
        let id = s.open_tab("file").unwrap();
        s.replace(id, 0..4, "recoverable").unwrap();
        assert!(matches!(
            command(s, id, Command::Save),
            Err(FileError::ReadOnly)
        ));
        assert!(s.tab(id).unwrap().is_dirty());
        s.save_as(id, "copy")?;
        assert!(!s.tab(id).unwrap().is_dirty());
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
    });
    fs::set_permissions(&path, original).unwrap();
    assert!(result.unwrap());
    worker.shutdown().unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"base");
    for (name, bytes) in opaque {
        assert_eq!(fs::read(dir.project.join(name)).unwrap(), bytes);
    }
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("copy").unwrap();
        assert_eq!(s.file(id).unwrap().document().text(), "recoverable");
        assert!(matches!(s.close_tab(id), Ok(TabClose::Closed)));
    });
    worker.shutdown().unwrap();
}
