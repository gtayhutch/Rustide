#![forbid(unsafe_code)]
#![cfg(feature = "local-files")]

#[path = "support/envelopes.rs"]
mod envelopes;
#[path = "comparison/exit.rs"]
mod exit;
mod support;

use rustide_editor::agent::{Call, Event, Limits, Part, ProposalId, Scripted};
use rustide_editor::compose::{Condition, comparison::Comparison};
use rustide_editor::workspace::{CloseChoice, ReviewId, Session, Tab, ViewState};
use std::{fs, sync::Arc};
use support::{Fixture, run};

const FILE: &str = "compose.yaml";
const SOURCE: &str = concat!(
    "\u{feff}# café 🧭\r\nservices:\r\n  worker:\r\n    depends_on:\r\n      db:\r\n",
    "        condition: service_started\r\n  db:\r\n    healthcheck:\r\n",
    "      test: [CMD, private_probe]\r\n",
);

fn tab(s: &Session) -> Tab {
    s.tab(s.active_tab().unwrap()).unwrap()
}

fn fixture(source: &str, op: impl FnOnce(&mut Session) + Send + 'static) {
    let dir = Fixture::new();
    fs::write(dir.project.join(FILE), source).unwrap();
    let mut worker = dir.worker();
    run(&worker, move |s| {
        s.open_tab(FILE).unwrap();
        op(s);
        for tab in s.tabs().collect::<Vec<_>>() {
            s.close(s.request_close(tab.id()).unwrap(), CloseChoice::Discard)
                .unwrap();
        }
    });
    worker.shutdown().unwrap();
}

fn propose(s: &mut Session, before: &str, after: &str) -> (ReviewId, ProposalId) {
    let id = tab(s).id();
    let doc = s.file(id).unwrap().document();
    let start = doc.text().find(before).unwrap();
    let range = start..start + before.len();
    let call = Call {
        id: 1,
        document: id,
        revision: doc.revision(),
        range: range.clone(),
        bytes: after.len(),
    };
    s.set_view(
        &tab(s),
        ViewState {
            anchor: range.start,
            cursor: range.end,
            ..ViewState::default()
        },
    )
    .unwrap();
    let provider = Scripted::new([
        Part::ProposeEdit(call),
        Part::Replacement(after.into()),
        Part::Complete,
        Part::Complete,
    ]);
    let review = s
        .start_review(&tab(s), "Review startup", provider, Limits::default())
        .unwrap();
    for _ in 0..5 {
        assert!(!matches!(
            s.advance_review(review).unwrap(),
            Event::Reviewing(_)
        ));
    }
    let Event::Reviewing(proposal) = s.advance_review(review).unwrap() else {
        panic!()
    };
    (review, proposal)
}

fn compare(s: &mut Session) -> Arc<Comparison> {
    let request = s.request_comparison(&tab(s)).unwrap();
    s.finish_comparison(request.analyze()).unwrap()
}

