#![forbid(unsafe_code)]
#![cfg(feature = "local-files")]

mod support;

use rustide_editor::workspace::controls::{
    Action, Disabled, InputContext, Invocation, Key, Menu, PaletteEvent, PaletteKey, Platform,
    Shortcut,
};
use rustide_editor::workspace::{CommandResult, FileError};
use std::fs;
use support::{Fixture, run};

#[test]
fn palette_menus_and_shortcuts_share_save_and_its_preconditions() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        let keys = Shortcut::new(Key::Letter('S')).ctrl();
        let clean = s.controls(Platform::Windows).unwrap();
        let save = clean.shortcut(keys, InputContext::Editor).unwrap();
        assert_eq!(save.disabled(), Some(Disabled::Clean));
        assert!(matches!(
            s.invoke(save),
            Ok(Invocation::Disabled(Disabled::Clean))
        ));
        for n in 0..3 {
            s.replace(id, 0..0, "x").unwrap();
            let model = s.controls(Platform::Windows).unwrap();
            let menu = model
                .menu(Menu::File)
                .find(|row| row.action() == Action::Save)
                .unwrap();
            let key = model.shortcut(keys, InputContext::Editor).unwrap();
            let mut palette = model.palette();
            palette.set_filter("fiLE sav").unwrap();
            let PaletteEvent::Chosen(pick) = palette.handle(PaletteKey::Enter) else {
                panic!()
            };
            for row in [menu, key, &pick] {
                assert_eq!(row.action(), Action::Save);
                assert_eq!(row.disabled(), None);
                assert_eq!(row.shortcut(), keys);
            }
            let row = [menu, key, &pick][n];
            assert!(matches!(
                s.invoke(row),
                Ok(Invocation::Executed(CommandResult::Saved))
            ));
            assert!(!s.tab(id).unwrap().is_dirty());
            assert!(matches!(s.invoke(menu), Err(FileError::StaleView)));
        }
        assert!(matches!(s.invoke(save), Err(FileError::StaleView)));
        assert!(matches!(
            s.close_tab(id),
            Ok(rustide_editor::workspace::TabClose::Closed)
        ));
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"xxxbase");
}

#[test]
fn shortcut_hints_match_their_platform_and_protect_composition_and_dialogs() {
    use std::collections::HashSet;
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        for (platform, save, redo, next, previous, palette) in [
            (
                Platform::Windows,
                "Ctrl+S",
                "Ctrl+Y",
                "F3",
                "Shift+F3",
                "Ctrl+Shift+P",
            ),
            (
                Platform::Linux,
                "Ctrl+S",
                "Ctrl+Shift+Z",
                "F3",
                "Shift+F3",
                "Ctrl+Shift+P",
            ),
            (
                Platform::Mac,
                "Cmd+S",
                "Cmd+Shift+Z",
                "Cmd+G",
                "Cmd+Shift+G",
                "Cmd+Shift+P",
            ),
        ] {
            let model = s.controls(platform).unwrap();
            let mut seen = HashSet::new();
            let mut bindings = HashSet::new();
            for group in Menu::ALL {
                assert!(model.menu(group).next().is_some());
                for item in model.menu(group) {
                    let key = item.shortcut();
                    let action = item.action();
                    assert!(seen.insert(action));
                    assert!(bindings.insert(key));
                    let review = group == Menu::Review;
                    assert_eq!(
                        model
                            .shortcut(key, InputContext::Editor)
                            .map(|i| i.action()),
                        (!review || action == Action::ShowReview).then_some(action)
                    );
                    assert_eq!(
                        model
                            .shortcut(key, InputContext::Review)
                            .map(|i| i.action()),
                        (review || action == Action::ShowPalette).then_some(action)
                    );
                    assert_eq!(
                        model.shortcut(key, InputContext::ReviewRepeat).is_some(),
                        matches!(action, Action::NextChange | Action::PreviousChange)
                    );
                    assert_eq!(
                        model.shortcut(key, InputContext::EditorRepeat).is_some(),
                        matches!(action, Action::Next | Action::Previous)
                    );
                    for context in [
                        InputContext::TextInput,
                        InputContext::Composing,
                        InputContext::Modal,
                    ] {
                        assert!(model.shortcut(key, context).is_none());
                    }
                    let mut alt = key;
                    alt.alt = true;
                    assert!(model.shortcut(alt, InputContext::Editor).is_none());
                    assert!(model.shortcut(alt, InputContext::Review).is_none());
                    let expected = match action {
                        Action::Save => save,
                        Action::Redo => redo,
                        Action::Next => next,
                        Action::Previous => previous,
                        Action::ShowPalette => palette,
                        Action::FindInFiles if platform == Platform::Mac => "Cmd+Shift+F",
                        Action::FindInFiles => "Ctrl+Shift+F",
                        Action::NextResult => "F4",
                        Action::PreviousResult => "Shift+F4",
                        Action::ShowReview if platform == Platform::Mac => "Cmd+Shift+R",
                        Action::ShowReview => "Ctrl+Shift+R",
                        Action::NextChange => "F7",
                        Action::PreviousChange => "Shift+F7",
                        Action::AcceptProposal if platform == Platform::Mac => "Cmd+Enter",
                        Action::AcceptProposal => "Ctrl+Enter",
                        Action::RejectProposal if platform == Platform::Mac => {
                            "Cmd+Shift+Backspace"
                        }
                        Action::RejectProposal => "Ctrl+Shift+Backspace",
                        Action::CancelReview if platform == Platform::Mac => "Cmd+Shift+K",
                        Action::CancelReview => "Ctrl+Shift+K",
                        _ => continue,
                    };
                    assert_eq!(key.to_string(), expected);
                }
            }
            assert_eq!(seen.len(), 19);
            assert!(
                model
                    .shortcut(Shortcut::new(Key::Letter('s')), InputContext::Editor)
                    .is_none()
            );
            let foreign = Shortcut::new(Key::Letter('s'));
            let foreign = if platform == Platform::Mac {
                foreign.ctrl()
            } else {
                foreign.cmd()
            };
            assert!(model.shortcut(foreign, InputContext::Editor).is_none());
        }
        assert!(matches!(
            s.close_tab(id),
            Ok(rustide_editor::workspace::TabClose::Closed)
        ));
    });
    worker.shutdown().unwrap();
}

