#![forbid(unsafe_code)]
#![cfg(feature = "local-files")]

#[path = "../src/workspace/performance.rs"]
mod performance;
#[path = "support/search.rs"]
mod search;
mod support;

use rustide_editor::workspace::{CloseChoice, FileError, MAX_SEARCH_HITS, SearchSource};
use search::finish;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};
use support::{Fixture, run};

#[test]
fn regression_decisions_compare_the_exact_median_and_keep_outliers_visible() {
    use performance::assess;
    let limit = Duration::from_millis(5);
    let slow = limit + Duration::from_nanos(1);
    let spike = Duration::from_secs(1);
    let exact = assess([spike, Duration::ZERO, limit, slow, limit], limit);
    assert_eq!(exact.median, limit);
    assert_eq!(exact.max, spike);
    assert!(!exact.over);
    let regression = assess([slow, limit, spike], limit);
    assert_eq!(regression.median, slow);
    assert!(regression.over);
}

#[test]
fn live_text_wins_over_disk_and_old_results_expire_on_edit() {
    let dir = Fixture::new();
    fs::create_dir(dir.project.join("sub")).unwrap();
    fs::write(dir.project.join("sub/note"), "a\r\n🧭draft\ndraft").unwrap();
    let mut worker = dir.worker();
    let (id, ticket) = run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        s.replace(id, 0..4, "draft").unwrap();
        (id, s.search_workspace("draft").unwrap())
    });
    let results = finish(&ticket).unwrap();
    let page = results.page().unwrap();
    assert_eq!(page.hits.len(), 3);
    assert_eq!(&*page.hits[0].path, Path::new("file"));
    assert_eq!(page.hits[0].source, SearchSource::Open(id, 1));
    assert!(matches!(page.hits[1].source, SearchSource::Disk(_)));
    assert_eq!(&*page.hits[1].path, Path::new("sub/note"));
    assert_eq!(page.hits[1].range, 7..12);
    assert_eq!((page.hits[1].line, page.hits[1].byte_column), (2, 5));
    assert_eq!((page.hits[2].line, page.hits[2].byte_column), (3, 1));
    assert!(page.limit.is_none());
    let absent = run(&worker, |s| s.search_workspace("base").unwrap());
    assert!(matches!(results.page(), Err(FileError::StaleSearch)));
    let none = finish(&absent).unwrap();
    assert!(none.page().unwrap().hits.is_empty());
    run(&worker, move |s| s.replace(id, 0..0, "more").unwrap());
    assert!(matches!(none.page(), Err(FileError::StaleSearch)));
    run(&worker, move |s| {
        let close = s.request_close(id).unwrap();
        s.close(close, CloseChoice::Discard).unwrap();
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"base");
}

#[test]
fn supersession_cancellation_invalid_input_and_shutdown_retire_every_old_ticket() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let (first, second) = run(&worker, |s| {
        let a = s.search_workspace("base").unwrap();
        let b = s.search_workspace("base").unwrap();
        (a, b)
    });
    first.cancel();
    assert!(matches!(first.try_take(), Err(FileError::StaleSearch)));
    let page = finish(&second).unwrap();
    assert_eq!(page.page().unwrap().hits.len(), 1);
    second.cancel();
    assert!(matches!(page.page(), Err(FileError::StaleSearch)));
    let last = run(&worker, |s| {
        for bad in ["", &"a".repeat(4097)] {
            let pending = s.search_workspace("base").unwrap();
            assert!(matches!(s.search_workspace(bad), Err(FileError::Find(_))));
            assert!(matches!(pending.try_take(), Err(FileError::StaleSearch)));
        }
        s.search_workspace("base").unwrap()
    });
    worker.shutdown().unwrap();
    assert!(matches!(last.try_take(), Err(FileError::StaleSearch)));
}

#[test]
fn bounded_results_and_chunk_crossing_literals_preserve_byte_offsets() {
    let dir = Fixture::new();
    let prefix = "a".repeat(65534);
    fs::write(dir.project.join("file"), format!("{prefix}🧭xyz🧭xyz")).unwrap();
    let mut worker = dir.worker();
    let ticket = run(&worker, |s| s.search_workspace("a🧭xy").unwrap());
    let results = finish(&ticket).unwrap();
    let page = results.page().unwrap();
    assert_eq!(page.hits.len(), 1);
    assert_eq!(page.hits[0].range, 65533..65540);
    let ticket = run(&worker, |s| s.search_workspace("a").unwrap());
    let results = finish(&ticket).unwrap();
    let page = results.page().unwrap();
    assert_eq!(page.hits.len(), MAX_SEARCH_HITS);
    assert_eq!(
        page.limit,
        Some(rustide_editor::workspace::SearchLimit::Hits)
    );
    worker.shutdown().unwrap();
}

