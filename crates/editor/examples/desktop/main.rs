#![forbid(unsafe_code)]

//! Check the comparison inputs offline. Use `--paced` for the real-time stream
//! or `--measure` for five accelerated repetitions. No graphics or provider.

mod composition;
mod fixture;
mod native;
mod replay;

use fixture::{CANCEL_AT, document, edges, files, messages, updates};
use rustide_editor::Document;

fn main() {
    match std::env::args_os()
        .nth(1)
        .as_deref()
        .and_then(|arg| arg.to_str())
    {
        Some("--paced") => replay::run(true, true),
        Some("--measure") => {
            for _ in 0..5 {
                replay::run(false, true);
            }
        }
        _ => {
            check_fixture();
            replay::run(false, false);
        }
    }
}

fn check_fixture() {
    let original = document();
    let mut editor = Document::new(&original);
    let mut history: Vec<_> = messages().collect();
    let last = history.last_mut().expect("the workload has messages");

    // A desktop view should keep this edit undoable while its side panel
    // grows. The reference replay skips the events a cancelled run must drop.
    // A native control selects the compass with two UTF-16 code units.
    let mut view = composition::View::default();
    let visible = 0.."a🧭b\r\n".len();
    // Focus leaves and returns while a committed replacement is queued.
    // The text, selection, document identity and revision are all unchanged.
    let late = view
        .begin(&editor, visible.clone(), 1, 2)
        .finish(editor.snapshot(), 1, |_| Some(b'A'.into()))
        .unwrap();
    view.cancel();
    let current = view.begin(&editor, visible, 1, 2);
    assert_eq!(
        view.apply(late, &mut editor),
        Err(composition::Error::Expired)
    );
    assert_eq!(editor.undo_depth(), 0);
    let edit = current
        .finish(editor.snapshot(), 1, |_| Some(b'X'.into()))
        .unwrap();
    view.apply(edit, &mut editor).unwrap();
    assert!(editor.text().starts_with("aXb\r\n"));
    let edited = editor.snapshot();
    let mut accepted = 0;
    let mut late = 0;
    for (deadline, text) in updates() {
        if deadline >= CANCEL_AT {
            late += 1;
            continue;
        }
        last.push_str(&text);
        accepted += 1;
    }
    assert!(editor.undo().unwrap());
    assert_eq!(editor.text(), original);
    assert!(!editor.is_dirty());
    assert_eq!((accepted, late), (3_000, 2));

    // Exercise history after the comparison workload has finished.
    let restored = editor.snapshot();
    assert!(editor.redo().unwrap());
    assert_eq!(editor.text(), edited.text());
    assert!(editor.is_dirty());
    assert!(editor.undo().unwrap());
    assert_eq!(editor.text(), restored.text());
    assert_eq!(restored.text(), original);

    println!(
        "{} lines, {} files, {} messages, {} nodes, {} edges",
        original.lines().count(),
        files().count(),
        history.len(),
        fixture::NODES,
        edges().count()
    );
    println!("{accepted} updates, {late} late events skipped, exact undo and redo verified");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::time::Duration;

    #[test]
    fn replay_preserves_the_large_document() {
        check_fixture();
    }

    #[test]
    fn edits_and_history_interleave_with_the_bounded_stream() {
        replay::run(false, false);
    }

    #[test]
    fn both_views_get_the_same_workload() {
        let text = document();
        assert_eq!(text.matches("\r\n").count(), 100_000);
        assert_eq!(text.lines().nth(1).unwrap().len(), 32_768);
        assert_eq!(files().collect::<HashSet<_>>().len(), 10_000);
        assert_eq!(messages().count(), 10_000);
        assert_eq!(messages().map(|m| m.lines().count()).max(), Some(5));
        assert_eq!(edges().collect::<HashSet<_>>().len(), 1_000);
        assert!(edges().all(|(from, to)| from < 500 && to < 500 && from != to));
    }

    #[test]
    fn replay_has_fifty_updates_per_second_then_two_late_events() {
        let deadlines: Vec<_> = updates().map(|(at, _)| at).collect();
        assert_eq!(deadlines.len(), 3_002);
        for (index, at) in deadlines[..3_000].iter().enumerate() {
            assert_eq!(*at, Duration::from_millis(index as u64 * 20));
        }
        assert_eq!(CANCEL_AT, Duration::from_secs(60));
        assert!(deadlines[3_000..].iter().all(|at| *at > CANCEL_AT));
    }
}
