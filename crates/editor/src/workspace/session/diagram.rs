//! Opt-in, per-tab Compose diagrams. Only an explicit request captures text.
//! Analysis runs outside the session. Publication never activates a tab.
mod layout;
mod navigation;
mod view;

use super::{Session, Tab, ViewState};
use crate::compose::{Analysis, Error, Evidence, Input, Source};
use crate::planning::{MapPosition, OutlineKey, Plan, PlanError, ServiceLink, ServiceOwner};
use crate::workspace::FileError;
use navigation::Focus;
use std::sync::Arc;
pub use view::{DiagramEdge, DiagramNode, DiagramRow, DiagramView, SourcePart};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagramStatus {
    Pending,
    Current,
    Changed,
    Failed,
}

/// Indices refer exclusively to the view that produced the interaction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagramItem {
    Service(usize),
    Dependency(usize),
}

/// A background refresh can retire just the graph. A tab switch can retire
/// just the command. Neither can be identified by document revision alone.
#[derive(Clone)]
pub(crate) struct DiagramBinding {
    diagram: Arc<()>,
    command: Arc<()>,
}

impl DiagramBinding {
    pub(crate) fn matches(&self, command: &Arc<()>, diagram: &Arc<()>) -> bool {
        Arc::ptr_eq(&self.command, command) && Arc::ptr_eq(&self.diagram, diagram)
    }
}

impl DiagramView {
    pub(crate) fn binding(&self) -> DiagramBinding {
        DiagramBinding {
            diagram: self.epoch.clone(),
            command: self.tab.command_epoch.clone(),
        }
    }
}

pub enum DiagramEdit<'a> {
    Move(MapPosition),
    ResetPosition,
    Note(&'a str),
}

#[must_use]
pub struct DiagramRequest {
    input: Input,
    ticket: Arc<()>,
}

#[must_use]
pub struct DiagramResult {
    ticket: Arc<()>,
    outcome: Result<Analysis, Error>,
}

impl DiagramRequest {
    /// One pure operation on the captured snapshot. No filesystem access.
    pub fn analyze(self) -> DiagramResult {
        DiagramResult {
            ticket: self.ticket,
            outcome: self.input.analyze(),
        }
    }
}

enum Phase {
    Pending(Arc<()>),
    Current,
    Failed(Arc<Error>),
}

pub(super) struct Diagram {
    source: Source,
    phase: Phase,
    facts: Option<Arc<Analysis>>,
    focus: Focus,
    epoch: Arc<()>,
}

impl Diagram {
    pub(super) fn current_epoch(&self, revision: u64) -> Option<Arc<()>> {
        (self.status(revision) == DiagramStatus::Current).then(|| self.epoch.clone())
    }
    fn status(&self, revision: u64) -> DiagramStatus {
        if revision != self.source.revision() {
            return DiagramStatus::Changed;
        }
        match self.phase {
            Phase::Pending(_) => DiagramStatus::Pending,
            Phase::Current => DiagramStatus::Current,
            Phase::Failed(_) => DiagramStatus::Failed,
        }
    }
}

impl Session {
    /// Start or retry analysis. A new request supersedes even a request for
    /// the same revision. Retain only the last successful graph in the tab.
    pub fn request_diagram(&mut self, tab: &Tab) -> Result<DiagramRequest, FileError> {
        let request = self.capture_diagram(tab)?;
        self.invalidate_commands();
        Ok(request)
    }

    // A background capture supersedes diagram work only. In particular it
    // cannot cancel an unrelated find or move keyboard focus out of a review.
    fn capture_diagram(&mut self, tab: &Tab) -> Result<DiagramRequest, FileError> {
        let input = self.compose_input(tab)?;
        let ticket = Arc::new(());
        let index = self.index(tab.id())?;
        let slot = &mut self.open[index].diagram;
        let previous = slot
            .take()
            .filter(|d| d.source.path() == input.source().path());
        *slot = Some(Diagram {
            source: input.source().clone(),
            phase: Phase::Pending(ticket.clone()),
            focus: previous.as_ref().map(|d| d.focus).unwrap_or_default(),
            facts: previous.and_then(|d| d.facts),
            epoch: Arc::new(()),
        });
        Ok(DiagramRequest { input, ticket })
    }

