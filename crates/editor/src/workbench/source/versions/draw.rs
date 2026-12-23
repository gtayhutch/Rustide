use super::{
    Comparison, CopyPlan,
    FileControl::{self, *},
    FileView, Index, Origin, SourcePane, Target, display_char,
};
use crate::workbench::theme::{GREEN, INK, ON_DARK, PAPER, PEACH, SELECTED, Swatch};
use crate::workbench::{Font, Frame, Item, Rect, tabs::shorten};

const MUTED: Swatch = Swatch(0x4c6264, 0x000000);
const RUST: Swatch = Swatch(0xa03d1c, 0x790e00);

fn button(f: &mut Frame, b: Rect, id: FileControl, label: impl Into<String>) {
    let target = Target::File(id);
    let label = label.into();
    let primary = matches!(id, SaveCopy | Create);
    f.fill(
        b.inset(2),
        6,
        if primary {
            GREEN
        } else {
            Swatch(0xe9f0ed, 0xe5ecf8)
        },
    );
    f.label(
        Rect::new(b.x + 10, b.y, b.width - 16, b.height),
        Font::Body,
        if primary { PAPER } else { INK },
        label.clone(),
    );
    f.items.push(Item {
        target,
        bounds: b,
        name: label,
        selected: false,
    });
}

impl SourcePane {
    pub(in crate::workbench::source) fn file_buttons(&self, f: &mut Frame) {
        let w = f.width;
        let tab = self.compare_tab() + 1;
        button(
            f,
            Rect::new(w - 346, 64, 127, 36),
            Compare,
            format!("Compare tab {tab}"),
        );
        button(f, Rect::new(w - 216, 64, 119, 36), SaveCopy, "Save a Copy");
    }
}

impl FileView {
    pub(in crate::workbench::source) fn draw(&self, f: &mut Frame) {
        match self {
            Self::Compare(c) => c.draw(f),
            Self::Copy { plan, source, .. } => confirm(f, plan, source),
        }
    }
}

fn confirm(f: &mut Frame, plan: &CopyPlan, source: &str) {
    let (w, h) = f.size();
    let width = (w - 32).min(576);
    let x = (w - width) / 2;
    let cols = ((width - 64) / 10) as usize;
    let lines = plan.destination.relative.chars().count().div_ceil(cols) as u32;
    let height = 198 + lines * 24;
    let y = (h - height) / 2;
    f.fill(Rect::new(0, 0, w, h), 0, INK);
    f.fill(Rect::new(x, y, width, height), 14, PAPER);
    f.label(
        Rect::new(x + 22, y + 12, width - 44, 34),
        Font::Heading,
        INK,
        "Save a copy?",
    );
    f.label(
        Rect::new(x + 22, y + 48, width - 44, 24),
        Font::Body,
        MUTED,
        format!(
            "Tab {}   ·   {}",
            plan.tab + 1,
            shorten(source, ((width - 120) / 10) as usize)
        ),
    );
    f.fill(
        Rect::new(x + 18, y + 78, width - 36, 8 + lines * 24),
        6,
        Swatch(0xe4efeb, 0xe5ecf8),
    );
    let mut chars = plan.destination.relative.chars();
    for row in 0..lines {
        let line: String = chars.by_ref().take(cols).collect();
        f.label(
            Rect::new(
                x + 30,
                y + 82 + row * 24,
                line.chars().count() as u32 * 10,
                24,
            ),
            Font::Source,
            GREEN,
            line,
        );
    }
    f.label(
        Rect::new(x + 22, y + height - 106, width - 44, 26),
        Font::Body,
        INK,
        "Create a new workspace file and keep the original tab.",
    );
    button(
        f,
        Rect::new(x + 18, y + height - 62, 104, 42),
        Cancel,
        "Cancel",
    );
    button(
        f,
        Rect::new(x + width - 155, y + height - 62, 137, 42),
        Create,
        "Create copy",
    );
}

impl Comparison {
    pub(super) fn columns(width: u32) -> usize {
        ((width - 154) / 10) as usize
    }

