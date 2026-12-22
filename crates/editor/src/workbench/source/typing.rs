//! Committed keyboard input. Plan from the acknowledged layout, then let
//! the session revalidate the binding before changing the document.
use super::caret::{CaretCommand, MAX_LINE_BYTES, SourceMetrics, SourceRow, State};
use super::{Error, MAX_BYTES, SourceInput, SourcePage, SourcePane, Target, Workbench};
use crate::DocumentId;
use crate::transaction::typing::{KeyTime, Keys, Run};
use std::{collections::VecDeque, ops::Range, sync::Arc, time::Duration};

const BATCH: usize = 256;
const CAPACITY: usize = 8192;

#[derive(Debug, PartialEq)]
pub enum Typing {
    Insert(String),
    Delete { forward: bool, word: bool },
    Newline,
    Tab,
    Outdent,
    Undo,
    Redo,
    Move(CaretCommand, bool),
}

impl Typing {
    pub const MAX_INSERT_BYTES: usize = BATCH;
}

#[derive(Default)]
pub struct TypingQueue {
    pending: VecDeque<(Typing, KeyTime)>,
    boundary: bool,
}

impl TypingQueue {
    /// Refuse pressure explicitly. Never evict older input. A movement,
    /// indentation, newline or deletion always ends an insertion batch.
    pub fn push(&mut self, input: Typing, at: Duration) -> Result<(), Error> {
        let mut time = KeyTime::from(at);
        time.boundary = self.boundary;
        if let Typing::Insert(value) = &input {
            validate(value)?;
            if let Some((Typing::Insert(last), previous)) = self.pending.back_mut()
                && time.follows(*previous)
                && last.len() + value.len() <= BATCH
            {
                last.push_str(value);
                previous.extend(time);
                return Ok(());
            }
        }
        if self.pending.len() >= CAPACITY {
            return Err(Error::SourceLimit);
        }
        self.pending.push_back((input, time));
        self.boundary = false;
        Ok(())
    }

    /// End the run after earlier queued input, even with a request in flight.
    pub fn end_run(&mut self) {
        self.boundary = true;
    }

    pub fn front(&self) -> Option<(&Typing, KeyTime)> {
        self.pending.front().map(|(key, time)| (key, *time))
    }
    pub fn pop(&mut self) -> Option<Typing> {
        self.pending.pop_front().map(|(key, _)| key)
    }
}

fn validate(s: &str) -> Result<(), Error> {
    if s.is_empty() || s.len() > BATCH || s.chars().any(char::is_control) {
        return Err(Error::InvalidSelection);
    }
    Ok(())
}

pub struct TypingInput {
    pub(crate) page: SourceInput,
    pub(crate) generation: Arc<()>,
    pub(crate) command: Arc<()>,
    pub(crate) update: Option<super::index::Update>,
}

#[derive(Clone, Copy)]
pub enum TypingStatus {
    Ready,
    Pending,
    Limit,
    Refused,
    Full,
}

pub(super) struct Binding {
    pub(super) navigated: bool,
    pub(super) composition: Option<Preedit>,
    id: DocumentId,
    revision: u64,
    generation: Arc<()>,
    command: Arc<()>,
    status: TypingStatus,
}

impl Binding {
    pub(super) fn blocked(&self) -> bool {
        !matches!(self.status, TypingStatus::Ready | TypingStatus::Pending)
    }
    pub(super) fn label(&self, dirty: bool) -> &'static str {
        match self.status {
            TypingStatus::Ready if dirty => "Unsaved",
            TypingStatus::Ready => "Ready",
            TypingStatus::Pending => "Applying…",
            TypingStatus::Limit => "Edit too large",
            TypingStatus::Refused => "Edit refused",
            TypingStatus::Full => "Input full",
        }
    }
}

impl TypingInput {
    /// Prepare on the host's background thread. No workbench or renderer
    /// objects need to cross the window thread boundary.
    pub fn prepare(self) -> Result<SourcePage, Error> {
        let (snapshot, _) = self.page.file.as_ref().ok_or(Error::InvalidTabs)?;
        let binding = Binding {
            navigated: false,
            composition: None,
            id: snapshot.id(),
            revision: snapshot.revision(),
            generation: self.generation,
            command: self.command,
            status: TypingStatus::Ready,
        };
        let mut page = self.page.prepare_with(|snapshot| match self.update {
            Some(update) => update.apply(snapshot),
            None => super::Index::new(snapshot),
        })?;
        let pane = page.pane.as_mut().ok_or(Error::InvalidTabs)?;
        pane.caret = Some(State::default());
        pane.typing = Some(binding);
        Ok(page)
    }
}

#[derive(Clone)]
pub struct TypingRequest {
    pub(crate) keys: Keys,
    pub(crate) history: Option<crate::Direction>,
    pub(crate) update: Option<super::index::Update>,
    pub(crate) id: DocumentId,
    pub(crate) revision: u64,
    pub(crate) generation: Arc<()>,
    pub(crate) command: Arc<()>,
    pub(crate) range: Range<usize>,
    pub(crate) text: String,
    pub(crate) anchor: usize,
    pub(crate) cursor: usize,
    pub(crate) top: usize,
}

