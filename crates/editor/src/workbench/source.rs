//! Explicit read-only display of an immutable revision. All model coordinates
//! are UTF-8 byte offsets. A display column can never authorize an edit.
pub(super) mod caret;
mod draw;
mod index;
#[cfg(feature = "local-files")]
pub(crate) mod typing;
mod versions;
pub(super) use index::Contents;
pub(super) use versions::Comparison;
pub use versions::FileControl;
pub(crate) use versions::{CopyDestination, CopyPlan, FileViewInput};

use super::{Error, Key, PaneLayout, Rect, TabStrip, Target, Workbench};
use crate::Snapshot;
use index::Index;
use std::ops::Range;

pub(super) const MAX_BYTES: usize = 16 * 1024 * 1024;
const CODE_X: u32 = 108;
const CELL: u32 = 10;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SourcePosition {
    pub anchor: usize,
    pub cursor: usize,
    pub top_byte: usize,
    pub horizontal_columns: u32,
}

impl SourcePosition {
    pub fn selection(self) -> Range<usize> {
        self.anchor.min(self.cursor)..self.anchor.max(self.cursor)
    }
}

/// Conflict tab numbers are one-based, including a failed background close.
/// No disk contents, raw errors or absolute paths enter the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceNotice {
    SearchCancelled,
    SearchFailed,
    StaleResult,
    TabLimit,
    WorkspaceHit(usize),
    OpenFailed,
    Found { wrapped: bool },
    NotFound,
    MatchUnavailable,
    Conflict { tab: usize, missing: bool },
    Saved,
    Stale,
    NavigationFailed,
    Copied,
    DestinationTaken,
    CopyFailed,
    ComparisonFailed,
    Failed,
}

/// Snapshot captured alongside the strip on the session worker.
pub struct SourceInput {
    pub(crate) center: Option<super::recovery::Center>,
    pub(crate) extra: Option<FileViewInput>,
    pub(crate) reveal: bool,
    pub(crate) strip: TabStrip,
    pub(crate) file: Option<(Snapshot, SourcePosition)>,
    pub(crate) notice: Option<SourceNotice>,
}

pub struct SourcePage {
    #[cfg(feature = "local-files")]
    listing: Option<Box<super::palette::Palette>>,
    center: Option<super::recovery::Center>,
    reveal: bool,
    strip: TabStrip,
    pane: Option<SourcePane>,
}

impl SourceInput {
    /// Multi-tab demonstration with optional simulated feedback.
    pub fn example(
        files: &[(&str, bool)],
        active: usize,
        snapshot: Snapshot,
        selection: Range<usize>,
        notice: Option<SourceNotice>,
    ) -> Result<Self, Error> {
        let strip = TabStrip::preview(files, active)?;
        let position = SourcePosition {
            anchor: selection.start,
            cursor: selection.end,
            top_byte: selection.start,
            horizontal_columns: 0,
        };
        Ok(Self {
            center: None,
            reveal: true,
            extra: None,
            strip,
            file: Some((snapshot, position)),
            notice,
        })
    }

    /// Synthetic, unbound preview. It cannot issue a session operation.
    pub fn preview(name: &str, snapshot: Snapshot, selection: Range<usize>, dirty: bool) -> Self {
        Self::example(&[(name, dirty)], 0, snapshot, selection, None).expect("one preview tab")
    }

    /// Run off the UI and session threads. Only this step walks the snapshot.
    pub fn prepare(self) -> Result<SourcePage, Error> {
        self.prepare_with(Index::new)
    }

