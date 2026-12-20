//! An explicit, single-use start decision. The provider instance is owned by
//! the prompt. Nothing in a plan, file or event can supply a replacement.
use super::{OpenFile, Session, Tab};
use crate::agent::{
    Failure, Limits, MAX_CONTEXT_BYTES, MAX_GOAL_BYTES, MAX_SELECTION_BYTES, MAX_TURNS, Provider,
};
use crate::planning::{CardFocus, MAX_CHECKS, Plan, PlanError, Task, TaskId};
use crate::workspace::{FileError, ReviewError, ReviewId};
use std::{ops::Range, time::Instant};

/// Neither mode reads a linked path. Both are restricted to the active tab.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CardContext {
    /// The developer selected a nonempty range.
    Selection,
    /// Use the insertion point and send no document text.
    Caret,
}

/// UI input from the trusted local host. The label identifies the exact
/// offline adapter supplied here. It is never read from the workspace.
pub struct CardRunOptions {
    destination: String,
    provider: Box<dyn Provider + Send>,
    context: CardContext,
    limits: Limits,
    checks: [bool; MAX_CHECKS],
}

impl CardRunOptions {
    pub fn new(
        destination: &str,
        provider: impl Provider + Send + 'static,
        context: CardContext,
        limits: Limits,
    ) -> Result<Self, ReviewError> {
        if destination.len() > 128
            || destination.trim().is_empty()
            || destination.chars().any(char::is_control)
        {
            return Err(ReviewError::InvalidDestination);
        }
        if limits.turns > MAX_TURNS || limits.context_bytes > MAX_CONTEXT_BYTES {
            return Err(Failure::InvalidLimits.into());
        }
        Ok(Self {
            destination: destination.to_owned(),
            provider: Box::new(provider),
            context,
            limits,
            checks: [false; MAX_CHECKS],
        })
    }

    /// Include only the wording of a chosen acceptance check. Indices are
    /// zero-based in the focused card. Selecting one twice is idempotent.
    pub fn include_check(&mut self, index: usize) -> Result<(), PlanError> {
        *self.checks.get_mut(index).ok_or(PlanError::InvalidCheck)? = true;
        Ok(())
    }

    fn goal(&self, task: &Task) -> Result<String, ReviewError> {
        selected_goal(task, &self.checks)
    }
}

pub(super) fn selected_goal(
    task: &Task,
    checks: &[bool; MAX_CHECKS],
) -> Result<String, ReviewError> {
    let mut goal = task.goal().to_owned();
    for (index, include) in checks.iter().enumerate() {
        if *include {
            let check = task.checks().get(index).ok_or(PlanError::InvalidCheck)?;
            goal.push_str("\n\nAcceptance check\n");
            goal.push_str(check.text());
            if goal.len() > MAX_GOAL_BYTES {
                return Err(Failure::SizeLimit.into());
            }
        }
    }
    Ok(goal)
}

/// Private display data. The host must show the destination, outgoing goal,
/// tab, UTF-8 range, selected text and limits. Drop to decline.
#[must_use]
pub struct CardRunPrompt {
    card: CardFocus,
    task: TaskId,
    title: String,
    tab: Tab,
    previous: Option<ReviewId>,
    range: Range<usize>,
    selection: String,
    goal: String,
    options: CardRunOptions,
    prepared: Instant,
}

impl CardRunPrompt {
    pub fn task(&self) -> TaskId {
        self.task
    }
    /// Local presentation only. The title is not part of the outgoing goal.
    pub fn title(&self) -> &str {
        &self.title
    }
    pub fn destination(&self) -> &str {
        &self.options.destination
    }
    pub fn tab(&self) -> &Tab {
        &self.tab
    }
    pub fn range(&self) -> Range<usize> {
        self.range.clone()
    }
    pub fn selection(&self) -> &str {
        &self.selection
    }
    pub fn goal(&self) -> &str {
        &self.goal
    }
    pub fn limits(&self) -> Limits {
        self.options.limits
    }
    pub fn context_bytes(&self) -> usize {
        self.selection.len() + self.goal.len()
    }

