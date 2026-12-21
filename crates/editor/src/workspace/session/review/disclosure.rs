//! Host-selected context for a single Responses request. File paths and card
//! identity stay local. The workspace worker never performs network I/O.
use super::super::card_run::{CardContext, selected_goal};
use super::{
    Event, Failure, Limits, Plan, PlanError, ReviewError, ReviewId, Session, State, Tab, TabRun,
    Task, TaskId,
};
use crate::agent::{
    TurnId,
    responses::{Access, Broker, Decoder, DeliveryStep, Disclosure, Error, Packet},
};
use crate::planning::{CardFocus, MAX_CHECKS};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

type Eligibility = Box<dyn Fn(&Path) -> bool + Send>;
type CheckedScope<'a> = (usize, Option<(&'a Plan, Task)>);

/// The trusted host supplies its own eligibility policy for the workspace.
/// It must deny ignored, sensitive, and unclassified files. The check must
/// remain nonblocking and current through delivery and final approval.
pub struct ResponseOptions<B> {
    broker: B,
    decoder: Option<Box<dyn Decoder>>,
    clock: Option<Box<dyn Fn() -> Duration + Send>>,
    context: CardContext,
    limits: Limits,
    eligible: Eligibility,
    checks: [bool; MAX_CHECKS],
}

impl<B: Broker> ResponseOptions<B> {
    pub fn new(
        broker: B,
        context: CardContext,
        limits: Limits,
        eligible: impl Fn(&Path) -> bool + Send + 'static,
    ) -> Self {
        Self {
            broker,
            decoder: None,
            clock: None,
            context,
            limits,
            eligible: Box::new(eligible),
            checks: [false; MAX_CHECKS],
        }
    }
    /// Supply a monotonic elapsed clock for deterministic host replays.
    pub fn with_clock(mut self, clock: impl Fn() -> Duration + Send + 'static) -> Self {
        self.clock = Some(Box::new(clock));
        self
    }
    /// Use bounded server-sent events instead of prevalidated packets.
    pub fn framed(mut self, decoder: impl Decoder + 'static) -> Self {
        self.decoder = Some(Box::new(decoder));
        self
    }
    pub fn include_check(&mut self, index: usize) -> Result<(), PlanError> {
        *self.checks.get_mut(index).ok_or(PlanError::InvalidCheck)? = true;
        Ok(())
    }
}

struct Card {
    focus: CardFocus,
    task: TaskId,
    title: String,
}

struct Scope {
    tab: Tab,
    previous: Option<ReviewId>,
    card: Option<Card>,
    path: PathBuf,
    eligible: Eligibility,
}

/// The host displays the local path, card and exact disclosure together.
/// Dismiss by dropping, or call Session::leave_review on loss of focus.
#[must_use]
pub struct ResponsePrompt<B> {
    scope: Scope,
    disclosure: Disclosure<B>,
}

impl<B: Broker> ResponsePrompt<B> {
    pub fn disclosure(&self) -> &Disclosure<B> {
        &self.disclosure
    }
    pub fn path(&self) -> &Path {
        &self.scope.path
    }
    pub fn task(&self) -> Option<TaskId> {
        self.scope.card.as_ref().map(|card| card.task)
    }
    pub fn title(&self) -> Option<&str> {
        self.scope.card.as_ref().map(|card| card.title.as_str())
    }

    /// Supply the current working plan for a card and None for a tab.
    /// A confirmed send grants no permission to apply the result.
    pub fn confirm(
        self,
        session: &mut Session,
        plan: Option<&Plan>,
    ) -> Result<ReviewId, ReviewError> {
        let Self { scope, disclosure } = self;
        session.responses.check_open()?;
        let (i, card) = scope.check(session, plan)?;
        // Only the current command epoch can reach this point. Its prompt
        // is now consumed, so later focus changes must not revoke the run.
        session.responses.pending = None;
        let live = session.open[i].file.document().snapshot();
        let range = disclosure.range();
        let authorized = disclosure.authorize(&live, range)?;
        if card.is_some() {
            session.journal.prepare_outcomes()?;
        }
        let (store, number) = session.journal.start_attempt(
            session.open[i].file.file_id(),
            scope.tab.revision(),
            |log, n| {
                card.as_ref()
                    .is_none_or(|(plan, _)| plan.fresh_attempt(log, n))
            },
        )?;
        // Authorization may have changed local policy or the disk. Recheck
        // after syncing the log and immediately before releasing any content.
        let start = (|| {
            scope.check(session, plan)?;
            let mut authorized = authorized.bind_attempt(store.encoded(), number);
            let id = ReviewId {
                document: scope.tab.id(),
                run: authorized.turn().run,
            };
            session.verify_attempt(i, id, super::InterruptedPhase::Running)?;
            authorized.restrict(move || (scope.eligible)(&scope.path));
            let stream = authorized.start(&live)?;
            Ok(session.attach_review(i, TabRun::Response(Box::new(stream)), card.map(|(_, t)| t)))
        })();
        session.invalidate_commands();
        if let Err(reason) = &start
            && !matches!(
                reason,
                ReviewError::Response(Error::Access(Access::Uncertain))
            )
            && let Err(error) = session.journal.retire_attempt(number, None)
        {
            session.review_cleanup_error = Some(error);
        }
        // Attach first. A local timeout just after broker acceptance still
        // leaves a visible attempted request, including its card outcome.
        let id = start?;
        session.tick_response(id)?;
        Ok(id)
    }
}

