//! Both input modes share a panel, journal entry and explicit edit decision.
//! Never poll a push stream as though it were a scripted provider.
use super::{Failure, ProposalId, Provider, ReviewError, Run, RunId, State};
use crate::agent::{Change, Meter, Preview, responses::Stream};
use crate::{Edit, Snapshot};

pub(in crate::workspace::session) enum TabRun {
    Script(Box<Run<Box<dyn Provider + Send>>>),
    Response(Box<Stream>),
}

impl TabRun {
    pub(in crate::workspace::session) fn id(&self) -> RunId {
        match self {
            Self::Script(run) => run.id(),
            Self::Response(stream) => stream.turn().run,
        }
    }
    pub(in crate::workspace::session) fn state(&self) -> State {
        match self {
            Self::Script(run) => run.state(),
            Self::Response(stream) => stream.state(),
        }
    }
    pub(in crate::workspace::session) fn base_revision(&self) -> u64 {
        match self {
            Self::Script(run) => run.base_revision(),
            Self::Response(stream) => stream.run().base_revision(),
        }
    }
    pub(in crate::workspace::session) fn turns(&self) -> usize {
        match self {
            Self::Script(run) => run.turns(),
            Self::Response(stream) => stream.run().turns(),
        }
    }
    pub(in crate::workspace::session) fn meter(&self) -> Meter {
        match self {
            Self::Script(run) => run.meter(),
            Self::Response(stream) => stream.meter(),
        }
    }
    pub(in crate::workspace::session) fn context_bytes(&self) -> usize {
        match self {
            Self::Script(run) => run.context_bytes(),
            Self::Response(stream) => stream.run().context_bytes(),
        }
    }
    pub(in crate::workspace::session) fn preview(&self) -> Option<Preview<'_>> {
        match self {
            Self::Script(run) => run.preview(),
            Self::Response(stream) => stream.preview(),
        }
    }
    pub(super) fn changes(&self) -> &[Change] {
        match self {
            Self::Script(run) => run.changes(),
            Self::Response(stream) => stream.run().changes(),
        }
    }
    pub(super) fn text(&self) -> &str {
        match self {
            Self::Script(run) => run.text(),
            Self::Response(stream) => stream.run().text(),
        }
    }
    pub(super) fn reviewed(&self, id: ProposalId) -> Result<Preview<'_>, Failure> {
        match self {
            Self::Script(run) => run.reviewed(id),
            Self::Response(stream) => stream.run().reviewed(id),
        }
    }
    pub(super) fn accept(
        &mut self,
        id: ProposalId,
        apply: impl FnOnce(&Snapshot, Edit<'_>) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        match self {
            Self::Script(run) => run.accept_if(id, || Ok(()), apply),
            Self::Response(stream) => stream.accept_with(id, apply),
        }
    }
    pub(super) fn reject(&mut self, id: ProposalId) -> Result<(), Failure> {
        match self {
            Self::Script(run) => run.reject(id),
            Self::Response(stream) => stream.reject(id),
        }
    }
    pub(in crate::workspace::session) fn cancel(&mut self) {
        match self {
            Self::Script(run) => run.cancel(),
            Self::Response(stream) => stream.cancel(),
        }
    }
    pub(super) fn interrupt(&mut self) {
        match self {
            Self::Script(run) => run.interrupt(),
            Self::Response(stream) => stream.fail(Failure::Interrupted),
        }
    }
    pub(super) fn invalidate(&mut self) {
        match self {
            Self::Script(run) => run.invalidate(),
            Self::Response(stream) => stream.fail(Failure::StaleDocument),
        }
    }
    pub(in crate::workspace::session) fn invalidate_context(&mut self) {
        match self {
            Self::Script(run) => run.invalidate_context(),
            Self::Response(stream) => stream.fail(Failure::StaleContext),
        }
    }
    pub(super) fn scripted(&mut self) -> Result<&mut Run<Box<dyn Provider + Send>>, ReviewError> {
        match self {
            Self::Script(run) => Ok(run),
            Self::Response(_) => Err(ReviewError::FixedScope),
        }
    }
}
