//! An offline change across the board, map, diagram and editor.
#[path = "exit/http.rs"]
mod http;

use super::support::{Fixture, run};
use super::{FILE, SOURCE, compare, fixture, propose, tab};
use rustide_editor::agent::{
    Call, Event, Failure, Frame, History, Limits, Part, Price, ProposalId, Provider, Request,
    Scripted, State, TurnId,
};
use rustide_editor::compose::{Analysis, Condition, HealthCheck, ServiceId};
use rustide_editor::planning::{
    CheckState, LinkStatus, MapPosition, MoveKey, MoveResult, NodeId, Outcome, Plan, ServiceOwner,
    Stage, TaskId,
};
use rustide_editor::workspace::controls::{Action, ApprovalPrompt, Invocation, Menu, Platform};
use rustide_editor::workspace::diagram::{DiagramItem, DiagramStatus, DiagramView, SourcePart};
use rustide_editor::workspace::{
    CardContext, CardRunOptions, CloseChoice, DiffKind, ReviewError, ReviewId, Session, TabClose,
};
use std::fs;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

const EFFECT: &str = "With this change, worker would wait for the health check on db to pass.";

#[test]
fn only_a_required_dependency_with_a_declared_check_gets_an_unqualified_wait_summary() {
    for (source, expected) in [
        (SOURCE.to_owned(), true),
        (
            SOURCE.replace(
                "condition: service_started",
                "condition: service_started\r\n        required: false",
            ),
            false,
        ),
        (
            SOURCE.replace("test: [CMD, private_probe]", "disable: true"),
            false,
        ),
        (
            SOURCE.replace(
                "healthcheck:\r\n      test: [CMD, private_probe]",
                "image: db",
            ),
            false,
        ),
        (
            SOURCE
                .split("  db:\r\n    healthcheck")
                .next()
                .unwrap()
                .to_owned(),
            false,
        ),
    ] {
        fixture(&source, move |s| {
            let (review, proposal) = propose(s, "service_started", "service_healthy");
            let text = compare(s).render_text();
            assert_eq!(text.contains(EFFECT), expected);
            assert_eq!(text.matches(EFFECT).count(), usize::from(expected));
            assert!(!text.contains("private_probe"));
            s.reject_review(review, proposal).unwrap();
            assert!(!compare(s).render_text().contains(EFFECT));
        });
    }
}

#[test]
fn an_outdated_proposal_directs_the_developer_to_compare_again() {
    fixture(SOURCE, |s| {
        let (review, _) = propose(s, "service_started", "service_healthy");
        let prompt = approval(s, review);
        s.replace(tab(s).id(), 0..0, "# manual\n").unwrap();
        let err = prompt.confirm(s).unwrap_err();
        assert!(matches!(err, ReviewError::Agent(Failure::StaleDocument)));
        assert!(err.to_string().contains("Compare"));
        assert!(compare(s).proposed().is_none());
    });
}

const TITLE: &str = "Wait for a healthy database";
const GOAL: &str = "Change only the worker startup condition.";
const CHECK: &str = "Require service_healthy for db.";
const BEFORE: &str = "service_started";
const AFTER: &str = "service_healthy";
const MANUAL: &str = "# developer note\r\n";

#[derive(Clone, Copy)]
struct Work {
    task: TaskId,
    node: NodeId,
    cause: NodeId,
}

fn graph(s: &Session, plan: &Plan) -> DiagramView {
    s.diagram_view(&tab(s), plan).unwrap()
}

fn analyze(s: &mut Session) {
    let result = s.request_diagram(&tab(s)).unwrap().analyze();
    assert_eq!(s.publish_diagram(result).unwrap(), DiagramStatus::Current);
}

fn verify_facts(facts: &Analysis, condition: Condition) {
    assert_eq!(facts.services().len(), 2);
    let [edge] = facts.dependencies() else {
        panic!("expected one dependency")
    };
    assert_eq!((edge.dependent(), edge.target()), ("worker", "db"));
    assert_eq!(edge.condition(), condition);
    assert!(facts.diagnostics().is_empty());
    assert!(matches!(
        facts.service("db").unwrap().healthcheck(),
        HealthCheck::Test(_)
    ));
}

fn advance(plan: &mut Plan, task: TaskId, to: Stage) {
    let command = plan.focus_card(task).unwrap().key(MoveKey::Right);
    assert!(matches!(
        plan.move_card(command).unwrap(),
        MoveResult::Moved(_)
    ));
    assert_eq!(plan.task(task).unwrap().stage(), to);
}

