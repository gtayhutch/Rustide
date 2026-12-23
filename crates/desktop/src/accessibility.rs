//! Offscreen Windows exercise only. No native provider owns this tree.
mod document;
#[cfg(test)]
mod tests;

use super::{INITIAL, Text, preview};
use accesskit::{
    Action, ActionData, ActionRequest, Live, Node, NodeId, Rect, Role, TreeId, TreeInfo, TreeUpdate,
};
use rustide_editor::{
    DocumentId,
    workbench::{self, Error, FrameStamp, Input, Item, Pending, SourceNotice, Target, Workbench},
};
use std::collections::VecDeque;

const ROOT: NodeId = NodeId(1);
const STATUS: NodeId = NodeId(2);
const MAX_CONTROLS: usize = 4096;

fn bounds(rect: workbench::Rect) -> Rect {
    Rect {
        x0: rect.x.into(),
        y0: rect.y.into(),
        x1: (rect.x + rect.width).into(),
        y1: (rect.y + rect.height).into(),
    }
}

#[derive(PartialEq, Eq)]
enum Key {
    Tab(DocumentId, bool),
    SampleTab(usize, bool),
    Control(Target, String),
    Document(DocumentId),
}

impl Key {
    fn control(ui: &Workbench<'_>, item: &Item) -> Self {
        match item.target {
            Target::Tab(i) | Target::CloseTab(i) => {
                let close = matches!(item.target, Target::CloseTab(_));
                ui.tab_document(i)
                    .map_or(Self::SampleTab(i, close), |id| Self::Tab(id, close))
            }
            field @ (Target::Filter | Target::Recovery(workbench::RecoveryControl::Path)) => {
                Self::Control(field, String::new())
            }
            other => Self::Control(other, item.name.clone()),
        }
    }
}

/// Keep recently hidden controls stable across overlays, without retaining the
/// history of every visited document or command. Evicted IDs are never recycled.
#[derive(Default)]
struct Model {
    serial: u32,
    recent: VecDeque<(Key, NodeId)>,
}

impl Model {
    fn id(&mut self, key: Key) -> Result<NodeId, Error> {
        if let Some(i) = self.recent.iter().position(|(k, _)| *k == key) {
            let entry = self.recent.remove(i).ok_or(Error::Stale)?;
            let id = entry.1;
            self.recent.push_front(entry);
            return Ok(id);
        }
        self.serial = self.serial.checked_add(1).ok_or(Error::SourceLimit)?;
        // The low half is reserved for this document's text runs.
        let id = NodeId(u64::from(self.serial) << 32);
        self.recent.push_front((key, id));
        Ok(id)
    }

    fn project(
        &mut self,
        ui: &Workbench<'_>,
        text: &mut Text,
        proposal_ready: bool,
    ) -> Result<Projection, Error> {
        let frame = ui.frame();
        let stamp = frame.stamp()?;
        if frame.items().len() > MAX_CONTROLS {
            return Err(Error::SourceLimit);
        }
        // Leave room for the previous frame until the new one is complete.
        self.recent.truncate(MAX_CONTROLS);
        let view = frame.viewport();
        let (width, height) = view.physical_size();
        let mut root = Node::new(Role::Window);
        root.set_label("Rustide");
        root.set_bounds(Rect {
            x0: 0.,
            y0: 0.,
            x1: width.into(),
            y1: height.into(),
        });
        let mut nodes = Vec::new();
        let mut controls = Vec::new();
        let mut editor = None;
        let mut focus = ROOT;
        let focused = frame.focus();
        for item in frame.items() {
            if matches!(item.target, Target::SourceLine(_))
                && let Some(document) = ui.source_document()
            {
                if editor.is_none() {
                    let id = self.id(Key::Document(document))?;
                    editor = Some(document::Editor::build(ui, text, id, &mut nodes)?);
                    root.push_child(id);
                    if frame.source_focused() {
                        focus = id;
                    }
                }
                continue;
            }
            let id = self.id(Key::control(ui, item))?;
            let role = match item.target {
                Target::Tab(_) => Role::Tab,
                Target::Filter | Target::Recovery(workbench::RecoveryControl::Path) => {
                    Role::TextInput
                }
                Target::Service(_)
                | Target::Command(_)
                | Target::Dependency(_)
                | Target::SourceLine(_) => Role::ListBoxOption,
                _ => Role::Button,
            };
            let mut node = Node::new(role);
            node.set_label(item.name.as_str());
            node.set_bounds(bounds(view.physical_rect(item.bounds)));
            if item.selected || matches!(role, Role::Tab | Role::ListBoxOption) {
                node.set_selected(item.selected);
            }
            if ui.composition().is_none() {
                node.add_action(Action::Click);
            }
            if focused == Some(item.target) {
                focus = id;
            }
            root.push_child(id);
            nodes.push((id, node));
            controls.push((id, item.target));
        }

        // A persistent, atomic live region. Streaming text is deliberately
        // absent from the input to this model.
        let mut status = Node::new(Role::Status);
        status.set_live(Live::Polite);
        status.set_live_atomic();
        let message = match ui.source_notice() {
            Some(SourceNotice::Conflict { .. }) => "Save conflict",
            Some(SourceNotice::Failed) => "Save failed",
            _ if proposal_ready => "Proposal ready",
            Some(SourceNotice::Saved) => "Saved",
            _ => "",
        };
        status.set_label(message);
        root.push_child(STATUS);
        nodes.push((STATUS, status));
        nodes.push((ROOT, root));
        self.recent.truncate(controls.len() + 256);
        Ok(Projection {
            stamp,
            controls,
            editor,
            update: TreeUpdate {
                nodes,
                tree: Some(TreeInfo::new(ROOT)),
                tree_id: TreeId::ROOT,
                focus,
            },
        })
    }
}

