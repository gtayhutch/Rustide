use super::*;
use crate::workbench::{Font, Frame, Item, PaneLayout, Rect, tabs::shorten};

const INK: u32 = 0x182e33;
const GREEN: u32 = 0x07685f;
const PAPER: u32 = 0xfafbf8;
const DIM: u32 = 0x4a6464;
const LINE: u32 = 0xd1deda;
const MINT: u32 = 0xd3ede3;
const RUST: u32 = 0xa23f25;
const WHITE: u32 = 0xffffff;

fn control(f: &mut Frame, b: Rect, id: RecoveryControl, name: String, selected: bool) {
    let target = Target::Recovery(id);
    if f.focus == Some(target) {
        // Two-tone inset remains distinct on both light and dark surfaces.
        for (n, color) in [(0, WHITE), (1, 0xd05120)] {
            let r = b.inset(n);
            for (x, y, w, h) in [
                (r.x, r.y, r.width, 1),
                (r.x, r.y + r.height - 1, r.width, 1),
                (r.x, r.y, 1, r.height),
                (r.x + r.width - 1, r.y, 1, r.height),
            ] {
                f.fill(Rect::new(x, y, w, h), 0, color);
            }
        }
    }
    f.items.push(Item {
        target,
        bounds: b,
        name,
        selected,
    });
}

fn button(f: &mut Frame, b: Rect, id: RecoveryControl, text: &str, bg: u32, fg: u32) {
    f.fill(b, 6, bg);
    f.label(
        Rect::new(b.x + 12, b.y, b.width - 16, b.height),
        Font::Body,
        fg,
        text,
    );
    control(f, b, id, text.into(), false);
}

impl Center {
    pub(super) fn viewport(&self, (w, h): (u32, u32)) -> PaneLayout {
        let width = (w * 36 / 100).min(420);
        let mut pane = PaneLayout::new(
            Rect::new(0, 56, width, h - 90),
            102,
            if h < 480 { 55 } else { 70 },
            5,
        );
        pane.fit(self.rows.len(), self.top);
        if !self.rows.is_empty() {
            pane.reveal(self.selected);
        }
        pane
    }

    pub(in crate::workbench) fn draw(&self, f: &mut Frame) {
        if let Some(view) = &self.comparison {
            view.draw(f);
            return;
        }
        if let Some(decision) = self.decision {
            self.confirmation(f, decision);
            return;
        }
        let (w, h) = f.size();
        f.fill(Rect::new(0, 0, w, h), 0, PAPER);
        f.fill(Rect::new(0, 0, w, 56), 0, INK);
        for (i, height) in [22, 15, 9].into_iter().enumerate() {
            f.fill(Rect::new(20 + i as u32 * 7, 17, 5, height), 2, 0xffac7e);
        }
        f.label(
            Rect::new(56, 0, 215, 56),
            Font::Heading,
            WHITE,
            "Recovery center",
        );
        if w >= 720 {
            f.label(
                Rect::new(269, 0, w - 470, 56),
                Font::Body,
                0xb5cec6,
                "Private workspace",
            );
        }
        button(
            f,
            Rect::new(w - 199, 10, 90, 36),
            Refresh,
            "Refresh",
            0x2e5054,
            WHITE,
        );
        button(f, Rect::new(w - 98, 10, 82, 36), Close, "Close", MINT, INK);

        let pane = self.viewport((w, h));
        let split = pane.bounds().width;
        f.fill(pane.bounds(), 0, 0xecf1ef);
        f.fill(Rect::new(split, 56, 1, h - 90), 0, LINE);
        let visible = pane.visible();
        let count = if self.rows.len() == 1 {
            "1 item".to_owned()
        } else if visible.len() == self.rows.len() {
            format!("{} items", visible.len())
        } else {
            format!(
                "{}–{} of {}",
                visible.start + 1,
                visible.end,
                self.rows.len()
            )
        };
        f.label(Rect::new(20, 57, 57, 44), Font::Caption, DIM, "INBOX");
        f.label(
            Rect::new(split - 92, 57, 85, 44),
            Font::Caption,
            GREEN,
            count,
        );
        for (n, i) in visible.enumerate() {
            let entry = &self.rows[i];
            let b = Rect::new(10, pane.row_y(n, false), split - 23, pane.row_height());
            let active = i == self.selected;
            let top = b.y + (b.height - 46) / 2;
            f.fill(b, 8, if active { MINT } else { WHITE });
            if active {
                f.fill(Rect::new(16, top + 3, 4, 40), 2, GREEN);
            }
            let color = if entry.choices.is_empty() {
                RUST
            } else {
                GREEN
            };
            f.label(
                Rect::new(30, top, b.width - 24, 20),
                Font::Caption,
                color,
                entry.category,
            );
            f.label(
                Rect::new(30, top + 20, b.width - 24, 26),
                Font::Body,
                INK,
                shorten(&entry.name, ((b.width - 24) / 9) as usize),
            );
            control(
                f,
                b,
                Row(i),
                format!(
                    "{}, {}, {}, {}, {}",
                    entry.category, entry.name, entry.identity, entry.detail, entry.note
                ),
                active,
            );
        }
        if let Some(thumb) = pane.thumb() {
            f.fill(thumb, 2, 0x759891);
        }
        if let Some(entry) = self.rows.get(self.selected) {
            entry.details(f, split);
        } else {
            f.label(
                Rect::new(split + 22, 100, w - split - 32, 38),
                Font::Heading,
                INK,
                "No pending items",
            );
            f.label(
                Rect::new(split + 22, 144, w - split - 32, 36),
                Font::Body,
                DIM,
                "Live work stays in the editor.",
            );
        }
        f.fill(Rect::new(0, h - 34, w, 34), 0, 0xdfe9e5);
        let text = if self.status.is_empty() {
            "↑ ↓  Select     ·     Tab  Actions     ·     Esc  Close"
        } else {
            self.status
        };
        f.label(Rect::new(18, h - 34, w - 36, 34), Font::Caption, INK, text);
        if w >= 800 {
            f.label(
                Rect::new(w - 258, h - 34, 246, 34),
                Font::Caption,
                DIM,
                "Offline   /   No automatic recovery",
            );
        }
    }

