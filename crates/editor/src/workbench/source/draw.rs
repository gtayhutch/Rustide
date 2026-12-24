use super::{CELL, CODE_X, SourceNotice, SourcePane};
use crate::workbench::theme::{CHROME_BUTTON, GREEN, INK, MUTED, ON_DARK, PAPER, Swatch};
use crate::workbench::{
    Font, Frame, Item, Key, Rect, Target,
    tabs::{COMPACT_MENUS, REVIEW_WIDTH, Tabs, shorten},
};

const ORANGE: Swatch = Swatch(0xa63c19, 0x790e00);

impl SourcePane {
    pub(in crate::workbench) fn draw(&self, f: &mut Frame, tabs: &Tabs) {
        if let Some(extra) = &self.extra {
            return extra.draw(f);
        }
        let (w, h) = f.size();
        f.fill(Rect::new(0, 0, w, h), 0, PAPER);
        if self.saving() || self.searching() {
            f.fill(Rect::new(0, 0, w, 56), 0, INK);
            f.label(
                Rect::new(18, 0, w - 36, 56),
                Font::Body,
                PAPER,
                if self.searching() {
                    "Searching workspace…   Esc  Cancel"
                } else {
                    "Saving…   Further typing will apply after the save."
                },
            );
        } else {
            if tabs.draw_header(f, self.file_controls, self.editor()) && self.editor() {
                self.menus(f);
            }
        }
        self.heading(f);
        let pane = self.viewport(f.size());
        let top = pane.bounds().y;
        f.fill(
            Rect::new(0, top, 88, h - 36 - top),
            0,
            Swatch(0xeff3f0, 0xf1f4fa),
        );
        f.fill(
            Rect::new(88, top, 1, h - 36 - top),
            0,
            Swatch(0xd7e1dc, 0x364257),
        );
        let at = self.selected();
        for (n, row) in pane.visible().enumerate() {
            self.line(f, row, pane.row_y(n, false), at.row == row);
        }
        if let Some(thumb) = pane.thumb() {
            f.fill(thumb, 2, GREEN);
        }
        let y = h - 36;
        f.fill(Rect::new(0, y, w, 36), 0, INK);
        let planning = cfg!(feature = "local-files") && self.editor() && !self.searching();
        let compact = w < 590 || (planning && w < 650);
        f.label(
            Rect::new(16, y, if compact { 134 } else { 214 }, 36),
            Font::Caption,
            ON_DARK,
            if compact {
                format!("L{} · B{}", at.row + 1, at.at - at.start + 1)
            } else {
                format!("Line {}   ·   Byte {}", at.row + 1, at.at - at.start + 1)
            },
        );
        if self.editor() && !self.searching() {
            let mut button = |x, width, label: &str, key| {
                let b = Rect::new(x, y + 4, width, 28);
                f.fill(b, 5, CHROME_BUTTON);
                f.label(
                    Rect::new(x + 14, b.y, width - 16, 28),
                    Font::Body,
                    PAPER,
                    label,
                );
                f.items.push(Item {
                    bounds: b,
                    target: Target::Command(key),
                    name: label.into(),
                    selected: false,
                });
            };
            if w >= 986 {
                button(235, 106, "Explorer", Key::Explorer);
                button(349, 124, "Find in files", Key::FindInFiles);
                button(481, 102, "Results", Key::Results);
            }
            #[cfg(feature = "local-files")]
            button(
                if w < 986 { w - 326 } else { 591 },
                80,
                "Board",
                Key::Board(crate::workbench::board::Control::Open),
            );
            #[cfg(feature = "local-files")]
            button(
                if w < 986 { w - 238 } else { 679 },
                92,
                "Diagram",
                Key::Board(crate::workbench::board::Control::Diagram),
            );
        } else if w >= 986 {
            f.label(
                Rect::new(240, y, w - 604, 36),
                Font::Caption,
                PAPER,
                if self.file_controls && self.input_label().is_some() {
                    "Ctrl+F  Find    ·    Ctrl+S  Save    ·    Ctrl+Q  Quit"
                } else if self.input_label().is_some() {
                    "Ctrl+C  Copy    ·    Ctrl+X  Cut    ·    Ctrl+V  Paste"
                } else if self.caret.is_some() {
                    "Shift  Select    ·    Ctrl + ← →  Word    ·    PgUp / PgDn  Page"
                } else {
                    "↑ ↓  Line    ·    ← →  Pan    ·    PgUp / PgDn  Page    ·    Enter  Go to source"
                },
            );
        }
        if self.caret.is_some() {
            f.label(
                Rect::new(w - 136, y, 130, 36),
                Font::Caption,
                PAPER,
                self.input_label().unwrap_or("Read only"),
            );
        } else {
            f.launcher();
        }
        if planning && w < 620 {
            return;
        }
        f.label(
            if planning && w < 986 {
                Rect::new(w - 406, y, 76, 36)
            } else if planning {
                Rect::new(w - 209, y, 70, 36)
            } else if compact {
                Rect::new(172, y, w - 320, 36)
            } else {
                Rect::new(w - 346, y, 196, 36)
            },
            Font::Caption,
            PAPER,
            if compact || planning {
                format!("{}–{}", pane.visible().start + 1, pane.visible().end)
            } else {
                format!(
                    "Lines {}–{} of {}",
                    pane.visible().start + 1,
                    pane.visible().end,
                    self.index.rows
                )
            },
        );
    }

