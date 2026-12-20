//! Explicit developer operations. No planning command starts a run, opens a
//! linked file, changes a buffer or grants the provider more context.
use super::Session;
use crate::agent::{Failure, State};
use crate::planning::{LinkStatus, Outcome, Plan, PlanError, TaskId};
use crate::workspace::{ReviewId, Tab, identity::Info};
use std::path::Path;

impl Session {
    fn check_plan_root(&self) -> Result<(), PlanError> {
        self.explorer.resolve(Path::new(""), true)?;
        Ok(())
    }

    /// Load a detached working copy. An empty workspace creates no plan files.
    pub fn plan(&mut self) -> Result<Plan, PlanError> {
        self.check_plan_root()?;
        self.journal.read_plan()
    }

    /// Publish all changes together. Keep this working copy on failure and
    /// reload the committed state before retrying an uncertain write.
    pub fn save_plan(&mut self, plan: &mut Plan) -> Result<(), PlanError> {
        self.check_plan_root()?;
        plan.editable()?;
        self.journal.publish_plan(plan)
    }

    /// Confirm migration of the exact, read-only v1 preview. The source
    /// survives until a subsequent explicit save reuses its bank.
    pub fn migrate_plan(&mut self, plan: &mut Plan) -> Result<(), PlanError> {
        self.check_plan_root()?;
        if !plan.needs_migration() {
            return Err(PlanError::Stale);
        }
        self.journal.publish_plan(plan)
    }

    /// Explicitly discard an incomplete write in favor of the displayed
    /// committed version. A v1 preview instead requires explicit migration.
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

    /// Attach an observed outcome while its run is still on the original tab.
    /// Nothing in a stored attempt can be converted back to a live ReviewId.
    pub fn record_task_attempt(
        &self,
        plan: &mut Plan,
        task: TaskId,
        review: ReviewId,
    ) -> Result<(), PlanError> {
        self.journal.check_plan_session(plan)?;
        let run = self
            .open
            .iter()
            .find(|item| item.file.document().id() == review.document)
            .and_then(|item| item.review.as_ref())
            .filter(|run| run.id() == review.run)
            .ok_or(PlanError::ReviewUnavailable)?;
        let outcome = match run.state() {
            State::Running | State::Reviewing => return Err(PlanError::ReviewUnavailable),
            State::Accepted => Outcome::Accepted,
            State::Rejected => Outcome::Rejected,
            State::Cancelled => Outcome::Cancelled,
            State::Explained => Outcome::Explained,
            State::Failed(Failure::Interrupted) => Outcome::Interrupted,
            State::Failed(_) => Outcome::Failed,
            State::Paused(_) => Outcome::Paused,
        };
        let key = run.id().attempt_key().ok_or(PlanError::ReviewUnavailable)?;
        plan.record(task, key, run.base_revision(), outcome)
    }
}