    /// Poll on buffer changes. Coalesce edits to the newest revision without
    /// activating analysis on a tab the developer has never diagrammed.
    pub fn refresh_diagram(&mut self, tab: &Tab) -> Result<Option<DiagramRequest>, FileError> {
        let item = &self.open[self.command_target(tab)?];
        if item
            .diagram
            .as_ref()
            .is_some_and(|d| d.status(tab.revision()) == DiagramStatus::Changed)
        {
            return self.capture_diagram(tab).map(Some);
        }
        Ok(None)
    }

    /// Only the latest request for this exact binding may update the view.
    /// Failures carry the new diagnostic alongside any older, stale facts.
    pub fn publish_diagram(&mut self, result: DiagramResult) -> Result<DiagramStatus, FileError> {
        let source = match &result.outcome {
            Ok(facts) => facts.source(),
            Err(error) => error.evidence().source(),
        };
        let i = self.index(source.document())?;
        let item = &mut self.open[i];
        let diagram = item.diagram.as_mut().ok_or(FileError::StaleView)?;
        let revision = item.file.document().revision();
        if !matches!(&diagram.phase, Phase::Pending(t) if Arc::ptr_eq(t, &result.ticket))
            || source != &diagram.source
            || revision != source.revision()
            || item.file.path().strip_prefix(self.explorer.root()).ok() != Some(source.path())
        {
            return Err(FileError::StaleView);
        }
        diagram.phase = match result.outcome {
            Ok(facts) => {
                diagram.focus = diagram.focus.rebind(diagram.facts.as_deref(), &facts);
                diagram.facts = Some(Arc::new(facts));
                Phase::Current
            }
            Err(error) => Phase::Failed(Arc::new(error)),
        };
        diagram.epoch = Arc::new(());
        Ok(diagram.status(revision))
    }

    /// Compose the current private annotations with this tab's last valid facts.
    pub fn diagram_view(&self, tab: &Tab, plan: &Plan) -> Result<DiagramView, PlanError> {
        self.journal.check_plan_session(plan)?;
        let item = &self.open[self.command_target(tab)?];
        let diagram = item.diagram.as_ref().ok_or(FileError::StaleView)?;
        Ok(DiagramView::capture(tab, diagram, plan))
    }

    fn diagram_target(&self, view: &DiagramView) -> Result<usize, FileError> {
        let i = self.command_target(&view.tab)?;
        let diagram = self.open[i].diagram.as_ref().ok_or(FileError::StaleView)?;
        if !Arc::ptr_eq(&view.epoch, &diagram.epoch)
            || diagram.status(view.tab.revision()) != DiagramStatus::Current
        {
            return Err(FileError::StaleView);
        }
        Ok(i)
    }

    fn set_diagram_focus(&mut self, view: &DiagramView, focus: Focus) -> Result<(), FileError> {
        let i = self.diagram_target(view)?;
        let diagram = self.open[i].diagram.as_mut().ok_or(FileError::StaleView)?;
        diagram.focus = focus;
        diagram.epoch = Arc::new(());
        self.invalidate_commands();
        Ok(())
    }

    /// Pointer and keyboard navigation share one focus and one expanded service.
    pub fn focus_diagram(
        &mut self,
        view: &DiagramView,
        item: DiagramItem,
    ) -> Result<(), FileError> {
        self.set_diagram_focus(view, view.focus.select(view, item)?)
    }

    pub fn diagram_key(&mut self, view: &DiagramView, key: OutlineKey) -> Result<(), FileError> {
        self.set_diagram_focus(view, view.focus.navigate(view, key)?)
    }

    /// Select exact evidence in the existing buffer, including unsaved text.
    /// No fallbacks to an approximate line, a disk reload or a different tab.
    pub fn jump_diagram(&mut self, view: &DiagramView, part: SourcePart) -> Result<(), FileError> {
        let evidence = view.evidence(part).ok_or(FileError::StaleView)?;
        self.reveal_diagram_source(view, evidence)
    }