fn open(s: &mut Session) {
    assert!(s.active_tab().is_none());
    assert!(s.interrupted_reviews().unwrap().is_empty());
    let id = s.open_tab(FILE).unwrap();
    assert!(s.tab_review(id).unwrap().is_none());
    assert!(!tab(s).is_dirty());
    analyze(s);
}

fn seed(s: &mut Session) -> Work {
    open(s);
    let mut p = s.plan().unwrap();
    let initial = graph(s, &p);
    let facts = initial.analysis().unwrap();
    verify_facts(facts, Condition::ServiceStarted);
    let edge = &facts.dependencies()[0];
    let source = s.compose_input(&tab(s)).unwrap();
    assert_eq!(
        edge.condition_source().unwrap().resolve(&source),
        Some(BEFORE)
    );
    let HealthCheck::Test(check) = facts.service("db").unwrap().healthcheck() else {
        panic!()
    };
    assert_eq!(check.resolve(&source), Some("[CMD, private_probe]"));

    let mut map = p.outline();
    let cause = map
        .add_note(
            &mut p,
            "Startup race",
            "Investigate readiness",
            MapPosition::default(),
        )
        .unwrap();
    let node = map
        .add_note(&mut p, "Startup", GOAL, MapPosition { x: 200, y: 40 })
        .unwrap();
    p.focus_node(cause)
        .unwrap()
        .connect(&mut p, node, "addressed by")
        .unwrap();
    let task = p.focus_node(node).unwrap().convert(&mut p).unwrap();
    let mut card = p.task_mut(task).unwrap();
    card.add_check(CHECK).unwrap();
    card.add_check("Preserve the declared health test.")
        .unwrap();
    card.rename(TITLE).unwrap();
    advance(&mut p, task, Stage::Ready);
    advance(&mut p, task, Stage::InProgress);
    for owner in [ServiceOwner::Task(task), ServiceOwner::Node(node)] {
        s.link_diagram_service(&graph(s, &p), &mut p, owner)
            .unwrap();
    }
    s.focus_diagram(&graph(s, &p), DiagramItem::Dependency(0))
        .unwrap();
    s.jump_diagram(&graph(s, &p), SourcePart::Condition)
        .unwrap();
    s.link_task_file(&mut p, task, &tab(s)).unwrap();
    s.save_plan(&mut p).unwrap();
    assert!(matches!(
        s.close_tab(tab(s).id()).unwrap(),
        TabClose::Closed
    ));
    Work { task, node, cause }
}

fn check_links(plan: &Plan, work: Work) {
    let task = plan.task(work.task).unwrap();
    assert_eq!(plan.tasks().len(), 1);
    assert_eq!(task.title(), TITLE);
    assert_eq!(task.checks().len(), 2);
    assert_eq!(task.links().len(), 1);
    let node = plan.node(work.node).unwrap();
    assert_eq!(node.title, task.title());
    assert_eq!(node.task, Some(work.task));
    assert_eq!(node.position, MapPosition { x: 200, y: 40 });
    let [link] = plan.map_links() else { panic!() };
    assert_eq!(
        (link.from(), link.to(), link.label()),
        (work.cause, work.node, "addressed by")
    );
    let service = ServiceId::new(FILE, "worker").unwrap();
    assert_eq!(plan.service_links().len(), 2);
    assert!(plan.service_links().iter().all(|l| l.service() == &service));
}

fn approval(s: &mut Session, id: ReviewId) -> ApprovalPrompt {
    s.focus_review(s.review_panel(id).unwrap().focus_target())
        .unwrap();
    let controls = s.controls(Platform::Windows).unwrap();
    let action = controls
        .menu(Menu::Review)
        .find(|row| row.action() == Action::AcceptProposal)
        .unwrap();
    let Invocation::Approval(prompt) = s.invoke(action).unwrap() else {
        panic!()
    };
    prompt
}

// Verify every outbound turn, including the receipt turn. Neither the
// second check nor the neighboring health command belongs to this scope.
struct Witness {
    calls: Arc<AtomicUsize>,
    script: Scripted<std::vec::IntoIter<Part>>,
}

