//! Presentation and input only. A choice is never an approval handle.
use super::{
    Font, Frame, Input, Item, Key, Rect, Target, Workbench,
    theme::{GREEN, INK, MUTED, ON_DARK, PAPER, SELECTED, Swatch},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Open,
    Back,
    Run,
    Cancel,
    Reject,
    Accept,
    Apply,
    Fresh,
}

impl Choice {
    fn label(self) -> &'static str {
        match self {
            Self::Open => "Review",
            Self::Back => "Editor",
            Self::Run => "Start run",
            Self::Cancel => "Cancel",
            Self::Reject => "Reject",
            Self::Accept => "Accept...",
            Self::Apply => "Apply edit",
            Self::Fresh => "Fresh run",
        }
    }

    fn target(self) -> Target {
        Target::Command(Key::Agent(self))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Disclosure,
    Running,
    Ready,
    Confirm,
    Cancelled,
    Rejected,
    Outdated,
    Applied,
    NoMatch,
    Conflict,
    Failed,
}

/// The host supplies a bounded, single-line comparison from the review diff.
pub struct Screen {
    pub phase: Phase,
    pub goal: &'static str,
    pub revision: u64,
    pub offset: usize,
    pub original: String,
    pub proposed: String,
    pub step: usize,
    pub total: usize,
    pub usage: String,
    pub warning: bool,
    document: String,
    selected: usize,
}

impl Screen {
    pub fn new(phase: Phase, goal: &'static str) -> Self {
        Self {
            phase,
            goal,
            revision: 0,
            offset: 0,
            original: String::new(),
            proposed: String::new(),
            step: 0,
            total: 0,
            usage: String::new(),
            warning: false,
            document: String::new(),
            selected: 0,
        }
    }

    fn choices(&self) -> &'static [Choice] {
        use Choice::*;
        match self.phase {
            Phase::Disclosure => &[Back, Run],
            Phase::Running => &[Cancel],
            Phase::Ready => &[Back, Reject, Accept],
            Phase::Confirm => &[Back, Apply],
            Phase::Outdated | Phase::Cancelled | Phase::Rejected => &[Back, Fresh],
            _ => &[Back],
        }
    }

    pub(super) fn focus(&self) -> Target {
        self.choices()[self.selected].target()
    }
}

impl Workbench<'_> {
    pub fn show_review(&mut self, screen: Option<Screen>) {
        self.pressed = None;
        self.agent_choice = None;
        self.agent = screen.map(|mut view| {
            view.document = self.source_name().unwrap_or_default().to_owned();
            Box::new(view)
        });
        self.refresh();
    }

    pub fn review_phase(&self) -> Option<Phase> {
        self.agent.as_ref().map(|s| s.phase)
    }
    pub fn take_review_choice(&mut self) -> Option<Choice> {
        self.agent_choice.take()
    }

    pub(super) fn review_input(&mut self, input: Input, held: Option<Target>) {
        let Some(screen) = &mut self.agent else {
            return;
        };
        let choices = screen.choices();
        let target = match input {
            Input::Press { x, y } => {
                if held.is_none() {
                    self.pressed = self.frame.hit(x, y);
                }
                return;
            }
            Input::Move { .. } => {
                self.pressed = held;
                return;
            }
            Input::Release { x, y } => held.filter(|&id| self.frame.hit(x, y) == Some(id)),
            Input::Activate(id) => Some(id),
            Input::Key(Key::Tab | Key::Right | Key::Down) => {
                screen.selected = (screen.selected + 1) % choices.len();
                None
            }
            Input::Key(Key::BackTab | Key::Left | Key::Up) => {
                screen.selected = (screen.selected + choices.len() - 1) % choices.len();
                None
            }
            Input::Key(Key::Enter) => Some(screen.focus()),
            Input::Key(Key::Escape) => Some(choices[0].target()),
            Input::Key(Key::Agent(Choice::Accept)) => Some(Choice::Accept.target()),
            _ => None,
        };
        if let Some(Target::Command(Key::Agent(choice))) = target
            && choices.contains(&choice)
        {
            self.agent_choice = Some(choice);
        }
        self.refresh();
    }
}