#[test]
fn skipped_files_cannot_publish_a_partial_match_or_leak_staged_text() {
    use rustide_editor::workspace::{FileBuffer, MAX_FILE_BYTES};
    let dir = Fixture::new();
    let root = &dir.project;
    let mut file = FileBuffer::open(root.join("file")).unwrap();
    file.replace(0..4, "needle in pending save").unwrap();
    let pending = file.prepare_save().unwrap();
    fs::write(root.join("bad"), b"needle\xff").unwrap();
    fs::write(root.join("binary"), b"needle\0").unwrap();
    fs::File::create(root.join("large"))
        .unwrap()
        .set_len(MAX_FILE_BYTES as u64 + 1)
        .unwrap();
    fs::create_dir(root.join(".git")).unwrap();
    fs::write(root.join(".git/private"), "needle").unwrap();
    fs::write(root.join("alias"), "needle").unwrap();
    fs::hard_link(root.join("alias"), root.join("alias2")).unwrap();
    fs::write(root.join("visible"), "needle").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root, root.join("loop")).unwrap();
        std::os::unix::fs::symlink(root.join("visible"), root.join("link")).unwrap();
    }
    let mut worker = dir.worker();
    let ticket = run(&worker, |s| s.search_workspace("needle").unwrap());
    let results = finish(&ticket).unwrap();
    let page = results.page().unwrap();
    assert!(page.limit.is_none());
    assert_eq!(page.skipped_entries, if cfg!(unix) { 9 } else { 7 });
    assert_eq!(page.searched_files, 2);
    assert_eq!(page.hits.len(), 1);
    assert_eq!(&*page.hits[0].path, Path::new("visible"));
    worker.shutdown().unwrap();
    drop(pending);
    assert_eq!(fs::read(root.join("file")).unwrap(), b"base");
}

#[test]
fn a_replaced_root_cannot_supply_results_even_for_identical_text() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    fs::rename(&dir.project, dir.root.join("old")).unwrap();
    fs::create_dir(&dir.project).unwrap();
    fs::write(dir.project.join("file"), "base").unwrap();
    let ticket = run(&worker, |s| s.search_workspace("base").unwrap());
    assert!(matches!(finish(&ticket), Err(FileError::OutsideWorkspace)));
    worker.shutdown().unwrap();
}

#[test]
fn deep_traversal_reports_an_incomplete_search() {
    let dir = Fixture::new();
    let mut path = dir.project.clone();
    for _ in 0..33 {
        path.push("d");
    }
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("hidden"), "needle").unwrap();
    let mut worker = dir.worker();
    let ticket = run(&worker, |s| s.search_workspace("needle").unwrap());
    let results = finish(&ticket).unwrap();
    let page = results.page().unwrap();
    assert!(page.hits.is_empty());
    assert_eq!(
        page.limit,
        Some(rustide_editor::workspace::SearchLimit::Entries)
    );
    worker.shutdown().unwrap();
}

#[test]
fn utf8_windows_match_whole_string_even_with_overlaps_and_line_breaks() {
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let text = format!(
        "{}abaabaaba\r\n{}xyz\n界\n界\n界\n",
        "a".repeat(65533),
        "🧭".repeat(16381)
    );
    fs::write(dir.project.join("file"), &text).unwrap();
    for needle in [
        "aab",
        "abaaba",
        "界\n界",
        "a\r\n🧭",
        "🧭xyz\n",
        "xyz",
        "界\n",
        "no match",
    ] {
        let ticket = run(&worker, move |s| s.search_workspace(needle).unwrap());
        let results = finish(&ticket).unwrap();
        let page = results.page().unwrap();
        let expected: Vec<_> = text
            .match_indices(needle)
            .map(|(at, _)| {
                let before = &text[..at];
                let line = before.matches('\n').count() + 1;
                let column = before.rsplit('\n').next().unwrap().len() + 1;
                (at..at + needle.len(), line, column)
            })
            .collect();
        let actual: Vec<_> = page
            .hits
            .iter()
            .map(|h| (h.range.clone(), h.line, h.byte_column))
            .collect();
        assert_eq!(actual, expected);
    }
    worker.shutdown().unwrap();
}

