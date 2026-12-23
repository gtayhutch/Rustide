//! One modal list of inert previews. Writes require a separate decision.
//! The renderer never resolves a recorded path.
mod draw;
mod input;

use super::{
    Error, SourceInput, Target,
    frame::display_char,
    source::{Comparison, Contents, CopyDestination, MAX_BYTES},
};
use RecoveryControl::*;
use RecoveryDecision::*;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryDecision {
    /// Read a separately selected disk snapshot for this draft.
    InspectDisk,
    Restore,
    Rescue,
    Acknowledge,
    Publish,
    Discard,
}

impl RecoveryDecision {
    fn label(self) -> &'static str {
        match self {
            InspectDisk => "Read disk",
            Restore => "Restore",
            Rescue => "Rescue…",
            Acknowledge => "Acknowledge",
            Publish => "Publish",
            Discard => "Discard",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryControl {
    Open,
    Row(usize),
    Compare,
    Choose(RecoveryDecision),
    Refresh,
    Close,
    Path,
    ReviewPath,
    Cancel,
    Confirm,
}

#[cfg(feature = "local-files")]
pub(crate) enum Receipt {
    Draft(Arc<crate::workspace::Recovery>),
    Notice(crate::workspace::InterruptedReview),
    Card(crate::workspace::RecoveredOutcome),
}

struct DraftExcerpt {
    slot: usize,
    lines: [String; 2],
}

pub(crate) struct Entry {
    category: &'static str,
    name: String,
    identity: String,
    detail: String,
    note: &'static str,
    change: Option<DraftExcerpt>,
    damaged: bool,
    choices: &'static [RecoveryDecision],
    #[cfg(feature = "local-files")]
    pub receipt: Option<Box<Receipt>>,
}

impl Entry {
    fn can_compare(&self) -> bool {
        self.change.is_some() && !self.choices.is_empty()
    }

    fn new(
        category: &'static str,
        name: String,
        identity: String,
        detail: String,
        note: &'static str,
        choices: &'static [RecoveryDecision],
    ) -> Self {
        Self {
            category,
            name,
            identity,
            detail,
            note,
            change: None,
            damaged: false,
            choices,
            #[cfg(feature = "local-files")]
            receipt: None,
        }
    }

    #[cfg(feature = "local-files")]
    pub fn blocked(category: &'static str, name: String, reason: &'static str) -> Self {
        Self::new(
            category,
            name,
            "Unavailable".into(),
            reason.into(),
            "Check private storage and refresh.",
            &[],
        )
    }

    pub fn draft(slot: usize, path: Option<&str>, saved: &str, local: &str, damage: bool) -> Self {
        let mut entry = Self::new(
            "Editor draft",
            path.unwrap_or("Unsupported file name").into(),
            format!("Slot {}   ·   {} bytes", slot + 1, local.len()),
            format!(
                "Saved {} bytes   ·   Draft {} bytes",
                saved.len(),
                local.len()
            ),
            if damage {
                "Damaged journal. Draft may be older."
            } else if path.is_none() {
                "Review this path outside the center."
            } else {
                "Restore to a tab or rescue to a new file."
            },
            if path.is_some() {
                &[Restore, Rescue, Discard]
            } else {
                &[]
            },
        );
        // Compute the first changed line once, on the worker. Never pass a
        // whole line of arbitrary length through the display layer.
        let byte = saved
            .bytes()
            .zip(local.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        let excerpt = |s: &str| {
            let start = s[..s.floor_char_boundary(byte)]
                .rfind('\n')
                .map_or(0, |i| i + 1);
            let from = s.ceil_char_boundary(start.max(byte.saturating_sub(36)));
            let mut out = String::new();
            if from != start {
                out.push('…');
            }
            let mut chars = s[from..].chars().peekable();
            for i in 0..=100 {
                let Some(c) = chars.next() else { break };
                if c == '\n' || (c == '\r' && chars.peek() == Some(&'\n')) {
                    break;
                }
                if i == 100 {
                    out.push('…');
                    break;
                }
                out.push(display_char(c));
            }
            out
        };
        entry.damaged = damage;
        entry.change = Some(DraftExcerpt {
            slot,
            lines: [excerpt(saved), excerpt(local)],
        });
        entry
    }

    pub fn notice(number: u64, revision: u64, phase: &str) -> Self {
        Self::new(
            "Interrupted review",
            format!("Attempt #{number}"),
            format!("Revision {revision}"),
            format!("Last state   ·   {phase}"),
            "Unknown outcome. No run will resume.",
            &[Acknowledge],
        )
    }

    pub fn card(task: u64, number: u64, revision: u64, outcome: &str, available: bool) -> Self {
        Self::new(
            "Card outcome",
            format!("Card #{task}   ·   {outcome}"),
            format!("Attempt #{number}"),
            format!("Revision {revision}   ·   {outcome}"),
            if available {
                "Publish adds only this result to history."
            } else {
                "Saved card unavailable. Check the board."
            },
            if available {
                &[Publish, Discard]
            } else {
                &[Discard]
            },
        )
    }
}

struct PendingComparison {
    saved: Contents,
    draft: Contents,
    disk: Option<(String, bool)>,
}

pub(crate) struct Center {
    rows: Vec<Entry>,
    selected: usize,
    top: usize,
    focus: RecoveryControl,
    pending: Option<PendingComparison>,
    comparison: Option<Box<Comparison>>,
    pub(super) wheel_units: i32,
    status: &'static str,
    decision: Option<RecoveryDecision>,
    pub typed: String,
    pub destination: Option<CopyDestination>,
    path_error: Option<&'static str>,
    invalid: bool,
    #[cfg(feature = "local-files")]
    pub plan: Option<Box<crate::planning::Plan>>,
}

impl Center {
    pub fn new(rows: Vec<Entry>, status: &'static str) -> Self {
        Self {
            focus: if rows.is_empty() { Close } else { Row(0) },
            pending: None,
            comparison: None,
            wheel_units: 0,
            rows,
            selected: 0,
            top: 0,
            status,
            decision: None,
            typed: String::new(),
            destination: None,
            path_error: None,
            invalid: false,
            #[cfg(feature = "local-files")]
            plan: None,
        }
    }

    #[cfg(feature = "local-files")]
    pub fn receipt(&self) -> Option<&Receipt> {
        self.rows.get(self.selected)?.receipt.as_deref()
    }

    #[cfg(feature = "local-files")]
    pub fn compare(
        &mut self,
        preview: Arc<crate::workspace::Recovery>,
        disk: Option<(String, bool)>,
    ) {
        self.finish_draft("");
        self.pending = Some(PendingComparison {
            saved: Contents::Saved(preview.clone()),
            draft: Contents::Draft(preview),
            disk,
        });
    }

    pub(super) fn prepare_comparison(&mut self) -> Result<(), Error> {
        if let Some(pending) = self.pending.take() {
            let entry = self
                .rows
                .get(self.selected)
                .filter(|e| e.can_compare())
                .ok_or(Error::InvalidSelection)?;
            let excerpt = entry.change.as_ref().ok_or(Error::InvalidSelection)?;
            self.comparison = Some(Box::new(Comparison::draft(
                entry.name.clone(),
                excerpt.slot,
                entry.damaged,
                pending.saved,
                pending.draft,
                pending.disk,
            )?));
        }
        Ok(())
    }

    pub(super) fn focus_target(&self) -> Target {
        match &self.comparison {
            Some(c) => Target::File(c.focus),
            None => Target::Recovery(self.focus),
        }
    }

    fn action(&self) -> Option<RecoveryControl> {
        match self.decision? {
            Restore | InspectDisk
                if self.invalid || self.typed != self.rows[self.selected].name =>
            {
                None
            }
            Rescue if self.destination.is_none() => {
                (!self.invalid && !self.typed.is_empty()).then_some(ReviewPath)
            }
            _ => Some(Confirm),
        }
    }

    fn entering_path(&self) -> bool {
        matches!(self.decision, Some(Restore | Rescue | InspectDisk)) && self.destination.is_none()
    }

    pub(crate) fn review_destination(&mut self, destination: CopyDestination) {
        self.path_error = None;
        self.destination = Some(destination);
        self.focus = Cancel;
        self.typed.clear();
    }

    #[cfg(feature = "local-files")]
    pub fn retry_path(&mut self, reason: &'static str) {
        self.path_error = Some(reason);
        self.focus = Path;
    }

    #[cfg(feature = "local-files")]
    pub fn finish_draft(&mut self, status: &'static str) {
        self.cancel();
        self.status = status;
    }
}

impl SourceInput {
    /// Unbound comparison with no private journal or worker authority.
    pub fn draft_comparison_preview(
        name: &str,
        saved: String,
        draft: String,
    ) -> Result<Self, Error> {
        Self::draft_preview(name, saved, draft, None)
    }

    /// Synthetic disk snapshot with no file access or recovery authority.
    pub fn draft_disk_preview(
        name: &str,
        saved: String,
        draft: String,
        disk: String,
    ) -> Result<Self, Error> {
        Self::draft_preview(name, saved, draft, Some((disk, false)))
    }

    fn draft_preview(
        name: &str,
        saved: String,
        draft: String,
        disk: Option<(String, bool)>,
    ) -> Result<Self, Error> {
        if !CopyDestination::can_display(name) {
            return Err(Error::InvalidDestination);
        }
        if saved.len() > MAX_BYTES
            || draft.len() > MAX_BYTES
            || disk.as_ref().is_some_and(|(s, _)| s.len() > MAX_BYTES)
        {
            return Err(Error::SourceLimit);
        }
        let mut input = Self::preview(name, crate::Document::new("").snapshot(), 0..0, false);
        let row = Entry::draft(0, Some(name), &saved, &draft, false);
        let mut center = Center::new(vec![row], "");
        center.pending = Some(PendingComparison {
            saved: Contents::Text(Arc::new(saved)),
            draft: Contents::Text(Arc::new(draft)),
            disk,
        });
        input.center = Some(center);
        Ok(input)
    }

    /// Display the second rescue step without any session or filesystem authority.
    pub fn rescue_preview(relative: &str) -> Result<Self, super::Error> {
        if !CopyDestination::can_display(relative) {
            return Err(super::Error::InvalidDestination);
        }
        let mut input = Self::recovery_preview();
        let center = input.center.as_mut().expect("synthetic drafts");
        center.decision = Some(Rescue);
        center.review_destination(CopyDestination {
            relative: relative.to_owned(),
            #[cfg(feature = "local-files")]
            parent: None,
        });
        Ok(input)
    }

    /// Synthetic, unbound example. No private recovery data or worker authority.
    pub fn recovery_preview() -> Self {
        let mut input = Self::preview(
            "compose.yaml",
            crate::Document::new("").snapshot(),
            0..0,
            false,
        );
        input.center = Some(Center::new(
            vec![
                Entry::draft(
                    0,
                    Some("deploy/compose.yaml"),
                    "      condition: service_started\n",
                    "      condition: service_healthy\n",
                    false,
                ),
                Entry::draft(
                    1,
                    Some("src/queue.rs"),
                    "let retries = 1;",
                    "let retries = 3;",
                    false,
                ),
                Entry::notice(17, 8, "Awaiting review"),
                Entry::card(42, 16, 3, "Accepted", true),
                Entry::card(38, 15, 2, "Cancelled", true),
            ],
            "",
        ));
        input
    }
}