impl Scope {
    fn check<'a>(
        &self,
        s: &mut Session,
        plan: Option<&'a Plan>,
    ) -> Result<CheckedScope<'a>, ReviewError> {
        let i = s.command_target(&self.tab)?;
        if s.tab_review(self.tab.id())? != self.previous || s.open[i].active_review().is_some() {
            return Err(ReviewError::Stale);
        }
        let card = match (&self.card, plan) {
            (Some(card), Some(plan)) if card.focus.task_id(plan)? == card.task => {
                Some((plan, s.launch_task(plan, card.task, i)?))
            }
            (None, None) => None,
            _ => return Err(ReviewError::Stale),
        };
        s.check_share(i, &self.path, &self.eligible)?;
        Ok((i, card))
    }
}

impl Session {
    pub fn prepare_tab_response<B: Broker>(
        &mut self,
        tab: &Tab,
        goal: &str,
        instructions: &[&str],
        options: ResponseOptions<B>,
    ) -> Result<ResponsePrompt<B>, ReviewError> {
        self.responses.check_open()?;
        if options.checks.contains(&true) {
            return Err(PlanError::InvalidCheck.into());
        }
        self.prepare_response(tab, goal, instructions, None, options)
    }

    pub fn prepare_card_response<B: Broker>(
        &mut self,
        plan: &Plan,
        focus: CardFocus,
        tab: &Tab,
        options: ResponseOptions<B>,
    ) -> Result<ResponsePrompt<B>, ReviewError> {
        self.responses.check_open()?;
        let i = self.command_target(tab)?;
        let task = focus.task_id(plan)?;
        let saved = self.launch_task(plan, task, i)?;
        let goal = selected_goal(&saved, &options.checks)?;
        let card = Card {
            focus,
            task,
            title: saved.title().to_owned(),
        };
        self.prepare_response(tab, &goal, &[], Some(card), options)
    }

    fn prepare_response<B: Broker>(
        &mut self,
        tab: &Tab,
        goal: &str,
        instructions: &[&str],
        card: Option<Card>,
        options: ResponseOptions<B>,
    ) -> Result<ResponsePrompt<B>, ReviewError> {
        let i = self.command_target(tab)?;
        if self.open[i].active_review().is_some() {
            return Err(ReviewError::Active);
        }
        let path = tab
            .path()
            .strip_prefix(self.explorer.root())
            .map_err(|_| ReviewError::Ineligible)?
            .to_owned();
        let view = tab.view();
        let range = view.anchor.min(view.cursor)..view.anchor.max(view.cursor);
        if range.is_empty() != (options.context == CardContext::Caret) {
            return Err(Failure::InvalidRange.into());
        }
        self.check_share(i, &path, &options.eligible)?;
        let base = self.open[i].file.document().snapshot();
        let start = Instant::now();
        let clock = options
            .clock
            .unwrap_or_else(|| Box::new(move || start.elapsed()));
        let mut disclosure = Disclosure::with_clock(
            &base,
            range,
            goal,
            instructions,
            options.limits,
            options.broker,
            clock,
        )?;
        if let Some(decoder) = options.decoder {
            disclosure = disclosure.with_decoder(decoder);
        }
        self.invalidate_commands();
        self.responses.pending = Some(disclosure.revocation());
        let scope = Scope {
            tab: self.tab(tab.id())?,
            previous: self.tab_review(tab.id())?,
            card,
            path,
            eligible: options.eligible,
        };
        Ok(ResponsePrompt { scope, disclosure })
    }

    fn check_share(
        &self,
        i: usize,
        path: &Path,
        eligible: &Eligibility,
    ) -> Result<(), ReviewError> {
        let file = &self.open[i];
        if file.file.path().strip_prefix(self.explorer.root()) != Ok(path)
            || path
                .iter()
                .any(|name| name.to_str().is_none_or(private_component))
            || !eligible(path)
        {
            return Err(ReviewError::Ineligible);
        }
        self.check_spelling(path)?;
        file.check_context_file()
    }

