//! Shared filtering and traversal for the menu model and graphical palette.
//! Results keep their original typed action. Text is never a command.
pub const MAX_FILTER_BYTES: usize = 128;

pub(crate) trait Choice {
    fn labels(&self) -> (&str, &str);
    fn enabled(&self) -> bool;
}

pub(crate) struct Picker<T> {
    items: Vec<T>,
    visible: Vec<usize>,
    selected: Option<usize>,
}

impl<T: Choice> Picker<T> {
    pub(crate) fn new(items: Vec<T>) -> Self {
        Self {
            visible: (0..items.len()).collect(),
            items,
            selected: None,
        }
    }

    pub(crate) fn clear(&mut self) {
        self.selected = None;
        self.visible.clear();
    }

    pub(crate) fn filter(&mut self, text: &str) -> bool {
        self.clear();
        if text.len() > MAX_FILTER_BYTES {
            return false;
        }
        let filter = text.trim().to_ascii_lowercase();
        for (i, item) in self.items.iter().enumerate() {
            let (menu, label) = item.labels();
            let label = label.to_ascii_lowercase();
            let menu = menu.to_ascii_lowercase();
            if filter
                .split_whitespace()
                .all(|word| label.contains(word) || menu.contains(word))
            {
                if !filter.is_empty() && self.selected.is_none() && item.enabled() {
                    self.selected = Some(self.visible.len());
                }
                self.visible.push(i);
            }
        }
        true
    }

    pub(crate) fn rows(&self) -> impl ExactSizeIterator<Item = &T> {
        self.visible.iter().map(|&i| &self.items[i])
    }

    pub(crate) fn selected(&self) -> Option<usize> {
        self.selected
    }

    pub(crate) fn current(&self) -> Option<&T> {
        Some(&self.items[self.visible[self.selected?]])
    }

    pub(crate) fn step(&mut self, down: bool) {
        let n = self.visible.len();
        if n == 0 {
            return;
        }
        let mut pos = self.selected.unwrap_or(if down { n - 1 } else { 0 });
        for _ in 0..n {
            pos = if down {
                (pos + 1) % n
            } else {
                (pos + n - 1) % n
            };
            if self.items[self.visible[pos]].enabled() {
                self.selected = Some(pos);
                break;
            }
        }
    }

    pub(super) fn edge(&mut self, end: bool) {
        self.selected = None;
        self.step(!end);
    }

    pub(super) fn deselect(&mut self) {
        self.selected = None;
    }

    pub(super) fn near(&mut self, index: usize, down: bool) {
        let enabled = |&i: &usize| self.items[self.visible[i]].enabled();
        let after = || (index..self.visible.len()).find(enabled);
        let before = || (0..=index).rev().find(enabled);
        self.selected = if down {
            after().or_else(before)
        } else {
            before().or_else(after)
        };
    }
}