    fn prepare_with(mut self, index: impl FnOnce(Snapshot) -> Index) -> Result<SourcePage, Error> {
        if let Some(center) = &mut self.center {
            center.prepare_comparison()?;
        }
        let pane = if let Some((snapshot, position)) = self.file {
            let text = snapshot.text();
            if text.len() > MAX_BYTES {
                return Err(Error::SourceLimit);
            }
            if ![position.anchor, position.cursor, position.top_byte]
                .iter()
                .all(|&i| text.is_char_boundary(i))
            {
                return Err(Error::InvalidSelection);
            }
            let (path, dirty) = self.strip.active_file().ok_or(Error::InvalidTabs)?;
            let document = snapshot.id();
            let revision = snapshot.revision();
            let index = index(snapshot);
            let first = index.locate(position.top_byte).row;
            Some(SourcePane {
                document,
                revision,
                active: self.strip.active().ok_or(Error::InvalidTabs)?,
                extra: self.extra.map(|v| v.prepare(&self.strip)).transpose()?,
                wheel_units: 0,
                caret: None,
                file_controls: true,
                #[cfg(feature = "local-files")]
                typing: None,
                path: path.to_owned(),
                dirty,
                index,
                position,
                first,
                notice: self.notice,
            })
        } else {
            None
        };
        Ok(SourcePage {
            #[cfg(feature = "local-files")]
            listing: self
                .strip
                .binding
                .as_ref()
                .and_then(|b| b.listing.as_deref())
                .and_then(super::palette::Palette::listing)
                .map(Box::new),
            center: self.center,
            reveal: self.reveal,
            strip: self.strip,
            pane,
        })
    }
}

#[cfg(feature = "local-files")]
impl SourcePage {
    /// Close the delivery race between preparing results and presenting them.
    pub fn cancel_search(&mut self) {
        self.listing = None;
        if let Some(binding) = &mut self.strip.binding {
            binding.listing = None;
            binding.edits.retain(|e| {
                !matches!(
                    e.action(),
                    crate::workspace::controls::Action::NextResult
                        | crate::workspace::controls::Action::PreviousResult
                )
            });
        }
        if let Some(pane) = &mut self.pane {
            pane.notice = Some(SourceNotice::SearchCancelled);
        }
    }
}

pub(super) fn wheel_rows(pending: &mut i32, inside: bool, units: i32) -> i32 {
    if !inside {
        *pending = 0;
        return 0;
    }
    let total = i64::from(*pending) + i64::from(units);
    *pending = (total % 120) as i32;
    (total / 120) as i32
}

impl Workbench<'_> {
    pub(super) fn reset_wheel(&mut self) {
        if let Some(center) = &mut self.center {
            center.wheel_units = 0;
        }
        if let Some(source) = &mut self.source {
            source.wheel_units = 0;
        }
    }
    pub fn from_source(page: SourcePage, width: u32, height: u32) -> Result<Self, Error> {
        let mut ui = Self::open(None, 0, width, height)?;
        ui.set_source(page);
        Ok(ui)
    }

    /// Publish serialized worker replies in order. Retire the old diagram,
    /// prompt, gestures and pending paint before accepting source input.
    pub fn set_source(&mut self, page: SourcePage) {
        #[cfg(feature = "local-files")]
        if matches!(self.board, Some(super::board::Screen::Diagram(_))) {
            self.board = None;
        }
        self.agent = None;
        self.agent_choice = None;
        self.facts = None;
        #[cfg(feature = "local-files")]
        {
            self.binding = None;
        }
        self.detail = None;
        self.links.clear();
        self.set_tabs(page.strip);
        self.center = page.center;
        self.source = page.pane;
        #[cfg(feature = "local-files")]
        if self.active && !self.suspended && self.source.as_ref().is_some_and(|s| s.editor()) {
            self.palette = page.listing.map(|mut p| {
                p.reveal_selected(self.frame.size());
                *p
            });
        }
        if let Some(source) = &mut self.source {
            let size = self.frame.size();
            let selection = source.position.selection();
            let at = source.index.locate(selection.start);
            if page.reveal {
                source.first = at.row.saturating_sub(3);
                source.reveal(size);
            } else if source.caret.is_some() {
                source.reveal(size);
            } else {
                source.fit(size);
            }
        }
        self.refresh();
    }

    pub fn source_position(&self) -> Option<SourcePosition> {
        Some(self.source.as_ref()?.position)
    }

    /// A display hint only. Never use this shortened label for file access.
    pub fn source_name(&self) -> Option<&str> {
        Some(&self.source.as_ref()?.path)
    }

    /// A host exit cancels other prompts. Never interpret a highlighted
    /// choice as approval. The session must still confirm the last close.
    #[cfg(feature = "local-files")]
    pub fn request_editor_close(&mut self) -> Result<(), Error> {
        let pending = self.capture(super::Input::Key(Key::CloseTab))?;
        let pane = self.source.as_mut().ok_or(Error::InvalidTabs)?;
        if !pane.file_controls || pane.typing.is_none() {
            return Err(Error::InvalidTabs);
        }
        pane.extra = None;
        self.center = None;
        self.palette = None;
        self.tabs.dismiss();
        self.dispatch(pending).map(|_| ())
    }

    /// Zero-based physical lines. A trailing terminator adds an empty line.
    pub fn source_lines(&self) -> Option<Range<usize>> {
        Some(self.source.as_ref()?.viewport(self.frame.size()).visible())
    }

    pub fn source_notice(&self) -> Option<SourceNotice> {
        self.source.as_ref()?.notice
    }

    /// Identity of the displayed snapshot, also while a modal covers the pane.
    /// This describes the view and cannot authorize a change.
    pub fn source_identity(&self) -> Option<(crate::DocumentId, u64)> {
        let pane = self.source.as_ref()?;
        Some((pane.document, pane.revision))
    }
}

