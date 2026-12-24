//! Developer-authored nodes and directed links. A converted node keeps its
//! own ID and location, and reads its content from the board thereafter.
mod outline;
pub use outline::{Outline, OutlineKey, OutlineRow};

use super::{MAX_TEXT, MAX_TITLE, Plan, PlanError, Task, TaskId, next_creation, validate_text};
use std::collections::{BTreeSet, HashSet};
use std::fmt;

pub const MAX_NODES: usize = 512;
pub const MAX_MAP_LINKS: usize = 1024;
pub const MAX_LABEL: usize = 256;
pub const MAX_COORDINATE: i32 = 1_000_000;

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct NodeId {
    pub(crate) store: [u8; 16],
    pub(crate) creation: u64,
}

impl fmt::Debug for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("NodeId(..)")
    }
}

/// Signed logical map units, independent of screen size, zoom and outline order.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Default)]
pub struct MapPosition {
    pub x: i32,
    pub y: i32,
}

/// A pointer press captures one node. Keyboard navigation cannot retarget
/// an outstanding drag. Drop this value on cancellation.
#[must_use]
pub struct NodeDrag(Outline);

impl NodeDrag {
    pub(crate) fn outline(&self) -> &Outline {
        &self.0
    }

    pub fn drop_at(mut self, plan: &mut Plan, position: MapPosition) -> Result<(), PlanError> {
        self.0.move_node(plan, position)
    }
}

impl MapPosition {
    pub(super) fn validate(self) -> Result<(), PlanError> {
        let range = -MAX_COORDINATE..=MAX_COORDINATE;
        if range.contains(&self.x) && range.contains(&self.y) {
            Ok(())
        } else {
            Err(PlanError::InvalidPosition)
        }
    }
}

#[derive(Eq, PartialEq)]
pub(crate) enum NodeKind {
    Note { title: String, body: String },
    Task(TaskId),
}

#[derive(Eq, PartialEq)]
pub(crate) struct Node {
    pub(crate) id: NodeId,
    pub(crate) kind: NodeKind,
    pub(crate) position: MapPosition,
}

/// A borrowed view. For a task, body is the current goal.
pub struct NodeView<'a> {
    pub id: NodeId,
    pub position: MapPosition,
    pub title: &'a str,
    pub body: &'a str,
    pub task: Option<TaskId>,
}

#[derive(Eq, PartialEq)]
pub struct MapLink {
    pub(crate) from: NodeId,
    pub(crate) to: NodeId,
    pub(crate) label: String,
}

impl MapLink {
    pub fn from(&self) -> NodeId {
        self.from
    }
    pub fn to(&self) -> NodeId {
        self.to
    }
    pub fn label(&self) -> &str {
        &self.label
    }
    fn touches(&self, id: NodeId) -> bool {
        self.from == id || self.to == id
    }
}

#[derive(Default, Eq, PartialEq)]
pub(crate) struct MindMap {
    pub(crate) nodes: Vec<Node>,
    pub(crate) links: Vec<MapLink>,
}

fn validate_note(title: &str, body: &str) -> Result<(), PlanError> {
    validate_text(title, MAX_TITLE)?;
    if !body.is_empty() {
        validate_text(body, MAX_TEXT)?;
    }
    Ok(())
}

impl MindMap {
    fn index(&self, id: NodeId) -> Result<usize, PlanError> {
        self.nodes
            .iter()
            .position(|n| n.id == id)
            .ok_or(PlanError::UnknownNode)
    }

