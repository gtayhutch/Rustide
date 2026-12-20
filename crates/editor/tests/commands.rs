#![forbid(unsafe_code)]
#![cfg(feature = "local-files")]

mod support;

use rustide_editor::workspace::{
    Command, CommandResult, FileError, FindAction, Session, ViewState,
};
use rustide_editor::{FindError, FindQuery};
use std::fs;
use support::{Fixture, run};

fn find(text: &str) -> Command {
    Command::Find(FindAction::Start(FindQuery::new(text).unwrap()))
}

fn dispatch(s: &mut Session, cmd: Command) -> Result<CommandResult, FileError> {
    let tab = s.tab(s.active_tab().unwrap())?;
    s.dispatch(&tab, cmd)
}

#[test]
fn find_changes_only_the_active_selection_and_leaves_history_clean() {
    let dir = Fixture::new();
    fs::write(dir.project.join("file"), "a🧭b\r\na🧭b").unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        let view = ViewState {
            anchor: 5,
            cursor: 1,
            top_byte: 0,
            horizontal_columns: 5,
        };
        s.set_view(&s.tab(id).unwrap(), view).unwrap();
        assert!(matches!(
            dispatch(s, Command::Find(FindAction::Next)),
            Err(FileError::Find(FindError::NoQuery))
        ));
        assert!(
            matches!(dispatch(s, find("🧭")), Ok(CommandResult::Find(Some(hit))) if hit.range == (1..5))
        );
        assert!(
            matches!(dispatch(s, Command::Find(FindAction::Next)), Ok(CommandResult::Find(Some(hit))) if hit.range == (9..13) && !hit.wrapped)
        );
        let selected = ViewState {
            anchor: 9,
            cursor: 13,
            ..view
        };
        assert_eq!(s.tab(id).unwrap().view(), selected);
        assert!(
            matches!(dispatch(s, Command::Find(FindAction::Next)), Ok(CommandResult::Find(Some(hit))) if hit.wrapped)
        );
        assert!(
            matches!(dispatch(s, Command::Find(FindAction::Previous)), Ok(CommandResult::Find(Some(hit))) if hit.wrapped)
        );
        assert!(matches!(
            dispatch(s, find("missing")),
            Ok(CommandResult::Find(None))
        ));
        assert_eq!(s.tab(id).unwrap().view(), selected);
        let doc = s.file(id).unwrap().document();
        assert_eq!(
            (doc.revision(), doc.undo_depth(), doc.is_dirty()),
            (0, 0, false)
        );
        assert!(matches!(
            dispatch(s, Command::ClearFind),
            Ok(CommandResult::FindCleared)
        ));
        assert!(s.find_query(id).unwrap().is_none());
        assert!(matches!(
            dispatch(s, Command::CloseTab),
            Ok(CommandResult::Close(_))
        ));
        assert_eq!(s.active_tab(), None);
    });
    worker.shutdown().unwrap();
}

fn start(text: &str) -> FindAction {
    FindAction::Start(FindQuery::new(text).unwrap())
}

#[test]
fn only_the_latest_search_can_change_the_view_or_query() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let (old, latest) = run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        let tab = s.tab(id).unwrap();
        (
            s.prepare_find(&tab, start("base")).unwrap(),
            s.prepare_find(&tab, start("as")).unwrap(),
        )
    });
    // The host can scan outside the session. Finish the older request first.
    let old = old.run().unwrap();
    let latest = latest.run().unwrap();
    run(&worker, move |s| {
        let id = s.active_tab().unwrap();
        assert!(matches!(s.finish_find(old), Err(FileError::StaleView)));
        assert_eq!(s.tab(id).unwrap().view(), ViewState::default());
        assert!(s.find_query(id).unwrap().is_none());
        assert_eq!(s.finish_find(latest).unwrap().unwrap().range, 1..3);
        let tab = s.tab(id).unwrap();
        let later = s.prepare_find(&tab, start("se")).unwrap();
        assert!(matches!(
            dispatch(s, find("absent")),
            Ok(CommandResult::Find(None))
        ));
        assert!(matches!(
            s.finish_find(later.run().unwrap()),
            Err(FileError::StaleView)
        ));
        assert_eq!(s.find_query(id).unwrap().unwrap().text(), "absent");
        assert_eq!(s.tab(id).unwrap().view(), tab.view());
        assert!(matches!(
            s.dispatch(&tab, Command::ClearFind),
            Err(FileError::StaleView)
        ));
        let pending = s.prepare_find(&s.tab(id).unwrap(), start("ba")).unwrap();
        assert!(matches!(
            dispatch(s, Command::ClearFind),
            Ok(CommandResult::FindCleared)
        ));
        assert!(matches!(
            s.finish_find(pending.run().unwrap()),
            Err(FileError::StaleView)
        ));
        assert!(s.find_query(id).unwrap().is_none());
        assert!(matches!(
            dispatch(s, Command::CloseTab),
            Ok(CommandResult::Close(_))
        ));
    });
    worker.shutdown().unwrap();
}

