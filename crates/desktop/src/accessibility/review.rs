//! Read-only offscreen review. Proposal content belongs in the focused
//! comparison, never in live announcements or executable controls.
use super::{
    Error, Key, Model, Node, NodeId, ROOT, Role, STATUS, TreeId, TreeInfo, TreeUpdate, Workbench,
};
use rustide_editor::{
    agent::{MAX_REPLACEMENT_BYTES, MAX_SELECTION_BYTES, Preview, ProposalId},
    workbench::Key as Command,
};

pub(crate) struct Review {
    proposal: ProposalId,
    dialog: NodeId,
    asking: bool,
    tree: TreeUpdate,
}

impl Model {
    pub(super) fn review(
        &mut self,
        ui: &Workbench<'_>,
        preview: &Preview<'_>,
    ) -> Result<Review, Error> {
        ui.frame().stamp()?;
        if !ui.frame().source_focused()
            || ui.composition().is_some()
            || !self.announcements.reviewing(preview)
            || ui.source_identity() != Some((preview.document, preview.revision))
        {
            return Err(Error::Stale);
        }
        if preview.before.len() > MAX_SELECTION_BYTES || preview.after.len() > MAX_REPLACEMENT_BYTES
        {
            return Err(Error::SourceLimit);
        }
        self.recent.truncate(super::MAX_CONTROLS);
        let id = self.id(Key::Review(preview.id))?;
        let mut root = Node::new(Role::Window);
        root.set_label("Rustide");
        root.push_child(id);
        root.push_child(STATUS);
        let mut dialog = Node::new(Role::Dialog);
        dialog.set_modal();
        dialog.set_label("Review proposed edit");
        let mut nodes = vec![(ROOT, root)];
        // The two sides retain their identities across focus changes.
        for (offset, label, value) in [
            (1, "Original", preview.before),
            (2, "Proposed", preview.after),
        ] {
            let child = NodeId(id.0 + offset);
            dialog.push_child(child);
            let mut side = Node::new(Role::Label);
            side.set_label(label);
            side.set_value(value);
            nodes.push((child, side));
        }
        nodes.push((id, dialog));
        if let Some(status) = self.announcements.update(ui) {
            nodes.push((STATUS, status));
        }
        Ok(Review {
            proposal: preview.id,
            dialog: id,
            asking: false,
            tree: TreeUpdate {
                nodes,
                tree: Some(TreeInfo::new(ROOT)),
                tree_id: TreeId::ROOT,
                focus: id,
            },
        })
    }
}

impl Review {
    pub(crate) fn tree(&self) -> &TreeUpdate {
        &self.tree
    }

    /// The host retains the actual approval. The tree can only describe
    /// a choice for the proposal that was presented.
    pub(crate) fn ask(&mut self, proposal: ProposalId) -> Result<(), Error> {
        if self.asking || self.proposal != proposal || self.tree.focus != self.dialog {
            return Err(Error::Stale);
        }
        let dialog = &mut self
            .tree
            .nodes
            .iter_mut()
            .find(|n| n.0 == self.dialog)
            .ok_or(Error::Hidden)?
            .1;
        dialog.set_label("Apply this edit to the buffer?");
        let cancel = NodeId(self.dialog.0 + 3);
        let apply = NodeId(self.dialog.0 + 4);
        dialog.push_child(cancel);
        dialog.push_child(apply);
        for (id, name) in [(cancel, "Cancel"), (apply, "Apply edit")] {
            let mut button = Node::new(Role::Button);
            button.set_label(name);
            self.tree.nodes.push((id, button));
        }
        self.tree.focus = cancel;
        self.asking = true;
        Ok(())
    }

    /// Consume one fresh decision. The worker must still validate the prompt.
    pub(crate) fn decision(&mut self, key: Command, repeat: bool) -> Option<bool> {
        if !self.asking || repeat {
            return None;
        }
        let cancel = NodeId(self.dialog.0 + 3);
        let apply = NodeId(self.dialog.0 + 4);
        match key {
            Command::Tab | Command::BackTab => {
                self.tree.focus = if self.tree.focus == cancel {
                    apply
                } else {
                    cancel
                };
                None
            }
            Command::Escape | Command::Enter => {
                self.asking = false;
                Some(key == Command::Enter && self.tree.focus == apply)
            }
            _ => None,
        }
    }
}