impl Provider for Witness {
    fn price(&self, _: TurnId) -> Price {
        Price::Free
    }
    fn begin(&mut self, request: Request<'_>) {
        assert_eq!(request.goal, format!("{GOAL}\n\nAcceptance check\n{CHECK}"));
        assert_eq!(request.selection, BEFORE);
        assert!(request.instructions.is_empty());
        match (request.turn.number, request.history) {
            (1, []) => assert!(request.previous.is_none()),
            (
                2,
                [
                    History::Exchange {
                        turn,
                        text,
                        call,
                        replacement,
                        receipt,
                    },
                ],
            ) => {
                assert_eq!(turn.number, 1);
                assert!(text.is_empty());
                assert_eq!(call.document, request.document);
                assert_eq!(call.revision, request.revision);
                assert_eq!(call.range, request.range);
                assert_eq!(replacement, AFTER);
                assert_eq!(Some(*receipt), request.previous);
            }
            _ => panic!("unexpected history in scoped request"),
        }
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.script.begin(request);
    }
    fn pull(&mut self) -> Option<Frame> {
        self.script.pull()
    }
}

fn select_condition(s: &mut Session, p: &Plan) {
    s.follow_service_link(&graph(s, p), p, &p.service_links()[0])
        .unwrap();
    s.focus_diagram(&graph(s, p), DiagramItem::Dependency(0))
        .unwrap();
    s.jump_diagram(&graph(s, p), SourcePart::Condition).unwrap();
}

fn script(
    s: &mut Session,
    p: &mut Plan,
    task: TaskId,
    calls: &Arc<AtomicUsize>,
) -> (ReviewId, ProposalId) {
    let prior = calls.load(Ordering::Relaxed);
    let current = tab(s);
    let view = current.view();
    let call = Call {
        id: 1,
        document: current.id(),
        revision: current.revision(),
        range: view.anchor..view.cursor,
        bytes: AFTER.len(),
    };
    let script = Scripted::new(vec![
        Part::ProposeEdit(call),
        Part::Replacement(AFTER.into()),
        Part::Complete,
        Part::Complete,
    ]);
    let mut opts = CardRunOptions::new(
        "Offline",
        Witness {
            script,
            calls: calls.clone(),
        },
        CardContext::Selection,
        Limits::default(),
    )
    .unwrap();
    opts.include_check(0).unwrap();
    let focus = p.focus_card(task).unwrap();
    let prompt = s.prepare_card_run(p, focus, &current, opts).unwrap();
    assert_eq!(prompt.selection(), BEFORE);
    assert_eq!(prompt.title(), TITLE);
    assert_eq!(prompt.destination(), "Offline");
    let review = prompt.confirm(s, p).unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), prior);
    for _ in 0..5 {
        assert!(!matches!(
            s.advance_review(review).unwrap(),
            Event::Reviewing(_)
        ));
    }
    let Event::Reviewing(proposal) = s.advance_review(review).unwrap() else {
        panic!()
    };
    assert_eq!(calls.load(Ordering::Relaxed), prior + 2);
    (review, proposal)
}

fn review(
    s: &mut Session,
    p: &mut Plan,
    work: Work,
    launch: &mut impl FnMut(&mut Session, &mut Plan, TaskId) -> (ReviewId, ProposalId),
) -> ReviewId {
    select_condition(s, p);
    let view = tab(s).view();
    let (review, proposal) = launch(s, p, work.task);
    let panel = s.review_panel(review).unwrap();
    assert_eq!(panel.task, Some(work.task));
    let diff = panel.diff.unwrap();
    assert_eq!(diff.id(), proposal);
    assert_eq!((diff.before(), diff.after()), (BEFORE, AFTER));
    assert_eq!(diff.rows().len(), 1);
    assert_eq!(diff.rows()[0].kind, DiffKind::Changed);
    let comparison = compare(s);
    let proposed = comparison.proposed().unwrap().unwrap();
    assert_eq!(proposed.source().proposal(), Some(diff.id()));
    verify_facts(comparison.saved().unwrap(), Condition::ServiceStarted);
    verify_facts(comparison.unsaved().unwrap(), Condition::ServiceStarted);
    verify_facts(proposed, Condition::ServiceHealthy);
    let delta = comparison.proposed_changes().unwrap();
    assert!(delta.services.is_empty());
    let [edge] = delta.dependencies.as_slice() else {
        panic!()
    };
    let mut expected = edge.before.unwrap();
    expected.condition = Condition::ServiceHealthy;
    assert_eq!(edge.after, Some(expected));
    assert_eq!(&edge.dependent, p.service_links()[0].service());
    assert!(comparison.render_text().contains(EFFECT));
    assert_eq!(tab(s).view(), view);
    assert_eq!(p.task(work.task).unwrap().stage(), Stage::InProgress);
    review
}