#[test]
fn the_byte_budget_includes_rejected_files_and_returns_a_partial_result() {
    use rustide_editor::workspace::{MAX_FILE_BYTES, MAX_SEARCH_BYTES, SearchLimit};
    let dir = Fixture::new();
    // Sparse, NUL-filled fixtures cost their full observed length even though
    // the scanner rejects them on the first read.
    for n in 0..MAX_SEARCH_BYTES / MAX_FILE_BYTES {
        fs::File::create(dir.project.join(format!("a{n}")))
            .unwrap()
            .set_len(MAX_FILE_BYTES as u64)
            .unwrap();
    }
    let mut worker = dir.worker();
    let ticket = run(&worker, |s| s.search_workspace("base").unwrap());
    let results = finish(&ticket).unwrap();
    let page = results.page().unwrap();
    assert_eq!(page.limit, Some(SearchLimit::Bytes));
    assert_eq!(page.skipped_entries, MAX_SEARCH_BYTES / MAX_FILE_BYTES);
    assert!(page.hits.is_empty());
    worker.shutdown().unwrap();
}

#[test]
fn four_mib_search_fixture() {
    let dir = Fixture::new();
    let size = 1024 * 1024;
    let text = format!("{}needle", "x".repeat(size - 6));
    for path in ["file", "two", "three", "four"] {
        fs::write(dir.project.join(path), &text).unwrap();
    }
    let mut worker = dir.worker();
    let mut timings = [Duration::ZERO; 5];
    for duration in &mut timings {
        let started = Instant::now();
        let ticket = run(&worker, |s| s.search_workspace("needle").unwrap());
        let results = finish(&ticket).unwrap();
        let page = results.page().unwrap();
        *duration = started.elapsed();
        assert_eq!(page.searched_files, 4);
        assert_eq!(page.hits.len(), 4);
        assert!(page.hits.iter().all(|hit| hit.range == (size - 6..size)));
        assert_eq!(page.skipped_entries, 0);
        assert!(page.limit.is_none());
    }
    worker.shutdown().unwrap();
    eprintln!("4 MiB from submission through collection {timings:?}");
    performance::report("search_4mib", timings, 10, 6);
}

#[test]
fn workspace_commands_work_without_a_tab_and_cycle_through_the_same_page() {
    use rustide_editor::workspace::controls::{
        Action, InputContext, Invocation, Key, Menu, PaletteEvent, PaletteKey, Platform, Shortcut,
    };
    use rustide_editor::workspace::{CommandResult, Session, TabClose};
    for entry in 0..3 {
        let dir = Fixture::new();
        fs::write(dir.project.join("file"), "🧭hit hit").unwrap();
        fs::write(dir.project.join("other"), "hit").unwrap();
        let mut worker = dir.worker();
        let invoke = move |s: &mut Session, action| {
            let model = s.controls(Platform::Windows).unwrap();
            let item = model
                .menu(Menu::Find)
                .find(|item| item.action() == action)
                .unwrap();
            assert_eq!(item.disabled(), None);
            let shortcut = match action {
                Action::FindInFiles => Shortcut::new(Key::Letter('f')).ctrl().shift(),
                Action::NextResult => Shortcut::new(Key::F4),
                Action::PreviousResult => Shortcut::new(Key::F4).shift(),
                _ => panic!(),
            };
            assert_eq!(item.shortcut(), shortcut);
            match entry {
                0 => s.invoke(item).unwrap(),
                1 => s
                    .invoke(model.shortcut(shortcut, InputContext::Editor).unwrap())
                    .unwrap(),
                _ => {
                    let mut picker = model.palette();
                    picker.set_filter(item.label()).unwrap();
                    let PaletteEvent::Chosen(row) = picker.handle(PaletteKey::Enter) else {
                        panic!()
                    };
                    assert_eq!(row.action(), action);
                    s.invoke(&row).unwrap()
                }
            }
        };
        let ticket = run(&worker, move |s| {
            let Invocation::WorkspaceInput(prompt) = invoke(s, Action::FindInFiles) else {
                panic!()
            };
            prompt.submit(s, "hit").unwrap()
        });
        let results = finish(&ticket).unwrap();
        run(&worker, move |s| {
            for (action, row, range) in [
                (Action::NextResult, 0, 4..7),
                (Action::NextResult, 1, 8..11),
                (Action::NextResult, 2, 0..3),
                (Action::NextResult, 0, 4..7),
                (Action::PreviousResult, 2, 0..3),
            ] {
                let Invocation::Executed(CommandResult::SearchHit { id, index }) =
                    invoke(s, action)
                else {
                    panic!()
                };
                assert_eq!(index, row);
                assert_eq!(Some(id), s.active_tab());
                let view = s.tab(id).unwrap().view();
                assert_eq!(view.anchor..view.cursor, range);
                assert_eq!(results.page().unwrap().hits.len(), 3);
            }
            let controls = s.controls(Platform::Windows).unwrap();
            assert!(matches!(
                s.open_search_result(&controls, &results, 1),
                Ok(CommandResult::SearchHit { index: 1, .. })
            ));
            assert!(matches!(
                s.open_search_result(&controls, &results, 0),
                Err(FileError::StaleView)
            ));
            assert_eq!(s.tabs().len(), 2);
            while let Some(id) = s.active_tab() {
                assert!(matches!(s.close_tab(id), Ok(TabClose::Closed)));
            }
        });
        worker.shutdown().unwrap();
    }
}

