//! An immutable, bounded scene. Geometry and outline refer to the very same
//! service and dependency indices as the extractor. Notes are separate data.
use super::{
    Analysis, Arc, Diagram, DiagramItem, DiagramStatus, Error, Focus, MapPosition, Phase, Plan,
    Tab, layout,
};
use crate::compose::{Condition, Evidence, HealthCheck, Issue, ServiceId};
use crate::planning::{ServiceAnnotation, ServiceLink, ServiceOwner};
use std::fmt::Write;

pub struct DiagramNode {
    pub id: ServiceId,
    pub linked_owners: Vec<ServiceOwner>,
    pub name: String,
    pub position: MapPosition,
    pub manual: bool,
    pub note: String,
}

pub struct DiagramEdge {
    pub from: usize,
    /// Missing services have a reference, never a fabricated node.
    pub target: Option<usize>,
    pub issue: Option<Issue>,
}

pub struct DiagramRow {
    pub item: DiagramItem,
    pub label: String,
    pub depth: u8,
    pub selected: bool,
    pub expandable: bool,
    pub expanded: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourcePart {
    Declaration,
    DependsOn,
    Reference,
    Target,
    Condition,
    HealthCheck,
    Required,
    Restart,
}

pub struct DiagramView {
    pub(super) tab: Tab,
    pub(super) epoch: Arc<()>,
    pub(super) plan_epoch: Arc<()>,
    pub(super) focus: Focus,
    status: DiagramStatus,
    facts: Option<Arc<Analysis>>,
    error: Option<Arc<Error>>,
    nodes: Vec<DiagramNode>,
    edges: Vec<DiagramEdge>,
    outline: Vec<DiagramRow>,
    unresolved: Vec<ServiceAnnotation>,
    unresolved_links: Vec<ServiceLink>,
}

impl DiagramView {
    pub(super) fn capture(tab: &Tab, diagram: &Diagram, plan: &Plan) -> Self {
        let status = diagram.status(tab.revision());
        let mut view = Self {
            tab: tab.clone(),
            epoch: diagram.epoch.clone(),
            plan_epoch: plan.board_epoch.clone(),
            focus: diagram.focus,
            status,
            facts: diagram.facts.clone(),
            error: match &diagram.phase {
                Phase::Failed(e) if status == DiagramStatus::Failed => Some(e.clone()),
                _ => None,
            },
            nodes: Vec::new(),
            edges: Vec::new(),
            outline: Vec::new(),
            unresolved: Vec::new(),
            unresolved_links: Vec::new(),
        };
        let Some(facts) = diagram.facts.as_deref() else {
            return view;
        };
        view.nodes = facts
            .services()
            .iter()
            .map(|s| DiagramNode {
                id: s.id(),
                linked_owners: Vec::new(),
                name: s.name().into(),
                position: MapPosition::default(),
                manual: false,
                note: String::new(),
            })
            .collect();
        for annotation in plan
            .service_annotations()
            .iter()
            .filter(|a| a.path() == facts.source().path())
        {
            if let Some(node) = view
                .nodes
                .iter_mut()
                .find(|n| n.name == annotation.service())
            {
                node.note = annotation.note().into();
                if let Some(position) = annotation.position() {
                    node.position = position;
                    node.manual = true;
                }
            } else {
                view.unresolved.push(annotation.clone());
            }
        }
        for link in plan
            .service_links()
            .iter()
            .filter(|l| l.service().path() == facts.source().path())
        {
            if let Some(node) = view
                .nodes
                .iter_mut()
                .find(|n| n.name == link.service().name())
            {
                node.linked_owners.push(link.owner());
            } else {
                view.unresolved_links.push(link.clone());
            }
        }
        view.edges = layout::connect(facts, &mut view.nodes);
        view.build_outline(facts);
        view
    }

    pub fn status(&self) -> DiagramStatus {
        self.status
    }
    pub fn is_stale(&self) -> bool {
        self.facts.is_some() && self.status != DiagramStatus::Current
    }
    pub fn analysis(&self) -> Option<&Analysis> {
        self.facts.as_deref()
    }
    pub fn error(&self) -> Option<&Error> {
        self.error.as_deref()
    }
    pub fn nodes(&self) -> &[DiagramNode] {
        &self.nodes
    }
    pub fn edges(&self) -> &[DiagramEdge] {
        &self.edges
    }
    pub fn outline(&self) -> &[DiagramRow] {
        &self.outline
    }
    pub fn unresolved_annotations(&self) -> &[ServiceAnnotation] {
        &self.unresolved
    }
    /// Links in this file whose services are absent from the displayed graph.
    pub fn unresolved_links(&self) -> &[ServiceLink] {
        &self.unresolved_links
    }
    pub fn selected(&self) -> Option<DiagramItem> {
        self.focus.selected
    }

