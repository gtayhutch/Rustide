use super::{Choice, Palette};
use crate::workbench::theme::{CHROME_BUTTON, GREEN, INK, MUTED, PAPER, Swatch};
use crate::workbench::{Font, Frame, Item, PaneLayout, Rect, Target};

const ROW: u32 = 44;

impl Frame {
    pub(in crate::workbench) fn launcher(&mut self) {
        let (w, h) = self.size();
        let b = Rect::new(w - 141, h - 32, 125, 28);
        self.fill(b, 5, CHROME_BUTTON);
        self.label(
            Rect::new(b.x + 9, b.y, 83, 28),
            Font::Caption,
            PAPER,
            "Commands",
        );
        self.fill(
            Rect::new(b.x + 88, b.y + 4, 29, 20),
            4,
            Swatch(0xd7eee5, 0xe5ecf8),
        );
        self.label(Rect::new(b.x + 96, b.y, 20, 28), Font::Caption, INK, "F1");
        self.items.push(Item {
            bounds: b,
            target: Target::Palette,
            selected: false,
            name: "Open command palette, F1".into(),
        });
    }
}

impl Palette {
    fn panel(&self, (w, h): (u32, u32)) -> Rect {
        let width = (w - 32).min(672);
        let rows = self.picker.rows().len().clamp(3, 9) as u32;
        let height = if self.field.is_some() {
            144
        } else {
            144 + ROW * rows.min((h - 176) / ROW)
        };
        Rect::new((w - width) / 2, (h - height) / 3, width, height)
    }

    pub(super) fn viewport(&self, size: (u32, u32)) -> PaneLayout {
        let Rect {
            x,
            y,
            width,
            height,
        } = self.panel(size);
        let mut pane = PaneLayout::new(Rect::new(x, y + 100, width, height - 136), y + 100, ROW, 0);
        pane.fit(self.picker.rows().len(), self.top);
        pane
    }