    pub(in crate::workbench) fn draw(&self, f: &mut Frame) {
        let (w, h) = f.size();
        let mid = w / 2;
        f.fill(Rect::new(0, 0, w, h), 0, PAPER);
        f.fill(Rect::new(0, 0, w, 58), 0, INK);
        button(f, Rect::new(12, 10, 75, 38), Back, "‹ Back");
        let many = self.changes();
        let draft = matches!(self.origin, Origin::Draft { .. });
        let right = if matches!(
            self.origin,
            Origin::Draft {
                alternate: None,
                ..
            }
        ) {
            w - 13
        } else {
            w - 141
        };
        let path_x = if draft && w >= 740 {
            f.label(
                Rect::new(101, 9, 99, 40),
                Font::Body,
                ON_DARK,
                "Recovery   /",
            );
            200
        } else {
            101
        };
        let space = (right - path_x - 10) - if many { 170 } else { 0 };
        f.label(
            Rect::new(path_x, 9, space, 40),
            Font::Code,
            PAPER,
            shorten(&self.path, (space / 10) as usize),
        );
        if many {
            button(
                f,
                Rect::new(right - 170, 10, 91, 38),
                Previous,
                "↑ Previous",
            );
            button(f, Rect::new(right - 73, 10, 73, 38), Next, "↓ Next");
        }
        let added = (SELECTED, GREEN);
        let removed = (Swatch(0xf9e6d9, 0xffdaca), RUST);
        let (titles, colors) = match self.origin {
            Origin::File { tab, status } => {
                button(f, Rect::new(w - 135, 10, 122, 38), SaveCopy, "Save a Copy");
                (
                    [format!("Local buffer   ·   Tab {}", tab + 1), status.into()],
                    [added, removed],
                )
            }
            Origin::Draft {
                slot,
                ref alternate,
                ..
            } => {
                let mut title = "Saved baseline";
                if let Some(other) = alternate {
                    let action = if other.showing_disk {
                        title = other.disk_title;
                        "Show saved"
                    } else {
                        "Show disk"
                    };
                    button(f, Rect::new(w - 135, 10, 122, 38), SwitchReference, action);
                }
                (
                    [
                        title.into(),
                        format!("Unsaved draft   ·   Slot {}", slot + 1),
                    ],
                    [removed, added],
                )
            }
        };
        for ((x, title), (bg, ink)) in [0, mid].into_iter().zip(titles).zip(colors) {
            f.fill(
                Rect::new(x, 58, if x == 0 { mid } else { w - x }, 44),
                0,
                bg,
            );
            f.label(Rect::new(x + 18, 58, mid - 36, 44), Font::Body, ink, title);
        }
        let pane = self.viewport((w, h));
        for (n, i) in pane.visible().enumerate() {
            let y = pane.row_y(n, false);
            let (first, second, different) = self
                .rows
                .as_ref()
                .map_or((Some(i), None, false), |r| r.row(i));
            if different {
                f.fill(
                    Rect::new(0, y, mid, 26),
                    0,
                    if first.is_some() {
                        colors[0].0
                    } else {
                        Swatch(0xeef1ee, 0xf1f4fa)
                    },
                );
                f.fill(
                    Rect::new(mid, y, w - mid, 26),
                    0,
                    if second.is_some() {
                        colors[1].0
                    } else {
                        Swatch(0xeef1ee, 0xf1f4fa)
                    },
                );
                if self.current == i {
                    f.fill(Rect::new(0, y, 4, 26), 0, colors[0].1);
                    f.fill(Rect::new(mid + 1, y, 4, 26), 0, colors[1].1);
                }
            }
            if let Some(row) = first {
                self.line(f, &self.first, row, 0, y, different);
            }
            if let (Some(index), Some(row)) = (&self.second, second) {
                self.line(f, index, row, mid, y, different);
            }
        }
        if self.second.is_none() {
            f.label(
                Rect::new(mid + 16, 118, mid - 30, 32),
                Font::Caption,
                MUTED,
                "No disk text to display",
            );
        }
        f.fill(Rect::new(mid, 58, 1, h - 94), 0, Swatch(0xb7cbc5, 0x364257));
        if let Some(thumb) = pane.thumb() {
            f.fill(thumb, 2, MUTED);
        }
        f.fill(Rect::new(0, h - 36, w, 36), 0, INK);
        let summary = match &self.rows {
            None => "Comparison unavailable".into(),
            Some(r) if r.changed() == 0 => "Identical bytes".into(),
            Some(r) => format!(
                "{} changed row{}{}",
                r.changed(),
                if r.changed() == 1 { "" } else { "s" },
                if r.aligned() {
                    ""
                } else {
                    "   ·   Paired in order"
                }
            ),
        };
        f.label(
            Rect::new(16, h - 36, (w - 270).min(296), 36),
            Font::Caption,
            ON_DARK,
            summary,
        );
        if w >= 940 {
            f.label(
                Rect::new(312, h - 36, w - 605, 36),
                Font::Caption,
                PAPER,
                "F7 / Shift + F7   Changes    ·    ← →   Pan    ·    Esc   Back",
            );
        }
        if let Origin::Draft { damaged, .. } = self.origin {
            let (color, status) = if damaged {
                (PEACH, "May be older")
            } else {
                (ON_DARK, "Read only")
            };
            f.label(
                Rect::new(w - 122, h - 36, 110, 36),
                Font::Caption,
                color,
                status,
            );
        } else {
            f.launcher();
        }
        f.label(
            Rect::new(w - 248, h - 36, 104, 36),
            Font::Caption,
            PAPER,
            format!("Column {}", self.left + 1),
        );
    }