#[test]
fn stale_disk_hits_never_open_a_tab_or_steal_the_selection() {
    use rustide_editor::workspace::{ViewState, controls::Platform};
    for case in ["rewrite", "replace", "rename", "alias", "remove"] {
        let dir = Fixture::new();
        let path = dir.project.join("other");
        let moved = dir.project.join("moved");
        fs::write(&path, "hit same").unwrap();
        let mut worker = dir.worker();
        let before = ViewState {
            anchor: 3,
            cursor: 1,
            top_byte: 1,
            horizontal_columns: 8,
        };
        let (id, ticket) = run(&worker, move |s| {
            let id = s.open_tab("file").unwrap();
            s.replace(id, 0..4, "dirty").unwrap();
            s.set_view(&s.tab(id).unwrap(), before).unwrap();
            (id, s.search_workspace("hit").unwrap())
        });
        let results = finish(&ticket).unwrap();
        match case {
            "rewrite" => {
                let time = fs::metadata(&path).unwrap().modified().unwrap();
                fs::write(&path, "hit diff").unwrap();
                fs::File::options()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_modified(time)
                    .unwrap();
            }
            "replace" => {
                fs::rename(&path, &moved).unwrap();
                fs::write(&path, "hit same").unwrap();
            }
            "rename" => fs::rename(&path, &moved).unwrap(),
            "alias" => fs::hard_link(&path, &moved).unwrap(),
            _ => fs::remove_file(&path).unwrap(),
        }
        run(&worker, move |s| {
            let model = s.controls(Platform::Linux).unwrap();
            assert!(
                matches!(
                    s.open_search_result(&model, &results, 0),
                    Err(FileError::StaleSearch)
                ),
                "{case}"
            );
            assert!(matches!(results.page(), Err(FileError::StaleSearch)));
            assert_eq!(s.active_tab(), Some(id));
            assert_eq!(s.tabs().len(), 1);
            assert_eq!(s.tab(id).unwrap().view(), before);
            assert_eq!(s.file(id).unwrap().document().text(), "dirty");
            assert!(
                s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
                    .unwrap()
            );
        });
        worker.shutdown().unwrap();
    }
}

