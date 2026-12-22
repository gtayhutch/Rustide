//! Bounded, offline IME exercise. The script has its own immutable sample
//! and no reference to the typing session or its recovery worker.
use rustide_editor::{
    Document, Snapshot,
    agent::{Event, Part, Run, Scripted},
};
use std::time::{Duration, Instant};

const PARTS: usize = 600;
const TICK: Duration = Duration::from_millis(400);

pub(super) struct Stream {
    base: Snapshot,
    run: Run<Scripted<std::vec::IntoIter<Part>>>,
    due: Option<Instant>,
    delivered: usize,
}

impl Stream {
    pub(super) fn new() -> Result<Self, &'static str> {
        let base = Document::new("sample").snapshot();
        let mut parts: Vec<_> = (0..PARTS).map(|_| Part::Text("step ".into())).collect();
        parts.push(Part::Complete);
        let run = Run::start(
            &base,
            0..base.text().len(),
            "Exercise streaming",
            Scripted::new(parts),
        )
        .map_err(|_| "could not start offline agent")?;
        Ok(Self {
            base,
            run,
            due: Some(Instant::now()),
            delivered: 0,
        })
    }

    pub(super) fn next(&self) -> Option<Instant> {
        self.due
    }

    // At most one in-memory frame per wake. No catch-up loop or backlog.
    pub(super) fn tick(&mut self, now: Instant) -> Option<String> {
        if now < self.due? {
            return None;
        }
        self.due = Some(now + TICK);
        match self.run.advance(&self.base) {
            Ok(Event::Requested(_)) => Some("Rustide  ·  Offline agent starting".into()),
            Ok(Event::Text) => {
                self.delivered += 1;
                Some(format!(
                    "Rustide  ·  Offline agent streaming  {}/{PARTS}",
                    self.delivered
                ))
            }
            Ok(Event::Explained) => {
                self.due = None;
                Some("Rustide  ·  Offline agent finished".into())
            }
            _ => {
                self.due = None;
                Some("Rustide  ·  Offline agent stopped".into())
            }
        }
    }
}

#[test]
fn script_ends_and_never_bursts_after_a_delayed_wake() {
    let mut stream = Stream::new().unwrap();
    let start = stream.next().unwrap();
    stream.tick(start).unwrap();
    let later = start + Duration::from_secs(5);
    stream.tick(later).unwrap();
    assert!(stream.tick(later).is_none());
    assert_eq!(stream.delivered, 1);
    for _ in 1..PARTS {
        assert!(
            stream
                .tick(stream.next().unwrap())
                .unwrap()
                .contains("streaming")
        );
    }
    assert!(
        stream
            .tick(stream.next().unwrap())
            .unwrap()
            .contains("finished")
    );
    assert!(stream.next().is_none());
}
