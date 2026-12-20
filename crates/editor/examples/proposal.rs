#![forbid(unsafe_code)]
//! A synthetic offline provider turn. The example stops at developer review.

use rustide_editor::Document;
use rustide_editor::agent::{Call, Event, Failure, Part, Run, Scripted, State};

fn main() -> Result<(), Failure> {
    let document = Document::new("worker:\n  condition: service_started\n");
    let base = document.snapshot();
    let old = "service_started";
    let new = "service_healthy";
    let start = base.text().find(old).expect("fixed example selection");
    let range = start..start + old.len();
    let call = Call {
        id: 1,
        document: base.id(),
        revision: base.revision(),
        range: range.clone(),
        bytes: new.len(),
    };
    let provider = Scripted::new([
        Part::ProposeEdit(call.clone()),
        Part::Replacement("service_".into()),
        Part::Replacement("healthy".into()),
        Part::Complete,
        Part::ProposeEdit(call),
        Part::Replacement(new.into()),
        Part::Complete,
        Part::Text("Ready for review.".into()),
        Part::Complete,
    ]);
    let mut run = Run::start(&base, range, "Wait for a healthy database", provider)?;
    let mut first = None;
    while run.state() == State::Running {
        match run.advance(&base)? {
            Event::Proposed(result) => {
                first = Some(result);
                println!("Created one edit proposal.");
            }
            Event::Reused(result) => {
                assert_eq!(Some(result), first);
                println!("Repeated call received the original result.");
            }
            _ => {}
        }
    }
    let review = run.preview().ok_or(Failure::NotReviewing)?;
    assert!(review.before == old && review.after == new);
    assert_eq!(run.proposals(), 1);
    assert_eq!(document.undo_depth(), 0);
    assert!(!document.is_dirty());
    println!(
        "{} turns. Awaiting developer review. No edits applied.",
        run.turns()
    );
    Ok(())
}

#[test]
fn offline_proposal_stops_before_approval() {
    main().unwrap();
}