#[test]
fn palette_navigation_skips_disabled_actions_and_never_accepts_an_old_choice() {
    use rustide_editor::workspace::controls::{MAX_FILTER_BYTES, PaletteError};
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let model = s.controls(Platform::Windows).unwrap();
        let show = model.menu(Menu::View).next().unwrap();
        assert_eq!(show.action(), Action::ShowPalette);
        let Invocation::Palette(mut empty) = s.invoke(show).unwrap() else {
            panic!()
        };
        assert_eq!(empty.rows().len(), 18);
        for row in empty.rows() {
            let reason = match row.action() {
                Action::FindInFiles => None,
                Action::NextResult | Action::PreviousResult => Some(Disabled::NoResults),
                _ => Some(Disabled::NoTab),
            };
            assert_eq!(row.disabled(), reason);
        }
        assert!(matches!(
            empty.handle(PaletteKey::Enter),
            PaletteEvent::Open
        ));
        assert_eq!(empty.selected(), None);
        let id = s.open_tab("file").unwrap();
        let current = s.controls(Platform::Windows).unwrap();
        let key = current
            .shortcut(Shortcut::new(Key::F1), InputContext::Editor)
            .unwrap();
        let Invocation::Palette(mut pick) = s.invoke(key).unwrap() else {
            panic!()
        };
        let selected = |p: &rustide_editor::workspace::controls::Palette| {
            p.rows().nth(p.selected().unwrap()).unwrap().action()
        };
        assert!(pick.selected().is_none());
        assert!(matches!(pick.handle(PaletteKey::Enter), PaletteEvent::Open));
        assert!(matches!(pick.handle(PaletteKey::Up), PaletteEvent::Open));
        assert_eq!(selected(&pick), Action::FindInFiles);
        assert!(matches!(pick.handle(PaletteKey::Down), PaletteEvent::Open));
        assert_eq!(selected(&pick), Action::CloseTab);
        pick.set_filter("  ").unwrap();
        assert!(matches!(pick.handle(PaletteKey::Enter), PaletteEvent::Open));
        assert!(matches!(pick.handle(PaletteKey::Down), PaletteEvent::Open));
        assert_eq!(selected(&pick), Action::CloseTab);
        pick.set_filter(" EDIT  ").unwrap();
        assert_eq!(pick.rows().len(), 3);
        assert_eq!(selected(&pick), Action::SelectAll);
        pick.set_filter("redo").unwrap();
        assert!(pick.selected().is_none());
        assert!(matches!(pick.handle(PaletteKey::Enter), PaletteEvent::Open));
        pick.set_filter("missing").unwrap();
        assert_eq!(pick.rows().len(), 0);
        assert!(matches!(pick.handle(PaletteKey::Up), PaletteEvent::Open));
        pick.set_filter("close").unwrap();
        assert_eq!(
            pick.set_filter(&"🧭".repeat(MAX_FILTER_BYTES / 4 + 1)),
            Err(PaletteError::FilterTooLong)
        );
        assert!(matches!(pick.handle(PaletteKey::Enter), PaletteEvent::Open));
        assert_eq!(pick.rows().len(), 0);
        pick.set_filter("clos tab").unwrap();
        assert!(matches!(
            pick.handle(PaletteKey::Escape),
            PaletteEvent::Dismissed
        ));
        assert!(matches!(
            pick.handle(PaletteKey::Enter),
            PaletteEvent::Dismissed
        ));
        assert_eq!(pick.set_filter("undo"), Err(PaletteError::Closed));
        assert_eq!(s.active_tab(), Some(id));
        assert!(matches!(
            s.close_tab(id),
            Ok(rustide_editor::workspace::TabClose::Closed)
        ));
    });
    worker.shutdown().unwrap();
}

