//! Modal command search. Rows dispatch only keys the current graphical
//! page owns. Typed text cannot supply a path, approval or command.
mod draw;
#[cfg(feature = "local-files")]
mod listing;
use super::{
    Input, Key, MAX_FILTER_BYTES, Reveal, Target, Workbench,
    frame::display_char,
    picker::{Choice, Picker},
};

struct Row {
    key: Key,
    group: &'static str,
    label: String,
    hint: String,
    disabled: Option<&'static str>,
}

impl Choice for Row {
    fn labels(&self) -> (&str, &str) {
        (self.group, &self.label)
    }
    fn enabled(&self) -> bool {
        self.disabled.is_none()
    }
}

pub(super) struct Palette {
    title: &'static str,
    field: Option<Key>,
    summary: Option<String>,
    picker: Picker<Row>,
    filter: String,
    invalid: bool,
    top: usize,
    context: String,
}

impl Workbench<'_> {
    /// Preserve bounded filter text typed while an earlier edit or save
    /// finished. No navigation, execution or source input can be replayed.
    #[cfg(feature = "local-files")]
    pub fn open_editor_filter(&mut self, key: Key, text: &str) -> Result<(), super::Error> {
        if !matches!(key, Key::Find | Key::FindInFiles | Key::ShowPalette) || !self.is_typing_view()
        {
            return Err(super::Error::Hidden);
        }
        let pending = self.capture(Input::Key(key))?;
        self.dispatch(pending)?;
        if let Some(palette) = self.palette.as_mut() {
            for c in text.chars().take(MAX_FILTER_BYTES + 1) {
                palette.text(c, self.frame.size());
            }
            self.refresh();
        }
        Ok(())
    }

    fn palette_rows(&self) -> Option<(String, Vec<Row>)> {
        use Key::*;
        let mut rows = Vec::new();
        let mut add = |group, key, label: &str, hint: &str, disabled| {
            rows.push(Row {
                key,
                group,
                label: label.into(),
                hint: hint.into(),
                disabled,
            });
        };
        let count = self.tabs.count();
        let mut context = "Tabs".to_string();
        if let Some(source) = &self.source {
            if let Some(changes) = source.comparing() {
                let disabled = (!changes).then_some("No changes to visit.");
                add("Compare", NextChange, "Next Change", "F7", disabled);
                add(
                    "Compare",
                    PreviousChange,
                    "Previous Change",
                    "Shift+F7",
                    disabled,
                );
                add("File", SaveCopy, "Save a Copy…", "", None);
                add("Compare", Escape, "Back to Source", "Esc", None);
                return Some(("Comparison".into(), rows));
            }
            if matches!(source.focus(), Target::File(_)) {
                return None;
            }
            context = format!("Source   ·   Tab {}", source.active + 1);
            add(
                "File",
                Save,
                "Save",
                if cfg!(target_os = "macos") {
                    "Cmd+S"
                } else {
                    "Ctrl+S"
                },
                (!source.dirty).then_some("All changes are saved."),
            );
            add(
                "File",
                SaveCopy,
                "Save a Copy…",
                if source.editor() { "Ctrl+Shift+S" } else { "" },
                None,
            );
            add(
                "File",
                Compare,
                &format!("Compare Tab {} with Disk", source.compare_tab() + 1),
                if source.editor() { "Ctrl+D" } else { "" },
                None,
            );
        }
        if count > 0 {
            add(
                "File",
                CloseTab,
                "Close Tab",
                if cfg!(target_os = "macos") {
                    "Cmd+W"
                } else {
                    "Ctrl+W"
                },
                None,
            );
        }
        if let Some(source) = &self.source {
            if source.editor() {
                add("File", Explorer, "Folder Explorer", "Ctrl+Shift+E", None);
                #[cfg(feature = "local-files")]
                if self
                    .tabs
                    .editor_items()
                    .any(|(k, i)| k == NextResult && i.disabled().is_none())
                {
                    add("Find", Results, "Show Search Results", "Ctrl+Shift+H", None);
                }
            }
            #[cfg(feature = "local-files")]
            for (key, item) in self.tabs.editor_items() {
                if !source.editor() && !matches!(key, Undo | Redo | SelectAll) {
                    continue;
                }
                add(
                    item.menu().label(),
                    key,
                    item.label(),
                    &item.shortcut().to_string(),
                    item.disabled().map(|reason| reason.reason()),
                );
            }
            if !source.editor() {
                add("Source", Enter, "Go to Selected Line", "Enter", None);
                add("Source", Home, "First Line", "Home", None);
                add("Source", End, "Last Line", "End", None);
                add("Source", PageUp, "Page Up", "PgUp", None);
                add("Source", PageDown, "Page Down", "PgDn", None);
            }
        } else if self.facts.is_some() {
            context = "Compose explorer".into();
            let split = self.frame.divider();
            add("Diagram", Tab, "Switch Pane", "Tab", None);
            add(
                "Diagram",
                ResizeLeft,
                "Narrow Services",
                "Shift+←",
                (split.position == split.minimum).then_some("At minimum width."),
            );
            add(
                "Diagram",
                ResizeRight,
                "Widen Services",
                "Shift+→",
                (split.position == split.maximum).then_some("At maximum width."),
            );
            add(
                "Diagram",
                ResetDivider,
                "Reset Pane Width",
                "Shift+Home",
                None,
            );
            add("Diagram", Home, "First Item", "Home", None);
            add("Diagram", End, "Last Item", "End", None);
        }
        if self.can_recover() {
            if self.source.as_ref().is_some_and(|s| s.editor()) {
                add("File", Recovery, "Recovery Center", "Ctrl+R", None);
            } else {
                add("Workspace", Recovery, "Recovery Center", "", None);
            }
        }
        if count > 0 {
            let single = (count == 1).then_some("Open another tab first.");
            add("Tabs", NextTab, "Next Tab", "Ctrl+Tab", single);
            add(
                "Tabs",
                PreviousTab,
                "Previous Tab",
                "Ctrl+Shift+Tab",
                single,
            );
        }
        (!rows.is_empty()).then_some((context, rows))
    }

    pub(super) fn open_palette(&mut self, key: Key) {
        if !self.tabs.has_prompt()
            && (key == Key::ShowPalette || self.source.as_ref().is_some_and(|s| s.editor()))
            && let Some((context, mut rows)) = self.palette_rows()
        {
            let title = match key {
                Key::FileMenu => "File",
                Key::EditMenu => "Edit",
                Key::FindMenu => "Find",
                Key::Find => "Find in document",
                Key::FindInFiles => "Find in files",
                _ => "Command palette",
            };
            let field = matches!(key, Key::Find | Key::FindInFiles).then_some(key);
            if field.is_some() {
                if !rows.iter().any(|r| r.key == key && r.enabled()) {
                    return;
                }
                rows.clear();
            } else if key != Key::ShowPalette {
                rows.retain(|r| r.group == title);
            }
            self.palette = Some(Palette {
                title,
                field,
                summary: None,
                picker: Picker::new(rows),
                filter: String::new(),
                invalid: false,
                top: 0,
                context,
            });
        }
    }

    pub(super) fn palette_input(&mut self, input: Input, held: Option<Target>) -> Option<Reveal> {
        let palette = self.palette.as_mut()?;
        let size = self.frame.size();
        let choice = match input {
            Input::Move { .. } => {
                self.pressed = held;
                return None;
            }
            Input::Press { x, y } => {
                if held.is_none() {
                    self.pressed = self.frame.hit(x, y);
                }
                return None;
            }
            Input::Release { x, y } => held.filter(|&id| self.frame.hit(x, y) == Some(id)),
            Input::Activate(id) => Some(id),
            Input::Text(c) => {
                palette.text(c, size);
                None
            }
            Input::Scroll { x, y, rows } => {
                if palette.field.is_some() {
                    return None;
                }
                let mut pane = palette.viewport(size);
                if pane.bounds().contains(x, y) {
                    pane.scroll(rows);
                    palette.top = pane.visible().start;
                    if palette
                        .picker
                        .selected()
                        .is_some_and(|n| !pane.visible().contains(&n))
                    {
                        palette.picker.deselect();
                    }
                }
                None
            }
            Input::Cancel | Input::Key(Key::Escape) => Some(Target::DismissPalette),
            Input::Key(Key::Enter) if palette.field.is_some() => palette.field.map(Target::Command),
            Input::Key(Key::Enter) => self.frame.focus(),
            Input::Key(key) => {
                palette.key(key, size);
                None
            }
            Input::SourceWheel { .. } => None,
        };
        let result = match choice {
            #[cfg(feature = "local-files")]
            Some(Target::Command(key)) if palette.field == Some(key) && !palette.invalid => {
                if let Ok(query) = crate::FindQuery::new(&palette.filter)
                    && self.tabs.editor_key(key, Some(query))
                {
                    self.palette = None;
                }
                None
            }
            Some(Target::Command(key))
                if palette
                    .picker
                    .rows()
                    .any(|row| row.key == key && row.enabled()) =>
            {
                self.palette = None;
                #[cfg(feature = "local-files")]
                if let Key::Entry(index) = key {
                    self.tabs.submit(super::TabAction::Entry(index));
                    self.refresh();
                    return None;
                }
                self.key(key)
            }
            Some(Target::DismissPalette) => {
                self.palette = None;
                None
            }
            _ => None,
        };
        self.refresh();
        result
    }
}