fn decide(
    s: &mut Session,
    work: Work,
    mut launch: impl FnMut(&mut Session, &mut Plan, TaskId) -> (ReviewId, ProposalId),
) {
    let mut plan = s.plan().unwrap();
    check_links(&plan, work);
    open(s);
    let id = tab(s).id();
    let path = tab(s).path().to_owned();
    assert_eq!(
        s.task_link_status(&plan, work.task, 0).unwrap(),
        LinkStatus::MatchesIdentity
    );
    let initial = graph(s, &plan);
    let first = review(s, &mut plan, work, &mut launch);
    let proposal = s.review_panel(first).unwrap().diff.unwrap().id();
    s.reject_review(first, proposal).unwrap();
    s.save_plan(&mut plan).unwrap();
    assert!(!tab(s).is_dirty());
    assert_eq!(fs::read_to_string(&path).unwrap(), SOURCE);
    assert_eq!(s.file(id).unwrap().document().text(), SOURCE);
    let now = graph(s, &plan);
    assert!(std::ptr::eq(
        initial.analysis().unwrap(),
        now.analysis().unwrap()
    ));
    let rejected = compare(s);
    assert!(rejected.proposed().is_none());
    verify_facts(rejected.saved().unwrap(), Condition::ServiceStarted);
    println!("Rejected · original disk bytes, editor and graph preserved");

    let second = review(s, &mut plan, work, &mut launch);
    let approval_waiting = approval(s, second);
    let delayed = s.request_comparison(&tab(s)).unwrap();
    // Keep the developer's change in the file through the retry and save.
    let bom = '\u{feff}'.len_utf8();
    s.replace(id, bom..bom, MANUAL).unwrap();
    let edited = SOURCE.replacen("# café", &format!("{MANUAL}# café"), 1);
    assert!(matches!(
        approval_waiting.confirm(s),
        Err(ReviewError::Agent(Failure::StaleDocument))
    ));
    assert_eq!(
        s.review_panel(second).unwrap().state,
        State::Failed(Failure::StaleDocument)
    );
    assert!(s.finish_comparison(delayed.analyze()).is_err());
    assert!(graph(s, &plan).is_stale());
    let refreshed = compare(s);
    assert!(refreshed.proposed().is_none());
    assert!(refreshed.unsaved_changes().unwrap().is_empty());
    assert_eq!(s.file(id).unwrap().document().text(), edited);
    assert!(tab(s).is_dirty());
    s.save_plan(&mut plan).unwrap();
    println!("Superseded · old approval and late result refused, manual edit retained");

    analyze(s);
    let third = review(s, &mut plan, work, &mut launch);
    let preview = s.comparison(&tab(s)).unwrap();
    println!("{}", preview.render_text());
    let confirm = approval(s, third);
    assert_eq!(s.file(id).unwrap().document().text(), edited);
    confirm.confirm(s).unwrap();
    assert!(graph(s, &plan).is_stale());
    let expected = edited.replace(BEFORE, AFTER);
    assert_eq!(s.file(id).unwrap().document().text(), expected);
    assert_eq!(fs::read_to_string(&path).unwrap(), SOURCE);
    let accepted = compare(s);
    assert_eq!(accepted.unsaved_changes(), preview.proposed_changes());
    assert!(accepted.proposed().is_none());
    assert!(s.undo(id).unwrap());
    assert_eq!(s.file(id).unwrap().document().text(), edited);
    assert!(tab(s).is_dirty());
    assert!(s.redo(id).unwrap());
    analyze(s);
    let after = graph(s, &plan);
    verify_facts(after.analysis().unwrap(), Condition::ServiceHealthy);
    let at = after.evidence(SourcePart::HealthCheck).unwrap();
    assert_eq!(
        at.resolve(&s.compose_input(&tab(s)).unwrap()),
        Some("[CMD, private_probe]")
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), SOURCE);
    s.save(id).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    assert!(!tab(s).is_dirty());
    let saved = compare(s);
    verify_facts(saved.saved().unwrap(), Condition::ServiceHealthy);
    assert!(saved.unsaved_changes().unwrap().is_empty());
    s.save_plan(&mut plan).unwrap();
    let card = plan.task(work.task).unwrap();
    assert_eq!(card.stage(), Stage::InProgress);
    assert!(
        card.checks()
            .iter()
            .all(|c| c.state() == &CheckState::Pending)
    );
    advance(&mut plan, work.task, Stage::Review);
    println!("Accepted · one undo group, original test and manual edit preserved on save");

    let mut edit = plan.task_mut(work.task).unwrap();
    edit.set_check(0, CheckState::Verified).unwrap();
    edit.set_check(
        1,
        CheckState::Unresolved("Verify the saved test after reopening.".into()),
    )
    .unwrap();
    let request = plan.focus_card(work.task).unwrap().key(MoveKey::Right);
    let MoveResult::ConfirmCompletion(prompt) = plan.move_card(request).unwrap() else {
        panic!()
    };
    assert!(matches!(
        prompt.task(&plan).unwrap().checks()[1].state(),
        CheckState::Unresolved(_)
    ));
    drop(prompt);
    s.save_plan(&mut plan).unwrap();
    assert_eq!(plan.task(work.task).unwrap().stage(), Stage::Review);
    let TabClose::NeedsDecision(request) = s.close_tab(id).unwrap() else {
        panic!("saving leaves the protected edit for explicit cleanup")
    };
    assert!(!request.is_dirty() && request.has_recovery());
    assert_eq!(s.inspect(0).unwrap().unwrap().text(), expected);
    assert!(s.close(request, CloseChoice::Discard).unwrap());
}