/// Marked text belongs only to the currently displayed typing binding.
/// Replacing the page or tab strip retires that binding and its mark.
#[derive(Default)]
pub struct Preedit {
    text: String,
    cursor: Option<(usize, usize)>,
}

impl Preedit {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn cursor(&self) -> Option<(usize, usize)> {
        self.cursor
    }
}

impl Workbench<'_> {
    pub fn accepts_composition(&self) -> bool {
        self.active
            && !self.suspended
            && matches!(self.frame.focus, Some(Target::SourceLine(_)))
            && self
                .caret_pane()
                .and_then(|pane| pane.typing.as_ref())
                .is_some_and(|binding| !binding.blocked())
    }

    pub fn composition(&self) -> Option<&Preedit> {
        self.caret_pane()?.typing.as_ref()?.composition.as_ref()
    }

    fn mark(&mut self) -> Result<&mut Option<Preedit>, Error> {
        let binding = self
            .source
            .as_mut()
            .and_then(|pane| pane.typing.as_mut())
            .ok_or(Error::Hidden)?;
        Ok(&mut binding.composition)
    }

    pub fn begin_composition(&mut self) -> Result<(), Error> {
        if !self.accepts_composition() {
            return Err(Error::Inactive);
        }
        *self.mark()? = Some(Preedit::default());
        Ok(())
    }

    pub fn cancel_composition(&mut self) {
        if let Ok(mark) = self.mark() {
            *mark = None;
        }
    }

    /// An empty preedit immediately before a commit erases only the ink.
    pub fn update_composition(
        &mut self,
        value: &str,
        cursor: Option<(usize, usize)>,
    ) -> Result<(), Error> {
        let mark = self.mark()?;
        if mark.take().is_none() {
            return Err(Error::Stale);
        }
        if value.len() > BATCH {
            return Err(Error::SourceLimit);
        }
        if value.chars().any(char::is_control)
            || cursor.is_some_and(|(a, b)| !value.is_char_boundary(a) || !value.is_char_boundary(b))
        {
            return Err(Error::InvalidSelection);
        }
        *mark = Some(Preedit {
            text: value.to_owned(),
            cursor,
        });
        Ok(())
    }

    /// Consume once, including on failure. Bind the final replacement now,
    /// before it can wait for the worker. It must never join a typing run.
    pub fn commit_composition(
        &mut self,
        value: &str,
        metrics: &mut impl SourceMetrics,
    ) -> Result<TypingRequest, Error> {
        if self.mark()?.take().is_none() {
            return Err(Error::Stale);
        }
        if value.len() > BATCH {
            return Err(Error::SourceLimit);
        }
        validate(value)?;
        let mut request =
            self.typing_request(&Typing::Insert(value.to_owned()), Duration::ZERO, metrics)?;
        request.keys.run = None;
        Ok(request)
    }

    pub fn is_typing_view(&self) -> bool {
        self.caret_pane().is_some_and(|p| p.typing.is_some())
    }

    pub fn typing_status(&mut self, status: TypingStatus) {
        if let Some(binding) = self.source.as_mut().and_then(|p| p.typing.as_mut()) {
            binding.status = status;
            self.refresh();
        }
    }

    pub fn typing_request(
        &self,
        input: &Typing,
        time: impl Into<KeyTime>,
        metrics: &mut impl SourceMetrics,
    ) -> Result<TypingRequest, Error> {
        if !self.active || self.suspended {
            return Err(Error::Inactive);
        }
        if !self.frame.display.ready() {
            return Err(Error::Unpresented);
        }
        if !matches!(self.frame.focus, Some(Target::SourceLine(_))) {
            return Err(Error::Hidden);
        }
        let pane = self.caret_pane().ok_or(Error::Hidden)?;
        let binding = pane.typing.as_ref().ok_or(Error::Hidden)?;
        let mut time = time.into();
        time.boundary |= binding.navigated;
        let before = (pane.position.anchor, pane.position.cursor);
        let mut request = TypingRequest {
            keys: Keys {
                run: None,
                time,
                before,
                after: before,
            },
            history: None,
            update: None,
            id: binding.id,
            revision: binding.revision,
            generation: binding.generation.clone(),
            command: binding.command.clone(),
            range: pane.position.selection(),
            text: String::new(),
            anchor: pane.position.anchor,
            cursor: pane.position.cursor,
            top: pane.position.top_byte,
        };
        match input {
            Typing::Undo => request.history = Some(crate::Direction::Backward),
            Typing::Redo => request.history = Some(crate::Direction::Forward),
            _ => {}
        }
        if request.history.is_some() {
            return Ok(request);
        }
        pane.plan(input, metrics, &mut request)?;
        request.keys.after = (request.anchor, request.cursor);
        if pane.index.text().len() - request.range.len() + request.text.len() > MAX_BYTES {
            return Err(Error::SourceLimit);
        }
        request.top = request.top.min(request.range.start);
        request.update = Some(pane.index.update(request.range.clone()));
        Ok(request)
    }
}