    /// Test for exact, navigable source parts. Implied defaults have no token.
    pub fn evidence(&self, part: SourcePart) -> Option<&Evidence> {
        if self.status != DiagramStatus::Current {
            return None;
        }
        let facts = self.analysis()?;
        let service = match self.selected()? {
            DiagramItem::Service(i) => {
                let service = &facts.services()[i];
                if part == SourcePart::Declaration {
                    return Some(service.declaration());
                }
                service
            }
            DiagramItem::Dependency(i) => {
                let edge = &facts.dependencies()[i];
                match part {
                    SourcePart::Declaration => return Some(edge.declaration()),
                    SourcePart::DependsOn => return Some(edge.depends_on_source()),
                    SourcePart::Reference => return Some(edge.target_source()),
                    SourcePart::Condition => return edge.condition_source(),
                    SourcePart::Required => return edge.required().map(|(_, e)| e),
                    SourcePart::Restart => return edge.restart().map(|(_, e)| e),
                    SourcePart::Target => return Some(facts.service(edge.target())?.declaration()),
                    SourcePart::HealthCheck => facts.service(edge.target())?,
                }
            }
        };
        match (part, service.healthcheck()) {
            (SourcePart::HealthCheck, HealthCheck::Test(e) | HealthCheck::Disabled(e)) => Some(e),
            _ => None,
        }
    }

    fn build_outline(&mut self, facts: &Analysis) {
        for (i, service) in facts.services().iter().enumerate() {
            let health = match service.healthcheck() {
                HealthCheck::Test(_) => "health check defined",
                HealthCheck::Disabled(_) => "health check disabled",
                HealthCheck::Unresolved => "no local health check",
            };
            let item = DiagramItem::Service(i);
            let expanded = self.focus.expanded == Some(i);
            let count = self.nodes[i].linked_owners.len();
            let mut label = format!("{} ({health})", service.name());
            if count > 0 {
                let _ = write!(label, " · planning links {count}");
            }
            self.outline.push(DiagramRow {
                item,
                label,
                depth: 0,
                selected: self.selected() == Some(item),
                expandable: self.edges.iter().any(|e| e.from == i),
                expanded,
            });
            if expanded {
                for (j, edge) in self.edges.iter().enumerate().filter(|(_, e)| e.from == i) {
                    let item = DiagramItem::Dependency(j);
                    self.outline.push(DiagramRow {
                        item,
                        label: edge.label(facts, j),
                        depth: 1,
                        selected: self.selected() == Some(item),
                        expandable: false,
                        expanded: false,
                    });
                }
            }
        }
    }

    /// A text presentation for the developer. Excludes commands, environment
    /// values, paths and private note contents. Never send it to a log.
    pub fn render_text(&self) -> String {
        let mut out = String::from("Compose configuration");
        if self.is_stale() {
            out.push_str(" [STALE]");
        }
        let _ = writeln!(out, " [{:?}]", self.status);
        if let Some(error) = self.error() {
            let _ = writeln!(out, "{error}");
        }
        let Some(facts) = self.analysis() else {
            return out;
        };
        for (i, node) in self.nodes.iter().enumerate() {
            let MapPosition { x, y } = node.position;
            let focus = self.marker(DiagramItem::Service(i));
            let note = if node.note.is_empty() { "" } else { " [note]" };
            let _ = writeln!(out, "{focus} [{}] ({x}, {y}){note}", node.name);
            for (j, edge) in self.edges.iter().enumerate().filter(|(_, e)| e.from == i) {
                let focus = self.marker(DiagramItem::Dependency(j));
                let _ = writeln!(out, "{focus}   └─ {}", edge.label(facts, j));
            }
        }
        for entry in &self.unresolved {
            let _ = writeln!(out, "Unresolved annotation for {}", entry.service());
        }
        for link in &self.unresolved_links {
            let _ = writeln!(
                out,
                "Unresolved planning link for {}",
                link.service().name()
            );
        }
        out
    }

    fn marker(&self, item: DiagramItem) -> char {
        if self.selected() == Some(item) {
            '>'
        } else {
            ' '
        }
    }
}

impl DiagramEdge {
    fn label(&self, facts: &Analysis, index: usize) -> String {
        let d = &facts.dependencies()[index];
        let condition = match d.condition() {
            Condition::ServiceStarted => "service_started",
            Condition::ServiceHealthy => "service_healthy",
            Condition::ServiceCompletedSuccessfully => "service_completed_successfully",
        };
        let required = if matches!(d.required(), Some((false, _))) {
            "optional"
        } else {
            "required"
        };
        let restart = if matches!(d.restart(), Some((true, _))) {
            ", restart"
        } else {
            ""
        };
        let mut text = format!("{condition} ({required}{restart}) ─▶ {}", d.target());
        if let Some(issue) = self.issue {
            let _ = write!(text, " [{issue}]");
        }
        text
    }
}
