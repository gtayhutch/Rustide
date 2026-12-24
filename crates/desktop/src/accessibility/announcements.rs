//! One foreground attempt. No transcript, diff, file name or queue of fragments.
use super::{DocumentId, Live, Model, Node, Role, STATUS, SourceNotice, Text, Workbench};
use rustide_editor::agent::{Failure, RunId, RunStatus, State};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Message {
    Quiet,
    Save(DocumentId, u64, SourceNotice),
    Agent(RunId, State),
}

impl Message {
    fn label(self) -> &'static str {
        match self {
            Self::Save(_, _, SourceNotice::Conflict { .. }) => "Save conflict",
            Self::Save(_, _, SourceNotice::Failed) => "Save failed",
            Self::Save(_, _, SourceNotice::Saved) => "Saved",
            Self::Agent(_, state) => match state {
                State::Running => "",
                State::Reviewing => "Proposal ready",
                State::Accepted => "Proposal accepted",
                State::Rejected => "Proposal rejected",
                State::Cancelled => "Run cancelled",
                State::Paused(_) => "Run paused",
                State::Explained => "Response complete",
                State::Failed(Failure::Interrupted) => "Run interrupted",
                State::Failed(_) => "Run failed",
            },
            _ => "",
        }
    }
}

#[derive(Default)]
pub(super) struct Announcements {
    current: Option<RunStatus>,
    pending: bool,
    saved: Option<(DocumentId, u64)>,
    published: Option<Message>,
}

impl Announcements {
    pub(super) fn reviewing(&self, preview: &rustide_editor::agent::Preview<'_>) -> bool {
        self.current.is_some_and(|run| {
            run.state == State::Reviewing
                && run.id == preview.id.run()
                && run.document == preview.document
                && run.revision == preview.revision
        })
    }

    // Only the host starting a foreground run can replace the binding.
    pub(super) fn follow(&mut self, ui: &Workbench<'_>, start: RunStatus) {
        if start.state == State::Running
            && ui.frame().source_focused()
            && ui.source_identity() == Some((start.document, start.revision))
            && self.current.is_none_or(|old| old.id != start.id)
        {
            self.current = Some(start);
            self.pending = false;
        }
    }

    // Report whether the host needs another projection. A tool receipt alone
    // cannot make a proposal reviewable. A terminal state retires the run.
    pub(super) fn observe(&mut self, next: RunStatus) -> bool {
        let Some(old) = self.current else {
            return false;
        };
        if old.id != next.id
            || old.document != next.document
            || old.revision != next.revision
            || !matches!(old.state, State::Running | State::Reviewing)
            || next.state == State::Running
            || old.state == next.state
        {
            return false;
        }
        self.current = Some(next);
        self.pending = true;
        true
    }

    fn message(&mut self, ui: &Workbench<'_>) -> Message {
        let source = ui.source_identity();
        let notice = ui.source_notice();
        // Saved can persist across many frames. Let a fresh success displace
        // old agent feedback without replaying an earlier save after review.
        let saved = source.filter(|_| notice == Some(SourceNotice::Saved));
        let new_save = saved.is_some() && saved != self.saved;
        self.saved = saved;
        if let Some(run) = self.current {
            // Accept applies exactly one in-memory revision. Other changes
            // invalidate the binding even if the old tab is later restored.
            let accepted = run.state == State::Accepted
                && run
                    .revision
                    .checked_add(1)
                    .is_some_and(|revision| source == Some((run.document, revision)));
            if source != Some((run.document, run.revision)) && !accepted {
                self.current = None;
                self.pending = false;
            }
        }
        let Some((document, revision)) = source else {
            return Message::Quiet;
        };
        if let Some(error @ (SourceNotice::Conflict { .. } | SourceNotice::Failed)) = notice {
            return Message::Save(document, revision, error);
        }
        if let Some(run) = self.current
            && ui.frame().source_focused()
            && ui.composition().is_none()
        {
            let message = Message::Agent(run.id, run.state);
            if self.pending || (!new_save && self.published == Some(message)) {
                self.pending = false;
                return message;
            }
        }
        let success = Message::Save(document, revision, SourceNotice::Saved);
        if new_save || (saved.is_some() && self.published == Some(success)) {
            return success;
        }
        Message::Quiet
    }

    pub(super) fn update(&mut self, ui: &Workbench<'_>) -> Option<Node> {
        let message = self.message(ui);
        if self.published == Some(message) {
            return None;
        }
        self.published = Some(message);
        let mut status = Node::new(Role::Status);
        status.set_live(Live::Polite);
        status.set_live_atomic();
        status.set_label(message.label());
        Some(status)
    }
}

/// A deterministic smoke check for the command-line offscreen preview.
pub(super) fn exercise(text: &mut Text) -> Result<(), &'static str> {
    use rustide_editor::{
        Document,
        agent::{Call, Part, Run, Scripted},
        workbench::SourceInput,
    };
    const ERROR: &str = "offline announcement check failed";
    let base = Document::new("old").snapshot();
    let page =
        SourceInput::caret_example(&[("sample", false)], 0, base.clone()).map_err(|_| ERROR)?;
    let ui = Workbench::from_source(page, 680, 360).map_err(|_| ERROR)?;
    let mut model = Model::default();
    let mut check = |model: &mut Model, expected: Option<&str>| {
        let tree = model.project(&ui, text).map_err(|_| ERROR)?;
        let actual = tree
            .update
            .nodes
            .iter()
            .find(|(id, _)| *id == STATUS)
            .and_then(|(_, node)| node.label());
        if actual != expected {
            return Err(ERROR);
        }
        Ok(())
    };
    check(&mut model, Some(""))?;
    let start =
        |parts| Run::start(&base, 0..3, "Replace sample", Scripted::new(parts)).map_err(|_| ERROR);
    let mut run = start(vec![
        Part::Text("Proposal ready".into()),
        Part::ProposeEdit(Call {
            id: 1,
            document: base.id(),
            revision: base.revision(),
            range: 0..3,
            bytes: 3,
        }),
        Part::Replacement("new".into()),
        Part::Complete,
        Part::Complete,
    ])?;
    model.announcements.follow(&ui, run.status());
    while run.state() == State::Running {
        run.advance(&base).map_err(|_| ERROR)?;
        if model.announcements.observe(run.status()) {
            check(&mut model, Some("Proposal ready"))?;
        }
    }
    let proposal = run.preview().ok_or(ERROR)?;
    let mut panel = model.review(&ui, &proposal).map_err(|_| ERROR)?;
    if panel
        .tree()
        .nodes
        .iter()
        .filter(|(_, n)| n.role() == Role::Label)
        .filter_map(|(_, n)| n.value())
        .ne(["old", "new"])
    {
        return Err(ERROR);
    }
    let proposal = proposal.id;
    panel.ask(proposal).map_err(|_| ERROR)?;
    if panel.decision(rustide_editor::workbench::Key::Enter, false) != Some(false) {
        return Err(ERROR);
    }
    run.reject(proposal).map_err(|_| ERROR)?;
    model.announcements.observe(run.status());
    check(&mut model, Some("Proposal rejected"))?;
    let mut cancelled = start(vec![Part::Text("partial".into()), Part::Complete])?;
    model.announcements.follow(&ui, cancelled.status());
    for _ in 0..2 {
        cancelled.advance(&base).map_err(|_| ERROR)?;
        if model.announcements.observe(cancelled.status()) {
            return Err(ERROR);
        }
    }
    cancelled.cancel();
    model.announcements.observe(cancelled.status());
    check(&mut model, Some("Run cancelled"))?;
    check(&mut model, None)
}