#[test]
fn disabled_actions_explain_the_same_reason_in_every_entry_point() {
    let dir = Fixture::new();
    fs::write(dir.project.join("file"), "").unwrap();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        let model = s.controls(Platform::Linux).unwrap();
        let palette = model.palette();
        for (action, reason) in [
            (Action::Undo, Disabled::NoUndo),
            (Action::Redo, Disabled::NoRedo),
            (Action::Save, Disabled::Clean),
            (Action::SelectAll, Disabled::EmptyDocument),
            (Action::Next, Disabled::NoQuery),
            (Action::Previous, Disabled::NoQuery),
            (Action::ClearFind, Disabled::NoQuery),
        ] {
            let choice = palette.rows().find(|row| row.action() == action).unwrap();
            let menu = model
                .menu(choice.menu())
                .find(|row| row.action() == action)
                .unwrap();
            let key = model
                .shortcut(menu.shortcut(), InputContext::Editor)
                .unwrap();
            for item in [choice, menu, key] {
                assert_eq!(item.disabled(), Some(reason));
                assert!(!reason.reason().is_empty());
                assert!(
                    matches!(s.invoke(item), Ok(Invocation::Disabled(actual)) if actual == reason)
                );
            }
        }
        assert_eq!(s.tab(id).unwrap().revision(), 0);
        assert!(matches!(
            s.close_tab(id),
            Ok(rustide_editor::workspace::TabClose::Closed)
        ));
    });
    worker.shutdown().unwrap();
}

#[test]
fn every_entry_point_runs_the_same_edit_find_and_close_sequence() {
    use rustide_editor::FindQuery;
    use rustide_editor::workspace::{CloseChoice, Session, TabClose};
    for entry in 0..3 {
        let dir = Fixture::new();
        fs::write(dir.project.join("file"), "ab ab").unwrap();
        let mut worker = dir.worker();
        run(&worker, move |s| {
            let id = s.open_tab("file").unwrap();
            let invoke = |s: &mut Session, action: Action| {
                let model = s.controls(Platform::Mac).unwrap();
                let item = Menu::ALL
                    .into_iter()
                    .flat_map(|menu| model.menu(menu))
                    .find(|item| item.action() == action)
                    .unwrap();
                match entry {
                    0 => s.invoke(item).unwrap(),
                    1 => s
                        .invoke(
                            model
                                .shortcut(item.shortcut(), InputContext::Editor)
                                .unwrap(),
                        )
                        .unwrap(),
                    _ => {
                        let mut picker = model.palette();
                        picker.set_filter(item.label()).unwrap();
                        let PaletteEvent::Chosen(row) = picker.handle(PaletteKey::Enter) else {
                            panic!()
                        };
                        assert_eq!(row.action(), action);
                        assert!(matches!(
                            picker.handle(PaletteKey::Enter),
                            PaletteEvent::Dismissed
                        ));
                        s.invoke(&row).unwrap()
                    }
                }
            };
            let Invocation::FindInput(input) = invoke(s, Action::Find) else {
                panic!()
            };
            assert_eq!(input.initial(), None);
            assert!(
                matches!(input.submit(s, FindQuery::new("ab").unwrap()), Ok(CommandResult::Find(Some(hit))) if hit.range == (0..2))
            );
            let Invocation::FindInput(prompt) = invoke(s, Action::Find) else {
                panic!()
            };
            assert_eq!(prompt.initial(), Some("ab"));
            drop(prompt);
            assert!(
                matches!(invoke(s, Action::Next), Invocation::Executed(CommandResult::Find(Some(hit))) if hit.range == (3..5))
            );
            assert!(
                matches!(invoke(s, Action::Previous), Invocation::Executed(CommandResult::Find(Some(hit))) if hit.range == (0..2))
            );
            assert!(matches!(
                invoke(s, Action::ClearFind),
                Invocation::Executed(CommandResult::FindCleared)
            ));
            assert!(matches!(
                invoke(s, Action::SelectAll),
                Invocation::Executed(CommandResult::SelectedAll)
            ));
            s.replace_selection(&s.tab(id).unwrap(), "draft").unwrap();
            assert!(matches!(
                invoke(s, Action::Undo),
                Invocation::Executed(CommandResult::History(true))
            ));
            assert_eq!(s.file(id).unwrap().document().text(), "ab ab");
            assert!(matches!(
                invoke(s, Action::Redo),
                Invocation::Executed(CommandResult::History(true))
            ));
            assert_eq!(s.file(id).unwrap().document().text(), "draft");
            let Invocation::Executed(CommandResult::Close(TabClose::NeedsDecision(decision))) =
                invoke(s, Action::CloseTab)
            else {
                panic!()
            };
            assert_eq!(decision.id(), id);
            assert!(!s.close(decision, CloseChoice::Cancel).unwrap());
            assert!(matches!(
                invoke(s, Action::Save),
                Invocation::Executed(CommandResult::Saved)
            ));
            assert!(matches!(
                invoke(s, Action::CloseTab),
                Invocation::Executed(CommandResult::Close(TabClose::Closed))
            ));
            assert_eq!(s.active_tab(), None);
        });
        worker.shutdown().unwrap();
        assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"draft");
    }
}