impl Palette {
    pub(super) fn focus(&self) -> Target {
        self.picker
            .current()
            .map_or(Target::Filter, |row| Target::Command(row.key))
    }

    fn text(&mut self, c: char, size: (u32, u32)) {
        if self.invalid {
            return;
        }
        if self.filter.len() + c.len_utf8() > MAX_FILTER_BYTES || display_char(c) != c || c == '�'
        {
            self.filter.clear();
            self.picker.clear();
            self.invalid = true;
            self.top = 0;
        } else {
            self.filter.push(c);
            self.refilter(size);
        }
    }
    fn refilter(&mut self, size: (u32, u32)) {
        self.picker.filter(&self.filter);
        self.top = 0;
        if let Some(i) = self.picker.selected() {
            let mut pane = self.viewport(size);
            pane.reveal(i);
            self.top = pane.visible().start;
        }
    }
    fn key(&mut self, key: Key, size: (u32, u32)) {
        use Key::*;
        if key == Backspace {
            self.invalid = false;
            self.filter.pop();
            self.refilter(size);
            return;
        }
        if self.field.is_some() {
            return;
        }
        let mut pane = self.viewport(size);
        match key {
            Up | Down | Tab | BackTab => self.picker.step(matches!(key, Down | Tab)),
            Home | End => self.picker.edge(key == End),
            PageUp | PageDown => {
                let down = key == PageDown;
                if let Some(n) = pane.page(self.picker.selected(), down) {
                    self.picker.near(n, down);
                }
            }
            _ => return,
        }
        if let Some(i) = self.picker.selected() {
            pane.reveal(i);
            self.top = pane.visible().start;
        }
    }
}
