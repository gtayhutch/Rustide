//! Explicit plan operations. Attaching or inspecting a link never opens it,
//! changes a buffer or expands a provider request.
use super::{Session, card_history::outcome};
use crate::planning::{Attempt, LinkStatus, Plan, PlanError, TaskId};
use crate::workspace::{ReviewId, Tab, identity::Info};
use std::path::Path;

impl Session {
    pub(super) fn check_plan_root(&self) -> Result<(), PlanError> {
        self.explorer.resolve(Path::new(""), true)?;
        Ok(())
    }

    /// Load a detached working copy. An empty workspace creates no plan files.
    pub fn plan(&mut self) -> Result<Plan, PlanError> {
        self.check_plan_root()?;
        self.journal.read_plan()
    }

    /// Publish all changes and finished card runs together. Keep this working
    /// copy on failure and reload before retrying an uncertain write.
    pub fn save_plan(&mut self, plan: &mut Plan) -> Result<(), PlanError> {
        self.check_plan_root()?;
        plan.editable()?;
        self.journal.check_plan_session(plan)?;
        self.publish_card_reviews(plan)
    }

    /// Confirm migration of the exact, read-only legacy preview. The source
    /// survives until a subsequent explicit save reuses its bank.
    pub fn migrate_plan(&mut self, plan: &mut Plan) -> Result<(), PlanError> {
        self.check_plan_root()?;
        if !plan.needs_migration() {
            return Err(PlanError::Stale);
        }
        self.journal.publish_plan(plan)
    }

    /// Explicitly discard an incomplete write in favor of the displayed
    /// committed version. An older format requires explicit migration.
    pub fn recover_plan(&mut self, plan: &mut Plan) -> Result<(), PlanError> {
        self.check_plan_root()?;
        if plan.needs_migration() {
            return Err(PlanError::MigrationRequired);
        }
        if !plan.has_interrupted_write() {
            return Err(PlanError::Stale);
        }
        self.journal.publish_plan(plan)
    }

    /// Capture the current selection without copying its contents.
    pub fn link_task_file(
        &self,
        plan: &mut Plan,
        task: TaskId,
        tab: &Tab,
    ) -> Result<(), PlanError> {
        self.journal.check_plan_session(plan)?;
        let index = self.current_view(tab)?;
        let file = &self.open[index].file;
        file.check_disk()?;
        let relative = file
            .path()
            .strip_prefix(self.explorer.root())
            .map_err(|_| PlanError::InvalidLink)?;
        let view = tab.view();
        plan.task_mut(task)?.link(
            relative,
            file.file_id().encoded(),
            tab.revision(),
            view.cursor.min(view.anchor)..view.cursor.max(view.anchor),
        )
    }

    /// Explicit metadata query. Never follow a rename or treat a historical
    /// revision and span as a current selection.
    pub fn task_link_status(
        &self,
        plan: &Plan,
        task: TaskId,
        index: usize,
    ) -> Result<LinkStatus, PlanError> {
        self.journal.check_plan_session(plan)?;
        self.check_plan_root()?;
        let link = plan
            .task(task)?
            .links()
            .get(index)
            .ok_or(PlanError::InvalidLink)?;
        let found = self
            .explorer
            .resolve(link.path(), false)
            .and_then(|path| Info::named_file(&path));
        Ok(match found {
            Ok(info) if info.links == 1 && link.matches(info.id.encoded()) => {
                LinkStatus::MatchesIdentity
            }
            _ => LinkStatus::Unresolved,
        })
    }

    /// Manually attach an unbound outcome while its run is on the original tab.
    /// A run started from a card belongs exclusively to that card at save time.
    /// Nothing in a stored attempt can be converted back to a live ReviewId.
    pub fn record_task_attempt(
        &mut self,
        plan: &mut Plan,
        task: TaskId,
        review: ReviewId,
    ) -> Result<(), PlanError> {
        self.journal.check_plan_session(plan)?;
        // A manual entry must not overtake a reserved card attempt.
        if self.has_pending_review(task)? {
            return Err(PlanError::ReviewUnavailable);
        }
        let run = self
            .open
            .iter()
            .find(|item| item.file.document().id() == review.document)
            .filter(|item| item.card.is_none())
            .and_then(|item| item.review.as_ref())
            .filter(|run| run.id() == review.run)
            .ok_or(PlanError::ReviewUnavailable)?;
        let outcome = outcome(run.state()).ok_or(PlanError::ReviewUnavailable)?;
        let key = run.id().attempt_key().ok_or(PlanError::ReviewUnavailable)?;
        plan.record(task, Attempt::new(key, run.base_revision(), outcome))
    }
}
