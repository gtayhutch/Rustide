use super::*;
use crate::workbench::{
    FileControl, Input, Key, TabAction, Workbench, source::wheel_rows, tabs::Tabs,
};

impl Workbench<'_> {
    pub(in crate::workbench) fn can_recover(&self) -> bool {
        self.facts.is_none()
            && matches!(self.tabs, Tabs::Open { prompt: None, .. })
            && self
                .source
                .as_ref()
                .is_none_or(|source| !matches!(source.focus(), Target::File(_)))
    }

    pub(in crate::workbench) fn cancel_resolution(&mut self) -> bool {
        if let Some(center) = &mut self.center
            && center.decision.is_some()
        {
            center.cancel();
            return true;
        }
        false
    }

    pub(in crate::workbench) fn recovery_input(&mut self, input: Input, held: Option<Target>) {
        let Some(center) = self.center.as_mut() else {
            return;
        };
        let size = self.frame.size();
        let target = match input {
            Input::Press { x, y } => {
                if held.is_none() {
                    self.pressed = self.frame.hit(x, y);
                }
                return;
            }
            Input::Move { x } => {
                if x < 0 || x as u32 >= size.0 {
                    center.wheel_units = 0;
                }
                self.pressed = held;
                return;
            }
            Input::Release { x, y } => held.filter(|&id| self.frame.hit(x, y) == Some(id)),
            Input::Activate(id) => Some(id),
            Input::Cancel if center.comparison.is_some() => Some(Target::File(FileControl::Back)),
            Input::Key(key) if center.comparison.is_some() => center
                .comparison
                .as_mut()
                .and_then(|v| v.key(key, size))
                .map(Target::File),
            Input::Key(Key::Compare) if center.can_compare() => Some(Target::Recovery(Compare)),
            Input::Cancel | Input::Key(Key::Escape) => {
                Some(Target::Recovery(if center.decision.is_some() {
                    Cancel
                } else {
                    Close
                }))
            }
            Input::Key(Key::Enter) => self.frame.focus(),
            Input::Key(key) => {
                center.key(key, size);
                None
            }
            Input::Text(c) => {
                center.path_error = None;
                if !center.invalid {
                    if display_char(c) == '�' || center.typed.len() + c.len_utf8() > 120 {
                        center.typed.clear();
                        center.invalid = true;
                    } else {
                        center.typed.push(c);
                    }
                }
                None
            }
            Input::Scroll { x, y, rows } => {
                let mut pane = center.viewport(size);
                if let Some(view) = &mut center.comparison {
                    view.scroll(size, x, y, rows);
                } else if center.decision.is_none()
                    && pane.bounds().contains(x, y)
                    && !center.rows.is_empty()
                {
                    pane.scroll(rows);
                    let visible = pane.visible();
                    center.top = visible.start;
                    center.select(center.selected.clamp(visible.start, visible.end - 1), size);
                }
                None
            }
            Input::SourceWheel { x, y, units } => {
                let Some(view) = &mut center.comparison else {
                    return;
                };
                let rows = wheel_rows(&mut center.wheel_units, view.contains(size, x, y), units);
                if rows == 0 {
                    return;
                }
                view.scroll(size, x, y, rows);
                None
            }
        };
        if let Some(view) = &mut center.comparison {
            match target {
                Some(Target::File(FileControl::Back)) => {
                    center.comparison = None;
                    center.select(center.selected, size);
                }
                Some(Target::File(id @ (FileControl::Previous | FileControl::Next))) => {
                    view.navigate(id == FileControl::Next, size);
                }
                Some(Target::File(FileControl::SwitchReference)) => view.switch_reference(),
                _ => {}
            }
            self.refresh();
            return;
        }
        match target {
            Some(Target::Recovery(Close)) => self.center = None,
            Some(Target::Recovery(Refresh)) => {
                self.center = None;
                self.tabs.submit(TabAction::Recovery);
            }
            Some(Target::Recovery(id @ (Compare | ReviewPath | Confirm))) => {
                let action = match id {
                    Compare if center.can_compare() => TabAction::CompareDraft,
                    ReviewPath if center.action() == Some(id) => TabAction::PrepareRescue,
                    Confirm if center.action() == Some(id) => {
                        TabAction::Resolve(center.decision.unwrap())
                    }
                    _ => return,
                };
                self.tabs.submit(action);
                #[cfg(feature = "local-files")]
                if let Tabs::Waiting(Some(request)) = &mut self.tabs {
                    request.recovery = self.center.take().map(Box::new);
                }
                self.center = None;
            }
            Some(Target::Recovery(Cancel)) => center.cancel(),
            Some(Target::Recovery(Path)) => center.focus = Path,
            Some(Target::Recovery(Row(i))) => center.select(i, size),
            Some(Target::Recovery(Choose(action))) => {
                center.decision = Some(action);
                center.focus = if center.entering_path() { Path } else { Cancel };
            }
            _ => {}
        }
        self.refresh();
    }
}

impl Center {
    fn can_compare(&self) -> bool {
        self.decision.is_none() && self.rows.get(self.selected).is_some_and(Entry::can_compare)
    }

    pub(super) fn cancel(&mut self) {
        self.path_error = None;
        self.decision = None;
        self.destination = None;
        self.typed.clear();
        self.invalid = false;
        self.focus = Row(self.selected);
    }

    fn select(&mut self, i: usize, size: (u32, u32)) {
        self.selected = i;
        self.focus = Row(i);
        self.top = self.viewport(size).visible().start;
    }

    fn key(&mut self, key: Key, size: (u32, u32)) {
        if key == Key::Backspace && self.focus == Path {
            self.path_error = None;
            self.typed.pop();
            self.invalid = false;
            return;
        }
        if matches!(key, Key::Tab | Key::BackTab) {
            let mut order = Vec::with_capacity(8);
            if self.decision.is_some() {
                if self.entering_path() {
                    order.push(Path);
                }
                order.push(Cancel);
                if let Some(next) = self.action() {
                    order.push(next);
                }
            } else {
                if let Some(row) = self.rows.get(self.selected) {
                    order.push(Row(self.selected));
                    if self.can_compare() {
                        order.push(Compare);
                        order.push(Choose(InspectDisk));
                    }
                    order.extend(row.choices.iter().copied().map(Choose));
                }
                order.extend([Refresh, Close]);
            }
            let at = order
                .iter()
                .position(|&item| item == self.focus)
                .unwrap_or_default();
            let step = if key == Key::Tab { 1 } else { order.len() - 1 };
            self.focus = order[(at + step) % order.len()];
            return;
        }
        if self.decision.is_some() || self.rows.is_empty() {
            return;
        }
        let last = self.rows.len() - 1;
        let i = match key {
            Key::Up => self.selected.saturating_sub(1),
            Key::Down => (self.selected + 1).min(last),
            Key::Home => 0,
            Key::End => last,
            Key::PageUp | Key::PageDown => self
                .viewport(size)
                .page(Some(self.selected), key == Key::PageDown)
                .unwrap_or(self.selected),
            _ => return,
        };
        self.select(i, size);
    }
}
