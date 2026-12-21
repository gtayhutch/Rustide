//! Fixed-height rows shared by workbench panes. Indices are local to the
//! pane's data, independent of document coordinates and pointer positions.
use super::Rect;
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    Services,
    Dependencies,
}

#[derive(Debug, Clone, Copy)]
pub struct PaneLayout {
    bounds: Rect,
    top: u32,
    pitch: u32,
    height: u32,
    capacity: usize,
    total: usize,
    first: usize,
}

impl PaneLayout {
    // The pane includes its heading. Only whole rows below any pinned
    // controls participate in scrolling, paging and scrollbar geometry.
    pub(super) fn new(bounds: Rect, top: u32, height: u32, gap: u32) -> Self {
        let pitch = height + gap;
        let bottom = bounds.y + bounds.height - 8;
        debug_assert!(height > 0 && top >= bounds.y && top + height <= bottom);
        let capacity = ((bottom - top + gap) / pitch) as usize;
        Self {
            bounds,
            top,
            pitch,
            height,
            capacity,
            total: 0,
            first: 0,
        }
    }

    pub fn bounds(&self) -> Rect {
        self.bounds
    }

    pub fn total(&self) -> usize {
        self.total
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Half-open data indices. The last page stays full when possible.
    pub fn visible(&self) -> Range<usize> {
        self.first..self.first + self.capacity.min(self.total)
    }

    pub(super) fn fit(&mut self, total: usize, first: usize) {
        self.total = total;
        self.first = first.min(total.saturating_sub(self.capacity));
    }

    pub(super) fn scroll(&mut self, rows: i32) {
        self.fit(self.total, self.first.saturating_add_signed(rows as isize));
    }

    pub(super) fn reveal(&mut self, at: usize) {
        debug_assert!(at < self.total);
        self.first = self.first.clamp((at + 1).saturating_sub(self.capacity), at);
    }

    /// Move to the visible edge first. A repeated key advances by a full
    /// viewport. A pinned header is outside the row range.
    pub(super) fn page(&self, at: Option<usize>, down: bool) -> Option<usize> {
        let bottom = self.visible().end.checked_sub(1)?;
        let edge = if down { bottom } else { self.first };
        Some(if at != Some(edge) {
            edge
        } else if down {
            bottom.saturating_add(self.capacity).min(self.total - 1)
        } else {
            self.first.saturating_sub(self.capacity)
        })
    }

    pub(super) fn row_height(&self) -> u32 {
        self.height
    }

    pub(super) fn center(&self) -> u32 {
        self.top + (self.bounds.y + self.bounds.height - 8 - self.top) / 2
    }

    pub(super) fn row_y(&self, row: usize, centered: bool) -> u32 {
        let count = self.visible().len();
        debug_assert!(row < count);
        let start = if centered {
            self.center() - ((count as u32 - 1) * self.pitch + self.height) / 2
        } else {
            self.top
        };
        start + row as u32 * self.pitch
    }

    pub(super) fn thumb(&self) -> Option<Rect> {
        if self.total <= self.capacity {
            return None;
        }
        let span = self.bounds.y + self.bounds.height - 8 - self.top;
        let height = (span * self.capacity as u32 / self.total as u32).max(18);
        let offset =
            (span - height) as u64 * self.first as u64 / (self.total - self.capacity) as u64;
        Some(Rect::new(
            self.bounds.x + self.bounds.width - 7,
            self.top + offset as u32,
            4,
            height,
        ))
    }
}
