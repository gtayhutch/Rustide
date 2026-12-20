use super::{Action, CommandItem, Controls};
use std::fmt;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Platform {
    Windows,
    Linux,
    Mac,
}

/// Logical keys after keyboard-layout translation. Modifiers are explicit.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Key {
    Letter(char),
    F1,
    F3,
    F4,
    F7,
    Enter,
    Backspace,
    Escape,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Shortcut {
    pub key: Key,
    pub control: bool,
    pub command: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Shortcut {
    pub fn new(key: Key) -> Self {
        Self {
            key: match key {
                Key::Letter(c) => Key::Letter(c.to_ascii_uppercase()),
                other => other,
            },
            control: false,
            command: false,
            shift: false,
            alt: false,
        }
    }
    pub fn ctrl(mut self) -> Self {
        self.control = true;
        self
    }
    pub fn cmd(mut self) -> Self {
        self.command = true;
        self
    }
    pub fn shift(mut self) -> Self {
        self.shift = true;
        self
    }
}

impl fmt::Display for Shortcut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (active, prefix) in [
            (self.control, "Ctrl+"),
            (self.command, "Cmd+"),
            (self.alt, "Alt+"),
            (self.shift, "Shift+"),
        ] {
            if active {
                f.write_str(prefix)?;
            }
        }
        match self.key {
            Key::Letter(c) => write!(f, "{c}"),
            Key::F1 => f.write_str("F1"),
            Key::F3 => f.write_str("F3"),
            Key::F4 => f.write_str("F4"),
            Key::F7 => f.write_str("F7"),
            Key::Enter => f.write_str("Enter"),
            Key::Backspace => f.write_str("Backspace"),
            Key::Escape => f.write_str("Esc"),
        }
    }
}

impl Platform {
    pub(super) fn binding(self, action: Action) -> Shortcut {
        let modified = |key| {
            let key = Shortcut::new(key);
            if self == Self::Mac {
                key.cmd()
            } else {
                key.ctrl()
            }
        };
        let primary = |c| modified(Key::Letter(c));
        match action {
            Action::Save => primary('S'),
            Action::CloseTab => primary('W'),
            Action::Undo => primary('Z'),
            Action::Redo if self == Self::Windows => primary('Y'),
            Action::Redo => primary('Z').shift(),
            Action::SelectAll => primary('A'),
            Action::Find => primary('F'),
            Action::FindInFiles => primary('F').shift(),
            Action::NextResult => Shortcut::new(Key::F4),
            Action::PreviousResult => Shortcut::new(Key::F4).shift(),
            Action::ShowReview => primary('R').shift(),
            Action::NextChange => Shortcut::new(Key::F7),
            Action::PreviousChange => Shortcut::new(Key::F7).shift(),
            Action::AcceptProposal => modified(Key::Enter),
            Action::RejectProposal => modified(Key::Backspace).shift(),
            Action::CancelReview => primary('K').shift(),
            Action::Next if self == Self::Mac => primary('G'),
            Action::Previous if self == Self::Mac => primary('G').shift(),
            Action::Next => Shortcut::new(Key::F3),
            Action::Previous => Shortcut::new(Key::F3).shift(),
            Action::ClearFind => Shortcut::new(Key::Escape),
            Action::ShowPalette => primary('P').shift(),
        }
    }
}

/// Only initial key-down events in editor focus may trigger file operations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputContext {
    Editor,
    EditorRepeat,
    Review,
    ReviewRepeat,
    TextInput,
    Composing,
    Modal,
}

impl Controls {
    /// Disabled bindings remain discoverable. No match leaves the event for
    /// the focused widget. Repeat is reserved for navigation.
    pub fn shortcut(&self, key: Shortcut, context: InputContext) -> Option<&CommandItem> {
        self.items.iter().find(|item| {
            let allowed = match context {
                InputContext::Editor => {
                    item.menu != super::Menu::Review || item.action == Action::ShowReview
                }
                InputContext::EditorRepeat => {
                    matches!(item.action, Action::Next | Action::Previous)
                }
                InputContext::Review => {
                    item.menu == super::Menu::Review || item.action == Action::ShowPalette
                }
                InputContext::ReviewRepeat => {
                    matches!(item.action, Action::NextChange | Action::PreviousChange)
                }
                InputContext::TextInput | InputContext::Modal | InputContext::Composing => false,
            };
            allowed
                && (key == item.shortcut()
                    || (item.action == Action::ShowPalette && key == Shortcut::new(Key::F1)))
        })
    }
}
