//! Only complete, previously disclosed exchanges have editable identities.
use super::{Call, Failure, Receipt, TurnId};

pub const MAX_INSTRUCTION_BYTES: usize = 8 * 1024;
pub const MAX_INSTRUCTIONS: usize = 16;
pub const MAX_SUMMARY_BYTES: usize = 4096;

/// Untrusted working context. A summary carries no action or authorization.
pub enum History {
    Exchange {
        turn: TurnId,
        text: String,
        call: Call,
        replacement: String,
        receipt: Receipt,
    },
    Summary {
        turn: TurnId,
        text: String,
    },
}

impl History {
    pub fn turn(&self) -> TurnId {
        match self {
            Self::Exchange { turn, .. } | Self::Summary { turn, .. } => *turn,
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Self::Exchange {
                text, replacement, ..
            } => text.len() + replacement.len(),
            Self::Summary { text, .. } => text.len(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Change {
    pub turn: TurnId,
    pub summarized: bool,
}

struct Revision {
    index: usize,
    summary: Option<String>,
}

#[derive(Default)]
pub(super) struct Context {
    pub instructions: Vec<String>,
    pub history: Vec<History>,
    pub changes: Vec<Change>,
    revision: Option<Revision>,
}

impl Context {
    pub fn instruct(&mut self, instruction: &str) -> Result<(), Failure> {
        if self.instructions.len() >= MAX_INSTRUCTIONS
            || self.instruction_bytes() + instruction.len() > MAX_INSTRUCTION_BYTES
        {
            return Err(Failure::SizeLimit);
        }
        if instruction.trim().is_empty() || instruction.contains('\0') {
            return Err(Failure::InvalidInstruction);
        }
        self.instructions.push(instruction.to_owned());
        Ok(())
    }

    fn instruction_bytes(&self) -> usize {
        self.instructions.iter().map(String::len).sum()
    }

    pub fn bytes(&self) -> usize {
        self.instruction_bytes() + self.history.iter().map(History::bytes).sum::<usize>()
    }

    // Limit edits to one whole exchange per turn. Nothing in the current
    // response is in history until completion, including its pending call.
    pub fn stage(&mut self, turn: TurnId, summary: Option<String>) -> Result<(), Failure> {
        let index = self
            .history
            .iter()
            .position(|h| h.turn() == turn)
            .ok_or(Failure::InvalidHistory)?;
        if self.revision.is_some()
            || summary.as_ref().is_some_and(|s| {
                s.len() > MAX_SUMMARY_BYTES || s.trim().is_empty() || s.contains('\0')
            })
        {
            return Err(Failure::InvalidHistory);
        }
        self.revision = Some(Revision {
            index,
            summary: summary.map(|s| s.as_str().to_owned()),
        });
        Ok(())
    }

    /// Validate the combined result before touching either history or its log.
    pub fn commit(&mut self, exchange: Option<History>, remaining: usize) -> bool {
        let mut bytes = self.bytes() + exchange.as_ref().map_or(0, History::bytes);
        if let Some(edit) = &self.revision {
            bytes -= self.history[edit.index].bytes();
            bytes += edit.summary.as_ref().map_or(0, String::len);
        }
        if bytes > remaining {
            return false;
        }
        if let Some(edit) = self.revision.take() {
            let turn = self.history[edit.index].turn();
            self.changes.push(Change {
                turn,
                summarized: edit.summary.is_some(),
            });
            if let Some(text) = edit.summary {
                self.history[edit.index] = History::Summary { turn, text };
            } else {
                self.history.remove(edit.index);
            }
        }
        if let Some(entry) = exchange {
            self.history.push(entry);
        }
        true
    }
}