    /// Authorize a new offline attempt, never its eventual edit. An expired
    /// prompt cannot be refreshed or redirected to a different provider.
    pub fn confirm(self, session: &mut Session, plan: &Plan) -> Result<ReviewId, ReviewError> {
        let id = self.card.task_id(plan)?;
        let i = session.command_target(&self.tab)?;
        if id != self.task || session.tab_review(self.tab.id())? != self.previous {
            return Err(ReviewError::Stale);
        }
        let task = session.launch_task(plan, id, i)?;
        if self.prepared.elapsed() >= self.options.limits.elapsed {
            return Err(Failure::ApprovalExpired.into());
        }
        let review = session.begin_review(
            &self.tab,
            &self.goal,
            self.options.provider,
            self.options.limits,
            Some((plan, task)),
        )?;
        session.invalidate_commands();
        Ok(review)
    }
}

pub(super) struct Binding {
    pub(super) task: Task,
    pub(super) published: bool,
}

impl OpenFile {
    pub(super) fn check_context_file(&self) -> Result<(), ReviewError> {
        self.file.check_disk()?;
        if self.file.anchor.has_multiple_links() {
            return Err(FileError::MultipleLinks.into());
        }
        Ok(())
    }
}

impl Session {
    pub(super) fn launch_task(
        &mut self,
        plan: &Plan,
        id: TaskId,
        i: usize,
    ) -> Result<Task, ReviewError> {
        if self.open[i].active_review().is_some()
            || self.open.iter().any(|tab| {
                tab.card.as_ref().is_some_and(|b| b.task.id() == id)
                    && tab.active_review().is_some()
            })
        {
            return Err(ReviewError::Active);
        }
        self.check_plan_root()?;
        let saved = self.journal.current_board(plan)?;
        if saved.task(id).ok() != Some(plan.task(id)?) {
            return Err(ReviewError::SaveCardFirst);
        }
        // Both a freshly loaded board and this draft must fit the outcome.
        if saved.tasks() != plan.tasks() {
            self.reserve_card_attempt(&saved, id)?;
        }
        self.reserve_card_attempt(plan, id)?;
        saved
            .tasks
            .into_iter()
            .find(|t| t.id() == id)
            .ok_or(ReviewError::SaveCardFirst)
    }

    /// Prepare a review without calling the provider or allocating an attempt.
    /// A newer prompt, blur, changed tab, card or publication retires this one.
    pub fn prepare_card_run(
        &mut self,
        plan: &Plan,
        card: CardFocus,
        tab: &Tab,
        options: CardRunOptions,
    ) -> Result<CardRunPrompt, ReviewError> {
        let task = card.task_id(plan)?;
        let i = self.command_target(tab)?;
        let view = tab.view();
        let range = view.anchor.min(view.cursor)..view.anchor.max(view.cursor);
        if range.is_empty() != (options.context == CardContext::Caret) {
            return Err(Failure::InvalidRange.into());
        }
        if range.len() > MAX_SELECTION_BYTES {
            return Err(Failure::SizeLimit.into());
        }
        let saved = self.launch_task(plan, task, i)?;
        self.open[i].check_context_file()?;
        let goal = options.goal(&saved)?;
        if goal.len() + range.len() > options.limits.context_bytes {
            return Err(Failure::SizeLimit.into());
        }
        let text = self.open[i].file.document().text();
        let selection = text.get(range.clone()).ok_or(Failure::InvalidRange)?;
        if selection.contains('\0') {
            return Err(Failure::InvalidRange.into());
        }
        let selection = selection.to_owned();
        self.invalidate_commands();
        Ok(CardRunPrompt {
            card,
            task,
            title: saved.title().to_owned(),
            tab: self.tab(tab.id())?,
            previous: self.tab_review(tab.id())?,
            range,
            selection,
            goal,
            options,
            prepared: Instant::now(),
        })
    }

    /// Re-read the committed task before dispatch or approval. Another card,
    /// map motion, or an earlier outcome being saved cannot widen the scope.
    pub(super) fn check_card_scope(&mut self, i: usize) -> Result<(), ReviewError> {
        let current = self.plan()?;
        current.editable()?;
        let file = &self.open[i];
        let bound = file.card.as_ref().ok_or(ReviewError::Stale)?;
        if !current.task(bound.task.id())?.matches_run(&bound.task) {
            return Err(Failure::StaleContext.into());
        }
        file.check_context_file()
    }
}
