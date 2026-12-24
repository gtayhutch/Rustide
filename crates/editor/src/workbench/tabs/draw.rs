use super::{COMPACT_MENUS, Entry, REVIEW_WIDTH, TabDecision, Tabs};
use crate::workbench::theme::{GREEN, INK, PEACH, SELECTED, Swatch};
use crate::workbench::{Font, Frame, Item, Rect, Target};

const PAPER: Swatch = Swatch(0xf8f9f6, 0xffffff);
const MUTED: Swatch = Swatch(0x4e6468, 0x000000);
const ORANGE: Swatch = Swatch(0xb04421, 0x790e00);

pub(in crate::workbench) fn shorten(name: &str, limit: usize) -> String {
    if name.chars().count() <= limit {
        return name.to_owned();
    }
    let tail = (limit - 1) / 2;
    let mut text: String = name.chars().take(limit - 1 - tail).collect();
    text.push('…');
    text.extend(name.chars().skip(name.chars().count() - tail));
    text
}

impl Tabs {
    pub(in crate::workbench) fn header(&self, f: &mut Frame) -> bool {
        self.draw_header(f, true, false)
    }

    pub(in crate::workbench) fn draw_header(
        &self,
        f: &mut Frame,
        closable: bool,
        menus: bool,
    ) -> bool {
        let Self::Open { strip, .. } = self else {
            return false;
        };
        let w = f.width;
        f.fill(Rect::new(0, 0, w, 56), 0, INK);
        let start = if w >= 840 || strip.entries.is_empty() {
            for (i, len) in [22, 15, 9].into_iter().enumerate() {
                f.fill(Rect::new(20 + i as u32 * 7, 17, 5, len), 2, PEACH);
            }
            f.label(Rect::new(54, 10, 94, 36), Font::Heading, PAPER, "Rustide");
            148
        } else {
            6
        };
        let n = strip.entries.len().max(1) as u32;
        // Leave room for File, Edit, Find and F1 when each tab can still
        // show a short name, its dirty marker and the entire close target.
        let available = w - start - 6;
        let room = available.saturating_sub(n * 128);
        let reserve = if menus && room >= COMPACT_MENUS + REVIEW_WIDTH {
            COMPACT_MENUS + REVIEW_WIDTH
        } else if menus && room >= COMPACT_MENUS {
            COMPACT_MENUS
        } else {
            0
        };
        let step = ((available - reserve) / n).min(236);
        for (i, entry) in strip.entries.iter().enumerate() {
            let x = start + i as u32 * step;
            let width = step - 4;
            let active = Some(i) == strip.active;
            let color = if active { INK } else { PAPER };
            let bg = if active {
                PAPER
            } else {
                Swatch(0x2c464b, 0x14213b)
            };
            f.fill(Rect::new(x, 8, width, 44), 7, bg);
            if active {
                f.fill(Rect::new(x, 39, width, 17), 0, bg);
                f.fill(
                    Rect::new(x + 8, 8, width - 16, 3),
                    1,
                    Swatch(0x70c5a5, 0x002c8c),
                );
            }
            let status = if entry.dirty {
                "unsaved changes"
            } else if entry.recovery {
                "saved, recovery available"
            } else {
                "saved"
            };
            let label = format!("Tab {} of {n}, {}, {status}", i + 1, entry.path);
            let select = Rect::new(x, 8, if closable { width - 32 } else { width }, 44);
            if f.focus == Some(Target::Tab(i)) {
                f.fill(Rect::new(x + 5, 16, 3, 28), 1, GREEN);
            }
            f.items.push(Item {
                bounds: select,
                target: Target::Tab(i),
                name: label.clone(),
                selected: active,
            });
            f.label(
                Rect::new(x + 12, 12, 12, 36),
                Font::Caption,
                if active {
                    GREEN
                } else {
                    Swatch(0xbad5cf, 0xffffff)
                },
                (i + 1).to_string(),
            );
            let space = select.width - 32 - u32::from(entry.dirty) * 14;
            f.label(
                Rect::new(x + 28, 12, space, 36),
                Font::Body,
                color,
                shorten(&entry.name, (space / 8) as usize),
            );
            let right = x + select.width;
            if entry.dirty {
                f.fill(
                    Rect::new(right - 13, 26, 9, 9),
                    5,
                    if active { ORANGE } else { PEACH },
                );
            }
            if !closable {
                continue;
            }
            f.label(
                Rect::new(right + 8, 12, 22, 36),
                Font::Heading,
                if active {
                    MUTED
                } else {
                    Swatch(0xc0d7d1, 0xffffff)
                },
                "×",
            );
            f.items.push(Item {
                bounds: Rect::new(right, 8, 32, 44),
                target: Target::CloseTab(i),
                name: format!("Close {label}"),
                selected: false,
            });
        }
        true
    }