#[test]
fn dirty_hits_use_the_live_revision_and_recheck_the_saved_disk_version() {
    use rustide_editor::workspace::{CommandResult, controls::Platform};
    let dir = Fixture::new();
    let mut worker = dir.worker();
    let (id, ticket) = run(&worker, |s| {
        let id = s.open_tab("file").unwrap();
        s.replace(id, 0..4, "🧭needle").unwrap();
        (id, s.search_workspace("needle").unwrap())
    });
    let results = finish(&ticket).unwrap();
    let page = results.clone();
    run(&worker, move |s| {
        let model = s.controls(Platform::Mac).unwrap();
        assert!(matches!(
            s.open_search_result(&model, &page, usize::MAX),
            Err(FileError::StaleSearch)
        ));
        assert!(
            matches!(s.open_search_result(&model,&page,0),Ok(CommandResult::SearchHit{id:open,index:0}) if open==id)
        );
        let tab = s.tab(id).unwrap();
        assert!(tab.is_dirty());
        assert_eq!(tab.view().anchor..tab.view().cursor, 4..10);
        s.set_view(&tab, Default::default()).unwrap();
    });
    fs::write(dir.project.join("file"), "other").unwrap();
    run(&worker, move |s| {
        let model = s.controls(Platform::Mac).unwrap();
        assert!(matches!(
            s.open_search_result(&model, &results, 0),
            Err(FileError::StaleSearch)
        ));
        assert_eq!(s.tab(id).unwrap().view(), Default::default());
        assert_eq!(s.file(id).unwrap().document().text(), "🧭needle");
        assert!(
            s.close(s.request_close(id).unwrap(), CloseChoice::KeepRecovery)
                .unwrap()
        );
    });
    worker.shutdown().unwrap();
    assert_eq!(fs::read(dir.project.join("file")).unwrap(), b"other");
}

#[test]
fn old_prompts_pages_and_cross_session_rows_are_rejected() {
    use rustide_editor::workspace::controls::{Action, Invocation, Menu, Platform};
    let dir = Fixture::new();
    let other = Fixture::new();
    let mut worker = dir.worker();
    let mut second = other.worker();
    let ticket = run(&worker, |s| {
        let controls = s.controls(Platform::Windows).unwrap();
        let search = controls
            .menu(Menu::Find)
            .find(|item| item.action() == Action::FindInFiles)
            .unwrap();
        let Invocation::WorkspaceInput(prompt) = s.invoke(search).unwrap() else {
            panic!()
        };
        let current = s.search_workspace("base").unwrap();
        assert!(matches!(
            prompt.submit(s, "late"),
            Err(FileError::StaleView)
        ));
        current
    });
    let first = finish(&ticket).unwrap();
    let other_ticket = run(&second, |s| s.search_workspace("base").unwrap());
    let _other_results = finish(&other_ticket).unwrap();
    let foreign = first.clone();
    run(&second, move |s| {
        let model = s.controls(Platform::Linux).unwrap();
        assert!(matches!(
            s.open_search_result(&model, &foreign, 0),
            Err(FileError::StaleSearch)
        ));
        assert_eq!(s.tabs().len(), 0);
    });
    let next = run(&worker, |s| s.search_workspace("base").unwrap());
    let latest = finish(&next).unwrap();
    run(&worker, move |s| {
        let model = s.controls(Platform::Linux).unwrap();
        assert!(matches!(
            s.open_search_result(&model, &first, 0),
            Err(FileError::StaleSearch)
        ));
        assert_eq!(s.tabs().len(), 0);
        s.open_search_result(&model, &latest, 0).map(drop).unwrap();
        let id = s.active_tab().unwrap();
        s.replace(id, 0..4, "base!").unwrap();
        s.undo(id).unwrap();
        assert!(matches!(
            s.open_search_result(&s.controls(Platform::Mac).unwrap(), &latest, 0),
            Err(FileError::StaleSearch)
        ));
        assert!(
            s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
                .unwrap()
        );
    });
    worker.shutdown().unwrap();
    second.shutdown().unwrap();
}

#[test]
fn full_tabs_refuse_a_new_file_but_keep_existing_hits_available() {
    use rustide_editor::workspace::{CommandResult, RECOVERY_SLOTS, TabClose, controls::Platform};
    let dir = Fixture::new();
    for i in 0..=RECOVERY_SLOTS {
        fs::write(dir.project.join(i.to_string()), "hit").unwrap();
    }
    let mut worker = dir.worker();
    let ticket = run(&worker, |s| {
        for i in 0..RECOVERY_SLOTS {
            s.open_tab(i.to_string()).unwrap();
        }
        s.search_workspace("hit").unwrap()
    });
    let results = finish(&ticket).unwrap();
    run(&worker, move |s| {
        let controls = s.controls(Platform::Windows).unwrap();
        let current = s.active_tab();
        assert!(matches!(
            s.open_search_result(&controls, &results, RECOVERY_SLOTS),
            Err(FileError::SessionFull)
        ));
        assert_eq!(s.active_tab(), current);
        assert_eq!(s.tabs().len(), RECOVERY_SLOTS);
        assert!(matches!(
            s.open_search_result(&controls, &results, 0),
            Ok(CommandResult::SearchHit { index: 0, .. })
        ));
        while let Some(id) = s.active_tab() {
            assert!(matches!(s.close_tab(id), Ok(TabClose::Closed)));
        }
    });
    worker.shutdown().unwrap();
}