    fn confirmation(&self, f: &mut Frame, decision: RecoveryDecision) {
        let entry = &self.rows[self.selected];
        if let Some(destination) = &self.destination {
            rescue_summary(f, entry, &destination.relative);
            return;
        }
        let (w, h) = f.size();
        let width = (w - 24).min(600);
        let x = (w - width) / 2;
        let y = (h - 300) / 2;
        let left = x + 20;
        let span = width - 40;
        let color = if decision == Discard { RUST } else { GREEN };
        f.fill(Rect::new(0, 0, w, h), 0, INK);
        f.fill(Rect::new(x, y, width, 300), 12, PAPER);
        let (title, effect) = match decision {
            InspectDisk => (
                "Compare with disk",
                "Type the matching workspace-relative path.",
            ),
            Rescue => ("Rescue draft", "Enter a new workspace-relative file name."),
            Restore => (
                "Restore draft?",
                "Type the relative path. Disk stays unchanged.",
            ),
            Discard if entry.change.is_some() => (
                "Discard draft?",
                "Permanently delete this draft and its older recovery.",
            ),
            Discard => (
                "Discard pending result?",
                "Remove this private result. Saved history stays intact.",
            ),
            Publish => (
                "Publish to card history?",
                "Record this outcome only. Reload the board afterwards.",
            ),
            Acknowledge => (
                "Acknowledge interruption?",
                "Clear only this notice. The run will not resume.",
            ),
        };
        f.label(
            Rect::new(left, y + 6, span, 36),
            Font::Heading,
            color,
            title,
        );
        f.label(Rect::new(left, y + 42, span, 24), Font::Body, INK, effect);
        for (i, line) in entry
            .name
            .chars()
            .collect::<Vec<_>>()
            .chunks(40)
            .enumerate()
        {
            f.label(
                Rect::new(left, y + 69 + i as u32 * 21, line.len() as u32 * 10, 21),
                Font::Source,
                INK,
                line.iter().collect::<String>(),
            );
        }
        if self.entering_path() {
            let b = Rect::new(left, y + 143, span, 40);
            f.fill(b, 5, if self.invalid { RUST } else { GREEN });
            f.fill(b.inset(2), 4, WHITE);
            let text = if self.invalid {
                "Invalid input. Backspace to clear.".into()
            } else if self.typed.is_empty() {
                "Workspace-relative file name".into()
            } else {
                let mut tail: Vec<_> = self.typed.chars().rev().take(38).collect();
                tail.reverse();
                tail.push('│');
                tail.into_iter().collect::<String>()
            };
            f.label(
                Rect::new(left + 10, b.y, text.chars().count() as u32 * 10, b.height),
                Font::Source,
                INK,
                text,
            );
            let purpose = if decision == Rescue {
                "New file for"
            } else {
                "Type"
            };
            control(
                f,
                b,
                Path,
                format!("{purpose} {}, entered {}", entry.name, self.typed),
                false,
            );
        } else {
            f.label(
                Rect::new(left, y + 143, span, 24),
                Font::Body,
                INK,
                &entry.identity,
            );
            f.label(
                Rect::new(left, y + 168, span, 22),
                Font::Caption,
                DIM,
                &entry.detail,
            );
        }
        // Keep confirm entirely above the original buttons at every height.
        // A second click at the same point can never authorize the action.
        button(
            f,
            Rect::new(left, y + 202, 112, 34),
            Cancel,
            "Cancel",
            LINE,
            INK,
        );
        if self.action() == Some(ReviewPath) {
            // Keep Review and Create horizontally separate across the
            // worker round trip, even at the smallest supported width.
            button(
                f,
                Rect::new(left + 124, y + 202, 126, 34),
                ReviewPath,
                "Review name",
                GREEN,
                WHITE,
            );
        } else if self.action() == Some(Confirm) {
            button(
                f,
                Rect::new(left + span - 149, y + 202, 149, 34),
                Confirm,
                decision.label(),
                color,
                WHITE,
            );
        }
        f.label(
            Rect::new(left, y + 248, span, 36),
            Font::Caption,
            if self.path_error.is_some() { RUST } else { DIM },
            self.path_error.unwrap_or(match decision {
                InspectDisk => "Read one snapshot. No file or draft will change.",
                Rescue => "Use an existing folder. Review the name before creating.",
                _ => entry.note,
            }),
        );
    }
}