pub(super) struct SourcePane {
    document: crate::DocumentId,
    revision: u64,
    #[cfg(feature = "local-files")]
    typing: Option<typing::Binding>,
    caret: Option<caret::State>,
    file_controls: bool,
    pub(super) active: usize,
    extra: Option<versions::FileView>,
    wheel_units: i32,
    path: String,
    pub(super) dirty: bool,
    index: Index,
    position: SourcePosition,
    first: usize,
    notice: Option<SourceNotice>,
}

impl SourcePane {
    pub(super) fn searching(&self) -> bool {
        #[cfg(feature = "local-files")]
        if let Some(binding) = &self.typing {
            return binding.searching();
        }
        false
    }

    pub(super) fn saving(&self) -> bool {
        #[cfg(feature = "local-files")]
        if let Some(binding) = &self.typing {
            return binding.saving();
        }
        false
    }

    pub(super) fn editor(&self) -> bool {
        self.file_controls
            && self.input_label().is_some()
            && self.extra.is_none()
            && !self.saving()
            && !self.typing_blocked()
    }

    fn typing_blocked(&self) -> bool {
        #[cfg(feature = "local-files")]
        if let Some(binding) = &self.typing {
            return binding.blocked();
        }
        false
    }

    fn input_label(&self) -> Option<&'static str> {
        #[cfg(feature = "local-files")]
        if let Some(binding) = &self.typing {
            return Some(binding.label(self.dirty));
        }
        None
    }

    pub(super) fn viewport(&self, (w, h): (u32, u32)) -> PaneLayout {
        let y = if self.notice.is_some() { 158 } else { 108 };
        let mut pane = PaneLayout::new(Rect::new(0, y, w, h - y - 36), y + 6, 26, 0);
        pane.fit(self.index.rows, self.first);
        pane
    }

    fn columns(w: u32) -> usize {
        ((w - CODE_X - 26) / CELL) as usize
    }

    fn max_left(&self, w: u32) -> u32 {
        (self.index.widest + 1).saturating_sub(Self::columns(w)) as u32
    }

    pub(super) fn fit(&mut self, size: (u32, u32)) {
        self.first = self.viewport(size).visible().start;
        self.position.top_byte = self.index.start(self.first);
        self.position.horizontal_columns =
            self.position.horizontal_columns.min(self.max_left(size.0));
    }

    fn selected(&self) -> index::Mark {
        self.index.locate(if self.caret.is_some() {
            self.position.cursor
        } else {
            self.position.selection().start
        })
    }

    pub(super) fn focus(&self) -> Target {
        if let Some(view) = &self.extra {
            return Target::File(view.focus());
        }
        Target::SourceLine(self.selected().start)
    }

    fn reveal(&mut self, size: (u32, u32)) {
        let at = self.selected();
        let mut pane = self.viewport(size);
        pane.reveal(at.row);
        self.first = pane.visible().start;
        if self.caret.is_some() {
            self.position.top_byte = self.index.start(self.first);
            return;
        }
        let left = self.position.horizontal_columns as usize;
        let width = Self::columns(size.0);
        if !(left..left + width).contains(&at.column) {
            self.position.horizontal_columns = at.column.saturating_sub(width / 3) as u32;
        }
        self.fit(size);
    }

    pub(super) fn scroll(&mut self, size: (u32, u32), x: u32, y: u32, rows: i32) {
        if let Some(view) = &mut self.extra {
            return view.scroll(size, x, y, rows);
        }
        let mut pane = self.viewport(size);
        if pane.bounds().contains(x, y) {
            pane.scroll(rows);
            self.first = pane.visible().start;
            self.fit(size);
        }
    }

    pub(super) fn wheel(&mut self, size: (u32, u32), x: u32, y: u32, units: i32) -> bool {
        let inside = self.extra.as_ref().map_or_else(
            || self.viewport(size).bounds().contains(x, y),
            |view| view.contains(size, x, y),
        );
        let rows = wheel_rows(&mut self.wheel_units, inside, units);
        if rows == 0 {
            return false;
        }
        self.scroll(size, x, y, rows);
        true
    }

    pub(super) fn go_to(&mut self, at: usize, size: (u32, u32)) {
        self.position.anchor = at;
        self.position.cursor = at;
        self.position.horizontal_columns = 0;
        self.reveal(size);
    }

    /// Arrow and page movement preview a location. Only Enter requests
    /// navigation. If the location is hidden, reveal it first.
    pub(super) fn key(&mut self, key: Key, size: (u32, u32)) -> bool {
        if self.caret.is_some() {
            if key == Key::Escape {
                self.notice = None;
                self.fit(size);
            } else if matches!(key, Key::NextResult | Key::PreviousResult)
                && self.editor()
                && self.notice.is_none()
            {
                // Enabled result keys have already gone to the worker.
                // Explain an expired search without reusing its positions.
                self.notice = Some(SourceNotice::SearchFailed);
                self.reveal(size);
            }
            return false;
        }
        let at = self.selected();
        let pane = self.viewport(size);
        let last = self.index.rows - 1;
        let left = self.position.horizontal_columns;
        let row = match key {
            Key::Home => 0,
            Key::End => last,
            Key::Up => at.row.saturating_sub(1),
            Key::Down => (at.row + 1).min(last),
            Key::PageDown | Key::PageUp => {
                pane.page(Some(at.row), key == Key::PageDown).unwrap_or(0)
            }
            Key::Left | Key::Right => {
                self.position.horizontal_columns = if key == Key::Left {
                    left.saturating_sub(8)
                } else {
                    left.saturating_add(8).min(self.max_left(size.0))
                };
                return false;
            }
            Key::Enter => {
                let columns = left as usize..left as usize + Self::columns(size.0);
                if pane.visible().contains(&at.row) && columns.contains(&at.column) {
                    return true;
                }
                self.reveal(size);
                return false;
            }
            Key::Escape => {
                self.notice = None;
                self.fit(size);
                return false;
            }
            _ => return false,
        };
        self.go_to(self.index.start(row), size);
        false
    }
}