const RUST: Swatch = Swatch(0x933d24, 0x780c00);
const REMOVED: Swatch = Swatch(0xfbe9df, 0xffe7e0);
const BORDER: Swatch = Swatch(0xcad9d4, 0x182238);

impl Screen {
    pub(super) fn draw(&self, f: &mut Frame) {
        use Phase::*;
        let (w, h) = f.size();
        let compact = h < 450;
        let margin = 16.max((w.saturating_sub(900)) / 2);
        let width = w - 2 * margin;
        let top = if compact { 42 } else { 60 };
        let y = top + if compact { 4 } else { 22 };
        f.fill(Rect::new(0, 0, w, h), 0, PAPER);
        f.fill(Rect::new(0, 0, w, top), 0, INK);
        f.label(
            Rect::new(margin, 0, 200, top),
            Font::Heading,
            PAPER,
            "Agent review",
        );
        if width >= 540 {
            f.label(
                Rect::new(margin + 170, 0, width - 370, top),
                Font::Body,
                ON_DARK,
                &self.document,
            );
        }
        f.label(
            Rect::new(w - margin - 188, 0, 188, top),
            Font::Body,
            ON_DARK,
            "Scripted provider   /   Local",
        );
        let (title, detail) = match self.phase {
            Disclosure => (
                "Review shared context",
                "Only the goal and text below go to the local script. No network.",
            ),
            Running => (
                "Running locally",
                "The scripted provider is preparing an edit. Esc cancels.",
            ),
            Ready => (
                "Proposed edit",
                "Accept changes the editor only. Saving is separate.",
            ),
            Confirm => (
                "Apply this edit?",
                "This changes the editor only. No file is saved. Esc backs out.",
            ),
            Applied => (
                "Edit applied",
                "Buffer updated. Return to the editor and press Ctrl+Z to undo.",
            ),
            Rejected => (
                "Proposal rejected",
                "The proposal was discarded. No changes were applied.",
            ),
            Cancelled => ("Run cancelled", "The run stopped without applying an edit."),
            Outdated => (
                "Outdated proposal",
                "The file changed. Review the new context before starting again.",
            ),
            Conflict => (
                "Outdated proposal",
                "Return to the editor and resolve the disk change first.",
            ),
            NoMatch => (
                "No matching condition",
                "Select service_started or place the caret in the sample file.",
            ),
            Failed => (
                "Review unavailable",
                "Check the document and recovery storage before retrying.",
            ),
        };
        let tone = if matches!(self.phase, Outdated | Conflict | Failed | NoMatch) {
            RUST
        } else {
            GREEN
        };
        f.label(Rect::new(margin, y, width, 30), Font::Heading, tone, title);
        f.label(
            Rect::new(margin, y + 30, width, 23),
            Font::Caption,
            INK,
            detail,
        );
        let body = y + if compact { 55 } else { 76 };
        f.label(
            Rect::new(margin, body, 55, 24),
            Font::Caption,
            MUTED,
            "GOAL",
        );
        f.label(
            Rect::new(margin + 56, body, width - 56, 24),
            Font::Body,
            INK,
            self.goal,
        );
        let base = body + if compact { 26 } else { 40 };
        let foot = h - if compact { 52 } else { 74 };
        let stats = (foot - 28).min(base + 175);
        if !self.original.is_empty() {
            let two = !self.proposed.is_empty();
            let col = if two { (width - 12) / 2 } else { width };
            let height = (stats - base - 4).min(148);
            for (i, (name, value, bg, fg)) in [
                (
                    if two { "Original" } else { "Shared text" },
                    &self.original,
                    if two { REMOVED } else { SELECTED },
                    if two { RUST } else { GREEN },
                ),
                ("Proposed", &self.proposed, SELECTED, GREEN),
            ]
            .into_iter()
            .enumerate()
            {
                if value.is_empty() {
                    continue;
                }
                let x = margin + (col + 12) * i as u32;
                f.fill(Rect::new(x, base, col, height), 6, bg);
                f.fill(Rect::new(x, base, 4, height), 2, fg);
                f.label(
                    Rect::new(x + 14, base + 3, col - 22, 23),
                    Font::Caption,
                    fg,
                    if two && i == 0 {
                        format!(
                            "Original   ·   r{}   ·   byte {}",
                            self.revision, self.offset
                        )
                    } else {
                        name.to_owned()
                    },
                );
                f.label(
                    Rect::new(x + 14, base + 26, col - 22, height - 27),
                    Font::Code,
                    INK,
                    value,
                );
            }
            if self.phase == Running && self.total > 0 {
                let progress = (u64::from(width) * self.step.min(self.total) as u64
                    / self.total as u64) as u32;
                f.fill(Rect::new(margin, stats - 4, width, 3), 1, BORDER);
                if progress > 0 {
                    f.fill(Rect::new(margin, stats - 4, progress, 3), 1, GREEN);
                }
            }
        }
        f.label(
            Rect::new(margin, stats, width, 26),
            Font::Caption,
            if self.warning { RUST } else { MUTED },
            if self.warning {
                "Recovery cleanup incomplete. Check recovery before closing."
            } else {
                &self.usage
            },
        );
        f.fill(Rect::new(margin, foot, width, 1), 0, BORDER);
        let choices = self.choices();
        let mut x = w - margin - (choices.len() as u32) * 114 + 10;
        // A second click on Fresh run or Accept must land outside the
        // new consent and application controls, even on the smallest client.
        if matches!(self.phase, Disclosure | Confirm) {
            x -= 114;
        }
        let button_y = foot + (h - foot - 34) / 2;
        if x > margin + 225 {
            f.label(
                Rect::new(margin, button_y, x - margin - 12, 34),
                Font::Caption,
                MUTED,
                if self.phase == Ready {
                    "Ctrl+Enter   Accept..."
                } else {
                    "Tab   Move       Enter   Choose"
                },
            );
        }
        for &choice in choices {
            let label = if choice == Choice::Back && matches!(self.phase, Disclosure | Confirm) {
                "Cancel"
            } else {
                choice.label()
            };
            let b = Rect::new(x, button_y, 104, 34);
            let main = matches!(
                choice,
                Choice::Accept | Choice::Apply | Choice::Run | Choice::Fresh
            );
            f.fill(b, 6, if main { GREEN } else { BORDER });
            f.label(
                Rect::new(x + 15, button_y, 86, 34),
                Font::Body,
                if main || f.high_contrast() {
                    PAPER
                } else if choice == Choice::Reject {
                    RUST
                } else {
                    INK
                },
                label,
            );
            f.items.push(Item {
                bounds: b,
                target: choice.target(),
                name: label.into(),
                selected: false,
            });
            x += 114;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_and_apply_are_separate_hits_at_each_size() {
        for (w, h) in [(480, 320), (540, 449), (640, 450), (1040, 610)] {
            for high in [false, true] {
                let button = |phase: Phase, choice: Choice| {
                    let mut frame = Frame::new(w, h).unwrap();
                    frame.high_contrast = high;
                    let mut view = Screen::new(phase, "Wait for a healthy database");
                    view.original = "service_started".into();
                    if phase != Phase::Disclosure {
                        view.proposed = "service_healthy".into()
                    }
                    frame.reset(Some(view.focus()));
                    view.draw(&mut frame);
                    assert_eq!(frame.focus(), Some(Choice::Back.target()));
                    let b = frame
                        .items()
                        .iter()
                        .find(|i| i.target == choice.target())
                        .unwrap()
                        .bounds;
                    assert_eq!(frame.hit(b.x, b.y), Some(choice.target()));
                    b
                };
                for (first, next) in [
                    (
                        button(Phase::Ready, Choice::Accept),
                        button(Phase::Confirm, Choice::Apply),
                    ),
                    (
                        button(Phase::Rejected, Choice::Fresh),
                        button(Phase::Disclosure, Choice::Run),
                    ),
                ] {
                    assert!(next.x + next.width <= first.x);
                }
            }
        }
    }
}