    // Use the free end of the tab strip. Keep every tab hit target intact
    // when horizontal space is tight. F1 is always available.
    fn menus(&self, f: &mut Frame) {
        let end = f
            .items
            .iter()
            .map(|i| i.bounds.x + i.bounds.width)
            .max()
            .unwrap_or(0);
        let mut x = f.width - 10;
        let room = x.saturating_sub(end);
        let commands = if room < COMPACT_MENUS + REVIEW_WIDTH + (118 - 46) {
            ("F1", 46)
        } else {
            ("Commands  F1", 118)
        };
        for (key, label, width) in [
            (Key::ShowPalette, commands.0, commands.1),
            (
                Key::Agent(crate::workbench::review::Choice::Open),
                "Review",
                REVIEW_WIDTH,
            ),
            (Key::FindMenu, "Find", 56),
            (Key::EditMenu, "Edit", 52),
            (Key::FileMenu, "File", 50),
        ] {
            // Preserve the three menus when four narrow tabs leave room
            // only for compact F1. Ctrl+Shift+R still opens the review.
            if matches!(key, Key::Agent(_)) && room < COMPACT_MENUS + REVIEW_WIDTH {
                continue;
            }
            if x < end + width + 6 {
                break;
            }
            x -= width;
            let b = Rect::new(x, 11, width, 34);
            let palette = key == Key::ShowPalette;
            if palette {
                f.fill(b, 6, CHROME_BUTTON);
            } else if matches!(key, Key::Agent(_)) {
                f.fill(Rect::new(x, 11, width - 5, 34), 6, GREEN);
            }
            f.label(
                Rect::new(x + 11, 11, width - 12, 34),
                Font::Body,
                PAPER,
                label,
            );
            f.items.push(Item {
                bounds: b,
                target: if palette {
                    Target::Palette
                } else {
                    Target::Command(key)
                },
                name: label.into(),
                selected: false,
            });
        }
    }

