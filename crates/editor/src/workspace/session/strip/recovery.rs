//! Recovery reads are opt-in worker operations. Never poll storage on a
//! normal editor frame. Resolve the exact reviewed record, never a row index.
use super::{FileError, Session, SourceInput, TabAction, TabRequest};
use crate::planning::PlanError;
use crate::workbench::{
    CopyPlan,
    RecoveryDecision::*,
    recovery::{Center, Entry, Receipt, Resolution},
};
use crate::workspace::{InterruptedPhase, RECOVERY_SLOTS};

impl Session {
    /// Capture private recovery items even when there is no open tab.
    /// Damaged stores get independent, inert rows. Live items stay with
    /// their ordinary close and review workflows.
    pub fn recovery_input(&mut self) -> SourceInput {
        self.capture_center("")
    }

    fn capture_center(&mut self, status: &'static str) -> SourceInput {
        let mut entries = Vec::new();
        for slot in 0..RECOVERY_SLOTS {
            let preview = match self.inspect(slot) {
                Ok(Some(preview)) if self.detached(&preview).is_ok() => preview,
                Ok(_) => continue,
                Err(_) => {
                    entries.push(Entry::blocked(
                        "Editor draft",
                        format!("Slot {}", slot + 1),
                        "Could not verify this draft.",
                    ));
                    continue;
                }
            };
            let path = preview
                .original_path()
                .strip_prefix(self.explorer.root())
                .ok()
                .and_then(|p| p.to_str())
                .filter(|name| CopyPlan::can_display(name));
            let mut row = Entry::draft(
                slot,
                path,
                preview.saved_text(),
                preview.text(),
                preview.has_damage(),
            );
            row.receipt = Some(Box::new(Receipt::Draft(preview)));
            entries.push(row);
        }
        match self.interrupted_reviews() {
            Ok(notices) => {
                for notice in notices {
                    let phase = match notice.phase() {
                        InterruptedPhase::Running => "Running",
                        InterruptedPhase::Reviewing => "Awaiting review",
                    };
                    let mut row = Entry::notice(notice.attempt_number(), notice.revision(), phase);
                    row.receipt = Some(Box::new(Receipt::Notice(notice)));
                    entries.push(row);
                }
            }
            Err(_) => entries.push(Entry::blocked(
                "Interrupted review",
                "Review notices".into(),
                "Could not verify the review log.",
            )),
        }
        let mut plan = None;
        match self.recovered_outcomes() {
            Ok(outcomes) => {
                if !outcomes.is_empty() {
                    plan = self
                        .plan()
                        .ok()
                        .filter(|board| board.editable().is_ok())
                        .map(Box::new);
                }
                for result in outcomes {
                    let available = plan
                        .as_ref()
                        .is_some_and(|board| board.task(result.task()).is_ok());
                    let mut row = Entry::card(
                        result.task().number(),
                        result.number(),
                        result.revision(),
                        &format!("{:?}", result.outcome()),
                        available,
                    );
                    row.receipt = Some(Box::new(Receipt::Card(result)));
                    entries.push(row);
                }
            }
            Err(_) => entries.push(Entry::blocked(
                "Card outcome",
                "Card history".into(),
                "Could not verify pending results.",
            )),
        }
        let mut input = self.source_input();
        let mut center = Center::new(entries, status);
        center.plan = plan;
        input.center = Some(center);
        input
    }

    pub(super) fn recovery_request(
        &mut self,
        request: TabRequest,
    ) -> (Result<(), FileError>, SourceInput) {
        if let Err(error) = self.check_strip(&request) {
            let mut input = self.source_input();
            input.notice = Some(crate::workbench::SourceNotice::Stale);
            return (Err(error), input);
        }
        let result = self.resolve_item(request.action, request.recovery.as_deref());
        if result.is_ok() && request.action == TabAction::Resolve(Restore) {
            let mut input = self.source_input();
            input.reveal = true;
            return (Ok(()), input);
        }
        let status = match (&result, request.action) {
            (Ok(()), TabAction::Resolve(Acknowledge)) => "Notice cleared. No run resumed.",
            (Ok(()), TabAction::Resolve(Publish)) => "Result recorded. Reload the board.",
            (Ok(()), TabAction::Resolve(Discard)) => "Private item discarded.",
            (Ok(()), _) => "",
            (Err(FileError::StaleView | FileError::StaleRecovery), _) => {
                "Item changed. Review the refreshed list."
            }
            (Err(FileError::AlreadyOpen), _) => "Close the open file before restoring.",
            (Err(FileError::SessionFull), _) => "Close a tab before restoring.",
            (Err(_), TabAction::Resolve(Restore)) => "Cannot verify original. Draft kept.",
            (Err(FileError::UnsavedAttempts), _) => "Check earlier results and history limits.",
            (Err(_), TabAction::Resolve(Publish)) => "Check saved history before retrying.",
            (Err(_), _) => "Check private storage before retrying.",
        };
        let mut input = self.capture_center(status);
        if let (Some(position), Some((_, view))) = (request.position, &mut input.file) {
            *view = position;
        }
        (result, input)
    }

    fn resolve_item(
        &mut self,
        action: TabAction,
        resolution: Option<&Resolution>,
    ) -> Result<(), FileError> {
        let TabAction::Resolve(decision) = action else {
            return Ok(());
        };
        let item = resolution.ok_or(FileError::StaleRecovery)?;
        match (&item.receipt, decision) {
            (Receipt::Draft(preview), Restore) => self.restore(preview, &item.typed).map(|_| ()),
            (Receipt::Draft(preview), Discard) => self.discard(preview),
            (Receipt::Notice(notice), Acknowledge) => self.acknowledge_interruption(notice),
            (Receipt::Card(result), Publish) => self
                .publish_recovered_outcome(
                    item.plan.as_deref().ok_or(FileError::StaleRecovery)?,
                    result,
                )
                .map_err(history_error),
            (Receipt::Card(result), Discard) => self
                .discard_recovered_outcome(result)
                .map_err(history_error),
            _ => Err(FileError::StaleRecovery),
        }
    }
}

fn history_error(error: PlanError) -> FileError {
    match error {
        PlanError::Storage(error) => error,
        PlanError::Stale | PlanError::UnknownTask => FileError::StaleRecovery,
        PlanError::ReviewUnavailable | PlanError::Limit => FileError::UnsavedAttempts,
        _ => FileError::InvalidJournal,
    }
}