    /// Consume a source action from the bound workbench. An old request
    /// cannot be paired with a refreshed view, even at identical offsets.
    pub fn reveal_workbench(
        &mut self,
        view: &DiagramView,
        request: crate::workbench::Reveal,
    ) -> Result<(), FileError> {
        let binding = request.binding.as_ref().ok_or(FileError::StaleView)?;
        if !Arc::ptr_eq(&binding.diagram, &view.epoch)
            || !Arc::ptr_eq(&binding.command, &view.tab.command_epoch)
        {
            return Err(FileError::StaleView);
        }
        self.reveal_diagram_source(view, request.evidence())
    }

    fn reveal_diagram_source(
        &mut self,
        view: &DiagramView,
        evidence: &Evidence,
    ) -> Result<(), FileError> {
        let i = self.diagram_target(view)?;
        let input = self.compose_input(&view.tab)?;
        evidence.resolve(&input).ok_or(FileError::StaleView)?;
        self.open[i].file.check_disk()?;
        let range = evidence.range();
        self.set_view(
            &view.tab,
            ViewState {
                anchor: range.start,
                cursor: range.end,
                top_byte: range.start - (evidence.byte_column() - 1),
                horizontal_columns: 0,
            },
        )?;
        self.invalidate_commands();
        Ok(())
    }

    fn check_diagram_plan(&self, view: &DiagramView, plan: &Plan) -> Result<(), PlanError> {
        self.diagram_target(view)?;
        self.journal.check_plan_session(plan)?;
        if !Arc::ptr_eq(&view.plan_epoch, &plan.board_epoch) {
            return Err(PlanError::Stale);
        }
        Ok(())
    }

    /// Publish only the working copy shown with this exact current graph.
    /// An intervening focus change, edit or disk conflict retires the action.
    pub fn save_diagram_plan(
        &mut self,
        view: &DiagramView,
        plan: &mut Plan,
    ) -> Result<(), PlanError> {
        self.check_diagram_plan(view, plan)?;
        self.file(view.tab.id())?.check_disk()?;
        self.save_plan(plan)
    }

    /// Save an explicit planning reference to the currently selected service.
    /// An edge or a candidate alone cannot create a link.
    pub fn link_diagram_service(
        &mut self,
        view: &DiagramView,
        plan: &mut Plan,
        owner: ServiceOwner,
    ) -> Result<(), PlanError> {
        self.check_diagram_plan(view, plan)?;
        let Some(DiagramItem::Service(index)) = view.selected() else {
            return Err(PlanError::InvalidService);
        };
        plan.link_service(owner, &view.nodes()[index].id)?;
        self.invalidate_commands();
        Ok(())
    }

    /// Select an existing link's destination only within the current diagram.
    /// Missing, renamed and other-file references never open or redirect a tab.
    pub fn follow_service_link(
        &mut self,
        view: &DiagramView,
        plan: &Plan,
        link: &ServiceLink,
    ) -> Result<(), PlanError> {
        self.check_diagram_plan(view, plan)?;
        if !plan.service_links().contains(link) {
            return Err(PlanError::InvalidServiceLink);
        }
        let index = view
            .nodes()
            .iter()
            .position(|n| &n.id == link.service())
            .ok_or(PlanError::InvalidServiceLink)?;
        self.focus_diagram(view, DiagramItem::Service(index))?;
        Ok(())
    }

    /// Update the developer's working copy. Publish separately via [Session::save_plan].
    pub fn edit_diagram_node(
        &mut self,
        view: &DiagramView,
        plan: &mut Plan,
        edit: DiagramEdit<'_>,
    ) -> Result<(), PlanError> {
        self.check_diagram_plan(view, plan)?;
        let Some(DiagramItem::Service(index)) = view.selected() else {
            return Err(PlanError::InvalidService);
        };
        let node = &view.nodes()[index];
        let (position, note) = match edit {
            DiagramEdit::Move(pos) => (Some(pos), node.note.as_str()),
            DiagramEdit::ResetPosition => (None, node.note.as_str()),
            DiagramEdit::Note(note) => (node.manual.then_some(node.position), note),
        };
        plan.set_service_annotation(node.id.path(), node.id.name(), position, note)?;
        self.invalidate_commands();
        Ok(())
    }
}
