//! The same edit sequence can be driven by a desktop host or the offline clock.

use crate::{fixture, native};
use rustide_editor::Document;
use std::sync::mpsc::{SendError, SyncSender, sync_channel};
use std::thread;
use std::time::{Duration, Instant};

const QUEUE: usize = 8;
const CYCLES: usize = 100;
const TICKS_PER_CYCLE: usize = 30;

enum Event {
    Append(String),
    Cancel,
}

// Dropping the view's receiver also wakes a sender waiting on a full queue.
// Leave immediately on disconnect, including during the cancellation tail.
fn produce(tx: SyncSender<Event>, paced: bool) -> Result<(), SendError<Event>> {
    let start = Instant::now();
    let send = |at: Duration, event| {
        if paced {
            thread::sleep(at.saturating_sub(start.elapsed()));
        }
        tx.send(event)
    };
    let mut updates = fixture::updates();
    for (at, text) in updates.by_ref().take(CYCLES * TICKS_PER_CYCLE) {
        assert!(at < fixture::CANCEL_AT);
        send(at, Event::Append(text))?;
    }
    send(fixture::CANCEL_AT, Event::Cancel)?;
    for (at, text) in updates {
        assert!(at > fixture::CANCEL_AT);
        send(at, Event::Append(text))?;
    }
    Ok(())
}

struct Transcript<'a> {
    last: &'a mut String,
    cancelled: bool,
    accepted: usize,
    late: usize,
}

impl Transcript<'_> {
    // Return a tick only when a live update actually reached the transcript.
    fn deliver(&mut self, event: Event) -> Option<usize> {
        match event {
            Event::Cancel => self.cancelled = true,
            Event::Append(_) if self.cancelled => self.late += 1,
            Event::Append(text) => {
                self.last.push_str(&text);
                self.accepted += 1;
                return Some(self.accepted - 1);
            }
        }
        None
    }
}

fn replace(doc: &mut Document, view_bytes: usize, at: usize, len: usize, input: &[u16]) {
    native::prepare(doc.snapshot(), 0..view_bytes, at, len, input.len(), |i| {
        input.get(i).copied()
    })
    .unwrap()
    .apply(doc)
    .unwrap();
}

const ORIGINAL: &str = "a🧭b\r\n";
const REPLACED: &str = "aXb\r\n";
const INSERTED: &str = "aXe\u{301}b\r\n";
const DELETED: &str = "ae\u{301}b\r\n";

fn step(doc: &mut Document, action: usize) -> Duration {
    let start = Instant::now();
    match action {
        0 => replace(doc, ORIGINAL.len(), 1, 2, &[b'X'.into()]),
        1 => replace(doc, REPLACED.len(), 2, 0, &[b'e'.into(), 0x301]),
        2 => replace(doc, INSERTED.len(), 1, 1, &[]),
        3..=5 | 7 => assert!(doc.undo().unwrap()),
        6 => assert!(doc.redo().unwrap()),
        _ => unreachable!(),
    }
    let elapsed = start.elapsed();
    let expected = [
        REPLACED, INSERTED, DELETED, INSERTED, REPLACED, ORIGINAL, REPLACED, ORIGINAL,
    ];
    assert!(doc.text().starts_with(expected[action]));
    elapsed
}

