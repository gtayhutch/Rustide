//! Read-only comparison and single-use confirmation. Never derive a
//! destination from a clipped label or route a click by a new row number.
mod draw;

use super::{
    Contents, Error, Index, Key, MAX_BYTES, PaneLayout, Rect, SourceInput, SourceNotice,
    SourcePane, TabStrip, Target, Workbench,
};
use crate::Snapshot;
use crate::line_diff::Alignment;
use crate::workbench::{TabAction, frame::display_char, tabs::Tabs};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileControl {
    Compare,
    SwitchReference,
    SaveCopy,
    Back,
    Previous,
    Next,
    Cancel,
    Create,
}
use FileControl::*;

pub(crate) struct CopyPlan {
    pub tab: usize,
    pub destination: CopyDestination,
}

/// The same reviewed name and pinned parent for editor and draft copies.
pub(crate) struct CopyDestination {
    pub relative: String,
    #[cfg(feature = "local-files")]
    pub parent: Option<crate::workspace::Explorer>,
}

impl CopyDestination {
    // Review every character, even in a 480 x 320 client.
    pub(crate) fn can_display(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= 120
            && name.chars().all(|c| display_char(c) == c && c != '�')
    }
}

pub(crate) enum FileViewInput {
    Compare {
        tab: usize,
        local: Snapshot,
        disk: Option<Vec<u8>>,
        replaced: bool,
    },
    Copy(CopyPlan),
}

pub(super) enum FileView {
    Compare(Box<Comparison>),
    Copy {
        plan: CopyPlan,
        focus: FileControl,
        source: String,
    },
}

enum Origin {
    File {
        tab: usize,
        status: &'static str,
    },
    Draft {
        slot: usize,
        damaged: bool,
        alternate: Option<Box<Alternate>>,
    },
}

// The right-hand draft stays fixed. Prepare the other two indexes and
// both alignments once, so swapping references never touches storage or
// recomputes a diff on the display thread.
struct Alternate {
    first: Index,
    rows: Option<Alignment>,
    disk_title: &'static str,
    showing_disk: bool,
}

pub(in crate::workbench) struct Comparison {
    origin: Origin,
    path: String,
    first: Index,
    second: Option<Index>,
    rows: Option<Alignment>,
    pub(in crate::workbench) focus: FileControl,
    current: usize,
    top: usize,
    left: usize,
}

impl SourceInput {
    /// Synthetic display without authority to read or create files.
    pub fn comparison_preview(name: &str, local: Snapshot, disk: Option<Vec<u8>>) -> Self {
        let mut input = Self::preview(name, local.clone(), 0..0, true);
        input.extra = Some(FileViewInput::Compare {
            tab: 0,
            local,
            disk,
            replaced: false,
        });
        input
    }

    pub fn copy_preview(name: &str, local: Snapshot, relative: &str) -> Result<Self, Error> {
        if !CopyDestination::can_display(relative) {
            return Err(Error::InvalidDestination);
        }
        let mut input = Self::preview(name, local, 0..0, true);
        input.extra = Some(FileViewInput::Copy(CopyPlan {
            tab: 0,
            destination: CopyDestination {
                relative: relative.to_owned(),
                #[cfg(feature = "local-files")]
                parent: None,
            },
        }));
        Ok(input)
    }
}

impl FileViewInput {
    pub(super) fn prepare(self, strip: &TabStrip) -> Result<FileView, Error> {
        let (tab, local, disk, replaced) = match self {
            Self::Compare {
                tab,
                local,
                disk,
                replaced,
            } => (tab, local, disk, replaced),
            Self::Copy(plan) => {
                return Ok(FileView::Copy {
                    source: strip.path(plan.tab).ok_or(Error::InvalidTabs)?.to_owned(),
                    plan,
                    focus: Cancel,
                });
            }
        };
        let path = strip.path(tab).ok_or(Error::InvalidTabs)?.to_owned();
        if local.text().len() > MAX_BYTES || disk.as_ref().is_some_and(|d| d.len() > MAX_BYTES) {
            return Err(Error::SourceLimit);
        }
        let (disk, status) = match disk {
            None => (None, "File missing"),
            Some(data) => match String::from_utf8(data) {
                Ok(s) if !s.contains('\0') => (
                    Some(Index::build(Arc::new(s))),
                    if replaced { "File replaced" } else { "On disk" },
                ),
                _ => (None, "Unsupported text"),
            },
        };
        Ok(FileView::Compare(Box::new(Comparison::new(
            Origin::File { tab, status },
            path,
            Index::new(local),
            disk,
        ))))
    }
}