#[test]
fn reject_accept_undo_and_save_keep_each_condition_in_its_own_layer() {
    fixture(SOURCE, |s| {
        let id = tab(s).id();
        let disk = tab(s).path().to_owned();
        let (review, proposal) = propose(s, "service_started", "service_healthy");
        let before = tab(s);
        let panel = compare(s);
        assert!(panel.unsaved_changes().unwrap().is_empty());
        let delta = panel.proposed_changes().unwrap();
        assert!(delta.services.is_empty());
        let [edge] = &delta.dependencies[..] else {
            panic!()
        };
        assert_eq!(
            (edge.dependent.name(), edge.target.name()),
            ("worker", "db")
        );
        assert_eq!(edge.before.unwrap().condition, Condition::ServiceStarted);
        assert_eq!(edge.after.unwrap().condition, Condition::ServiceHealthy);
        let projected = panel.proposed().unwrap().unwrap();
        assert_eq!(projected.source().proposal(), Some(proposal));
        let token = projected.dependencies()[0].condition_source().unwrap();
        assert!(token.resolve(&s.compose_input(&before).unwrap()).is_none());
        assert_eq!(
            panel.saved().unwrap().dependencies()[0].condition(),
            Condition::ServiceStarted
        );
        assert_eq!(
            panel.unsaved().unwrap().dependencies()[0].condition(),
            Condition::ServiceStarted
        );
        assert_eq!(before.view(), tab(s).view());
        assert!(!tab(s).is_dirty());
        let output = panel.render_text();
        assert!(!output.contains("private_probe"));
        println!("{output}");
        s.reject_review(review, proposal).unwrap();
        assert!(s.comparison(&tab(s)).is_err());
        assert!(compare(s).proposed().is_none());
        assert_eq!(s.file(id).unwrap().document().text(), SOURCE);

        let (review, proposal) = propose(s, "service_started", "service_healthy");
        s.focus_review(s.review_panel(review).unwrap().focus_target())
            .unwrap();
        let fresh = compare(s);
        assert_eq!(fresh.proposed_changes().unwrap(), delta);
        s.accept_review(&tab(s), review, proposal).unwrap();
        assert!(s.comparison(&tab(s)).is_err());
        let accepted = compare(s);
        assert!(accepted.proposed().is_none());
        assert_eq!(accepted.unsaved_changes().unwrap(), delta);
        assert_eq!(fs::read_to_string(&disk).unwrap(), SOURCE);
        assert!(s.undo(id).unwrap());
        assert!(compare(s).unsaved_changes().unwrap().is_empty());
        assert!(s.redo(id).unwrap());
        s.save(id).unwrap();
        let saved = compare(s);
        assert!(saved.unsaved_changes().unwrap().is_empty());
        assert_eq!(
            saved.saved().unwrap().dependencies()[0].condition(),
            Condition::ServiceHealthy
        );
        assert_eq!(
            fs::read_to_string(disk).unwrap(),
            SOURCE.replace("service_started", "service_healthy")
        );
    });
}

#[test]
fn a_link_from_either_planning_view_follows_only_a_current_matching_service() {
    use rustide_editor::planning::{MapPosition, Plan, ServiceOwner};
    use rustide_editor::workspace::diagram::{DiagramItem, DiagramStatus};
    fixture(SOURCE, |s| {
        let id = tab(s).id();
        let mut plan = s.plan().unwrap();
        let task = plan.create("Startup", "Wait for db").unwrap();
        let node = plan
            .outline()
            .add_note(&mut plan, "Startup", "", MapPosition::default())
            .unwrap();
        let graph = |s: &Session, p: &Plan| s.diagram_view(&tab(s), p).unwrap();
        let refresh = |s: &mut Session| {
            let result = s.request_diagram(&tab(s)).unwrap().analyze();
            assert_eq!(s.publish_diagram(result).unwrap(), DiagramStatus::Current);
        };
        refresh(s);
        let old = graph(s, &plan);
        s.link_diagram_service(&old, &mut plan, ServiceOwner::Task(task))
            .unwrap();
        assert!(
            s.link_diagram_service(&old, &mut plan, ServiceOwner::Node(node))
                .is_err()
        );
        s.link_diagram_service(&graph(s, &plan), &mut plan, ServiceOwner::Node(node))
            .unwrap();
        s.save_plan(&mut plan).unwrap();
        let current = graph(s, &plan);
        assert_eq!(
            current.nodes()[0].linked_owners,
            [ServiceOwner::Task(task), ServiceOwner::Node(node)]
        );
        let link = plan.service_links()[1].clone();
        let (review, proposal) = propose(s, "service_started", "service_healthy");
        let preview = compare(s);
        assert_eq!(
            &preview.proposed_changes().unwrap().dependencies[0].dependent,
            link.service()
        );
        assert!(
            preview
                .proposed()
                .unwrap()
                .unwrap()
                .service_by_id(link.service())
                .is_some()
        );
        s.reject_review(review, proposal).unwrap();
        let no_worker = "services:\n  db: {}";
        s.replace(id, 0..SOURCE.len(), no_worker).unwrap();
        assert!(s.follow_service_link(&current, &plan, &link).is_err());
        refresh(s);
        let missing = graph(s, &plan);
        assert_eq!(missing.unresolved_links().len(), 2);
        assert!(s.follow_service_link(&missing, &plan, &link).is_err());
        s.replace(id, 0..no_worker.len(), "services:\n  db: {}\n  worker: {}")
            .unwrap();
        refresh(s);
        for linked in plan.service_links() {
            s.follow_service_link(&graph(s, &plan), &plan, linked)
                .unwrap();
            let now = graph(s, &plan);
            assert!(now.unresolved_links().is_empty());
            assert_eq!(now.selected(), Some(DiagramItem::Service(1)));
            assert_eq!(now.nodes()[1].id, *link.service());
        }
        assert_eq!(tab(s).id(), id);
        let before = graph(s, &plan);
        plan.unlink_service(link.owner(), link.service()).unwrap();
        assert!(s.follow_service_link(&before, &plan, &link).is_err());
        assert!(
            s.follow_service_link(&graph(s, &plan), &plan, &link)
                .is_err()
        );
    });
}