pub fn run(paced: bool, report: bool) {
    let original = fixture::document();
    let mut editor = Document::new(&original);
    let mut history: Vec<_> = fixture::messages().collect();
    let last = history.last_mut().unwrap();
    let mut expected = last.clone();
    for (_, update) in fixture::updates().take_while(|(at, _)| *at < fixture::CANCEL_AT) {
        expected.push_str(&update);
    }
    let mut transcript = Transcript {
        last,
        cancelled: false,
        accepted: 0,
        late: 0,
    };
    let mut timings = Vec::with_capacity(CYCLES * 8);
    let started = Instant::now();
    thread::scope(|scope| {
        let (tx, rx) = sync_channel(QUEUE);
        let producer = scope.spawn(move || produce(tx, paced));
        for event in rx {
            if let Some(tick) = transcript.deliver(event) {
                let offset = tick % TICKS_PER_CYCLE;
                if offset.is_multiple_of(4) {
                    timings.push(step(&mut editor, offset / 4));
                }
            }
        }
        producer.join().unwrap().expect("incomplete replay");
    });
    let duration = started.elapsed();
    assert!(transcript.cancelled);
    assert_eq!((transcript.accepted, transcript.late), (3_000, 2));
    assert_eq!(*transcript.last, expected);
    assert_eq!(timings.len(), CYCLES * 8);
    assert_eq!(editor.revision(), timings.len() as u64);
    assert_eq!((editor.undo_depth(), editor.redo_depth()), (0, 3));
    assert_eq!(editor.text(), original);
    assert!(!editor.is_dirty());

    if report {
        println!(
            "paced={paced} elapsed_ms={} edits=300 history_actions=500 updates=3000 late=2 queue_capacity={QUEUE}",
            duration.as_millis()
        );
        // Keep raw samples in event order. Statistics describe model work only.
        for row in timings.chunks(80) {
            println!(
                "model_ns={:?}",
                row.iter().map(Duration::as_nanos).collect::<Vec<_>>()
            );
        }
        let (cycles, remainder) = timings.as_chunks::<8>();
        assert!(remainder.is_empty());
        let mut edits: Vec<_> = cycles.iter().flat_map(|row| &row[..3]).collect();
        edits.sort_unstable();
        let percentile = |p: usize| edits[(edits.len() * p).div_ceil(100) - 1].as_nanos();
        println!(
            "edit_ns p50={} p95={} p99={} max={}",
            percentile(50),
            percentile(95),
            percentile(99),
            percentile(100)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_a_full_queue_stops_the_producer_cleanly() {
        let (tx, rx) = sync_channel(QUEUE);
        for _ in 0..QUEUE {
            tx.try_send(Event::Append("queued".into())).unwrap();
        }
        let producer = thread::spawn(move || produce(tx, false));
        drop(rx);
        assert!(producer.join().unwrap().is_err());
    }

    #[test]
    fn one_hundred_reopens_reject_late_edits_and_stream_events() {
        use rustide_editor::EditError;
        use std::sync::mpsc::TrySendError;

        let original = fixture::document();
        let mut doc = Document::new(&original);
        // Warm up, then close and reopen 100 times under delivery pressure.
        for _ in 0..=100 {
            // This input is delayed until the same text and revision reappear.
            let pending = native::prepare(
                doc.snapshot(),
                0..ORIGINAL.len(),
                1,
                2,
                0,
                |_| unreachable!(),
            )
            .unwrap();
            let (tx, rx) = sync_channel(QUEUE);
            let late = tx.clone();
            let producer = thread::spawn(move || produce(tx, false));
            let next = || rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let mut last = String::new();
            let mut stream = Transcript {
                last: &mut last,
                cancelled: false,
                accepted: 0,
                late: 0,
            };
            for action in 0..8 {
                assert_eq!(stream.deliver(next()), Some(action));
                step(&mut doc, action);
            }
            let delivered = stream.last.clone();
            assert!(!delivered.is_empty());
            assert_eq!(stream.deliver(Event::Cancel), None);
            assert_eq!(stream.deliver(next()), None);
            assert_eq!((stream.accepted, stream.late), (8, 1));
            assert_eq!(*stream.last, delivered);
            assert_eq!(doc.text(), original);
            assert!(!doc.is_dirty());

            drop(rx);
            assert!(producer.join().unwrap().is_err());
            drop(doc);
            doc = Document::new(&original);
            assert!(matches!(
                late.try_send(Event::Cancel),
                Err(TrySendError::Disconnected(_))
            ));
            assert_eq!(pending.apply(&mut doc), Err(EditError::WrongDocument));
            assert_eq!(doc.text(), original);
            assert_eq!(
                (doc.revision(), doc.undo_depth(), doc.redo_depth()),
                (0, 0, 0)
            );
        }
    }

    #[test]
    fn cancellation_stops_delivery_even_when_more_updates_are_ready() {
        let mut text = String::new();
        let mut stream = Transcript {
            last: &mut text,
            cancelled: false,
            accepted: 0,
            late: 0,
        };
        assert_eq!(stream.deliver(Event::Append("live".into())), Some(0));
        assert_eq!(stream.deliver(Event::Cancel), None);
        assert_eq!(stream.deliver(Event::Append("late".into())), None);
        assert_eq!(stream.deliver(Event::Cancel), None);
        assert_eq!(stream.deliver(Event::Append("late".into())), None);
        assert_eq!((stream.accepted, stream.late), (1, 2));
        assert_eq!(text, "live");
    }
}