    fn line(&self, f: &mut Frame, index: &Index, row: usize, x: u32, y: u32, changed: bool) {
        let mid = f.width / 2;
        let addition = (x == 0) != matches!(self.origin, Origin::Draft { .. });
        let color = if !changed {
            MUTED
        } else if addition {
            GREEN
        } else {
            RUST
        };
        let number = (row + 1).to_string();
        f.label(Rect::new(x + 10, y, 65, 26), Font::Caption, color, number);
        if changed {
            f.label(
                Rect::new(x + 73, y, 14, 26),
                Font::Body,
                color,
                if addition { "+" } else { "−" },
            );
        }
        let end = if row + 1 < index.rows {
            index.start(row + 1)
        } else {
            index.text().len()
        };
        let text = index.text();
        let ending = if end > 0 && text.as_bytes()[end - 1] == b'\n' && row + 1 < index.rows {
            if end >= 2 && text.as_bytes()[end - 2] == b'\r' {
                "CRLF"
            } else {
                "LF"
            }
        } else if row + 1 < index.rows {
            "CR"
        } else {
            "EOF"
        };
        if changed {
            f.label(
                Rect::new(x + mid - 50, y, 40, 26),
                Font::Caption,
                color,
                ending,
            );
        }
        let right = self.left + Self::columns(mid);
        let mut mark = index.row(row, self.left);
        let mut line = String::new();
        for c in text[mark.at..].chars() {
            if mark.column >= right || matches!(c, '\n' | '\r') {
                break;
            }
            let from = mark.column;
            mark.advance(text, c);
            if mark.column <= self.left || from == mark.column {
                continue;
            }
            if c == '\t' {
                let cells = mark.column.min(right) - from.max(self.left);
                line.push('→');
                line.extend(std::iter::repeat_n(' ', cells - 1));
            } else {
                line.push(display_char(c));
            }
        }
        if row == 0 && text.starts_with('\u{feff}') {
            f.label(Rect::new(x + 34, y, 36, 26), Font::Caption, color, "BOM");
        }
        if self.left != 0 && mark.column != 0 {
            f.label(Rect::new(x + 62, y, 10, 26), Font::Body, MUTED, "‹");
        }
        if mark.column > right
            || text
                .as_bytes()
                .get(mark.at)
                .is_some_and(|b| !matches!(b, b'\r' | b'\n'))
        {
            f.label(Rect::new(x + mid - 66, y, 14, 26), Font::Body, MUTED, "›");
        }
        if !line.is_empty() {
            f.label(
                Rect::new(x + 87, y, line.chars().count() as u32 * 10, 26),
                Font::Source,
                if changed { color } else { INK },
                line,
            );
        }
    }
}
