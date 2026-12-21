use super::support::{Fixture, run};
use super::{Condition, HealthCheck, SAMPLE};
use rustide_editor::agent::{Call, Event, Limits, Part, Scripted};
use rustide_editor::workspace::{CardContext, CardRunOptions, CloseChoice, TabClose, ViewState};
use std::fs;
use std::path::Path;

#[test]
fn a_card_can_review_the_exact_condition_without_sharing_the_health_command() {
    let dir = Fixture::new();
    let path = dir.project.join("compose.yaml");
    let initial = SAMPLE.replace("service_healthy", "service_started");
    fs::write(&path, &initial).unwrap();
    let mut worker = dir.worker();
    let (tab, saved) = run(&worker, |s| {
        let id = s.open_tab("compose.yaml").unwrap();
        let tab = s.tab(id).unwrap();
        let input = s.compose_input(&tab).unwrap();
        assert!(s.tab_review(id).unwrap().is_none());
        (tab, input)
    });
    let facts = saved.analyze().unwrap();
    assert_eq!(facts.source().path(), Path::new("compose.yaml"));
    let edge = &facts.dependencies()[0];
    assert_eq!(edge.condition(), Condition::ServiceStarted);
    let at = edge.condition_source().unwrap().clone();
    let edited = run(&worker, move |s| {
        let id = tab.id();
        let active = s.compose_input(&tab).unwrap();
        assert_eq!(at.resolve(&active), Some("service_started"));
        let range = at.range();
        s.set_view(
            &tab,
            ViewState {
                anchor: range.start,
                cursor: range.end,
                ..ViewState::default()
            },
        )
        .unwrap();
        let mut plan = s.plan().unwrap();
        let task = plan
            .create("Startup race", "Wait for a healthy database")
            .unwrap();
        s.save_plan(&mut plan).unwrap();
        let focus = plan.focus_card(task).unwrap();
        let answer = "service_healthy";
        let opts = CardRunOptions::new(
            "Offline",
            Scripted::new([
                Part::ProposeEdit(Call {
                    id: 1,
                    document: id,
                    revision: at.source().revision(),
                    range,
                    bytes: answer.len(),
                }),
                Part::Replacement(answer.into()),
                Part::Complete,
                Part::Complete,
            ]),
            CardContext::Selection,
            Limits::default(),
        )
        .unwrap();
        let prompt = s
            .prepare_card_run(&plan, focus, &s.tab(id).unwrap(), opts)
            .unwrap();
        assert_eq!(prompt.selection(), "service_started");
        assert_eq!(prompt.goal(), "Wait for a healthy database");
        let review = prompt.confirm(s, &plan).unwrap();
        for _ in 0..5 {
            s.advance_review(review).unwrap();
        }
        let Event::Reviewing(proposal) = s.advance_review(review).unwrap() else {
            panic!()
        };
        assert!(!s.tab(id).unwrap().is_dirty());
        s.focus_review(s.review_panel(review).unwrap().focus_target())
            .unwrap();
        let before = s.tab(id).unwrap();
        s.accept_review(&before, review, proposal).unwrap();
        assert!(s.compose_input(&before).is_err());
        let dirty = s.tab(id).unwrap();
        assert!(dirty.is_dirty());
        let next = s.compose_input(&dirty).unwrap();
        assert!(at.resolve(&next).is_none());
        assert_eq!(s.file(id).unwrap().document().text(), SAMPLE);
        s.save_plan(&mut plan).unwrap();
        next
    });
    let updated = edited.analyze().unwrap();
    assert_eq!(updated.dependencies().len(), 1);
    assert!(edge.key() == updated.dependencies()[0].key());
    assert_eq!(
        updated.dependencies()[0].condition(),
        Condition::ServiceHealthy
    );
    assert!(updated.diagnostics().is_empty());
    let HealthCheck::Test(before) = facts.service("db").unwrap().healthcheck() else {
        panic!()
    };
    let HealthCheck::Test(after) = updated.service("db").unwrap().healthcheck() else {
        panic!()
    };
    assert_eq!(before.resolve(&saved), after.resolve(&edited));
    assert_eq!(fs::read_to_string(path).unwrap(), initial);
    run(&worker, |s| {
        let id = s.active_tab().unwrap();
        assert!(s.undo(id).unwrap());
        assert!(!s.tab(id).unwrap().is_dirty());
        let TabClose::NeedsDecision(request) = s.close_tab(id).unwrap() else {
            panic!("undo keeps the protected edit until explicit cleanup")
        };
        assert!(!request.is_dirty() && request.has_recovery());
        assert_eq!(s.inspect(0).unwrap().unwrap().text(), SAMPLE);
        assert!(s.close(request, CloseChoice::Discard).unwrap());
    });
    worker.shutdown().unwrap();
}