#[test]
fn distinguish_local_and_proposed_changes_including_a_proposal_that_reverts_the_editor() {
    fixture(SOURCE, |s| {
        let id = tab(s).id();
        let at = SOURCE.find("service_started").unwrap();
        s.replace(
            id,
            at..at + "service_started".len(),
            "service_completed_successfully",
        )
        .unwrap();
        let (run, proposal) = propose(s, "service_completed_successfully", "service_started");
        let panel = compare(s);
        let local = &panel.unsaved_changes().unwrap().dependencies[0];
        let suggested = &panel.proposed_changes().unwrap().dependencies[0];
        assert_eq!(local.before, suggested.after);
        assert_eq!(local.after, suggested.before);
        assert_eq!(
            local.after.unwrap().condition,
            Condition::ServiceCompletedSuccessfully
        );
        assert!(panel.combined_changes().unwrap().is_empty());
        assert!(tab(s).is_dirty());
        s.reject_review(run, proposal).unwrap();
        let after = compare(s);
        assert_eq!(after.unsaved_changes(), panel.unsaved_changes());
        assert!(after.combined_changes().is_none());
    });
}

#[test]
fn matching_uses_identity_and_effective_flags_but_detects_changed_test_commands() {
    use rustide_editor::compose::{Issue, comparison::Health};
    let original = "services:\n  app:\n    depends_on: [db]\n  db:\n    healthcheck:\n      test: [CMD, old_secret]\n";
    fixture(original, move |s| {
        let id = tab(s).id();
        let equivalent = concat!(
            "services:\n  db:\n    healthcheck:\n      test: [CMD, old_secret]\n",
            "  app:\n    depends_on:\n      db:\n        condition: service_started\n",
            "        required: true\n        restart: false\n",
        );
        s.replace(id, 0..original.len(), equivalent).unwrap();
        assert!(compare(s).unsaved_changes().unwrap().is_empty());
        let altered = equivalent
            .replace("old_secret", "new_secret")
            .replace("required: true", "required: false")
            .replace("restart: false", "restart: true");
        s.replace(id, 0..equivalent.len(), &altered).unwrap();
        let panel = compare(s);
        let changes = panel.unsaved_changes().unwrap();
        let [db] = &changes.services[..] else {
            panic!()
        };
        assert_eq!(db.service.name(), "db");
        assert_eq!(db.before, Some(Health::Test));
        assert_eq!(db.after, Some(Health::Test));
        assert!(db.test_changed);
        let [edge] = &changes.dependencies[..] else {
            panic!()
        };
        assert_eq!(edge.target, db.service);
        assert!(!edge.after.unwrap().required);
        assert!(edge.after.unwrap().restart);
        assert!(!panel.render_text().contains("secret"));
        assert!(panel.render_text().contains("test changed"));
        let removed = "services:\n  app:\n    depends_on: [db]\n  replacement: {}";
        s.replace(id, 0..altered.len(), removed).unwrap();
        let panel = compare(s);
        let changes = panel.unsaved_changes().unwrap();
        assert_eq!(changes.services.len(), 2);
        assert_eq!(changes.services[0].after, None);
        assert_eq!(changes.services[1].before, None);
        assert_eq!(
            changes.dependencies[0].after.unwrap().issue,
            Some(Issue::MissingService)
        );
        let other = "services:\n  app:\n    depends_on: [cache]\n  cache: {}";
        s.replace(id, 0..removed.len(), other).unwrap();
        let panel = compare(s);
        let edges = &panel.unsaved_changes().unwrap().dependencies;
        assert_eq!(edges.len(), 2);
        assert!(edges[0].before.is_none() && edges[0].after.is_some());
        assert!(edges[1].before.is_some() && edges[1].after.is_none());
    });
}