struct Projection {
    stamp: FrameStamp,
    controls: Vec<(NodeId, Target)>,
    editor: Option<document::Editor>,
    update: TreeUpdate,
}

impl Projection {
    /// Resolve against the originating projection at ingress. Only Pending can
    /// be queued, never a bare request rebound to a later view.
    fn capture(
        &self,
        ui: &Workbench<'_>,
        text: &mut Text,
        request: ActionRequest,
    ) -> Result<Pending, Error> {
        if !ui.frame().is_current(&self.stamp) {
            return Err(Error::Stale);
        }
        if request.target_tree != self.update.tree_id || ui.composition().is_some() {
            return Err(Error::Hidden);
        }
        let id = request.target_node;
        if !self
            .update
            .nodes
            .iter()
            .any(|(key, node)| *key == id && node.supports_action(request.action))
        {
            return Err(Error::Hidden);
        }
        if request.action == Action::Click && request.data.is_none() {
            let (_, target) = self
                .controls
                .iter()
                .find(|(node, _)| *node == id)
                .ok_or(Error::Hidden)?;
            return ui.capture(Input::Activate(*target));
        }
        let editor = self
            .editor
            .as_ref()
            .filter(|e| e.id == id)
            .ok_or(Error::Hidden)?;
        match (request.action, request.data) {
            (Action::SetTextSelection, Some(ActionData::SetTextSelection(range))) => {
                let (anchor, cursor) = editor.selection(range)?;
                ui.capture_source_selection(anchor, cursor, text)
            }
            (action @ (Action::ScrollDown | Action::ScrollUp), None) => {
                let visible = ui.source_lines().ok_or(Error::Hidden)?;
                let point = ui.source_bounds(visible.start).ok_or(Error::Hidden)?;
                let page = i32::try_from(visible.len()).map_err(|_| Error::SourceLimit)?;
                let rows = if action == Action::ScrollDown {
                    page
                } else {
                    -page
                };
                ui.capture(Input::Scroll {
                    x: point.x,
                    y: point.y,
                    rows,
                })
            }
            _ => Err(Error::Hidden),
        }
    }
}

/// Exercise the real frame, font layout and action pipeline on a fixed sample.
/// Do not create a window, accept a path or start a workspace worker.
pub(super) fn check(ui: &mut Workbench<'_>, text: &mut Text) -> Result<(), &'static str> {
    let fail = |_| "accessibility check failed";
    ui.set_active(true);
    ui.set_source(preview::source(0).map_err(fail)?);
    let mut pixels = vec![0; (INITIAL.width * INITIAL.height) as usize];
    if !preview::paint(ui, text, &mut pixels[..], |_| Ok((INITIAL, 1.0)))? {
        return Err("sample frame was not presented");
    }
    let tree = Model::default().project(ui, text, false).map_err(fail)?;
    let id = tree.editor.as_ref().ok_or("missing document")?.id;
    if tree.update.focus != id {
        return Err("missing document focus");
    }
    let mut selection = tree
        .update
        .nodes
        .iter()
        .find(|(key, _)| *key == id)
        .and_then(|(_, node)| node.text_selection())
        .copied()
        .ok_or("missing caret")?;
    selection.focus.character_index = 1;
    let request = || ActionRequest {
        action: Action::SetTextSelection,
        target_tree: TreeId::ROOT,
        target_node: id,
        data: Some(ActionData::SetTextSelection(selection)),
    };
    let pending = tree.capture(ui, text, request()).map_err(fail)?;
    ui.dispatch(pending).map_err(fail)?;
    if ui.source_position().map(|p| p.selection()) != Some(0..1)
        || !matches!(tree.capture(ui, text, request()), Err(Error::Stale))
    {
        return Err("sample selection failed");
    }
    Ok(())
}