impl Comparison {
    pub(in crate::workbench) fn draft(
        path: String,
        slot: usize,
        damaged: bool,
        saved: Contents,
        draft: Contents,
        disk: Option<(String, bool)>,
    ) -> Result<Self, Error> {
        if saved.text().len() > MAX_BYTES || draft.text().len() > MAX_BYTES {
            return Err(Error::SourceLimit);
        }
        let draft = Index::from_contents(draft);
        let saved = Index::from_contents(saved);
        let (first, alternate) = if let Some((text, replaced)) = disk {
            if text.len() > MAX_BYTES {
                return Err(Error::SourceLimit);
            }
            let disk_title = if replaced {
                "Disk snapshot · Replaced"
            } else if text == saved.text() {
                "Disk snapshot · Saved"
            } else {
                "Disk snapshot · Changed"
            };
            let rows = Some(Alignment::new(saved.text(), draft.text()));
            (
                Index::build(Arc::new(text)),
                Some(Box::new(Alternate {
                    first: saved,
                    rows,
                    disk_title,
                    showing_disk: true,
                })),
            )
        } else {
            (saved, None)
        };
        Ok(Self::new(
            Origin::Draft {
                slot,
                damaged,
                alternate,
            },
            path,
            first,
            Some(draft),
        ))
    }

    pub(in crate::workbench) fn switch_reference(&mut self) {
        let Origin::Draft {
            alternate: Some(other),
            ..
        } = &mut self.origin
        else {
            return;
        };
        std::mem::swap(&mut self.first, &mut other.first);
        std::mem::swap(&mut self.rows, &mut other.rows);
        other.showing_disk = !other.showing_disk;
        self.focus = SwitchReference;
        self.reveal_first_change();
    }

    fn new(origin: Origin, path: String, first: Index, second: Option<Index>) -> Self {
        let rows = second
            .as_ref()
            .map(|d| Alignment::new(first.text(), d.text()));
        let mut view = Self {
            origin,
            path,
            first,
            second,
            rows,
            current: 0,
            focus: Back,
            top: 0,
            left: 0,
        };
        view.reveal_first_change();
        view
    }

    fn reveal_first_change(&mut self) {
        self.current = self
            .rows
            .as_ref()
            .and_then(|r| r.next(usize::MAX, true))
            .unwrap_or(0);
        self.top = self.current.saturating_sub(4);
        self.left = 0;
    }
}

impl Workbench<'_> {
    pub(in crate::workbench) fn cancel_copy(&mut self) -> bool {
        if let Some(source) = &mut self.source
            && matches!(source.extra.as_ref(), Some(FileView::Copy { .. }))
        {
            source.extra = None;
            return true;
        }
        false
    }
}

impl Comparison {
    fn viewport(&self, (w, h): (u32, u32)) -> PaneLayout {
        let mut pane = PaneLayout::new(Rect::new(0, 102, w, h - 138), 108, 26, 0);
        pane.fit(
            self.rows.as_ref().map_or(self.first.rows, Alignment::len),
            self.top,
        );
        pane
    }

    fn changes(&self) -> bool {
        self.rows.as_ref().is_some_and(|rows| rows.changed() != 0)
    }

    pub(in crate::workbench) fn navigate(&mut self, forward: bool, size: (u32, u32)) {
        if let Some(index) = self
            .rows
            .as_ref()
            .and_then(|r| r.next(self.current, forward))
        {
            self.current = index;
            let mut pane = self.viewport(size);
            pane.reveal(index);
            self.top = pane.visible().start;
            self.left = 0;
        }
    }

    fn pan(&mut self, key: Key, size: (u32, u32)) {
        let mut pane = self.viewport(size);
        let widest = self
            .first
            .widest
            .max(self.second.as_ref().map_or(0, |d| d.widest));
        match key {
            Key::Up => pane.scroll(-1),
            Key::Down => pane.scroll(1),
            Key::PageDown => pane.scroll(pane.capacity() as i32),
            Key::PageUp => pane.scroll(-(pane.capacity() as i32)),
            Key::Home => pane.scroll(i32::MIN),
            Key::End => pane.scroll(i32::MAX),
            Key::Left => self.left = self.left.saturating_sub(8),
            Key::Right => {
                self.left = (self.left + 8).min(widest.saturating_sub(Self::columns(size.0 / 2)))
            }
            _ => (),
        }
        self.top = pane.visible().start;
    }

