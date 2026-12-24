use super::{Board, Control, Frame, Page, Plan, Position, STAGES, Screen, Stage};
use crate::planning::{CheckState, Task};
use crate::workbench::{
    Font, Item, Rect,
    frame::display_char,
    tabs::shorten,
    theme::{CHROME_BUTTON, GREEN, INK, MUTED, ON_DARK, PAPER, SELECTED, Swatch},
};

const MIST: Swatch = Swatch(0xe5ede9, 0xe7edf8);
const WHITE: Swatch = Swatch(0xffffff, 0xffffff);
const RUST: Swatch = Swatch(0x983615, 0x770c00);
const GOLD: Swatch = Swatch(0xffbc88, 0xffed92);
pub(super) const TRACK: [(&str, Swatch); 5] = [
    ("Backlog", MUTED),
    ("Ready", Swatch(0x345389, 0x002565)),
    ("In progress", Swatch(0x865208, 0x674000)),
    ("Review", Swatch(0x734180, 0x560268)),
    ("Done", GREEN),
];
const TOP: u32 = 124;
const STEP: u32 = 104;

// Drawing and drop resolution share the exact visible lanes and rows.
pub(super) struct Grid {
    first: usize,
    lanes: usize,
    pitch: u32,
    rows: usize,
    bottom: u32,
}

impl Grid {
    pub(super) fn new(board: &Board, (w, h): (u32, u32)) -> Self {
        let lanes = ((w - 24) / 180).min(5) as usize;
        let selected = board
            .plan
            .task(board.selected)
            .map_or(0, |t| t.stage() as usize);
        let first = board
            .lane
            .min(5 - lanes)
            .min(selected)
            .max((selected + 1).saturating_sub(lanes));
        Self {
            first,
            lanes,
            pitch: (w - 24) / lanes as u32,
            rows: ((h - 56 - TOP) / STEP) as usize,
            bottom: h - 52,
        }
    }

    pub(super) fn lane_at(&self, x: u32, y: u32) -> Option<Stage> {
        let i = (x.checked_sub(12)? / self.pitch) as usize;
        (i < self.lanes && (TOP - 8..self.bottom).contains(&y)).then(|| STAGES[self.first + i])
    }

    pub(super) fn gap(
        &self,
        plan: &Plan,
        first: &[usize; 5],
        (x, y): (u32, u32),
    ) -> Option<Position> {
        let stage = self.lane_at(x, y)?;
        let gap = ((y + STEP / 2 - TOP) / STEP) as usize;
        let row = (first[stage as usize] + gap.min(self.rows)).min(plan.column(stage).len());
        Some(Position { stage, row })
    }
}

pub(super) fn button(f: &mut Frame, b: Rect, control: Control, label: &str, color: Swatch) {
    f.fill(b, 5, color);
    f.label(
        Rect::new(b.x + 12, b.y, b.width - 14, b.height),
        Font::Body,
        PAPER,
        label,
    );
    f.items.push(Item {
        target: control.target(),
        bounds: b,
        name: label.into(),
        selected: false,
    });
}

impl Screen {
    pub(in crate::workbench) fn draw(&mut self, f: &mut Frame, active: bool) {
        let (w, h) = f.size();
        let focus = match self {
            Self::Active(b) => b.focus,
            _ => Control::Editor,
        };
        f.reset(active.then_some(focus.target()));
        f.fill(Rect::new(0, 0, w, h), 0, PAPER);
        f.fill(Rect::new(0, 0, w, 60), 0, INK);
        match self {
            Self::Diagram(d) => d.draw(f, active),
            Self::Active(b) => match b.page {
                Page::Grid if b.map.is_some() => b.draw_map(f, active),
                Page::Convert(id) => b.draw_convert(f, id),
                Page::Grid => b.draw_grid(f),
                Page::New(ref form) => form.draw(f, b.focus, b.map.is_some()),
                Page::Leave => b.draw_leave(f),
                _ => b.draw_details(f),
            },
            _ => {
                let msg = match self {
                    Self::Unavailable => {
                        "Board unavailable. Check private storage and plan format."
                    }
                    Self::Publish(..) | Self::Waiting(Some(_)) => "Saving board...",
                    _ => "Opening board...",
                };
                f.label(
                    Rect::new(18, 0, 210, 60),
                    Font::Heading,
                    PAPER,
                    "Project board",
                );
                f.label(Rect::new(18, 92, w - 36, 36), Font::Body, INK, msg);
                if matches!(self, Self::Unavailable) {
                    button(
                        f,
                        Rect::new(w - 110, 13, 92, 34),
                        Control::Editor,
                        "Editor",
                        CHROME_BUTTON,
                    );
                }
            }
        }
    }
}