impl Entry {
    fn details(&self, f: &mut Frame, split: u32) {
        let (w, h) = f.size();
        let roomy = h >= 510 && w >= 740;
        let pad = if roomy { 32 } else { 14 };
        let x = split + pad;
        let span = w - x - pad;
        let y = 56 + pad;
        let color = if self.choices.is_empty() { RUST } else { GREEN };
        let category_width = if self.can_compare() {
            button(
                f,
                Rect::new(x + span - 200, y - 6, 90, 30),
                Compare,
                "Compare",
                MINT,
                GREEN,
            );
            button(
                f,
                Rect::new(x + span - 104, y - 6, 104, 30),
                Choose(InspectDisk),
                "Read disk…",
                MINT,
                GREEN,
            );
            span - 208
        } else {
            span
        };
        f.label(
            Rect::new(x, y, category_width, 20),
            Font::Caption,
            color,
            if category_width < 100 {
                "DRAFT".to_owned()
            } else {
                self.category.to_uppercase()
            },
        );
        f.label(
            Rect::new(x, y + 23, span, 32),
            Font::Heading,
            INK,
            shorten(&self.name, (span / 13) as usize),
        );
        f.label(
            Rect::new(x, y + 56, span, 22),
            Font::Body,
            DIM,
            &self.identity,
        );
        let action = h - 74;
        if let Some(DraftExcerpt { lines, .. }) = &self.change
            && h >= 405
        {
            let step = if roomy { 84 } else { 48 };
            let first = y + if roomy { 108 } else { 82 };
            for (i, (label, bg, ink)) in [("Saved", 0xf3ebe5, RUST), ("Draft", 0xe1efe9, GREEN)]
                .into_iter()
                .enumerate()
            {
                let at = first + i as u32 * step;
                f.fill(Rect::new(x, at, span, step - 4), 6, bg);
                f.label(
                    Rect::new(x + 12, at + 2, span - 24, 20),
                    Font::Caption,
                    ink,
                    label,
                );
                let text = shorten(&lines[i], ((span - 24) / 10) as usize);
                if !text.is_empty() {
                    f.label(
                        Rect::new(
                            x + 12,
                            at + if roomy { 31 } else { 21 },
                            text.chars().count() as u32 * 10,
                            22,
                        ),
                        Font::Source,
                        INK,
                        text,
                    );
                }
            }
            if roomy {
                f.label(
                    Rect::new(x, first + 2 * step, span, 26),
                    Font::Caption,
                    DIM,
                    "Excerpt at the first change",
                );
            }
        } else {
            f.label(
                Rect::new(x, y + 82, span, 24),
                Font::Caption,
                INK,
                &self.detail,
            );
        }
        f.label(
            Rect::new(x, action - 36, span, 28),
            Font::Caption,
            color,
            self.note,
        );
        let step = if self.choices.len() == 3 {
            ((span + 8) / 3).min(132)
        } else {
            132
        };
        for (i, &choice) in self.choices.iter().enumerate() {
            let b = Rect::new(x + (i as u32) * step, action, step - 8, 34);
            let (bg, fg) = if choice == Discard {
                (0xf5e5df, RUST)
            } else {
                (GREEN, WHITE)
            };
            button(f, b, Choose(choice), choice.label(), bg, fg);
        }
    }
}

