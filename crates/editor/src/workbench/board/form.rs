//! Append-only, bounded single-line fields for a synthetic task. A field
//! value is never interpreted as a command or a completion decision.
use super::{Board, Control, Frame, Input, Key, Page, Screen, Workbench, draw::button};
use crate::workbench::{
    Font, Item, Rect,
    frame::display_char,
    theme::{CHROME_BUTTON, GREEN, INK, MUTED, PAPER, SELECTED},
};

const LIMIT: usize = 128;
const FIELDS: [&str; 4] = ["Title", "Goal", "Check 1", "Check 2"];

#[derive(Default)]
pub(super) struct Draft {
    text: [String; 4],
    pub(super) message: &'static str,
}

impl Workbench<'_> {
    /// Use the same host grapheme boundaries as editor navigation.
    pub fn erase_board_char(&mut self, selectable: fn(&str, std::ops::Range<usize>) -> bool) {
        if self.frame.stamp().is_err() {
            return;
        }
        let Some(Screen::Active(b)) = &mut self.board else {
            return;
        };
        let (Page::New(draft), Control::Field(i)) = (&mut b.page, b.focus) else {
            return;
        };
        let text = &mut draft.text[i];
        if let Some((at, _)) = text
            .char_indices()
            .rev()
            .find(|(at, _)| selectable(text, *at..text.len()))
        {
            text.truncate(at);
            draft.message = "";
            self.pressed = None;
            self.refresh();
        }
    }
}

impl Board {
    pub(super) fn form_input(&mut self, input: Input, choice: Option<Control>) {
        use Control::*;
        let Page::New(draft) = &mut self.page else {
            return;
        };
        let order = [Field(0), Field(1), Field(2), Field(3), Create, Back];
        if let Input::Text(c) = input {
            if let Field(i) = self.focus {
                let value = &mut draft.text[i];
                if display_char(c) != c || c == '�' {
                    draft.message = "Unsupported character. Check the field before creating.";
                } else if value.len() + c.len_utf8() > LIMIT {
                    draft.message = "Field full. Each field allows 128 UTF-8 bytes.";
                } else {
                    value.push(c);
                    draft.message = "";
                }
            }
            return;
        }
        if matches!(input, Input::Key(Key::Tab | Key::BackTab)) {
            if let Some(i) = order.iter().position(|&c| c == self.focus) {
                let step = if input == Input::Key(Key::Tab) {
                    1
                } else {
                    order.len() - 1
                };
                self.focus = order[(i + step) % order.len()];
            }
            return;
        }
        match choice {
            Some(Back) => self.grid(),
            Some(Field(i)) if i < FIELDS.len() => {
                self.focus = if input == Input::Key(Key::Enter) {
                    order[i + 1]
                } else {
                    Field(i)
                };
            }
            Some(Create) => {
                let [title, goal, one, two] = &draft.text;
                if title.trim().is_empty() || goal.trim().is_empty() {
                    draft.message = "Enter both a title and a goal.";
                    self.focus = Field(usize::from(!title.trim().is_empty()));
                    return;
                }
                // Only valid, bounded, nonblank checks enter a fresh task.
                let Ok(id) = self.plan.create(title, goal) else {
                    draft.message = "Cannot create this card. Check the board limits.";
                    return;
                };
                self.dirty = true;
                for check in [one, two].into_iter().filter(|c| !c.trim().is_empty()) {
                    if self
                        .plan
                        .task_mut(id)
                        .and_then(|mut t| t.add_check(check))
                        .is_err()
                    {
                        self.failed = true;
                        break;
                    }
                }
                self.select(id);
            }
            _ => {}
        }
    }
}

impl Draft {
    pub(super) fn draw(&self, f: &mut Frame, focus: Control) {
        let (w, h) = f.size();
        let width = (w - 32).min(850);
        let x = (w - width) / 2;
        f.label(
            Rect::new(x, 0, width, 60),
            Font::Heading,
            PAPER,
            "New card   /   Backlog",
        );
        let step = ((h - 148) / 4).min(62);
        for (i, &label) in FIELDS.iter().enumerate() {
            let y = 67 + i as u32 * step;
            let b = Rect::new(x + 83, y, width - 83, step - 5);
            let c = Control::Field(i);
            f.label(Rect::new(x, y, 80, b.height), Font::Body, MUTED, label);
            f.fill(b, 4, if focus == c { SELECTED } else { PAPER });
            f.fill(Rect::new(b.x, b.y, 3, b.height), 1, GREEN);
            let value = &self.text[i];
            let mut remaining = b.width - 44;
            let mut start = value.len();
            for (at, ch) in value.char_indices().rev() {
                let Some(next) = remaining.checked_sub(if ch.is_ascii() { 10 } else { 20 }) else {
                    break;
                };
                start = at;
                remaining = next;
            }
            let visible = format!(
                "{}{}{}",
                if start > 0 { "…" } else { "" },
                &value[start..],
                if focus == c { "▏" } else { "" }
            );
            f.label(
                Rect::new(b.x + 10, b.y, b.width - 16, b.height),
                Font::Code,
                INK,
                visible,
            );
            f.items.push(Item {
                target: c.target(),
                bounds: b,
                name: label.to_owned(),
                selected: focus == c,
            });
        }
        let y = 67 + 4 * step;
        f.label(
            Rect::new(x, y, width, 25),
            Font::Caption,
            INK,
            if self.message.is_empty() {
                "Title and goal required. Checks optional. Tab moves between fields."
            } else {
                self.message
            },
        );
        button(
            f,
            Rect::new(x, y + 30, 96, 34),
            Control::Back,
            "Cancel",
            CHROME_BUTTON,
        );
        button(
            f,
            Rect::new(x + width - 126, y + 30, 126, 34),
            Control::Create,
            "Create card",
            GREEN,
        );
    }
}