fn clean(text: &str) -> String {
    text.chars().map(display_char).collect()
}

impl Board {
    fn draw_grid(&mut self, f: &mut Frame) {
        let (w, h) = f.size();
        let grid = Grid::new(self, (w, h));
        self.lane = grid.first;
        f.label(
            Rect::new(18, 0, if w < 660 { 70 } else { 152 }, 60),
            Font::Heading,
            PAPER,
            if w < 660 { "Board" } else { "Project board" },
        );
        let tag = if self.failed {
            "Save failed"
        } else if self.dirty {
            "Unsaved"
        } else if self.sample {
            "Sample"
        } else {
            "Saved"
        };
        f.label(
            Rect::new(if w < 660 { 88 } else { 178 }, 0, 76, 60),
            Font::Caption,
            if self.dirty { GOLD } else { ON_DARK },
            tag,
        );
        if !self.failed {
            button(
                f,
                Rect::new(w - 319, 13, 88, 34),
                Control::New,
                "New card",
                CHROME_BUTTON,
            );
        }
        if w >= 590 {
            button(
                f,
                Rect::new(w - 431, 13, 103, 34),
                Control::Map,
                "Mind map",
                CHROME_BUTTON,
            );
        } else {
            button(
                f,
                Rect::new(10, h - 37, 64, 32),
                Control::Map,
                "Map",
                CHROME_BUTTON,
            );
        }
        if w >= 940 && !self.failed {
            f.label(
                Rect::new(265, 0, w - 704, 60),
                Font::Caption,
                ON_DARK,
                format!("{} cards   /   Ctrl+M   Mind map", self.plan.tasks().len()),
            );
        }
        if !self.failed && (self.dirty || self.sample) {
            button(
                f,
                Rect::new(w - 222, 13, 112, 34),
                Control::Save,
                "Save board",
                GREEN,
            );
        }
        button(
            f,
            Rect::new(w - 100, 13, 82, 34),
            Control::Editor,
            "Editor",
            CHROME_BUTTON,
        );
        let selected = self.plan.position(self.selected).ok();
        for i in 0..grid.lanes {
            let n = grid.first + i;
            let stage = STAGES[n];
            let (name, tone) = TRACK[n];
            let x = 16 + grid.pitch * i as u32;
            let width = grid.pitch - 8;
            let col = self.plan.column(stage);
            let len = col.len();
            let first = &mut self.first[n];
            *first = (*first).min(len.saturating_sub(grid.rows));
            if let Some(pos) = selected.filter(|pos| pos.stage == stage) {
                *first = (*first)
                    .min(pos.row)
                    .max((pos.row + 1).saturating_sub(grid.rows));
            }
            f.fill(Rect::new(x, 76, width, grid.bottom - 80), 7, MIST);
            f.fill(Rect::new(x, 76, width, 4), 2, tone);
            f.label(
                Rect::new(x + 10, 83, width - 48, 31),
                Font::Body,
                tone,
                name,
            );
            f.label(
                Rect::new(x + width - 35, 83, 34, 31),
                Font::Caption,
                tone,
                len.to_string(),
            );
            if len == 0 {
                f.label(
                    Rect::new(x + 14, TOP, width - 24, 58),
                    Font::Caption,
                    MUTED,
                    "Drop a card here",
                );
            }
            for (r, task) in col.skip(*first).take(grid.rows).enumerate() {
                let b = Rect::new(x + 6, TOP + STEP * r as u32, width - 12, STEP - 10);
                card(f, b, task, self.selected == task.id(), tone);
            }
            if len > grid.rows {
                let track = grid.bottom - TOP - 8;
                let height = (track * grid.rows as u32 / len as u32).max(6);
                let top = (track - height) * *first as u32 / (len - grid.rows) as u32;
                f.fill(Rect::new(x + width - 4, TOP + top, 3, height), 1, tone);
            }
            if let Some(p) = self
                .drag
                .as_ref()
                .and_then(|d| d.gap)
                .filter(|p| p.stage == stage)
            {
                let y = TOP + STEP * (p.row - *first) as u32 - 7;
                f.fill(Rect::new(x + 3, y, width - 6, 5), 2, GREEN);
            }
        }
        f.fill(Rect::new(0, h - 42, w, 42), 0, INK);
        let hint = if self.failed {
            "Save refused. Inspect this copy before discarding and reopening."
        } else if self.drag.is_some() {
            "Drop on a gap to move    ·    Esc cancels"
        } else if w >= 830 {
            "Tab   Select card       Arrows   Move       Home / End   Reorder       Enter   Details       Esc   Editor"
        } else {
            "Tab   Select    Arrows   Move    Enter   Details    Esc   Editor"
        };
        let left = if w < 590 { 82 } else { 18 };
        f.label(
            Rect::new(left, h - 42, w - left - 105, 42),
            Font::Caption,
            PAPER,
            hint,
        );
        if grid.lanes < 5 && !self.failed {
            button(
                f,
                Rect::new(w - 98, h - 37, 38, 32),
                Control::Previous,
                "←",
                CHROME_BUTTON,
            );
            button(
                f,
                Rect::new(w - 52, h - 37, 38, 32),
                Control::Next,
                "→",
                CHROME_BUTTON,
            );
        } else if !self.failed {
            f.label(
                Rect::new(w - 95, h - 42, 88, 42),
                Font::Caption,
                ON_DARK,
                "5 stages",
            );
        }
    }