    pub(in crate::workbench) fn draw(&self, f: &mut Frame) {
        let size = f.size();
        let Rect {
            x,
            y,
            width: w,
            height: h,
        } = self.panel(size);
        f.fill(Rect::new(0, 0, size.0, size.1), 0, INK);
        f.fill(Rect::new(x, y + 6, w, h), 14, Swatch(0x102326, 0x000000));
        f.fill(Rect::new(x, y, w, h), 14, PAPER);
        for (i, height) in [21, 14, 9].into_iter().enumerate() {
            f.fill(
                Rect::new(x + 21 + i as u32 * 7, y + 14, 5, height),
                2,
                if i == 2 {
                    Swatch(0xcd572c, 0x790e00)
                } else {
                    GREEN
                },
            );
        }
        f.label(
            Rect::new(x + 52, y + 5, 203, 38),
            Font::Heading,
            INK,
            self.title,
        );
        f.label(
            Rect::new(x + w - 183, y + 6, 133, 36),
            Font::Caption,
            MUTED,
            self.context.clone(),
        );
        let close = Rect::new(x + w - 46, y + 7, 34, 34);
        f.fill(close, 7, Swatch(0xe7eeeb, 0xe5ecf8));
        f.label(
            Rect::new(close.x + 10, close.y, 22, 34),
            Font::Heading,
            MUTED,
            "×",
        );
        f.items.push(Item {
            bounds: close,
            name: if self.field.is_some() {
                "Cancel find, Escape"
            } else {
                "Dismiss command palette, Escape"
            }
            .into(),
            selected: false,
            target: Target::DismissPalette,
        });

        let search = Rect::new(x + 16, y + 46, w - 32, 44);
        let accent = if self.invalid {
            Swatch(0xad391e, 0x790e00)
        } else {
            GREEN
        };
        f.fill(search, 8, accent);
        f.fill(search.inset(2), 6, Swatch(0xffffff, 0xffffff));
        f.label(
            Rect::new(x + 32, y + 46, 23, 44),
            Font::Heading,
            accent,
            "›",
        );
        if self.invalid {
            f.label(
                Rect::new(x + 54, y + 46, w - 84, 44),
                Font::Body,
                accent,
                "Use visible text up to 128 bytes. Backspace clears.",
            );
        } else {
            let mut caret = x + 56;
            if self.filter.is_empty() {
                f.label(
                    Rect::new(x + 64, y + 46, w - 96, 44),
                    Font::Body,
                    MUTED,
                    if self.field.is_some() {
                        "Type literal text"
                    } else if self.summary.is_some() {
                        "Filter paths"
                    } else {
                        "Search commands"
                    },
                );
            } else {
                let columns = ((w - 84) / 10) as usize;
                let count = self.filter.chars().count();
                let mut text = String::new();
                if count > columns {
                    text.push('…');
                    text.extend(self.filter.chars().skip(count + 1 - columns));
                } else {
                    text.push_str(&self.filter);
                }
                let cells = text.chars().count() as u32 * 10;
                f.label(Rect::new(caret, y + 46, cells, 44), Font::Source, INK, text);
                caret += cells;
            }
            f.fill(Rect::new(caret, y + 57, 2, 22), 1, GREEN);
        }
        f.items.push(Item {
            target: Target::Filter,
            name: if self.field.is_some() {
                "Find text".into()
            } else if self.summary.is_some() {
                "Filter paths".into()
            } else {
                format!("Filter commands, {}", self.filter)
            },
            bounds: search,
            selected: false,
        });
        if let Some(key) = self.field {
            f.label(
                Rect::new(x + 20, y + 94, w - 174, 44),
                Font::Caption,
                MUTED,
                "Case sensitive   ·   Enter  Find   ·   Esc  Cancel",
            );
            let b = Rect::new(x + w - 126, y + 100, 110, 32);
            let ready = !self.invalid && !self.filter.is_empty();
            f.fill(
                b,
                6,
                if ready {
                    GREEN
                } else {
                    Swatch(0xe7eeeb, 0xe5ecf8)
                },
            );
            f.label(
                Rect::new(b.x + 37, b.y, 70, 32),
                Font::Body,
                if ready { PAPER } else { MUTED },
                "Find",
            );
            if ready {
                f.items.push(Item {
                    bounds: b,
                    target: Target::Command(key),
                    name: format!("{}, Enter", self.title),
                    selected: false,
                });
            }
            return;
        }
        let pane = self.viewport(size);
        let visible = pane.visible();
        if visible.is_empty() {
            f.label(
                Rect::new(x + 32, y + 105, w - 64, 44),
                Font::Body,
                MUTED,
                if self.invalid {
                    "Commands paused"
                } else if self.summary.is_some() {
                    "No matching entries"
                } else {
                    "No matching commands"
                },
            );
        }
        for (n, row) in self
            .picker
            .rows()
            .skip(visible.start)
            .take(visible.len())
            .enumerate()
        {
            let top = pane.row_y(n, false);
            let b = Rect::new(x + 12, top, w - 24, ROW - 2);
            let selected = self.picker.selected() == Some(visible.start + n);
            let ink = if selected {
                PAPER
            } else if row.enabled() {
                INK
            } else {
                MUTED
            };
            let sub = if selected {
                Swatch(0xc5eede, 0xffffff)
            } else {
                MUTED
            };
            if selected {
                f.fill(b, 7, GREEN);
            }
            f.label(
                Rect::new(x + 30, top, 78, b.height),
                Font::Caption,
                sub,
                row.group.to_ascii_uppercase(),
            );
            let hint = row.disabled.unwrap_or(&row.hint);
            let mut right = x + w - 28;
            if !hint.is_empty() {
                let width = hint.chars().count() as u32 * 7 + 18;
                right -= width;
                if row.enabled() {
                    f.fill(
                        Rect::new(right, top + 9, width, 24),
                        5,
                        if selected {
                            Swatch(0x18514e, 0x001c52)
                        } else {
                            Swatch(0xe7eeeb, 0xe5ecf8)
                        },
                    );
                }
                f.label(
                    Rect::new(right + 9, top, width - 11, b.height),
                    Font::Caption,
                    if row.enabled() { ink } else { sub },
                    hint,
                );
            }
            f.label(
                Rect::new(x + 110, top, right - (x + 114), b.height),
                Font::Body,
                ink,
                row.label.clone(),
            );
            if row.enabled() {
                f.items.push(Item {
                    target: Target::Command(row.key),
                    name: format!("{}, {} {}", row.group, row.label, row.hint),
                    selected,
                    bounds: b,
                });
            }
        }
        if let Some(thumb) = pane.thumb() {
            f.fill(thumb, 2, Swatch(0x789893, 0x364257));
        }
        let bottom = y + h - 36;
        f.fill(
            Rect::new(x + 16, bottom - 1, w - 32, 1),
            0,
            Swatch(0xd1ddd9, 0x364257),
        );
        f.label(
            Rect::new(x + 23, bottom, w - 149, 34),
            Font::Caption,
            MUTED,
            self.summary
                .as_deref()
                .unwrap_or("↑ ↓  Move   ·   Enter  Run   ·   Esc  Dismiss"),
        );
        let total = self.picker.rows().len();
        let counter = if total == 0 {
            "0 matches".into()
        } else {
            format!("{}–{} of {}", visible.start + 1, visible.end, total)
        };
        f.label(
            Rect::new(x + w - 102, bottom, 87, 34),
            Font::Caption,
            GREEN,
            counter,
        );
    }
}
