#![forbid(unsafe_code)]
//! A synthetic offline provider turn. The example stops at developer review.

use rustide_editor::Document;
use rustide_editor::agent::{Call, Event, Failure, Part, Run, Scripted, Source, State, Usage};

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
    let usage = Usage {
        input_tokens: 24,
        output_tokens: 7,
        cached_tokens: Some(4),
        context_tokens: Some(31),
        context_capacity: Some(128),
        cost_micros: Some(0),
        source: Source::Estimated,
    };
    let provider = Scripted::new([
        Part::ProposeEdit(call.clone()),
        Part::Replacement("service_".into()),
        Part::Replacement("healthy".into()),
        Part::Usage(usage),
        Part::Complete,
        Part::ProposeEdit(call),
        Part::Replacement(new.into()),
        Part::Usage(usage),
        Part::Complete,
        Part::Text("Ready for review.".into()),
        Part::Usage(usage),
        Part::Complete,
    ]);
    let mut run = Run::start(&base, range, "Wait for a healthy database", provider)?;
    run.instruct("Keep all other services unchanged.")?;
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
    let meter = run.meter();
    assert_eq!(meter.cost_micros, Some(0));
    if let (Some(input), Some(output)) = (meter.input_tokens, meter.output_tokens) {
        println!("Simulated usage of {input} input and {output} output tokens. No charge.");
    }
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