#[test]
fn a_failed_projection_never_substitutes_an_empty_graph_or_leaks_the_replacement() {
    use rustide_editor::compose::ErrorKind;
    fixture(SOURCE, |s| {
        let (review, proposal) = propose(s, "service_started", "private_invalid_condition");
        let panel = compare(s);
        let Err(error) = panel.proposed().unwrap() else {
            panic!()
        };
        assert_eq!(error.kind(), ErrorKind::InvalidCondition);
        assert_eq!(error.evidence().source().proposal(), Some(proposal));
        assert!(panel.proposed_changes().is_none() && panel.combined_changes().is_none());
        assert!(panel.unsaved_changes().unwrap().is_empty());
        assert!(!panel.render_text().contains("private"));
        assert_eq!(s.file(tab(s).id()).unwrap().document().text(), SOURCE);
        s.reject_review(review, proposal).unwrap();
    });
    fixture("invalid", |s| {
        let (review, proposal) = propose(s, "invalid", "services: {}");
        let panel = compare(s);
        assert!(panel.saved().is_err() && panel.unsaved().is_err());
        assert!(panel.proposed().unwrap().unwrap().services().is_empty());
        assert!(panel.unsaved_changes().is_none());
        assert!(panel.proposed_changes().is_none());
        assert!(panel.combined_changes().is_none());
        s.reject_review(review, proposal).unwrap();
    });
}

#[test]
fn projection_enforces_the_compose_limit_before_copying_the_result() {
    use rustide_editor::compose::{ErrorKind, MAX_BYTES};
    let mut full = SOURCE.to_owned();
    while MAX_BYTES - full.len() > 4096 {
        full.push_str(&format!("#{}\n", "x".repeat(4094)));
    }
    full.push_str(&"#".repeat(MAX_BYTES - full.len()));
    fixture(&full, |s| {
        let (review, proposal) = propose(s, "service_started", "service_completed_successfully");
        let panel = compare(s);
        assert!(panel.unsaved_changes().unwrap().is_empty());
        let Err(error) = panel.proposed().unwrap() else {
            panic!()
        };
        assert_eq!(error.kind(), ErrorKind::Limit);
        assert_eq!(error.evidence().source().proposal(), Some(proposal));
        assert!(panel.proposed_changes().is_none());
        s.reject_review(review, proposal).unwrap();
    });
}

#[test]
fn a_late_result_cannot_replace_newer_work_or_outlive_its_review_or_file() {
    fixture(SOURCE, |s| {
        let id = tab(s).id();
        let request = |s: &mut Session| s.request_comparison(&tab(s)).unwrap();
        let older = request(s);
        let current = compare(s);
        assert!(s.finish_comparison(older.analyze()).is_err());
        assert!(Arc::ptr_eq(&current, &s.comparison(&tab(s)).unwrap()));
        let pending = request(s);
        let (review, _) = propose(s, "service_started", "service_healthy");
        assert!(s.finish_comparison(pending.analyze()).is_err());
        let pending = request(s);
        s.cancel_review(review).unwrap();
        assert!(s.finish_comparison(pending.analyze()).is_err());
        let (review, proposal) = propose(s, "service_started", "service_healthy");
        let late = request(s);
        s.reject_review(review, proposal).unwrap();
        let (next, _) = propose(s, "service_started", "service_healthy");
        assert!(s.finish_comparison(late.analyze()).is_err());
        let late = request(s);
        s.interrupt_review(next).unwrap();
        assert!(s.finish_comparison(late.analyze()).is_err());
        let pending = request(s);
        s.replace(id, 0..0, "# edit\n").unwrap();
        s.undo(id).unwrap();
        assert!(s.finish_comparison(pending.analyze()).is_err());
        s.replace(id, 0..0, "# save\n").unwrap();
        let saving = request(s);
        let same_revision = tab(s).revision();
        s.save(id).unwrap();
        assert_eq!(tab(s).revision(), same_revision);
        assert!(s.finish_comparison(saving.analyze()).is_err());
        let pending = request(s);
        s.save_as(id, "second.yaml").unwrap();
        assert!(s.finish_comparison(pending.analyze()).is_err());
        let pending = request(s);
        s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
            .unwrap();
        s.open_tab("second.yaml").unwrap();
        assert!(s.finish_comparison(pending.analyze()).is_err());
        let pending = request(s);
        fs::write(tab(s).path(), "services: {}").unwrap();
        assert!(s.finish_comparison(pending.analyze()).is_err());
        assert!(s.comparison(&tab(s)).is_err());
    });
}