    fn heading(&self, f: &mut Frame) {
        let w = f.width;
        f.fill(Rect::new(0, 56, w, 52), 0, Swatch(0xe7efeb, 0xe5ecf8));
        let x = if w >= 720 {
            f.label(Rect::new(16, 56, 74, 52), Font::Caption, GREEN, "SOURCE");
            96
        } else {
            16
        };
        f.label(
            Rect::new(x, 56, w - 354 - x, 52),
            Font::Code,
            INK,
            shorten(&self.path, ((w - 354 - x) / 10) as usize),
        );
        if self.saving() {
            return;
        }
        if !self.file_controls || self.typing_blocked() {
            f.label(
                Rect::new(w - 300, 56, 284, 52),
                Font::Caption,
                GREEN,
                if self.typing_blocked() {
                    "Esc   Discard pending keys and resume"
                } else if self.input_label().is_some() {
                    "Practice only   ·   Discarded on close"
                } else {
                    "Ctrl + 1 / 2 / 3    Switch file"
                },
            );
            return;
        }
        self.file_buttons(f);
        if self.dirty {
            let b = Rect::new(w - 90, 66, 74, 32);
            f.fill(b, 6, GREEN);
            f.label(Rect::new(b.x + 20, b.y, 52, 32), Font::Body, PAPER, "Save");
            f.items.push(Item {
                target: Target::Save,
                bounds: b,
                name: "Save active file".into(),
                selected: false,
            });
        } else {
            f.label(Rect::new(w - 76, 56, 70, 52), Font::Body, GREEN, "Saved");
        }
        let Some(notice) = self.notice else { return };
        use SourceNotice::*;
        let (title, detail) = match notice {
            SearchCancelled => (
                "Search cancelled".into(),
                "The editor stayed on this document.",
            ),
            SearchFailed => (
                "Search unavailable".into(),
                "Ctrl+Shift+F   Find in files to refresh results.",
            ),
            StaleResult => (
                "Results changed".into(),
                "The file could not be verified. Repeat the search.",
            ),
            TabLimit => (
                "Four tabs open".into(),
                "Close a tab before opening another document.",
            ),
            WorkspaceHit(n) => (
                format!("Workspace match   ·   {n}"),
                "F4  Next    ·    Shift+F4  Previous    ·    Ctrl+Shift+H  Results",
            ),
            OpenFailed => (
                "Could not open entry".into(),
                "Check its identity, type and size. Refresh the explorer.",
            ),
            Found { wrapped } => (
                if wrapped {
                    "Match found   ·   Wrapped"
                } else {
                    "Match found"
                }
                .into(),
                "F3  Next    ·    Shift+F3  Previous    ·    Ctrl+F  New search",
            ),
            NotFound => (
                "No match".into(),
                "Case-sensitive search. Selection unchanged.",
            ),
            MatchUnavailable => (
                "Cannot select this match".into(),
                "Check for a partial character or a long line. Selection unchanged.",
            ),
            Copied => (
                "Copy created".into(),
                "The original tab and its saved version are unchanged.",
            ),
            DestinationTaken => (
                "Name already in use".into(),
                "Nothing was overwritten. Choose a new destination.",
            ),
            CopyFailed => (
                "Copy stopped".into(),
                "Check the destination and permissions before trying again.",
            ),
            ComparisonFailed => (
                "Comparison unavailable".into(),
                "Check the file type, size and permissions.",
            ),
            Conflict { tab, missing } => (
                format!("Save conflict   ·   Tab {tab}"),
                if missing {
                    "File missing. Local edits kept. Save a copy before closing."
                } else {
                    "File changed on disk. Local edits kept. Review before saving."
                },
            ),
            Saved => (
                "File saved".into(),
                "The editor has refreshed the saved version.",
            ),
            Stale => (
                "View changed".into(),
                "Check the current file and try again.",
            ),
            NavigationFailed => (
                "Navigation stopped".into(),
                "The file could not be verified. Check the version on disk.",
            ),
            Failed => (
                "Operation incomplete".into(),
                "Check the file and recovery state before trying again.",
            ),
        };
        let (bg, fg) = if matches!(
            notice,
            Saved | Copied | Found { .. } | WorkspaceHit(_) | SearchCancelled
        ) {
            (Swatch(0xd8eee5, 0xc1f6df), GREEN)
        } else {
            (Swatch(0xffe7d5, 0xffdaca), ORANGE)
        };
        f.fill(Rect::new(0, 108, w, 50), 0, bg);
        f.fill(Rect::new(0, 108, 5, 50), 0, fg);
        f.label(Rect::new(16, 110, w - 114, 23), Font::Body, fg, title);
        f.label(Rect::new(16, 131, w - 32, 23), Font::Caption, INK, detail);
        f.label(
            Rect::new(w - 94, 110, 84, 23),
            Font::Caption,
            fg,
            "Esc  Dismiss",
        );
    }