// All four slots are in use. Navigate the last, already-open document:
// attempting to attach a fifth tab would only measure SessionFull.
#[test]
fn four_dirty_tabs_at_idle() {
    use rustide_editor::workspace::{
        CheckpointState, CommandResult, MAX_FILE_BYTES, controls::Platform,
    };
    const NEEDLE: &str = "tail-hit";
    const IDLE: Duration = Duration::from_secs(1);
    const TIMEOUT: Duration = Duration::from_secs(15);
    let dir = Fixture::new();
    let names = ["file", "second", "third", "fourth"];
    for name in &names[..3] {
        fs::write(dir.project.join(name), "d".repeat(1024 * 1024)).unwrap();
    }
    let mut large = "x".repeat(MAX_FILE_BYTES - NEEDLE.len());
    large.push_str(NEEDLE);
    fs::write(dir.project.join(names[3]), large).unwrap();
    let mut worker = dir.worker();
    let ids = run(&worker, move |s| {
        names.map(|name| s.open_tab(name).unwrap())
    });
    let protected = move |s: &rustide_editor::workspace::Session| {
        ids.map(|id| match s.status(id).unwrap() {
            CheckpointState::Pending => false,
            CheckpointState::Protected => true,
            _ => panic!("missing checkpoint or checkpoint failure"),
        })
    };

    for (phase, mark) in [
        ("early", "0"),
        ("across", "1"),
        ("after", "2"),
        ("large_first", "3"),
        ("queued_small", "4"),
        ("queued_large", "5"),
    ] {
        let (before, after, ticket) = run(&worker, move |s| {
            let mut edit_order = ids;
            if matches!(phase, "large_first" | "queued_large") {
                edit_order.rotate_right(1);
            }
            // One worker request, four real deadlines. Measure their spread.
            let before = Instant::now();
            for id in edit_order {
                s.replace(id, 0..1, mark).unwrap();
            }
            let after = Instant::now();
            s.select_tab(ids[0]).unwrap();
            (before, after, s.search_workspace(NEEDLE).unwrap())
        });
        let page = finish(&ticket).unwrap();
        assert_eq!(page.page().unwrap().hits.len(), 1);
        let aim = before + IDLE - Duration::from_millis(2);
        // The ordinary +2 ms requests can beat the worker's timer. For the
        // last two phases, briefly hold a test command across the deadline.
        // Release it only after navigation has entered the real FIFO queue.
        let gate = if matches!(phase, "queued_small" | "queued_large") {
            let arm = before + IDLE - Duration::from_millis(25);
            std::thread::sleep(arm.saturating_duration_since(Instant::now()));
            let (resume, wait) = std::sync::mpsc::sync_channel(1);
            let state = worker
                .submit(move |s| {
                    wait.recv_timeout(TIMEOUT).unwrap();
                    (protected(s), Instant::now())
                })
                .unwrap();
            Some((resume, state))
        } else {
            None
        };
        let at = match phase {
            "early" => Instant::now(),
            "across" => aim,
            _ => after + IDLE + Duration::from_millis(2),
        };
        std::thread::sleep(at.saturating_duration_since(Instant::now()));
        let submitted = Instant::now();
        let reply = worker
            .submit(move |s| {
                let received = Instant::now();
                let state = protected(s);
                let controls = s.controls(Platform::Windows).unwrap();
                let start = Instant::now();
                let hit = s.open_search_result(&controls, &page, 0).unwrap();
                let end = Instant::now();
                assert!(matches!(hit,CommandResult::SearchHit{id,..} if id==ids[3]));
                let view = s.tab(ids[3]).unwrap().view();
                assert_eq!(
                    view.anchor..view.cursor,
                    (MAX_FILE_BYTES - NEEDLE.len())..MAX_FILE_BYTES
                );
                assert_eq!(s.tabs().len(), 4);
                (received, state, start, end)
            })
            .unwrap();
        // Queue a second observation before releasing the gate. If navigation
        // goes first it must be followed by the due write before this probe.
        let probe = gate
            .as_ref()
            .map(|_| worker.submit(move |s| protected(s)).unwrap());
        let gate = gate.map(|(resume, state)| {
            resume.send(()).unwrap();
            state.recv_timeout(TIMEOUT).unwrap()
        });
        let (received, state, start, end) = reply.recv_timeout(TIMEOUT).unwrap();
        let elapsed = submitted.elapsed();
        let ready = state.iter().filter(|&&done| done).count();
        let next = probe.map(|reply| reply.recv_timeout(TIMEOUT).unwrap());
        // A ready count alone cannot prove the write occurred during the
        // queue wait. Observe pending -> protected around the same request.
        let (waited_for, service_us) = match gate {
            Some(([false, false, false, false], released)) if released >= after + IDLE => {
                let next = next.unwrap();
                assert_eq!(next.iter().filter(|&&done| done).count(), ready + 1);
                if ready == 0 {
                    assert_eq!(phase, "queued_large");
                    assert_eq!(next, [false, false, false, true]);
                    ("deferred_large", 0)
                } else {
                    assert_eq!(ready, 1, "one due write before the queued command");
                    let size = if state[3] { "large" } else { "small" };
                    (size, (received - released).as_micros())
                }
            }
            _ => ("unconfirmed", 0),
        };
        let observed = if ready == ids.len() {
            received
        } else {
            std::thread::sleep(aim.saturating_duration_since(Instant::now()));
            loop {
                if let Some(time) = run(&worker, move |s| {
                    protected(s).iter().all(|&done| done).then(Instant::now)
                }) {
                    break time;
                }
                assert!(Instant::now() < after + IDLE + TIMEOUT);
                std::thread::sleep(Duration::from_micros(250));
            }
        };
        let crossed = start <= before + IDLE && end >= after + IDLE;
        eprintln!(
            "phase={phase} crossed={crossed} ready={ready} queue_us={} nav_us={} round_trip_us={} checkpoint_observed_us={} edit_bracket_us={} waited_for={waited_for} service_us={service_us}",
            (received - submitted).as_micros(),
            (end - start).as_micros(),
            elapsed.as_micros(),
            observed
                .saturating_duration_since(before + IDLE)
                .as_micros(),
            (after - before).as_micros()
        );
        run(&worker, move |s| {
            for (slot, id) in ids.into_iter().enumerate() {
                let preview = s.inspect(slot).unwrap().unwrap();
                let file = s.file(id).unwrap();
                assert!(preview.original_path() == file.path());
                assert!(preview.text().starts_with(mark));
                assert!(preview.text() == file.document().text());
            }
        });
    }
    run(&worker, move |s| {
        for id in ids {
            s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
                .unwrap();
        }
    });
    worker.shutdown().unwrap();
}

