#![forbid(unsafe_code)]

//! Check the comparison inputs offline. This program uses logical time and
//! exercises no graphics driver, native event loop or real provider.

mod fixture;
mod native;

use fixture::{CANCEL_AT, document, edges, files, messages, updates};
use rustide_editor::Document;

fn main() {
    let original = document();
    let mut editor = Document::new(&original);
    let mut history: Vec<_> = messages().collect();
    let last = history.last_mut().expect("the workload has messages");

    // A desktop view should keep this edit undoable while its side panel
    // grows. The reference replay skips the events a cancelled run must drop.
    // A native control selects the compass with two UTF-16 code units.
    let replacement = [u16::from(b'X')];
    let edit = native::prepare(
        editor.snapshot(),
        0.."a🧭b\r\n".len(),
        1,
        2,
        replacement.len(),
        |index| replacement.get(index).copied(),
    )
    .unwrap();
    edit.apply(&mut editor).unwrap();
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
        main();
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
