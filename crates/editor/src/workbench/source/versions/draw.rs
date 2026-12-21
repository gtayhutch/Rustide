use super::{
    Comparison, CopyPlan,
    FileControl::{self, *},
    FileView, Index, SourcePane, Target, display_char,
};
use crate::workbench::{Font, Frame, Item, Rect, tabs::shorten};

const INK: u32 = 0x182e33;
const GREEN: u32 = 0x09675f;
const MUTED: u32 = 0x4c6264;
const PAPER: u32 = 0xf9faf7;
const RUST: u32 = 0xa03d1c;

fn button(f: &mut Frame, b: Rect, id: FileControl, label: impl Into<String>) {
    let target = Target::File(id);
    let label = label.into();
    let focus = f.focus == Some(target);
    let primary = matches!(id, SaveCopy | Create);
    if focus {
        f.fill(b, 7, 0xe38351);
    }
    f.fill(b.inset(2), 6, if primary { GREEN } else { 0xe9f0ed });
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
        0xe4efeb,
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

    fn draw(&self, f: &mut Frame) {
        let (w, h) = f.size();
        let mid = w / 2;
        f.fill(Rect::new(0, 0, w, h), 0, PAPER);
        f.fill(Rect::new(0, 0, w, 58), 0, INK);
        button(f, Rect::new(12, 10, 75, 38), Back, "‹ Back");
        let many = self.changes();
        let space = w - if many { 422 } else { 238 };
        f.label(
            Rect::new(101, 9, space, 40),
            Font::Code,
            PAPER,
            shorten(&self.path, (space / 10) as usize),
        );
        if many {
            button(f, Rect::new(w - 311, 10, 91, 38), Previous, "↑ Previous");
            button(f, Rect::new(w - 214, 10, 73, 38), Next, "↓ Next");
        }
        button(f, Rect::new(w - 135, 10, 122, 38), SaveCopy, "Save a Copy");
        for (x, title, bg, ink) in [
            (
                0,
                format!("Local buffer   ·   Tab {}", self.tab + 1),
                0xd9efe7,
                GREEN,
            ),
            (mid, self.status.into(), 0xf9e6d9, RUST),
        ] {
            f.fill(Rect::new(x, 58, w - x, 44), 0, bg);
            f.label(Rect::new(x + 18, 58, mid - 36, 44), Font::Body, ink, title);
        }
        let pane = self.viewport((w, h));
        for (n, i) in pane.visible().enumerate() {
            let y = pane.row_y(n, false);
            let (local, disk, different) = self
                .rows
                .as_ref()
                .map_or((Some(i), None, false), |r| r.row(i));
            if different {
                f.fill(
                    Rect::new(0, y, mid, 26),
                    0,
                    if local.is_some() { 0xd9efe7 } else { 0xeef1ee },
                );
                f.fill(
                    Rect::new(mid, y, w - mid, 26),
                    0,
                    if disk.is_some() { 0xffe7da } else { 0xeef1ee },
                );
                if self.current == i {
                    f.fill(Rect::new(0, y, 4, 26), 0, GREEN);
                    f.fill(Rect::new(mid + 1, y, 4, 26), 0, RUST);
                }
            }
            if let Some(row) = local {
                self.line(f, &self.local, row, 0, y, different);
            }
            if let (Some(index), Some(row)) = (&self.disk, disk) {
                self.line(f, index, row, mid, y, different);
            }
        }
        if self.disk.is_none() {
            f.label(
                Rect::new(mid + 16, 118, mid - 30, 32),
                Font::Caption,
                MUTED,
                "No disk text to display",
            );
        }
        f.fill(Rect::new(mid, 58, 1, h - 94), 0, 0xb7cbc5);
        if let Some(thumb) = pane.thumb() {
            f.fill(thumb, 2, MUTED);
        }
        f.fill(Rect::new(0, h - 36, w, 36), 0, INK);
        let summary = match &self.rows {
            None => "Comparison unavailable".into(),
            Some(r) if r.changed() == 0 => "Identical bytes".into(),
            Some(r) => format!(
                "{} changed rows{}",
                r.changed(),
                if r.aligned() {
                    ""
                } else {
                    "   ·   Paired in order"
                }
            ),
        };
        f.label(
            Rect::new(16, h - 36, w - 270, 36),
            Font::Caption,
            0xa4e1c8,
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
        f.launcher();
        f.label(
            Rect::new(w - 248, h - 36, 104, 36),
            Font::Caption,
            PAPER,
            format!("Column {}", self.left + 1),
        );
    }

    fn line(&self, f: &mut Frame, index: &Index, row: usize, x: u32, y: u32, changed: bool) {
        let mid = f.width / 2;
        let color = if !changed {
            MUTED
        } else if x == 0 {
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
                if x == 0 { "+" } else { "−" },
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