fn rescue_summary(f: &mut Frame, entry: &Entry, destination: &str) {
    let (w, h) = f.size();
    let width = (w - 24).min(600);
    let height = (h - 20).min(390);
    let x = (w - width) / 2;
    let y = (h - height) / 2;
    let roomy = height == 390;
    // At 480 px leave 440 for the label, forty cells and a right margin.
    // Two 120-byte paths can each take three rows at the minimum size.
    let pad = if width >= 540 { 24 } else { 8 };
    let left = x + pad;
    let span = width - 2 * pad;
    f.fill(Rect::new(0, 0, w, h), 0, INK);
    f.fill(Rect::new(x, y + 5, width, height), 12, 0x102326);
    f.fill(Rect::new(x, y, width, height), 12, PAPER);
    let head = y + if roomy { 16 } else { 4 };
    f.label(
        Rect::new(left, head, span, 30),
        Font::Heading,
        INK,
        "Rescue draft to a new file?",
    );
    if roomy {
        f.label(
            Rect::new(left, head + 31, span, 25),
            Font::Body,
            DIM,
            "The original file and private draft will stay unchanged.",
        );
    }
    let warning = entry.damaged;
    f.label(
        Rect::new(left, head + if roomy { 64 } else { 30 }, span, 19),
        Font::Caption,
        if warning { RUST } else { DIM },
        if warning {
            format!("{}   ·   Draft may be older", entry.identity)
        } else {
            entry.identity.clone()
        },
    );
    let first = y + if roomy { 108 } else { 56 };
    let pitch = if roomy { 82 } else { 69 };
    let indent = if width >= 540 { 84 } else { 34 };
    let cols = ((span - indent - 6) / 10) as usize;
    debug_assert!(cols >= 40);
    for (i, (label, path, bg, fg)) in [
        (
            if indent == 84 { "Draft" } else { "From" },
            entry.name.as_str(),
            0xe8eeec,
            DIM,
        ),
        (
            if indent == 84 { "New file" } else { "To" },
            destination,
            MINT,
            GREEN,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let at = first + i as u32 * pitch;
        let row = pitch - 5;
        f.fill(Rect::new(left, at, span, row), 6, bg);
        let inset = if indent == 84 { 14 } else { 4 };
        f.label(
            Rect::new(left + inset, at, indent - inset, row),
            Font::Caption,
            fg,
            label,
        );
        let lines = path.chars().count().div_ceil(cols) as u32;
        let top = at + (row - 20 * lines) / 2;
        let mut chars = path.chars();
        for n in 0..lines {
            let line: String = chars.by_ref().take(cols).collect();
            f.label(
                Rect::new(
                    left + indent,
                    top + n * 20,
                    line.chars().count() as u32 * 10,
                    20,
                ),
                Font::Source,
                INK,
                line,
            );
        }
    }
    let action = y + height - 98;
    button(
        f,
        Rect::new(left, action, 112, 34),
        Cancel,
        "Cancel",
        LINE,
        INK,
    );
    let b = Rect::new(left + span - 140, action, 140, 34);
    f.fill(b, 6, GREEN);
    f.label(
        Rect::new(b.x + 16, b.y, b.width - 20, b.height),
        Font::Body,
        WHITE,
        "Create file",
    );
    control(
        f,
        b,
        Confirm,
        format!(
            "Create workspace file {destination} from {}, {}. Keep the private draft.",
            entry.name, entry.identity
        ),
        false,
    );
    f.label(
        Rect::new(left, action + 46, span, 26),
        Font::Caption,
        DIM,
        "The new file may appear in search and source control.",
    );
}
