//! Shared, deterministic input for the native desktop comparisons.
//!
//! A prototype supplies the clock, event queue and UI. Keeping the data here
//! lets both views receive the same work without linking a toolkit into the editor.

use std::time::Duration;

pub const LINES: usize = 100_000;
pub const LONG_LINE: usize = 32_768;
pub const FILES: usize = 10_000;
pub const MESSAGES: usize = 10_000;
pub const NODES: usize = 500;
pub const CANCEL_AT: Duration = Duration::from_secs(60);
pub const UPDATE_PERIOD: Duration = Duration::from_millis(20);

/// Start with the small editing case. Follow it with a worst-case line for
/// wrapping and a mix of Latin, combining, right-to-left and CJK characters.
pub fn document() -> String {
    let mut text = String::from("a🧭b\r\n");
    text.extend(std::iter::repeat_n('x', LONG_LINE));
    text.push_str("\r\n");
    for _ in 2..LINES {
        text.push_str("Cafe\u{301} · שלום · 東京 · 🧭\r\n");
    }
    text
}

/// Relative paths describe a virtual tree. Opening it needs no disk access.
pub fn files() -> impl Iterator<Item = String> {
    (0..FILES).map(|i| format!("group{:03}/file{:03}.rs", i / 100, i % 100))
}

/// Vary line count even in views wide enough to avoid soft wrapping.
pub fn messages() -> impl Iterator<Item = String> {
    (0..MESSAGES).map(|i| format!("Task {i}{}", "\nChecking file".repeat(i % 5)))
}

/// Give every node two distinct outgoing links, including across the seam.
pub fn edges() -> impl Iterator<Item = (usize, usize)> {
    (0..NODES).flat_map(|id| [1, 17].map(move |step| (id, (id + step) % NODES)))
}

/// Schedule against the start of a run so processing time cannot shift
/// subsequent deadlines. Inject two additional events after cancellation.
pub fn updates() -> impl Iterator<Item = (Duration, String)> {
    let ticks = (CANCEL_AT.as_millis() / UPDATE_PERIOD.as_millis()) as u32;
    (0..ticks)
        .chain([ticks + 1, ticks + 2])
        .map(|i| (UPDATE_PERIOD * i, format!("Update {i}\n")))
}