#[test]
fn pinned_files_are_bounded_separately_from_hits() {
    use rustide_editor::workspace::{MAX_SEARCH_FILES, SearchLimit};
    let dir = Fixture::new();
    for n in 0..=MAX_SEARCH_FILES {
        fs::write(dir.project.join(format!("doc{n:03}")), "two two").unwrap();
    }
    let mut worker = dir.worker();
    let ticket = run(&worker, |s| s.search_workspace("two").unwrap());
    let results = finish(&ticket).unwrap();
    let page = results.page().unwrap();
    assert_eq!(page.hits.len(), MAX_SEARCH_FILES * 2);
    assert_eq!(page.limit, Some(SearchLimit::Files));
    ticket.cancel();
    assert!(matches!(results.page(), Err(FileError::StaleSearch)));
    worker.shutdown().unwrap();
}

// Time the real worker, including disk verification. The host alone waits.
// Report observations, never turn scheduler jitter into a correctness gate.
#[test]
fn navigation_alongside_checkpoints() {
    use rustide_editor::workspace::{CheckpointState, CommandResult, controls::Platform};

    const MIB: usize = 1024 * 1024;
    const NEEDLE: &str = "tail-hit";
    const IDLE: Duration = Duration::from_secs(1);
    let dir = Fixture::new();
    fs::write(dir.project.join("file"), "d".repeat(MIB)).unwrap();
    let mut target = "x".repeat(8 * MIB - NEEDLE.len());
    target.push_str(NEEDLE);
    fs::write(dir.project.join("target.txt"), target).unwrap();
    let mut worker = dir.worker();
    let draft = run(&worker, |s| s.open_tab("file").unwrap());

    // Keep all three submission targets separate. Only the controlled
    // four-tab profile guarantees that the request waits behind a write.
    let mut trips = [[Duration::ZERO; 3]; 3];
    let mut protected_after_idle = [[Duration::ZERO; 3]; 3];
    for (round, mark) in ["0", "1", "2", "3", "4", "5", "6", "7", "8"]
        .into_iter()
        .enumerate()
    {
        let (before, after, ticket) = run(&worker, move |s| {
            let before = Instant::now();
            s.replace(draft, 0..1, mark).unwrap();
            let after = Instant::now();
            (before, after, s.search_workspace(NEEDLE).unwrap())
        });
        let results = finish(&ticket).unwrap();
        assert_eq!(results.page().unwrap().hits.len(), 1);
        // Bracket the internal edit clock without changing production.
        // Also submit just after idle to measure delay in the other direction.
        let due = after + IDLE;
        let offset = Duration::from_millis(2);
        let aim = before + IDLE - offset;
        let (phase, send_at) = match round % 3 {
            0 => ("early", Instant::now()),
            1 => ("across", aim),
            _ => ("after", due + offset),
        };
        std::thread::sleep(send_at.saturating_duration_since(Instant::now()));
        let submitted = Instant::now();
        let (received, start, end, id, protected) = run(&worker, move |s| {
            let received = Instant::now();
            let protected = matches!(s.status(draft).unwrap(), CheckpointState::Protected);
            let controls = s.controls(Platform::Windows).unwrap();
            let start = Instant::now();
            let CommandResult::SearchHit { id, .. } =
                s.open_search_result(&controls, &results, 0).unwrap()
            else {
                panic!("missing selected hit")
            };
            let end = Instant::now();
            let view = s.tab(id).unwrap().view();
            assert_eq!(view.anchor..view.cursor, (8 * MIB - NEEDLE.len())..8 * MIB);
            (received, start, end, id, protected)
        });
        let round_trip = submitted.elapsed();
        std::thread::sleep(aim.saturating_duration_since(Instant::now()));
        let observed = if protected {
            received
        } else {
            loop {
                let protected = run(&worker, move |s| match s.status(draft).unwrap() {
                    CheckpointState::Pending => None,
                    CheckpointState::Protected => Some(Instant::now()),
                    _ => panic!("checkpoint not scheduled or failed"),
                });
                if let Some(time) = protected {
                    break time;
                }
                assert!(Instant::now() < due + Duration::from_secs(15));
                std::thread::sleep(Duration::from_micros(250));
            }
        };
        let crossed = start <= before + IDLE && end >= due;
        let delay = observed.saturating_duration_since(before + IDLE);
        trips[round % 3][round / 3] = round_trip;
        protected_after_idle[round % 3][round / 3] = delay;
        eprintln!(
            "phase={phase} crossed={crossed} protected_at_entry={protected} queue_us={} nav_us={} round_trip_us={} checkpoint_observed_us={} edit_bracket_us={}",
            (received - submitted).as_micros(),
            (end - start).as_micros(),
            round_trip.as_micros(),
            delay.as_micros(),
            (after - before).as_micros()
        );
        run(&worker, move |s| {
            let preview = s.inspect(0).unwrap().unwrap();
            assert!(preview.text().starts_with(mark));
            assert!(preview.text() == s.file(draft).unwrap().document().text());
            assert!(matches!(
                s.close_tab(id).unwrap(),
                rustide_editor::workspace::TabClose::Closed
            ));
        });
    }
    run(&worker, move |s| {
        s.close(s.request_close(draft).unwrap(), CloseChoice::Discard)
            .unwrap();
    });
    worker.shutdown().unwrap();
    performance::report("disk_8mib_early", trips[0], 10, 10);
    performance::report("disk_8mib_near_idle", trips[1], 10, 25);
    performance::report("disk_8mib_after_idle", trips[2], 35, 35);
    for (phase, delays) in ["early", "near_idle", "after_idle"]
        .into_iter()
        .zip(protected_after_idle)
    {
        performance::report(&format!("protected_1mib_{phase}"), delays, 30, 220);
    }
}