    // Check binding identity, not just ordinal, even on a checksummed snapshot.
    pub(crate) fn validate(&self, store: [u8; 16], tasks: &[Task]) -> Result<(), PlanError> {
        if self.nodes.len() > MAX_NODES || self.links.len() > MAX_MAP_LINKS {
            return Err(PlanError::Damaged);
        }
        let mut ids = BTreeSet::new();
        let mut mapped = HashSet::new();
        for n in &self.nodes {
            if n.id.store != store
                || n.id.creation == 0
                || !ids.insert(n.id)
                || n.position.validate().is_err()
            {
                return Err(PlanError::Damaged);
            }
            match &n.kind {
                NodeKind::Note { title, body } => {
                    validate_note(title, body).map_err(|_| PlanError::Damaged)?
                }
                NodeKind::Task(id) => {
                    if id.store != store
                        || !mapped.insert(*id)
                        || !tasks.iter().any(|t| t.id() == *id)
                    {
                        return Err(PlanError::Damaged);
                    }
                }
            }
        }
        let mut seen = BTreeSet::new();
        for link in &self.links {
            if link.from == link.to
                || !ids.contains(&link.from)
                || !ids.contains(&link.to)
                || validate_text(&link.label, MAX_LABEL).is_err()
                || !seen.insert((link.from, link.to, &link.label))
            {
                return Err(PlanError::Damaged);
            }
        }
        Ok(())
    }
}

impl Plan {
    fn view<'a>(&'a self, n: &'a Node) -> NodeView<'a> {
        let (title, body, task) = match &n.kind {
            NodeKind::Note { title, body } => (title.as_str(), body.as_str(), None),
            NodeKind::Task(id) => {
                // The codec and placement checks bind this exact stable ordinal.
                let t = &self.tasks[id.number as usize - 1];
                (t.title(), t.goal(), Some(*id))
            }
        };
        NodeView {
            id: n.id,
            position: n.position,
            title,
            body,
            task,
        }
    }

    pub fn node(&self, id: NodeId) -> Result<NodeView<'_>, PlanError> {
        Ok(self.view(&self.map.nodes[self.map.index(id)?]))
    }

    /// Creation order stays independent of board stage and map layout.
    pub fn nodes(&self) -> impl ExactSizeIterator<Item = NodeView<'_>> {
        self.map.nodes.iter().map(|n| self.view(n))
    }

    pub fn map_links(&self) -> &[MapLink] {
        &self.map.links
    }

    pub fn drag_node(&mut self, id: NodeId) -> Result<NodeDrag, PlanError> {
        self.editable()?;
        self.focus_node(id).map(NodeDrag)
    }
}

impl Outline {
    fn insert(
        &mut self,
        plan: &mut Plan,
        kind: NodeKind,
        position: MapPosition,
    ) -> Result<NodeId, PlanError> {
        position.validate()?;
        if plan.map.nodes.len() >= MAX_NODES {
            return Err(PlanError::Limit);
        }
        let id = NodeId {
            store: plan.origin.store,
            creation: next_creation()?,
        };
        if plan.map.nodes.iter().any(|n| n.id == id) {
            return Err(PlanError::Stale);
        }
        plan.map.nodes.push(Node { id, kind, position });
        self.refresh(plan, Some(id));
        Ok(id)
    }

    pub fn add_note(
        &mut self,
        plan: &mut Plan,
        title: &str,
        body: &str,
        position: MapPosition,
    ) -> Result<NodeId, PlanError> {
        self.editable(plan)?;
        validate_note(title, body)?;
        self.insert(
            plan,
            NodeKind::Note {
                title: title.to_owned(),
                body: body.to_owned(),
            },
            position,
        )
    }

    /// Place an existing card without duplicating its text or changing its stage.
    pub fn place_task(
        &mut self,
        plan: &mut Plan,
        task: TaskId,
        position: MapPosition,
    ) -> Result<NodeId, PlanError> {
        self.editable(plan)?;
        plan.task(task)?;
        if plan
            .map
            .nodes
            .iter()
            .any(|n| n.kind == NodeKind::Task(task))
        {
            return Err(PlanError::AlreadyMapped);
        }
        self.insert(plan, NodeKind::Task(task), position)
    }

