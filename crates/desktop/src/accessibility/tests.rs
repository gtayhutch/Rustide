use super::*;
use accesskit::{TextDirection, TextPosition, TextSelection};
use rustide_editor::{
    Document,
    workbench::{SourceInput, TabAction, TabDecision, TabStrip},
};
use std::collections::HashSet;

fn sample(s: &str) -> Workbench<'static> {
    Workbench::from_source(
        SourceInput::caret_example(&[("sample", false)], 0, Document::new(s).snapshot()).unwrap(),
        680,
        360,
    )
    .unwrap()
}

fn action(target_node: NodeId, action: Action) -> ActionRequest {
    ActionRequest {
        action,
        target_tree: TreeId::ROOT,
        target_node,
        data: None,
    }
}

fn position(node: NodeId, character_index: usize) -> TextPosition {
    TextPosition {
        node,
        character_index,
    }
}

impl Projection {
    fn node(&self, id: NodeId) -> &Node {
        &self.update.nodes.iter().find(|(k, _)| *k == id).unwrap().1
    }

    fn control(&self, target: Target) -> NodeId {
        self.controls.iter().find(|(_, t)| *t == target).unwrap().0
    }

    fn editor_id(&self) -> NodeId {
        self.editor.as_ref().unwrap().id
    }

    fn runs(&self) -> &[NodeId] {
        self.node(self.editor_id()).children()
    }

    fn select(&self, anchor: TextPosition, focus: TextPosition) -> ActionRequest {
        ActionRequest {
            data: Some(ActionData::SetTextSelection(TextSelection {
                anchor,
                focus,
            })),
            ..action(self.editor_id(), Action::SetTextSelection)
        }
    }

    fn verify(&self) {
        let mut ids = HashSet::new();
        let mut children = HashSet::from([ROOT]);
        for (id, node) in &self.update.nodes {
            assert!(ids.insert(*id));
            for child in node.children() {
                assert!(children.insert(*child));
            }
            if node.role() == Role::TextRun {
                let value = node.value().unwrap();
                let mut offset = 0;
                for &len in node.character_lengths() {
                    assert!(len > 0);
                    offset += usize::from(len);
                    assert!(value.is_char_boundary(offset));
                }
                assert_eq!(offset, value.len());
                let words = node.word_starts();
                assert!(words.windows(2).all(|p| p[0] < p[1]));
                assert!(
                    words
                        .iter()
                        .all(|&n| usize::from(n) < node.character_lengths().len())
                );
                if node.bounds().is_some() && node.text_direction().is_some() {
                    assert_eq!(
                        node.character_positions().unwrap().len(),
                        node.character_lengths().len()
                    );
                    assert_eq!(
                        node.character_widths().unwrap().len(),
                        node.character_lengths().len()
                    );
                }
            }
        }
        assert_eq!(ids, children);
        assert!(ids.contains(&self.update.focus));
    }
}

#[test]
fn presented_frame_and_scaled_controls_share_focus_and_geometry() {
    let facts = preview::analysis().unwrap();
    let mut ui = preview::workbench(&facts, INITIAL).unwrap();
    let mut text = Text::load().unwrap();
    let mut model = Model::default();
    assert!(model.project(&ui, &mut text, false).is_err());
    check(&mut ui, &mut text).unwrap();
    assert!(matches!(
        model.project(&ui, &mut text, false),
        Err(Error::Unpresented)
    ));
    let mut last = None;
    for scale in [1., 1.5, 2.] {
        let size = INITIAL.to_logical::<f64>(1.).to_physical::<u32>(scale);
        ui.resize_scaled(size.width, size.height, scale).unwrap();
        let mut pixels = vec![0; (size.width * size.height) as usize];
        assert!(
            preview::paint(&mut ui, &mut text, &mut pixels[..], |_| Ok((size, scale))).unwrap()
        );
        let tree = model.project(&ui, &mut text, false).unwrap();
        tree.verify();
        assert_eq!(tree.update.focus, tree.editor_id());
        let keys = (
            tree.editor_id(),
            tree.runs()[0],
            tree.control(Target::Tab(0)),
        );
        if let Some(old) = last.replace(keys) {
            assert_eq!(keys, old);
        }
        for item in ui.frame().items() {
            if !matches!(item.target, Target::SourceLine(_)) {
                let node = tree.node(tree.control(item.target));
                assert_eq!(node.label(), Some(item.name.as_str()));
                assert_eq!(
                    node.bounds(),
                    Some(bounds(ui.frame().viewport().physical_rect(item.bounds)))
                );
                assert_eq!(node.is_selected().unwrap_or_default(), item.selected);
            }
        }
        let first = tree.node(tree.runs()[0]);
        assert_eq!(
            first.bounds().unwrap().x0,
            tree.node(tree.editor_id()).bounds().unwrap().x0
        );
    }
}