    pub(in crate::workbench) fn empty_body(&self, f: &mut Frame) {
        let (w, h) = f.size();
        f.fill(Rect::new(0, 0, w, h), 0, Swatch(0xeff3f0, 0xf1f4fa));
        self.header(f);
        let entry = match self {
            Self::Open { strip, .. } => strip.active.map(|i| &strip.entries[i]),
            _ => None,
        };
        let title = entry.map_or_else(
            || "No files open".into(),
            |e| shorten(&e.path, ((w - 60) / 14) as usize),
        );
        f.label(Rect::new(24, 86, w - 48, 40), Font::Heading, INK, title);
        if let Some(e) = entry {
            let status = if e.dirty {
                "Unsaved changes"
            } else if e.recovery {
                "Saved   ·   Older recovery available"
            } else {
                "Saved"
            };
            f.label(Rect::new(24, 130, w - 48, 30), Font::Body, MUTED, status);
            f.fill(Rect::new(0, h - 36, w, 36), 0, Swatch(0xe0e9e5, 0xe5ecf8));
            f.label(
                Rect::new(16, h - 34, w - 162, 32),
                Font::Caption,
                MUTED,
                "Ctrl+Tab   Next    Ctrl+Shift+Tab   Previous",
            );
            f.launcher();
        } else if matches!(self, Self::Open { .. }) {
            let bounds = Rect::new(24, 140, 204, 42);
            f.fill(bounds, 7, GREEN);
            f.label(
                Rect::new(40, 140, 178, 42),
                Font::Body,
                PAPER,
                "Open recovery center",
            );
            f.items.push(Item {
                bounds,
                name: "Open recovery center".into(),
                selected: false,
                target: Target::Recovery(crate::workbench::RecoveryControl::Open),
            });
        }
    }

    // A decision owns the entire frame, including the semantic item list.
    pub(in crate::workbench) fn foreground(&self, f: &mut Frame) -> bool {
        let (w, h) = f.size();
        match self {
            Self::Waiting(_) => {
                f.fill(Rect::new(0, 0, w, h), 0, INK);
                f.label(
                    Rect::new(30, h / 2 - 16, w - 60, 32),
                    Font::Body,
                    PAPER,
                    "Updating tabs…",
                );
            }
            Self::Open {
                strip,
                prompt: Some((i, _)),
            } => dialog(f, *i, &strip.entries[*i]),
            _ => return false,
        }
        true
    }
}

fn dialog(f: &mut Frame, index: usize, entry: &Entry) {
    let (w, h) = f.size();
    let width = (w - 32).min(548);
    let x = (w - width) / 2;
    let y = (h - 300) / 2;
    f.fill(Rect::new(0, 0, w, h), 0, INK);
    f.fill(Rect::new(x, y, width, 300), 14, PAPER);
    f.fill(Rect::new(x + 24, y + 22, 10, 10), 5, ORANGE);
    let title = if entry.dirty {
        "Close with unsaved changes?"
    } else {
        "Close with an older recovery?"
    };
    f.label(
        Rect::new(x + 46, y + 8, width - 64, 38),
        Font::Heading,
        INK,
        title,
    );
    f.label(
        Rect::new(x + 24, y + 46, width - 48, 26),
        Font::Code,
        GREEN,
        format!(
            "{}   {}",
            index + 1,
            shorten(&entry.path, ((width - 92) / 10) as usize)
        ),
    );
    for (row, &choice) in entry.choices().iter().enumerate() {
        let target = Target::Decision(choice);
        let (name, detail) = match choice {
            TabDecision::Cancel => ("Cancel", "Leave this file open"),
            TabDecision::Save => ("Save", "Write file and clear its recovery"),
            TabDecision::KeepRecovery if entry.dirty => {
                ("Keep recovery", "Store draft without saving the file")
            }
            TabDecision::KeepRecovery => ("Keep recovery", "Retain the existing draft"),
            TabDecision::Discard if entry.dirty => ("Discard", "Delete edits and their recovery"),
            TabDecision::Discard => ("Delete recovery", "Remove the existing draft"),
        };
        let b = Rect::new(x + 16, y + 80 + row as u32 * 47, width - 32, 42);
        let focus = f.focus == Some(target);
        f.fill(
            b.inset(2),
            6,
            if focus {
                SELECTED
            } else {
                Swatch(0xe9eeec, 0xe5ecf8)
            },
        );
        f.label(
            Rect::new(b.x + 12, b.y, 130, 42),
            Font::Body,
            if choice == TabDecision::Discard {
                ORANGE
            } else {
                INK
            },
            name,
        );
        f.label(
            Rect::new(b.x + 144, b.y, b.width - 152, 42),
            Font::Caption,
            MUTED,
            detail,
        );
        f.items.push(Item {
            bounds: b,
            target,
            name: format!("{name}, {detail}, tab {}, {}", index + 1, entry.path),
            selected: false,
        });
    }
    f.label(
        Rect::new(x + 24, y + 268, width - 48, 22),
        Font::Caption,
        MUTED,
        "Tab / ↑ ↓   Choose     ·     Enter   Confirm     ·     Esc   Cancel",
    );
}