    pub fn edit_note(&mut self, plan: &mut Plan, title: &str, body: &str) -> Result<(), PlanError> {
        let id = self.current_node(plan)?;
        let index = plan.map.index(id)?;
        if !matches!(plan.map.nodes[index].kind, NodeKind::Note { .. }) {
            return Err(PlanError::NotNote);
        }
        validate_note(title, body)?;
        plan.map.nodes[index].kind = NodeKind::Note {
            title: title.to_owned(),
            body: body.to_owned(),
        };
        self.refresh(plan, Some(id));
        Ok(())
    }

    pub fn move_node(&mut self, plan: &mut Plan, position: MapPosition) -> Result<(), PlanError> {
        let id = self.current_node(plan)?;
        position.validate()?;
        let index = plan.map.index(id)?;
        plan.map.nodes[index].position = position;
        self.refresh(plan, Some(id));
        Ok(())
    }

    /// The note becomes the card's title and goal. A title-only note uses
    /// its title as the initial goal. No edges or positions need rewriting.
    pub fn convert(&mut self, plan: &mut Plan) -> Result<TaskId, PlanError> {
        let id = self.current_node(plan)?;
        let index = plan.map.index(id)?;
        let NodeKind::Note { title, body } = &plan.map.nodes[index].kind else {
            return Err(PlanError::NotNote);
        };
        let (title, body) = (title.clone(), body.clone());
        let task = plan.insert_task(&title, if body.is_empty() { &title } else { &body }, true)?;
        plan.map.nodes[index].kind = NodeKind::Task(task);
        self.refresh(plan, Some(id));
        Ok(task)
    }

    /// Remove an unlinked note or its map placement. A card always survives.
    pub fn remove_node(&mut self, plan: &mut Plan) -> Result<(), PlanError> {
        let id = self.current_node(plan)?;
        if plan.map.links.iter().any(|l| l.touches(id))
            || plan
                .service_links()
                .iter()
                .any(|link| link.owner() == super::ServiceOwner::Node(id))
        {
            return Err(PlanError::LinkedNode);
        }
        let i = plan.map.index(id)?;
        plan.map.nodes.remove(i);
        let next = plan
            .map
            .nodes
            .get(i)
            .or_else(|| plan.map.nodes.last())
            .map(|n| n.id);
        self.refresh(plan, next);
        Ok(())
    }

    pub fn connect(&mut self, plan: &mut Plan, to: NodeId, label: &str) -> Result<(), PlanError> {
        let from = self.current_node(plan)?;
        plan.add_map_link(from, to, label)?;
        self.refresh(plan, Some(from));
        Ok(())
    }
}

impl Plan {
    fn add_map_link(&mut self, from: NodeId, to: NodeId, label: &str) -> Result<(), PlanError> {
        self.map.index(from)?;
        self.map.index(to)?;
        validate_text(label, MAX_LABEL)?;
        if from == to
            || self
                .map
                .links
                .iter()
                .any(|l| l.from == from && l.to == to && l.label == label)
        {
            return Err(PlanError::InvalidMapLink);
        }
        if self.map.links.len() >= MAX_MAP_LINKS {
            return Err(PlanError::Limit);
        }
        self.map.links.push(MapLink {
            from,
            to,
            label: label.to_owned(),
        });
        Ok(())
    }
}

impl Outline {
    pub fn relabel(&mut self, plan: &mut Plan, label: &str) -> Result<(), PlanError> {
        let index = self.current_link(plan)?;
        validate_text(label, MAX_LABEL)?;
        let old = &plan.map.links[index];
        if old.label == label {
            return Ok(());
        }
        if plan
            .map
            .links
            .iter()
            .any(|l| l.from == old.from && l.to == old.to && l.label == label)
        {
            return Err(PlanError::InvalidMapLink);
        }
        plan.map.links[index].label = label.to_owned();
        self.cancel_link();
        Ok(())
    }

    pub fn unlink(&mut self, plan: &mut Plan) -> Result<(), PlanError> {
        let index = self.current_link(plan)?;
        plan.map.links.remove(index);
        self.return_to_parent(plan);
        Ok(())
    }
}