impl SourcePane {
    fn plan(
        &self,
        input: &Typing,
        metrics: &mut impl SourceMetrics,
        r: &mut TypingRequest,
    ) -> Result<(), Error> {
        let text = self.index.text();
        let mark = self.selected();
        let line = self.row(mark.row);
        let pos = mark.at - line.start;
        match input {
            Typing::Insert(s) => {
                validate(s)?;
                r.text = s.clone();
                if r.range.is_empty() {
                    r.keys.run = Some(Run::Insert);
                }
            }
            Typing::Move(..) | Typing::Undo | Typing::Redo => return Err(Error::InvalidSelection),
            Typing::Newline => {
                let ending = if line.next > line.end {
                    &text[line.end..line.next]
                } else if mark.row > 0 {
                    let prev = self.row(mark.row - 1);
                    &text[prev.end..prev.next]
                } else {
                    "\n"
                };
                if (ending == "\n" && text[..r.range.start].ends_with('\r'))
                    || (ending == "\r" && text[r.range.end..].starts_with('\n'))
                {
                    r.text.push_str("\r\n");
                } else {
                    r.text.push_str(ending);
                }
            }
            Typing::Tab if r.range.is_empty() => r.text.push('\t'),
            Typing::Outdent | Typing::Tab => return self.indent(r, matches!(input, Typing::Tab)),
            Typing::Delete { forward, word } if r.range.is_empty() => {
                let other = if *forward && mark.at == line.end {
                    line.next
                } else if !forward && pos == 0 {
                    if mark.row == 0 {
                        0
                    } else {
                        self.row(mark.row - 1).end
                    }
                } else {
                    if line.text.is_none() {
                        return Err(Error::SourceLimit);
                    }
                    let step = metrics.step(line, pos, *forward, *word).byte;
                    if step > line.end - line.start
                        || (*forward && step < pos)
                        || (!forward && step > pos)
                    {
                        return Err(Error::InvalidSelection);
                    }
                    line.start + step
                };
                r.range = mark.at.min(other)..mark.at.max(other);
                if !forward && !word && pos != 0 {
                    r.keys.run = Some(Run::Backspace);
                }
            }
            Typing::Delete { .. } => {}
        }
        let first = self.row(self.index.locate(r.range.start).row);
        let last = self.row(self.index.locate(r.range.end).row);
        if r.range.len() > 64 * 1024 || first.text.is_none() || last.text.is_none() {
            return Err(Error::SourceLimit);
        }
        let before = text
            .get(first.start..r.range.start)
            .ok_or(Error::InvalidSelection)?;
        let after = text
            .get(r.range.end..last.end)
            .ok_or(Error::InvalidSelection)?;
        r.cursor = r.range.start + r.text.len();
        if !matches!(input, Typing::Newline) {
            if before.len() + r.text.len() + after.len() > MAX_LINE_BYTES {
                return Err(Error::SourceLimit);
            }
            // Inserting before an accent or removing a separator can join
            // previously distinct clusters. Recompute the new trailing edge.
            let byte = r.cursor - first.start;
            if byte > 0 && !after.is_empty() {
                let joined = [before, &r.text, after].concat();
                let row = SourceRow {
                    start: 0,
                    end: joined.len(),
                    next: joined.len(),
                    text: Some(&joined),
                };
                let edge = metrics.step(row, byte - 1, true, false).byte;
                if edge < byte || !joined.is_char_boundary(edge) {
                    return Err(Error::InvalidSelection);
                }
                r.cursor = first.start + edge;
            }
        }
        if r.text.is_empty()
            && text[..r.range.start].ends_with('\r')
            && text[r.range.end..].starts_with('\n')
        {
            r.cursor += 1;
        }
        r.anchor = r.cursor;
        Ok(())
    }

    // Shift a bounded block as a single reversible replacement, preserving
    // line endings, selection direction and an excluded final line.
    fn indent(&self, r: &mut TypingRequest, increase: bool) -> Result<(), Error> {
        let first = self.index.locate(r.range.start).row;
        let end = self.index.locate(r.range.end);
        let last = if !r.range.is_empty() && end.start == end.at {
            end.row - 1
        } else {
            end.row
        };
        let start = self.index.start(first);
        let finish = self.row(last).next;
        if last - first >= 256 || finish - start > 64 * 1024 {
            return Err(Error::SourceLimit);
        }
        for n in first..=last {
            let row = self.row(n);
            let body = row.text.ok_or(Error::SourceLimit)?;
            let skip = if increase {
                if body.len() == MAX_LINE_BYTES {
                    return Err(Error::SourceLimit);
                }
                r.text.push('\t');
                0
            } else if body.starts_with('\t') {
                1
            } else {
                body.bytes().take(4).take_while(|&b| b == b' ').count()
            };
            for (old, new) in [
                (self.position.anchor, &mut r.anchor),
                (self.position.cursor, &mut r.cursor),
            ] {
                if old >= row.start && (old < row.next || n == last) {
                    *new = start + r.text.len() + (old - row.start).saturating_sub(skip);
                }
            }
            r.text
                .push_str(&self.index.text()[row.start + skip..row.next]);
        }
        r.range = start..finish;
        Ok(())
    }
}