    fn draw_leave(&self, f: &mut Frame) {
        let (w, h) = f.size();
        let width = (w - 40).min(600);
        let x = (w - width) / 2;
        f.label(
            Rect::new(18, 0, w - 36, 60),
            Font::Heading,
            PAPER,
            "Unsaved board",
        );
        f.label(
            Rect::new(x, 88, width, 40),
            Font::Heading,
            INK,
            "Leave this working copy?",
        );
        f.label(
            Rect::new(x, 132, width, 36),
            Font::Body,
            INK,
            if self.failed {
                "Save failed. Check storage before opening another copy."
            } else {
                "Go back and use Ctrl+S to save the board and map."
            },
        );
        f.label(
            Rect::new(x, 170, width, 32),
            Font::Caption,
            MUTED,
            "Discard leaves the saved plan and editor files untouched.",
        );
        button(
            f,
            Rect::new(x, h - 78, 112, 36),
            Control::Back,
            "Go back",
            GREEN,
        );
        button(
            f,
            Rect::new(x + width - 166, h - 78, 166, 36),
            Control::Discard,
            "Discard changes",
            RUST,
        );
    }
}

fn card(f: &mut Frame, b: Rect, t: &Task, selected: bool, tone: Swatch) {
    let status = t.card_status();
    let bg = if selected { SELECTED } else { WHITE };
    f.fill(b, 6, bg);
    let x = b.x + 12;
    let width = b.width - 22;
    let title = clean(t.title());
    let number = format!("#{}", t.id().number());
    f.label(Rect::new(x, b.y + 6, 54, 22), Font::Caption, tone, &number);
    if status.blocked {
        f.label(
            Rect::new(x + width - 60, b.y + 6, 62, 22),
            Font::Caption,
            RUST,
            "Blocked",
        );
    }
    f.label(
        Rect::new(x, b.y + 28, width, 28),
        Font::Body,
        INK,
        shorten(&title, (width / 8) as usize),
    );
    let summary = if t.checks().is_empty() {
        "No checks".to_owned()
    } else {
        format!("{}/{} verified", status.verified, t.checks().len())
    };
    f.label(
        Rect::new(x, b.y + 60, width, 24),
        Font::Caption,
        MUTED,
        &summary,
    );
    if !t.checks().is_empty() {
        let left = x + 85;
        let span = width - 85;
        f.fill(Rect::new(left, b.y + 70, span, 4), 2, MIST);
        let done = span * status.verified as u32 / t.checks().len() as u32;
        if done > 0 {
            f.fill(Rect::new(left, b.y + 70, done, 4), 2, GREEN);
        }
    }
    f.items.push(Item {
        bounds: b,
        target: Control::Card(t.id()).target(),
        name: format!("{number} {title}, {summary}"),
        selected,
    });
}

