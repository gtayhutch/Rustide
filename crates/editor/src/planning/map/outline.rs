//! Keyboard and pointer selections use the same operations. Expand one
//! neighborhood at a time. A link points to a node, never another subtree.
use super::{MapLink, NodeId, Plan, PlanError};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutlineKey {
    Up,
    Down,
    Home,
    End,
    Left,
    Right,
    Enter,
}

pub struct OutlineRow<'a> {
    /// Node at this row, or the other endpoint of a connection.
    pub node: NodeId,
    pub via: Option<&'a MapLink>,
    pub selected: bool,
    pub expanded: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Entry {
    Node(NodeId),
    Link(usize),
}

/// One transient selection. Never serialize row numbers or accept them as
/// mutation targets from a different render or a different working copy.
#[must_use]
pub struct Outline {
    epoch: Arc<()>,
    selected: Option<Entry>,
    expanded: Option<NodeId>,
    link_start: Option<NodeId>,
}

impl Plan {
    /// Take focus for the outline. Read-only previews still allow navigation.
    pub fn outline(&mut self) -> Outline {
        self.cancel_board_action();
        Outline {
            epoch: self.board_epoch.clone(),
            selected: self.map.nodes.first().map(|n| Entry::Node(n.id)),
            expanded: None,
            link_start: None,
        }
    }

    /// Begin a map gesture on the indicated node.
    pub fn focus_node(&mut self, id: NodeId) -> Result<Outline, PlanError> {
        self.map.index(id)?;
        let mut view = self.outline();
        view.select(id);
        Ok(view)
    }
}

impl Outline {
    /// The workbench checks the frame stamp before passing a visible row.
    /// Keep the pending link source and the parent of an incoming link.
    pub(crate) fn point(&mut self, plan: &Plan, row: usize) -> Result<(), PlanError> {
        self.check(plan)?;
        let entry = *self.entries(plan).get(row).ok_or(PlanError::Stale)?;
        self.selected = Some(entry);
        Ok(())
    }

    fn check(&self, plan: &Plan) -> Result<(), PlanError> {
        if Arc::ptr_eq(&self.epoch, &plan.board_epoch) {
            Ok(())
        } else {
            Err(PlanError::Stale)
        }
    }

    pub(super) fn editable(&self, plan: &Plan) -> Result<(), PlanError> {
        self.check(plan)?;
        plan.editable()
    }

    pub(super) fn current_node(&self, plan: &Plan) -> Result<NodeId, PlanError> {
        self.editable(plan)?;
        match self.selected {
            Some(Entry::Node(id)) => Ok(id),
            _ => Err(PlanError::UnknownNode),
        }
    }

    pub(super) fn current_link(&self, plan: &Plan) -> Result<usize, PlanError> {
        self.editable(plan)?;
        match self.selected {
            Some(Entry::Link(i)) => Ok(i),
            _ => Err(PlanError::InvalidMapLink),
        }
    }

    fn select(&mut self, id: NodeId) {
        self.selected = Some(Entry::Node(id));
        self.expanded = None;
    }

    pub(super) fn return_to_parent(&mut self, plan: &mut Plan) {
        self.refresh(plan, self.expanded);
    }

    pub(super) fn refresh(&mut self, plan: &mut Plan, focus: Option<NodeId>) {
        plan.cancel_board_action();
        self.epoch = plan.board_epoch.clone();
        self.selected = focus.map(Entry::Node);
        self.expanded = None;
        self.link_start = None;
    }

    /// Mark the source before navigating to a destination by keyboard.
    pub fn start_link(&mut self, plan: &Plan) -> Result<NodeId, PlanError> {
        let from = self.current_node(plan)?;
        self.link_start = Some(from);
        Ok(from)
    }

    pub fn link_source(&self, plan: &Plan) -> Result<Option<NodeId>, PlanError> {
        self.check(plan)?;
        Ok(self.link_start)
    }

    pub fn cancel_link(&mut self) {
        self.link_start = None;
    }

    pub fn finish_link(&mut self, plan: &mut Plan, label: &str) -> Result<(), PlanError> {
        let to = self.current_node(plan)?;
        let from = self.link_start.ok_or(PlanError::InvalidMapLink)?;
        plan.add_map_link(from, to, label)?;
        self.refresh(plan, Some(to));
        Ok(())
    }

    fn entries(&self, plan: &Plan) -> Vec<Entry> {
        let mut entries = Vec::with_capacity(plan.map.nodes.len());
        for n in &plan.map.nodes {
            entries.push(Entry::Node(n.id));
            if self.expanded == Some(n.id) {
                for (i, l) in plan.map.links.iter().enumerate() {
                    if l.touches(n.id) {
                        entries.push(Entry::Link(i));
                    }
                }
            }
        }
        entries
    }

    fn other(&self, link: &MapLink) -> NodeId {
        if self.expanded == Some(link.from) {
            link.to
        } else {
            link.from
        }
    }

    /// Link rows include the original direction and label for presentation.
    pub fn rows<'a>(&self, plan: &'a Plan) -> Result<Vec<OutlineRow<'a>>, PlanError> {
        self.check(plan)?;
        Ok(self
            .entries(plan)
            .into_iter()
            .map(|entry| {
                let (node, via) = match entry {
                    Entry::Node(id) => (id, None),
                    Entry::Link(i) => {
                        let link = &plan.map.links[i];
                        (self.other(link), Some(link))
                    }
                };
                OutlineRow {
                    node,
                    via,
                    selected: self.selected == Some(entry),
                    expanded: via.is_none() && self.expanded == Some(node),
                }
            })
            .collect())
    }

    /// Select an exact connection on the map. Parallel edges may have different labels.
    pub fn select_link(
        &mut self,
        plan: &Plan,
        from: NodeId,
        to: NodeId,
        label: &str,
    ) -> Result<(), PlanError> {
        self.check(plan)?;
        let index = plan
            .map
            .links
            .iter()
            .position(|l| l.from == from && l.to == to && l.label == label)
            .ok_or(PlanError::InvalidMapLink)?;
        self.expanded = Some(from);
        self.selected = Some(Entry::Link(index));
        self.cancel_link();
        Ok(())
    }

    pub fn key(&mut self, plan: &Plan, key: OutlineKey) -> Result<(), PlanError> {
        use OutlineKey::*;
        self.check(plan)?;
        let Some(entry) = self.selected else {
            return Ok(());
        };
        match (key, entry) {
            (Up | Down | Home | End, _) => {
                let rows = self.entries(plan);
                let row = rows
                    .iter()
                    .position(|r| *r == entry)
                    .ok_or(PlanError::Stale)?;
                let target = match key {
                    Up => row.saturating_sub(1),
                    Down => (row + 1).min(rows.len() - 1),
                    Home => 0,
                    _ => rows.len() - 1,
                };
                self.selected = Some(rows[target]);
            }
            (Left, Entry::Link(_)) => self.selected = self.expanded.map(Entry::Node),
            (Left, Entry::Node(id)) => {
                if self.expanded == Some(id) {
                    self.expanded = None;
                }
            }
            (Enter | Right, Entry::Link(i)) => self.select(self.other(&plan.map.links[i])),
            (Enter | Right, Entry::Node(id)) => {
                if let Some(i) = plan.map.links.iter().position(|l| l.touches(id)) {
                    if self.expanded != Some(id) {
                        self.expanded = Some(id);
                    } else if key == Enter {
                        self.expanded = None;
                    } else {
                        self.selected = Some(Entry::Link(i));
                    }
                }
            }
        }
        Ok(())
    }
}