    // Match actual directory-entry spellings, including every ancestor.
    // A short name or case alias must not bypass the host's exclusions.
    fn check_spelling(&self, path: &Path) -> Result<(), ReviewError> {
        use crate::workspace::{FileError, MAX_DIRECTORY_ENTRIES, MAX_SCAN_ENTRIES};
        let mut remaining = MAX_SCAN_ENTRIES;
        let mut parent = PathBuf::new();
        for name in path.iter() {
            let directory = self.explorer.resolve(&parent, true)?;
            let mut found = false;
            for entry in std::fs::read_dir(directory)
                .map_err(FileError::from)?
                .take(remaining.min(MAX_DIRECTORY_ENTRIES))
            {
                remaining -= 1;
                if entry.map_err(FileError::from)?.file_name() == name {
                    found = true;
                    break;
                }
            }
            if !found {
                return Err(ReviewError::Ineligible);
            }
            parent.push(name);
        }
        Ok(())
    }

    /// Route a validated, normalized event by the original attempt. The
    /// stream owns the local close callback even if the tab is invalidated.
    pub fn receive_response(
        &mut self,
        id: ReviewId,
        turn: TurnId,
        sequence: usize,
        packet: Packet<'_>,
    ) -> Result<Event, ReviewError> {
        let i = self.index(id.document)?;
        let base = self.open[i].file.document().snapshot();
        let TabRun::Response(stream) = self.review_mut(id)? else {
            return Err(ReviewError::Stale);
        };
        if stream.turn() != turn {
            return Err(ReviewError::Stale);
        }
        let result = stream.receive(&base, turn, sequence, packet);
        self.record_event(i, id, result)
    }

    /// At most one record per call. Drain the remaining bytes before EOF.
    /// Interrupt the review explicitly on a transport error.
    pub fn receive_response_bytes(
        &mut self,
        id: ReviewId,
        turn: TurnId,
        input: Option<&mut &[u8]>,
    ) -> Result<Event, ReviewError> {
        let i = self.index(id.document)?;
        let base = self.open[i].file.document().snapshot();
        let TabRun::Response(stream) = self.review_mut(id)? else {
            return Err(ReviewError::Stale);
        };
        if stream.turn() != turn {
            return Err(ReviewError::Stale);
        }
        let result = stream.receive_bytes(&base, turn, input);
        self.record_event(i, id, result)
    }

    /// Only the review ID travels through the host queue. Input and partial
    /// records stay with the original stream if submission is refused.
    pub fn poll_response(&mut self, id: ReviewId) -> Result<DeliveryStep, ReviewError> {
        let i = self.index(id.document)?;
        let base = self.open[i].file.document().snapshot();
        let TabRun::Response(stream) = self.review_mut(id)? else {
            return Err(ReviewError::Stale);
        };
        match stream.poll(&base) {
            Ok(DeliveryStep::Waiting) => Ok(DeliveryStep::Waiting),
            Ok(DeliveryStep::Cancelled) => {
                self.retire(id.run);
                Ok(DeliveryStep::Cancelled)
            }
            Ok(DeliveryStep::Event(event)) => {
                self.record_event(i, id, Ok(event)).map(DeliveryStep::Event)
            }
            Err(reason) => self
                .record_event(i, id, Err(reason))
                .map(DeliveryStep::Event),
        }
    }

    /// Run from the host timer during silence, including while reviewing.
    pub fn tick_response(&mut self, id: ReviewId) -> Result<State, ReviewError> {
        let i = self.index(id.document)?;
        let base = self.open[i].file.document().snapshot();
        let TabRun::Response(stream) = self.review_mut(id)? else {
            return Err(ReviewError::Stale);
        };
        if !matches!(stream.state(), State::Running | State::Reviewing) {
            return Ok(stream.state());
        }
        let result = stream.tick(&base);
        if self.open[i].active_review().is_none() {
            if result == Err(Failure::Interrupted) {
                self.keep_interrupted(id.run);
            } else {
                self.retire(id.run);
            }
        }
        Ok(result?)
    }
}

// Conservative path guard in addition to the host's workspace policy.
fn private_component(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with('.')
        || matches!(
            name.as_str(),
            "target" | "node_modules" | "credentials" | "id_rsa" | "id_ed25519"
        )
        || [".pem", ".pfx", ".key", ".p12", ".env"]
            .iter()
            .any(|ext| name.ends_with(ext))
}