#[test]
fn reverse_selection_round_trips_clusters_breaks_and_empty_lines() {
    let mut ui = sample("e\u{301} 👨‍👩‍👧‍👦\r\n日本\n");
    let mut text = Text::load().unwrap();
    let mut model = Model::default();
    let tree = model.project(&ui, &mut text, false).unwrap();
    tree.verify();
    let ids = tree.runs();
    assert_eq!(ids.len(), 3);
    assert_eq!(tree.node(ids[0]).character_lengths(), &[3, 1, 25, 2]);
    assert_eq!(tree.node(ids[2]).value(), Some(""));
    let anchor = position(ids[1], 1);
    let focus = position(ids[0], 3);
    let pending = tree
        .capture(&ui, &mut text, tree.select(anchor, focus))
        .unwrap();
    ui.dispatch(pending).unwrap();
    let pos = ui.source_position().unwrap();
    assert_eq!((pos.anchor, pos.cursor), (34, 29));
    let after = model.project(&ui, &mut text, false).unwrap();
    assert_eq!(
        after.node(after.editor_id()).text_selection(),
        Some(&TextSelection { anchor, focus })
    );
    let end = position(ids[2], 0);
    ui.dispatch(
        after
            .capture(&ui, &mut text, after.select(end, end))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(ui.source_position().unwrap().cursor, 38);
}

#[test]
fn stale_selection_is_rejected_before_capture_and_after_enqueue() {
    let mut ui = Workbench::from_source(preview::source(0).unwrap(), 1040, 610).unwrap();
    let mut text = Text::load().unwrap();
    let mut model = Model::default();
    let old = model.project(&ui, &mut text, false).unwrap();
    let p = position(old.runs()[0], 1);
    let queued = old.capture(&ui, &mut text, old.select(p, p)).unwrap();
    let click = action(old.control(Target::Tab(1)), Action::Click);
    ui.dispatch(old.capture(&ui, &mut text, click).unwrap())
        .unwrap();
    assert_eq!(
        ui.take_tab_request().unwrap().action(),
        TabAction::Select(1)
    );
    ui.set_source(preview::source(1).unwrap());
    let fresh = model.project(&ui, &mut text, false).unwrap();
    assert_ne!(old.editor_id(), fresh.editor_id());
    assert!(matches!(
        old.capture(&ui, &mut text, old.select(p, p)),
        Err(Error::Stale)
    ));
    assert!(matches!(ui.dispatch(queued), Err(Error::Stale)));
    assert!(matches!(
        fresh.capture(&ui, &mut text, fresh.select(p, p)),
        Err(Error::InvalidSelection)
    ));
    assert_eq!(ui.source_position().unwrap().cursor, 0);
}

#[test]
fn malformed_and_unadvertised_actions_leave_the_selection_alone() {
    let mut ui = sample("e\u{301}👨‍👩‍👧‍👦\r\nz");
    let mut text = Text::load().unwrap();
    let tree = Model::default().project(&ui, &mut text, false).unwrap();
    for byte in [1, 2, 7, 29, usize::MAX] {
        assert!(ui.capture_source_selection(0, byte, &mut text).is_err());
    }
    let id = tree.runs()[0];
    let start = position(id, 0);
    for request in [
        tree.select(start, position(id, usize::MAX)),
        tree.select(start, position(id, 3)),
        tree.select(start, position(ROOT, 0)),
        action(id, Action::Click),
        action(tree.editor_id(), Action::SetValue),
        action(tree.editor_id(), Action::SetTextSelection),
        ActionRequest {
            action: Action::Click,
            target_node: tree.control(Target::Tab(0)),
            ..tree.select(start, start)
        },
    ] {
        assert!(tree.capture(&ui, &mut text, request).is_err());
    }
    assert_eq!(ui.source_position().unwrap().cursor, 0);
    ui.set_active(false);
    assert!(
        tree.capture(&ui, &mut text, tree.select(start, start))
            .is_err()
    );
    assert!(ui.capture_source_selection(0, 0, &mut text).is_err());
}

#[test]
fn scrolling_retains_overlapping_runs_and_reveals_margin_selections() {
    let mut ui = sample(&"one two\n".repeat(1000));
    let mut text = Text::load().unwrap();
    let mut model = Model::default();
    let before = model.project(&ui, &mut text, false).unwrap();
    let n = ui.source_lines().unwrap().len();
    assert_eq!(before.runs().len(), n + 1);
    assert!(before.node(before.runs()[n]).bounds().is_none());
    assert!(
        ui.capture_source_selection(0, (n + 1) * 8, &mut text)
            .is_err()
    );
    let request = action(before.editor_id(), Action::ScrollDown);
    ui.dispatch(before.capture(&ui, &mut text, request).unwrap())
        .unwrap();
    let next = model.project(&ui, &mut text, false).unwrap();
    assert_eq!(next.runs().len(), n + 2);
    assert_eq!(&next.runs()[..2], &before.runs()[n - 1..]);
    assert_eq!(next.update.focus, before.editor_id());
    assert!(next.node(next.editor_id()).text_selection().is_none());
    let p = position(next.runs()[n + 1], 4);
    ui.dispatch(next.capture(&ui, &mut text, next.select(p, p)).unwrap())
        .unwrap();
    assert!(ui.source_lines().unwrap().contains(&(2 * n)));
    assert_eq!(ui.source_position().unwrap().cursor, 2 * n * 8 + 4);
    let tree = model.project(&ui, &mut text, false).unwrap();
    let request = action(tree.editor_id(), Action::ScrollUp);
    ui.dispatch(tree.capture(&ui, &mut text, request).unwrap())
        .unwrap();
    assert!(ui.source_lines().unwrap().start < n);
}

#[test]
fn words_and_mixed_direction_runs_use_the_displayed_layout() {
    let ui = sample("  one two\tthree\rhello مرحبا world\u{202e}");
    let mut text = Text::load().unwrap();
    let tree = Model::default().project(&ui, &mut text, false).unwrap();
    tree.verify();
    let runs = tree.runs();
    assert_eq!(tree.node(runs[0]).word_starts(), &[0, 2, 6, 10]);
    let mut s = String::new();
    for &id in runs {
        s.push_str(tree.node(id).value().unwrap());
    }
    assert_eq!(s, "  one two\tthree\nhello مرحبا world�");
    assert!(
        runs.iter()
            .any(|&id| tree.node(id).text_direction() == Some(TextDirection::RightToLeft))
    );
}

#[test]
fn long_words_split_without_inventing_a_word_or_splitting_a_grapheme() {
    let mut ui = sample(&format!("{}e\u{301} b\r\n", "a".repeat(255)));
    let mut text = Text::load().unwrap();
    let tree = Model::default().project(&ui, &mut text, false).unwrap();
    tree.verify();
    let ids = tree.runs();
    assert_eq!(tree.node(ids[0]).next_on_line(), Some(ids[1]));
    assert_eq!(tree.node(ids[1]).previous_on_line(), Some(ids[0]));
    assert_eq!(tree.node(ids[1]).character_lengths(), &[3, 1, 1, 2]);
    assert_eq!(tree.node(ids[1]).word_starts(), &[2]);
    let p = position(ids[1], 1);
    ui.dispatch(tree.capture(&ui, &mut text, tree.select(p, p)).unwrap())
        .unwrap();
    assert_eq!(ui.source_position().unwrap().cursor, 258);
}

#[test]
fn unrepresentable_rows_are_explicit_and_cannot_be_selected_or_bridged() {
    let oversized = format!("x{}", "\u{301}".repeat(128));
    for s in [oversized, "a".repeat(1025)] {
        let ui = sample(&format!("ok\n{s}\nend"));
        let mut text = Text::load().unwrap();
        let tree = Model::default().project(&ui, &mut text, false).unwrap();
        tree.verify();
        let ids = tree.runs();
        assert_eq!(tree.node(ids[1]).value(), Some("Line unavailable\n"));
        for &id in &ids[1..] {
            let request = tree.select(position(ids[0], 0), position(id, 0));
            assert!(tree.capture(&ui, &mut text, request).is_err());
        }
        assert_eq!(ui.source_row(1).unwrap().end, s.len() + 3);
    }
}

#[test]
fn contrast_change_retires_prior_approvals_and_preserves_stable_focus() {
    let strip = TabStrip::preview(&[("sample", true)], 0).unwrap();
    let mut ui = Workbench::from_tabs(strip, 680, 360).unwrap();
    let mut text = Text::load().unwrap();
    let mut model = Model::default();
    ui.dispatch(ui.capture(Input::Key(workbench::Key::CloseTab)).unwrap())
        .unwrap();
    ui.dispatch(ui.capture(Input::Key(workbench::Key::Tab)).unwrap())
        .unwrap();
    let old = model.project(&ui, &mut text, false).unwrap();
    let save = old.control(Target::Decision(TabDecision::Save));
    assert_eq!(old.update.focus, save);
    let pending = old
        .capture(&ui, &mut text, action(save, Action::Click))
        .unwrap();
    ui.set_high_contrast(true);
    assert!(matches!(ui.dispatch(pending), Err(Error::Stale)));
    assert!(
        old.capture(&ui, &mut text, action(save, Action::Click))
            .is_err()
    );
    let current = model.project(&ui, &mut text, false).unwrap();
    assert_eq!(current.update.focus, save);
    assert_eq!(current.node(save).bounds(), old.node(save).bounds());
    assert!(ui.take_tab_request().is_none());
    ui.dispatch(ui.capture(Input::Key(workbench::Key::Escape)).unwrap())
        .unwrap();
    assert_eq!(ui.frame().focus(), Some(Target::Tab(0)));
    assert!(ui.frame().high_contrast());
}

#[test]
fn dirty_close_exposes_only_the_prompt_and_defaults_to_cancel() {
    let strip = TabStrip::preview(&[("sample", true)], 0).unwrap();
    let mut ui = Workbench::from_tabs(strip, 1040, 610).unwrap();
    let mut text = Text::load().unwrap();
    let mut model = Model::default();
    let open = model.project(&ui, &mut text, false).unwrap();
    let close = open.control(Target::CloseTab(0));
    ui.dispatch(
        open.capture(&ui, &mut text, action(close, Action::Click))
            .unwrap(),
    )
    .unwrap();
    let prompt = model.project(&ui, &mut text, false).unwrap();
    let cancel = prompt.control(Target::Decision(TabDecision::Cancel));
    assert_eq!(prompt.update.focus, cancel);
    assert!(
        prompt
            .capture(&ui, &mut text, action(close, Action::Click))
            .is_err()
    );
    ui.dispatch(
        prompt
            .capture(&ui, &mut text, action(cancel, Action::Click))
            .unwrap(),
    )
    .unwrap();
    assert!(ui.take_tab_request().is_none());
    let after = model.project(&ui, &mut text, false).unwrap();
    assert_eq!(after.control(Target::CloseTab(0)), close);
}

#[test]
fn palette_filter_keeps_its_identity_while_the_editor_is_hidden() {
    let facts = preview::analysis().unwrap();
    let mut ui = Workbench::new(&facts, 1040, 610).unwrap();
    let mut text = Text::load().unwrap();
    let mut model = Model::default();
    let tree = model.project(&ui, &mut text, false).unwrap();
    tree.verify();
    let open = action(tree.control(Target::Palette), Action::Click);
    ui.dispatch(tree.capture(&ui, &mut text, open).unwrap())
        .unwrap();
    let palette = model.project(&ui, &mut text, false).unwrap();
    palette.verify();
    let filter = palette.control(Target::Filter);
    ui.dispatch(ui.capture(Input::Text('s')).unwrap()).unwrap();
    let filtered = model.project(&ui, &mut text, false).unwrap();
    assert_eq!(filtered.control(Target::Filter), filter);
    assert_ne!(filtered.node(filter).label(), palette.node(filter).label());
    assert!(
        palette
            .capture(&ui, &mut text, action(filter, Action::Click))
            .is_err()
    );
}

#[test]
fn oversized_view_refuses_a_partial_tree_and_recovers_on_resize() {
    let mut ui = sample(&format!("{}\n", "a".repeat(1024)).repeat(280));
    let mut text = Text::load().unwrap();
    let mut model = Model::default();
    ui.resize(680, 9000).unwrap();
    assert!(matches!(
        model.project(&ui, &mut text, false),
        Err(Error::SourceLimit)
    ));
    ui.resize(680, 360).unwrap();
    model.project(&ui, &mut text, false).unwrap().verify();
}

#[test]
fn status_changes_only_on_discrete_events_and_prioritizes_conflicts() {
    let mut ui = sample("");
    let mut text = Text::load().unwrap();
    let mut model = Model::default();
    let mut labels: Vec<String> = Vec::new();
    for ready in [false, false, true, true, false] {
        let tree = model.project(&ui, &mut text, ready).unwrap();
        let node = tree.node(STATUS);
        assert_eq!(node.live(), Some(Live::Polite));
        if labels.last().map(String::as_str) != node.label() {
            labels.push(node.label().unwrap().to_owned());
        }
    }
    assert_eq!(labels, ["", "Proposal ready", ""]);
    let input = SourceInput::example(
        &[("sample", true)],
        0,
        Document::new("").snapshot(),
        0..0,
        Some(SourceNotice::Conflict {
            tab: 1,
            missing: false,
        }),
    )
    .unwrap();
    ui.set_source(input.prepare().unwrap());
    let tree = model.project(&ui, &mut text, true).unwrap();
    assert_eq!(tree.node(STATUS).label(), Some("Save conflict"));
}