fn finish(s: &mut Session, work: Work) {
    open(s);
    let mut p = s.plan().unwrap();
    check_links(&p, work);
    assert!(s.card_reviews(&p, work.task).unwrap().is_empty());
    let task = p.task(work.task).unwrap();
    assert_eq!(task.stage(), Stage::Review);
    assert_eq!(
        task.attempts()
            .iter()
            .map(|a| a.outcome())
            .collect::<Vec<_>>(),
        [Outcome::Rejected, Outcome::Failed, Outcome::Accepted]
    );
    assert_eq!(task.checks()[0].state(), &CheckState::Verified);
    assert_eq!(
        task.checks()[1].state(),
        &CheckState::Unresolved("Verify the saved test after reopening.".into())
    );
    s.follow_service_link(&graph(s, &p), &p, &p.service_links()[1])
        .unwrap();
    let view = graph(s, &p);
    assert!(view.unresolved_links().is_empty());
    let facts = view.analysis().unwrap();
    verify_facts(facts, Condition::ServiceHealthy);
    let HealthCheck::Test(test) = facts.service("db").unwrap().healthcheck() else {
        panic!()
    };
    assert_eq!(
        test.resolve(&s.compose_input(&tab(s)).unwrap()),
        Some("[CMD, private_probe]")
    );
    p.task_mut(work.task)
        .unwrap()
        .set_check(1, CheckState::Verified)
        .unwrap();
    let move_card = p.focus_card(work.task).unwrap().key(MoveKey::Right);
    let MoveResult::ConfirmCompletion(confirm) = p.move_card(move_card).unwrap() else {
        panic!()
    };
    assert_eq!(confirm.task(&p).unwrap().stage(), Stage::Review);
    confirm.confirm(&mut p).unwrap();
    s.save_plan(&mut p).unwrap();
    let done = s.plan().unwrap();
    assert_eq!(done.task(work.task).unwrap().stage(), Stage::Done);
    assert!(
        done.task(work.task)
            .unwrap()
            .checks()
            .iter()
            .all(|c| c.state() == &CheckState::Verified)
    );
    assert!(matches!(
        s.close_tab(tab(s).id()).unwrap(),
        TabClose::Closed
    ));
    println!("Reopened · 3 attempts, 2 verified checks, developer confirmed Done");
}

#[test]
fn offline_exit() {
    walkthrough(|s, work| {
        let calls = Arc::new(AtomicUsize::new(0));
        decide(s, work, |s, p, task| script(s, p, task, &calls));
        assert_eq!(calls.load(Ordering::Relaxed), 6);
    });
}

fn walkthrough(exercise: impl FnOnce(&mut Session, Work) + Send + 'static) {
    let dir = Fixture::new();
    fs::write(dir.project.join(FILE), SOURCE).unwrap();
    let mut worker = dir.worker();
    let work = run(&worker, seed);
    worker.shutdown().unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| exercise(s, work));
    worker.shutdown().unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| finish(s, work));
    worker.shutdown().unwrap();
}