    pub(in crate::workbench) fn contains(&self, size: (u32, u32), x: u32, y: u32) -> bool {
        self.viewport(size).bounds().contains(x, y)
    }

    pub(in crate::workbench) fn scroll(&mut self, size: (u32, u32), x: u32, y: u32, rows: i32) {
        let mut pane = self.viewport(size);
        if pane.bounds().contains(x, y) {
            pane.scroll(rows);
            self.top = pane.visible().start;
        }
    }

    pub(in crate::workbench) fn key(&mut self, key: Key, size: (u32, u32)) -> Option<FileControl> {
        let action = match self.origin {
            Origin::File { .. } => Some(SaveCopy),
            Origin::Draft {
                alternate: Some(_), ..
            } => Some(SwitchReference),
            _ => None,
        };
        match key {
            Key::Escape => Some(Back),
            Key::Enter => Some(self.focus),
            Key::SaveCopy if action == Some(SaveCopy) => action,
            Key::Compare if action == Some(SwitchReference) => action,
            Key::NextChange => Some(Next),
            Key::PreviousChange => Some(Previous),
            Key::Tab | Key::BackTab => {
                let order: &[_] = match (action, self.changes()) {
                    (Some(last), true) => &[Back, Previous, Next, last],
                    (Some(last), false) => &[Back, last],
                    (None, true) => &[Back, Previous, Next],
                    (None, false) => &[Back],
                };
                let n = order.len();
                let at = order.iter().position(|id| *id == self.focus).unwrap_or(0);
                self.focus = order[(at + if key == Key::Tab { 1 } else { n - 1 }) % n];
                None
            }
            _ => {
                self.pan(key, size);
                None
            }
        }
    }
}

impl FileView {
    pub(super) fn focus(&self) -> FileControl {
        match self {
            Self::Copy { focus, .. } => *focus,
            Self::Compare(c) => c.focus,
        }
    }
    pub(super) fn contains(&self, size: (u32, u32), x: u32, y: u32) -> bool {
        matches!(self,Self::Compare(c) if c.contains(size,x,y))
    }
    pub(super) fn scroll(&mut self, size: (u32, u32), x: u32, y: u32, rows: i32) {
        if let Self::Compare(c) = self {
            c.scroll(size, x, y, rows);
        }
    }
}

impl SourcePane {
    pub(in crate::workbench) fn comparing(&self) -> Option<bool> {
        match self.extra.as_ref()? {
            FileView::Compare(view) => Some(view.changes()),
            _ => None,
        }
    }
    pub(in crate::workbench) fn compare_tab(&self) -> usize {
        match self.notice {
            Some(SourceNotice::Conflict { tab, .. }) => tab.saturating_sub(1),
            _ => self.active,
        }
    }

    pub(in crate::workbench) fn control(
        &mut self,
        control: FileControl,
        tabs: &mut Tabs,
        size: (u32, u32),
    ) {
        match (control, self.extra.as_mut()) {
            (Compare, None) => tabs.submit_file(TabAction::Compare(self.compare_tab()), None),
            (SaveCopy, None) => tabs.submit_file(TabAction::PrepareCopy(self.active), None),
            (SaveCopy, Some(FileView::Compare(c))) => {
                if let Origin::File { tab, .. } = c.origin {
                    tabs.submit_file(TabAction::PrepareCopy(tab), None)
                }
            }
            (Previous | Next, Some(FileView::Compare(c))) => c.navigate(control == Next, size),
            (Cancel | Back, _) => self.extra = None,
            (Create, Some(FileView::Copy { .. })) => {
                if let Some(FileView::Copy { plan, .. }) = self.extra.take() {
                    tabs.submit_file(TabAction::CreateCopy(plan.tab), Some(plan));
                }
            }
            _ => (),
        }
    }

    pub(in crate::workbench) fn file_key(
        &mut self,
        key: Key,
        tabs: &mut Tabs,
        size: (u32, u32),
    ) -> bool {
        let target = match self.extra.as_mut() {
            None => match key {
                Key::Compare => Compare,
                Key::SaveCopy => SaveCopy,
                _ => return false,
            },
            Some(FileView::Copy { focus, .. }) => match key {
                Key::Escape => Cancel,
                Key::Enter => *focus,
                Key::Tab | Key::BackTab => {
                    *focus = if *focus == Cancel { Create } else { Cancel };
                    return true;
                }
                _ => return true,
            },
            Some(FileView::Compare(c)) => match c.key(key, size) {
                Some(id) => id,
                None => return true,
            },
        };
        self.control(target, tabs, size);
        true
    }
}