    fn line(&self, f: &mut Frame, row: usize, y: u32, active: bool) {
        let w = f.width;
        let b = Rect::new(0, y, w - 14, 26);
        let left = self.position.horizontal_columns as usize;
        let right = left + Self::columns(w);
        let target = Target::SourceLine(self.index.start(row));
        let number = (row + 1).to_string();
        if active {
            f.fill(b, 0, Swatch(0xe0f1e9, 0xd8edff));
            if f.focus == Some(target) {
                f.fill(Rect::new(0, y, 4, 26), 0, GREEN);
            }
        }
        let width = number.len() as u32 * 9;
        f.label(
            Rect::new(78 - width, y, width + 5, 26),
            Font::Caption,
            if active { GREEN } else { MUTED },
            number,
        );
        f.items.push(Item {
            target,
            bounds: b,
            name: format!("Line {}", row + 1),
            selected: active,
        });
        // The native presenter shapes a complete row once, including the selection.
        if self.caret.is_some() {
            return;
        }
        let mut mark = self.index.row(row, left);
        let selection = self.position.selection();
        let text = self.index.text();
        let mut parts = [String::new(), String::new(), String::new()];
        let mut caret = None;
        for c in text[mark.at..].chars() {
            if mark.column >= right || matches!(c, '\r' | '\n') {
                break;
            }
            let before = mark;
            mark.advance(text, c);
            if mark.column <= left || mark.column == before.column {
                continue;
            }
            let part = if before.at < selection.start {
                0
            } else if before.at < selection.end {
                1
            } else {
                2
            };
            if c == '\t' {
                let count = mark.column.min(right) - before.column.max(left);
                parts[part].extend(std::iter::repeat_n(' ', count));
            } else {
                parts[part].push(crate::workbench::frame::display_char(c));
            }
        }
        if active && selection.is_empty() {
            let column = self.selected().column;
            if (left..right).contains(&column) {
                caret = Some(CODE_X + CELL * (column - left) as u32);
            }
        }
        let mut x = CODE_X;
        for (i, run) in parts.into_iter().enumerate() {
            if run.is_empty() {
                continue;
            }
            let width = CELL * run.chars().count() as u32;
            if i == 1 {
                f.fill(
                    Rect::new(x, y + 2, width, 22),
                    3,
                    Swatch(0xffcb9f, 0xffdb50),
                );
                f.fill(Rect::new(x, y + 23, width, 2), 1, ORANGE);
            }
            f.label(
                Rect::new(x, y, width, 26),
                Font::Source,
                if i == 1 {
                    Swatch(0x67280e, 0x000000)
                } else {
                    INK
                },
                run,
            );
            x += width;
        }
        if let Some(x) = caret {
            f.fill(Rect::new(x, y + 3, 2, 20), 0, GREEN);
        }
        if left != 0 {
            f.label(Rect::new(92, y, 14, 26), Font::Caption, MUTED, "‹");
        }
        if mark.column > right
            || (mark.column == right
                && text
                    .as_bytes()
                    .get(mark.at)
                    .is_some_and(|c| !matches!(c, b'\r' | b'\n')))
        {
            f.label(Rect::new(w - 25, y, 12, 26), Font::Caption, MUTED, "›");
        }
    }
}