#[test]
fn expired_previews_release_their_graphs_when_the_host_drops_its_copy() {
    fixture(SOURCE, |s| {
        let id = tab(s).id();
        for action in ["reject", "cancel", "interrupt"] {
            let (review, proposal) = propose(s, "service_started", "service_healthy");
            let panel = compare(s);
            let weak = Arc::downgrade(&panel);
            drop(panel);
            assert!(weak.upgrade().is_some());
            match action {
                "reject" => s.reject_review(review, proposal).unwrap(),
                "cancel" => s.cancel_review(review).unwrap(),
                _ => s.interrupt_review(review).unwrap(),
            }
            assert!(weak.upgrade().is_none());
        }
        let weak = Arc::downgrade(&compare(s));
        s.replace(id, 0..0, "# edit\n").unwrap();
        assert!(weak.upgrade().is_none());
        let weak = Arc::downgrade(&compare(s));
        s.save(id).unwrap();
        assert!(weak.upgrade().is_none());
    });
}

#[test]
fn an_image_change_cannot_be_mistaken_for_an_unchanged_file() {
    fixture("services:\n  db:\n    image: private:v1\n", |s| {
        let (review, proposal) = propose(s, "private:v1", "private:v2");
        let panel = compare(s);
        let text = panel.render_text();
        assert!(panel.proposed_changes().unwrap().is_empty());
        assert!(text.contains("No changes to tracked"));
        assert!(!text.contains("No configuration changes"));
        assert!(!text.contains("private"));
        s.reject_review(review, proposal).unwrap();
    });
}

#[test]
fn an_off_worker_preview_waits_for_review_and_never_activates_its_tab() {
    let dir = Fixture::new();
    fs::write(dir.project.join(FILE), SOURCE).unwrap();
    let mut worker = dir.worker();
    let (review, pending) = run(&worker, |s| {
        let id = s.open_tab(FILE).unwrap();
        let start = SOURCE.find("service_started").unwrap();
        let range = start..start + "service_started".len();
        s.set_view(
            &tab(s),
            ViewState {
                anchor: range.start,
                cursor: range.end,
                ..ViewState::default()
            },
        )
        .unwrap();
        let provider = Scripted::new([
            Part::ProposeEdit(Call {
                id: 1,
                document: id,
                revision: tab(s).revision(),
                range,
                bytes: 15,
            }),
            Part::Replacement("service_healthy".into()),
            Part::Complete,
            Part::Complete,
        ]);
        let review = s
            .start_review(&tab(s), "Startup", provider, Limits::default())
            .unwrap();
        for _ in 0..5 {
            s.advance_review(review).unwrap();
        }
        assert!(compare(s).proposed().is_none());
        (review, s.request_comparison(&tab(s)).unwrap())
    });
    let late = pending.analyze();
    let (request, other) = run(&worker, move |s| {
        assert!(matches!(
            s.advance_review(review).unwrap(),
            Event::Reviewing(_)
        ));
        assert!(s.finish_comparison(late).is_err());
        let job = s.request_comparison(&tab(s)).unwrap();
        (job, s.open_tab("file").unwrap())
    });
    let result = request.analyze();
    run(&worker, move |s| {
        let panel = s.finish_comparison(result).unwrap();
        assert_eq!(s.active_tab(), Some(other));
        assert!(s.comparison(&tab(s)).is_err());
        s.select_tab(review.document).unwrap();
        assert!(Arc::ptr_eq(&panel, &s.comparison(&tab(s)).unwrap()));
        let weak = Arc::downgrade(&panel);
        drop(panel);
        fs::write(tab(s).path(), "services: {}").unwrap();
        assert!(s.comparison(&tab(s)).is_err());
        assert!(weak.upgrade().is_none());
        s.cancel_review(review).unwrap();
        for id in [other, review.document] {
            s.close(s.request_close(id).unwrap(), CloseChoice::Discard)
                .unwrap();
        }
    });
    worker.shutdown().unwrap();
}
