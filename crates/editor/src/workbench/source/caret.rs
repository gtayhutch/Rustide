//! The document owns byte offsets. A presenter supplies positions on one shaped
//! line at a time. No editing authority or window dependencies enter this layer.
use super::{CODE_X, Error, Rect, SourceInput, SourcePage, SourcePane, Target, Workbench};
use std::ops::Range;

pub const MAX_LINE_BYTES: usize = 1024;

/// Absolute byte offsets. The gap from end to next is a single line break.
#[derive(Clone, Copy)]
pub struct SourceRow<'a> {
    pub start: usize,
    pub end: usize,
    pub next: usize,
    /// An over-limit line is displayed as a single, noneditable summary.
    pub text: Option<&'a str>,
}

/// Row-relative byte offset. At a bidi boundary the preceding glyph's
/// trailing edge can differ from the next glyph's leading edge.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaretStop {
    pub byte: usize,
    pub trailing: bool,
}

pub trait SourceMetrics {
    fn x(&mut self, row: SourceRow<'_>, stop: CaretStop) -> f32;
    fn nearest(&mut self, row: SourceRow<'_>, x: f32) -> CaretStop;
    fn step(&mut self, row: SourceRow<'_>, byte: usize, forward: bool, word: bool) -> CaretStop;
    fn word(&mut self, row: SourceRow<'_>, x: f32) -> Range<usize>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointAction {
    Place,
    Extend,
    Word,
    Line,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CaretCommand {
    Left,
    Right,
    WordLeft,
    WordRight,
    Home,
    End,
    DocumentStart,
    DocumentEnd,
    Up,
    Down,
    PageUp,
    PageDown,
    Point {
        row: usize,
        x: f32,
        action: PointAction,
    },
}

#[derive(Default)]
pub(super) struct State {
    trailing: bool,
    desired_x: Option<f32>,
}

impl SourceInput {
    /// Unbound, read-only sample. A caret preview cannot issue a workspace operation.
    pub fn caret_example(
        files: &[(&str, bool)],
        active: usize,
        snapshot: crate::Snapshot,
    ) -> Result<SourcePage, Error> {
        let mut page = Self::example(files, active, snapshot, 0..0, None)?.prepare()?;
        let pane = page.pane.as_mut().ok_or(Error::InvalidTabs)?;
        pane.caret = Some(State::default());
        pane.file_controls = false;
        Ok(page)
    }
}

impl SourceRow<'_> {
    fn checked(self, stop: CaretStop) -> Result<(usize, CaretStop), Error> {
        let len = self.end - self.start;
        if stop.byte > len || (self.text.is_none() && stop.byte != 0 && stop.byte != len) {
            return Err(Error::InvalidSelection);
        }
        Ok((self.start, stop))
    }
}

impl SourcePane {
    pub(super) fn row(&self, row: usize) -> SourceRow<'_> {
        let text = self.index.text();
        let start = self.index.start(row);
        let next = if row + 1 < self.index.rows {
            self.index.start(row + 1)
        } else {
            text.len()
        };
        let raw = &text[start..next];
        let body = raw
            .strip_suffix("\r\n")
            .or_else(|| raw.strip_suffix(['\n', '\r']))
            .unwrap_or(raw);
        SourceRow {
            start,
            end: start + body.len(),
            next,
            text: (body.len() <= MAX_LINE_BYTES).then_some(body),
        }
    }

    fn navigate(
        &mut self,
        cmd: CaretCommand,
        extend: bool,
        metrics: &mut impl SourceMetrics,
        size: (u32, u32),
    ) -> Result<(), Error> {
        use CaretCommand::*;
        let state = self.caret.as_ref().ok_or(Error::Hidden)?;
        let at = self.selected();
        let line = self.row(at.row);
        let byte = at.at - line.start;
        let last = self.index.rows - 1;
        let pane = self.viewport(size);
        let mut anchor = extend.then_some(self.position.anchor);
        let mut desired_x = None;
        let (dest, stop) = match cmd {
            Point { row, x, action } => {
                if !pane.visible().contains(&row) || !x.is_finite() {
                    return Err(Error::Hidden);
                }
                let target = self.row(row);
                match action {
                    PointAction::Line => {
                        anchor = Some(target.start);
                        (target.next, CaretStop::default())
                    }
                    PointAction::Word => {
                        let span = metrics.word(target, x);
                        if span.start > span.end || span.end > target.end - target.start {
                            return Err(Error::InvalidSelection);
                        }
                        anchor = Some(target.start + span.start);
                        (
                            target.start,
                            CaretStop {
                                byte: span.end,
                                trailing: true,
                            },
                        )
                    }
                    PointAction::Place | PointAction::Extend => {
                        anchor = (action == PointAction::Extend).then_some(self.position.anchor);
                        target.checked(metrics.nearest(target, x))?
                    }
                }
            }
            Up | Down | PageUp | PageDown => {
                let x = state.desired_x.unwrap_or_else(|| {
                    metrics.x(
                        line,
                        CaretStop {
                            byte,
                            trailing: state.trailing,
                        },
                    )
                });
                if !x.is_finite() {
                    return Err(Error::InvalidSelection);
                }
                desired_x = Some(x);
                let n = if matches!(cmd, PageUp | PageDown) {
                    pane.capacity()
                } else {
                    1
                };
                let row = if matches!(cmd, Up | PageUp) {
                    at.row.saturating_sub(n)
                } else {
                    (at.row + n).min(last)
                };
                let target = self.row(row);
                target.checked(metrics.nearest(target, x))?
            }
            Home | DocumentStart => (
                if cmd == Home { line.start } else { 0 },
                CaretStop::default(),
            ),
            End | DocumentEnd => (
                if cmd == End {
                    line.end
                } else {
                    self.index.text().len()
                },
                CaretStop {
                    byte: 0,
                    trailing: true,
                },
            ),
            Left | Right | WordLeft | WordRight => {
                let forward = matches!(cmd, Right | WordRight);
                let word = matches!(cmd, WordLeft | WordRight);
                let selection = self.position.selection();
                if !extend && !word && !selection.is_empty() {
                    (
                        if forward {
                            selection.end
                        } else {
                            selection.start
                        },
                        CaretStop {
                            byte: 0,
                            trailing: forward,
                        },
                    )
                } else if forward && at.at == line.end {
                    (line.next, CaretStop::default())
                } else if !forward && byte == 0 {
                    let prev = if at.row == 0 {
                        0
                    } else {
                        self.row(at.row - 1).end
                    };
                    (
                        prev,
                        CaretStop {
                            byte: 0,
                            trailing: true,
                        },
                    )
                } else {
                    line.checked(metrics.step(line, byte, forward, word))?
                }
            }
        };
        let cursor = dest.checked_add(stop.byte).ok_or(Error::InvalidSelection)?;
        let anchor = anchor.unwrap_or(cursor);
        self.select(
            anchor,
            cursor,
            State {
                trailing: stop.trailing,
                desired_x,
            },
        )?;
        // Move the viewport with the caret, even on the first page key.
        // Reveal below still handles an off-screen caret and file edges.
        if matches!(cmd, PageUp | PageDown) && pane.visible().contains(&at.row) {
            let offset = at.row - pane.visible().start;
            self.first = self.selected().row.saturating_sub(offset);
        }
        self.reveal(size);
        Ok(())
    }

    fn select(&mut self, anchor: usize, cursor: usize, caret: State) -> Result<(), Error> {
        let text = self.index.text();
        for n in [anchor, cursor] {
            if !text.is_char_boundary(n)
                || (n > 0
                    && text.as_bytes().get(n) == Some(&b'\n')
                    && text.as_bytes()[n - 1] == b'\r')
            {
                return Err(Error::InvalidSelection);
            }
        }
        #[cfg(feature = "local-files")]
        if let Some(binding) = &mut self.typing {
            binding.composition = None;
            binding.navigated = true;
        }
        self.position.anchor = anchor;
        self.position.cursor = cursor;
        self.caret = Some(caret);
        Ok(())
    }
}

impl Workbench<'_> {
    pub fn source_document(&self) -> Option<crate::DocumentId> {
        Some(self.caret_pane()?.document)
    }

    /// Keep the text window common to the presenter and selection validation.
    pub fn source_window(&self) -> Option<Range<usize>> {
        let pane = self.caret_pane()?;
        let rows = pane.viewport(self.frame.size()).visible();
        Some(rows.start.saturating_sub(1)..(rows.end + 1).min(pane.index.rows))
    }

    fn selection_pane(&self) -> Result<&SourcePane, Error> {
        if self.drag.is_some() {
            return Err(Error::Dragging);
        }
        if !self.frame.source_focused() {
            return Err(Error::Hidden);
        }
        #[cfg(feature = "local-files")]
        if self.composition().is_some() {
            return Err(Error::Hidden);
        }
        self.caret_pane().ok_or(Error::Hidden)
    }

    /// Capture a directed selection, never a replacement or a change of focus.
    pub fn capture_source_selection(
        &self,
        anchor: usize,
        cursor: usize,
        metrics: &mut impl SourceMetrics,
    ) -> Result<super::super::Pending, Error> {
        let stamp = self.frame.stamp()?;
        let pane = self.selection_pane()?;
        let window = self.source_window().ok_or(Error::Hidden)?;
        for byte in [anchor, cursor] {
            if !pane.index.text().is_char_boundary(byte) {
                return Err(Error::InvalidSelection);
            }
            let line = pane.index.locate(byte).row;
            if !window.contains(&line) {
                return Err(Error::Hidden);
            }
            let row = pane.row(line);
            if row.text.is_none() || byte > row.end {
                return Err(Error::InvalidSelection);
            }
            let offset = byte - row.start;
            if offset > 0 {
                let prev = metrics.step(row, offset, false, false).byte;
                if prev >= offset || metrics.step(row, prev, true, false).byte != offset {
                    return Err(Error::InvalidSelection);
                }
            }
        }
        Ok(super::super::Pending {
            epoch: stamp.0,
            event: super::super::Event::Selection { anchor, cursor },
        })
    }

    pub(in crate::workbench) fn apply_source_selection(
        &mut self,
        anchor: usize,
        cursor: usize,
    ) -> Result<(), Error> {
        self.frame.stamp()?;
        self.selection_pane()?;
        let pane = self.source.as_mut().ok_or(Error::Hidden)?;
        pane.select(anchor, cursor, State::default())?;
        pane.reveal(self.frame.size());
        self.pressed = None;
        self.reset_wheel();
        self.refresh();
        Ok(())
    }

    pub(super) fn caret_pane(&self) -> Option<&SourcePane> {
        #[cfg(feature = "local-files")]
        if self.board.is_some() {
            return None;
        }
        let pane = self.source.as_ref()?;
        (pane.caret.is_some()
            && pane.extra.is_none()
            && self.center.is_none()
            && self.palette.is_none()
            && self.agent.is_none()
            && !self.tabs.has_prompt())
        .then_some(pane)
    }

    pub fn source_row(&self, row: usize) -> Option<SourceRow<'_>> {
        let pane = self.caret_pane()?;
        (row < pane.index.rows).then(|| pane.row(row))
    }

    pub fn source_caret(&self) -> Option<(usize, CaretStop)> {
        let pane = self.caret_pane()?;
        let at = pane.selected();
        Some((
            at.row,
            CaretStop {
                byte: at.at - at.start,
                trailing: pane.caret.as_ref()?.trailing,
            },
        ))
    }

    pub fn source_bounds(&self, row: usize) -> Option<Rect> {
        let pane = self.caret_pane()?.viewport(self.frame.size());
        let visible = pane.visible();
        visible.contains(&row).then(|| {
            Rect::new(
                CODE_X,
                pane.row_y(row - visible.start, false),
                self.frame.size().0 - CODE_X - 26,
                pane.row_height(),
            )
        })
    }

    /// Resolve against the current frame synchronously, before handling the next event.
    pub fn navigate_source(
        &mut self,
        cmd: CaretCommand,
        extend: bool,
        metrics: &mut impl SourceMetrics,
    ) -> Result<(), Error> {
        if !self.active || self.suspended {
            return Err(Error::Inactive);
        }
        if !self.frame.display.ready() {
            return Err(Error::Unpresented);
        }
        if self.caret_pane().is_none() || !matches!(self.frame.focus, Some(Target::SourceLine(_))) {
            return Err(Error::Hidden);
        }
        self.source.as_mut().ok_or(Error::Hidden)?.navigate(
            cmd,
            extend,
            metrics,
            self.frame.size(),
        )?;
        self.pressed = None;
        self.refresh();
        Ok(())
    }
}