impl Board {
    fn draw_details(&mut self, f: &mut Frame) {
        let (w, h) = f.size();
        let Ok(t) = self.plan.task(self.selected) else {
            return;
        };
        let confirm = if let Page::Complete(prompt) = &self.page {
            prompt
                .task(&self.plan)
                .ok()
                .filter(|card| card.id() == t.id())
                .map(|_| prompt.destination())
        } else {
            None
        };
        let width = (w - 44).min(908);
        let x = (w - width) / 2;
        let heading = if confirm.is_some() {
            "Mark card done?"
        } else {
            "Card details"
        };
        f.label(
            Rect::new(x, 0, width - 153, 60),
            Font::Heading,
            PAPER,
            format!("{heading}   #{}", t.id().number()),
        );
        f.label(
            Rect::new(x + width - 136, 0, 136, 60),
            Font::Body,
            ON_DARK,
            TRACK[t.stage() as usize].0,
        );
        let note = match confirm {
            Some(dest) => format!(
                "Done, row {}   ·   Blockers and open checks will remain.",
                dest.row + 1
            ),
            None => "Card position and review outcomes are independent.".into(),
        };
        f.label(
            Rect::new(x, 62, width, 42),
            Font::Body,
            if confirm.is_some() { RUST } else { MUTED },
            note,
        );

        let rows = detail_rows(t, (width - 140) as usize);
        let limit = ((h - 168) / 28) as usize;
        self.scroll = self.scroll.min(rows.len().saturating_sub(limit));
        for (i, (key, value, color)) in rows.iter().skip(self.scroll).take(limit).enumerate() {
            let y = 104 + 28 * i as u32;
            f.fill(Rect::new(x, y, 120, 27), 2, MIST);
            f.label(Rect::new(x + 9, y, 109, 27), Font::Caption, *color, *key);
            f.label(
                Rect::new(x + 135, y, width - 135, 27),
                Font::Code,
                INK,
                value,
            );
        }
        let y = h - 49;
        if rows.len() > limit {
            button(
                f,
                Rect::new(x, y, 43, 34),
                Control::Previous,
                "↑",
                CHROME_BUTTON,
            );
            button(
                f,
                Rect::new(x + 49, y, 43, 34),
                Control::Next,
                "↓",
                CHROME_BUTTON,
            );
            f.label(
                Rect::new(x + 99, y, width - 353, 34),
                Font::Caption,
                MUTED,
                format!("{} / {}", self.scroll + limit, rows.len()),
            );
        } else if width >= 610 {
            f.label(
                Rect::new(x, y, 253, 34),
                Font::Caption,
                MUTED,
                "Tab   Choose     Enter   Confirm     Esc   Back",
            );
        }
        let right = x + width;
        if confirm.is_some() {
            button(
                f,
                Rect::new(right - 247, y, 103, 34),
                Control::Confirm,
                "Mark done",
                GREEN,
            );
            button(
                f,
                Rect::new(right - 111, y, 111, 34),
                Control::Back,
                "Cancel",
                CHROME_BUTTON,
            );
        } else {
            button(
                f,
                Rect::new(right - 247, y, 101, 34),
                Control::Back,
                "Board",
                CHROME_BUTTON,
            );
            if self.can_finish() {
                button(
                    f,
                    Rect::new(right - 138, y, 138, 34),
                    Control::Finish,
                    "Move to Done...",
                    GREEN,
                );
            }
        }
    }
}

fn detail_rows(t: &Task, pixels: usize) -> Vec<(&'static str, String, Swatch)> {
    let mut rows = Vec::new();
    // The plan limits each field and the number of checks and links.
    // Wrap values separately so user text cannot supply its own status label.
    let mut field = |label: &'static str, text: &str, color: Swatch| {
        let mut line = String::new();
        let mut used = 0;
        for c in text.chars().map(display_char) {
            let advance = if c.is_ascii() { 10 } else { 20 };
            if used + advance > pixels {
                rows.push((label, std::mem::take(&mut line), color));
                used = 0;
            }
            line.push(c);
            used += advance;
        }
        rows.push((label, line, color));
    };
    field("Title", t.title(), GREEN);
    field("Goal", t.goal(), GREEN);
    field(
        "Blocker",
        t.blocker().unwrap_or("None"),
        if t.blocker().is_some() { RUST } else { MUTED },
    );
    let status = t.card_status();
    let outcome = status
        .last_outcome
        .map_or_else(|| "No linked attempt".to_owned(), |o| format!("{o:?}"));
    field("Last outcome", &outcome, MUTED);
    if t.checks().is_empty() {
        field("Checks", "None", MUTED);
    }
    for check in t.checks() {
        match check.state() {
            CheckState::Pending => field("Pending", check.text(), MUTED),
            CheckState::Verified => field("Verified", check.text(), GREEN),
            CheckState::Unresolved(reason) => {
                field("Unresolved", check.text(), RUST);
                field("Reason", reason, RUST);
            }
        }
    }
    for link in t.links() {
        field(
            "File link",
            &format!(
                "{}   r{}   bytes {}..{}",
                link.path().to_string_lossy(),
                link.revision(),
                link.span().start,
                link.span().end
            ),
            MUTED,
        );
    }
    rows
}