#[test]
fn stale_choices_and_late_find_input_cannot_cross_tabs_or_bypass_conflict_checks() {
    use rustide_editor::FindQuery;
    use rustide_editor::workspace::{CloseChoice, TabClose};
    let dir = Fixture::new();
    fs::write(dir.project.join("other"), "other").unwrap();
    let mut worker = dir.worker();
    let pending = run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        s.replace(id, 0..4, "draft").unwrap();
        let model = s.controls(Platform::Windows).unwrap();
        let save = model
            .menu(Menu::File)
            .find(|row| row.action() == Action::Save)
            .unwrap();
        let find = model
            .menu(Menu::Find)
            .find(|row| row.action() == Action::Find)
            .unwrap();
        let Invocation::FindInput(prompt) = s.invoke(find).unwrap() else {
            panic!()
        };
        assert!(matches!(s.invoke(save), Err(FileError::StaleView)));
        let other = s.open_tab("other").unwrap();
        s.select_tab(id).unwrap();
        assert!(matches!(
            prompt.submit(s, FindQuery::new("draft").unwrap()),
            Err(FileError::StaleView)
        ));
        assert!(s.find_query(id).unwrap().is_none());
        assert!(matches!(s.close_tab(other), Ok(TabClose::Closed)));
        let model = s.controls(Platform::Windows).unwrap();
        model
            .menu(Menu::File)
            .find(|row| row.action() == Action::Save)
            .unwrap()
            .clone()
    });
    fs::write(dir.project.join("file"), "external").unwrap();
    run(&worker, move |s| {
        assert!(matches!(s.invoke(&pending), Err(FileError::Conflict(_))));
        let id = s.active_tab().unwrap();
        assert!(s.tab(id).unwrap().is_dirty());
        assert_eq!(s.file(id).unwrap().document().text(), "draft");
        let request = s.request_close(id).unwrap();
        assert!(s.close(request, CloseChoice::KeepRecovery).unwrap());
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"external");
    assert_eq!(fs::read(dir.project.join("other")).unwrap(), b"other");
}

#[test]
fn oversized_edits_explain_limits_and_leave_undo_available() {
    use rustide_editor::workspace::MAX_FILE_BYTES;
    let dir = Fixture::new();
    let mut worker = dir.worker();
    run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        s.replace(id, 0..0, &"x".repeat(MAX_FILE_BYTES - 4))
            .unwrap();
        let controls = s.controls(Platform::Windows).unwrap();
        assert_eq!(controls.menu(Menu::File).next().unwrap().disabled(), None);
        assert_eq!(controls.menu(Menu::Find).next().unwrap().disabled(), None);
        s.replace(id, 0..0, "x").unwrap();
        let controls = s.controls(Platform::Windows).unwrap();
        let mut picker = controls.palette();
        picker.set_filter("save").unwrap();
        let save = picker.rows().next().unwrap();
        assert_eq!(save.disabled(), Some(Disabled::TooLargeToSave));
        assert!(matches!(
            s.invoke(save),
            Ok(Invocation::Disabled(Disabled::TooLargeToSave))
        ));
        let find = controls.menu(Menu::Find).next().unwrap();
        assert_eq!(find.disabled(), Some(Disabled::TooLargeToFind));
        let undo = controls
            .menu(Menu::Edit)
            .find(|item| item.action() == Action::Undo)
            .unwrap();
        assert!(matches!(
            s.invoke(undo),
            Ok(Invocation::Executed(CommandResult::History(true)))
        ));
        let model = s.controls(Platform::Windows).unwrap();
        assert_eq!(model.menu(Menu::File).next().unwrap().disabled(), None);
        let request = s.request_close(id).unwrap();
        assert!(
            s.close(request, rustide_editor::workspace::CloseChoice::Discard)
                .unwrap()
        );
        assert_eq!(s.active_tab(), None);
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"base");
}