#[test]
fn switching_away_and_back_invalidates_old_work_even_when_the_view_matches() {
    let dir = Fixture::new();
    fs::write(dir.project.join("other"), "new text").unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let first = s.open_tab("file").unwrap();
        assert!(matches!(
            dispatch(s, find("as")),
            Ok(CommandResult::Find(Some(_)))
        ));
        let tab = s.tab(first).unwrap();
        let old = s.prepare_find(&tab, start("se")).unwrap();
        let second = s.open_tab("other").unwrap();
        assert!(s.find_query(second).unwrap().is_none());
        assert!(matches!(
            s.dispatch(&tab, Command::Save),
            Err(FileError::StaleView)
        ));
        assert!(matches!(
            dispatch(s, find("text")),
            Ok(CommandResult::Find(Some(_)))
        ));
        assert!(matches!(
            dispatch(s, Command::CloseTab),
            Ok(CommandResult::Close(_))
        ));
        assert_eq!(s.active_tab(), Some(first));
        assert!(matches!(
            s.finish_find(old.run().unwrap()),
            Err(FileError::StaleView)
        ));
        assert!(matches!(
            s.dispatch(&tab, Command::CloseTab),
            Err(FileError::StaleView)
        ));
        assert_eq!(s.tab(first).unwrap().view(), tab.view());
        assert_eq!(s.find_query(first).unwrap().unwrap().text(), "as");
        let pending = s.prepare_find(&s.tab(first).unwrap(), start("se")).unwrap();
        let second = s.open_tab("other").unwrap();
        assert!(s.find_query(second).unwrap().is_none());
        s.select_tab(first).unwrap();
        assert!(matches!(
            s.finish_find(pending.run().unwrap()),
            Err(FileError::StaleView)
        ));
        assert!(matches!(
            dispatch(s, Command::CloseTab),
            Ok(CommandResult::Close(_))
        ));
        assert!(matches!(
            dispatch(s, Command::CloseTab),
            Ok(CommandResult::Close(_))
        ));
    });
    worker.shutdown().unwrap();
}

#[test]
fn edit_undo_selection_round_trip_and_reopen_each_expire_pending_results() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        let captured = s.tab(id).unwrap();
        let old = s.prepare_find(&captured, start("ase")).unwrap();
        s.replace(id, 0..0, "🧭").unwrap();
        assert!(s.undo(id).unwrap());
        assert!(matches!(
            s.finish_find(old.run().unwrap()),
            Err(FileError::StaleView)
        ));
        let tab = s.tab(id).unwrap();
        let old = s.prepare_find(&tab, start("se")).unwrap();
        assert!(matches!(
            dispatch(s, Command::SelectAll),
            Ok(CommandResult::SelectedAll)
        ));
        s.set_view(&s.tab(id).unwrap(), tab.view()).unwrap();
        assert!(matches!(
            s.finish_find(old.run().unwrap()),
            Err(FileError::StaleView)
        ));
        assert!(s.find_query(id).unwrap().is_none());
        let old = s.prepare_find(&s.tab(id).unwrap(), start("as")).unwrap();
        assert!(matches!(
            dispatch(s, Command::CloseTab),
            Ok(CommandResult::Close(_))
        ));
        let reopened = s.open_tab("file").unwrap();
        assert!(matches!(
            s.finish_find(old.run().unwrap()),
            Err(FileError::NotOpen)
        ));
        assert!(s.find_query(reopened).unwrap().is_none());
        assert!(matches!(
            dispatch(s, Command::CloseTab),
            Ok(CommandResult::Close(_))
        ));
    });
    worker.shutdown().unwrap();
}

#[test]
fn command_routing_shares_history_save_and_close_checks_with_the_file_session() {
    use rustide_editor::workspace::{CloseChoice, TabClose};
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        assert!(matches!(
            dispatch(s, Command::Undo),
            Ok(CommandResult::History(false))
        ));
        assert!(matches!(
            dispatch(s, find("ase")),
            Ok(CommandResult::Find(Some(_)))
        ));
        s.replace_selection(&s.tab(id).unwrap(), "ook").unwrap();
        let saved_query = s.find_query(id).unwrap().unwrap().text();
        assert_eq!(saved_query, "ase");
        assert!(matches!(
            dispatch(s, Command::Undo),
            Ok(CommandResult::History(true))
        ));
        assert_eq!(s.file(id).unwrap().document().text(), "base");
        assert!(matches!(
            dispatch(s, Command::Redo),
            Ok(CommandResult::History(true))
        ));
        assert_eq!(s.file(id).unwrap().document().text(), "book");
        let CommandResult::Close(TabClose::NeedsDecision(cancel)) =
            dispatch(s, Command::CloseTab).unwrap()
        else {
            panic!()
        };
        assert!(!s.close(cancel, CloseChoice::Cancel).unwrap());
        assert!(matches!(
            dispatch(s, Command::Save),
            Ok(CommandResult::Saved)
        ));
        assert!(!s.tab(id).unwrap().is_dirty());
        assert!(matches!(
            dispatch(s, Command::SelectAll),
            Ok(CommandResult::SelectedAll)
        ));
        s.replace_selection(&s.tab(id).unwrap(), "local").unwrap();
    });
    fs::write(dir.project.join("file"), "outside").unwrap();
    run(&worker, |s| {
        assert!(matches!(
            dispatch(s, Command::Save),
            Err(FileError::Conflict(_))
        ));
        let CommandResult::Close(TabClose::NeedsDecision(close)) =
            dispatch(s, Command::CloseTab).unwrap()
        else {
            panic!()
        };
        assert!(close.is_dirty());
        assert!(s.close(close, CloseChoice::KeepRecovery).unwrap());
        assert_eq!(s.inspect(0).unwrap().unwrap().text(), "local");
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"outside");
}
