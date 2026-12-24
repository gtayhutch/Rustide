//! Only a captured session snapshot can issue a file operation. Keep the
//! visible labels separate from document identity and worker authority.
mod draw;
pub(super) use draw::shorten;

use super::{Error, Key, Target, Workbench};
#[cfg(feature = "local-files")]
use crate::workspace::CloseRequest;

const LIMIT: usize = 4;
// File, Edit, Find, compact F1 and six units of clearance.
pub(super) const COMPACT_MENUS: u32 = 50 + 52 + 56 + 46 + 6;
pub(super) const REVIEW_WIDTH: u32 = 78;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabDecision {
    Cancel,
    Save,
    KeepRecovery,
    Discard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabAction {
    #[cfg(feature = "local-files")]
    Explore,
    #[cfg(feature = "local-files")]
    Results,
    #[cfg(feature = "local-files")]
    Entry(usize),
    Recovery,
    /// Recheck the selected private receipt for a read-only comparison.
    CompareDraft,
    /// Validate a proposed name without creating a file.
    PrepareRescue,
    Resolve(super::RecoveryDecision),
    Select(usize),
    Close(usize, TabDecision),
    Save(usize),
    Navigate(usize),
    #[cfg(feature = "local-files")]
    Edit(usize, crate::workspace::controls::Action),
    Compare(usize),
    PrepareCopy(usize),
    CreateCopy(usize),
}

/// Inspect the intent for offline simulations. The session accepts only the
/// original, single-use request, never an index or the intent by itself.
#[must_use]
pub struct TabRequest {
    #[cfg(feature = "local-files")]
    pub(crate) query: Option<crate::FindQuery>,
    #[cfg(feature = "local-files")]
    pub(crate) recovery: Option<Box<super::recovery::Center>>,
    pub(crate) copy: Option<super::source::CopyPlan>,
    pub(crate) action: TabAction,
    pub(crate) position: Option<super::SourcePosition>,
    #[cfg(feature = "local-files")]
    pub(crate) binding: Option<StripBinding>,
}

impl TabRequest {
    pub fn copy_destination(&self) -> Option<&str> {
        Some(&self.copy.as_ref()?.destination.relative)
    }
    pub fn source_position(&self) -> Option<super::SourcePosition> {
        self.position
    }

    pub fn action(&self) -> TabAction {
        self.action
    }
}

#[cfg(feature = "local-files")]
pub(crate) enum Listing {
    Folder(std::path::PathBuf, Vec<crate::workspace::Entry>),
    Results(crate::workspace::SearchResults),
}

#[cfg(feature = "local-files")]
pub(crate) struct StripBinding {
    pub(crate) listing: Option<Box<Listing>>,
    pub edits: Vec<crate::workspace::controls::CommandItem>,
    pub command: super::Arc<()>,
    pub diagram: Option<super::Arc<()>>,
    pub rows: Vec<CloseRequest>,
}

struct Entry {
    path: String,
    name: String,
    dirty: bool,
    recovery: bool,
}

impl Entry {
    fn new(path: &str, dirty: bool, recovery: bool) -> Self {
        let name = path.rsplit(['/', '\\']).next().unwrap_or_default();
        Self {
            path: caption(path),
            name: caption(name),
            dirty,
            recovery,
        }
    }

    fn choices(&self) -> &'static [TabDecision] {
        use TabDecision::*;
        if self.dirty {
            &[Cancel, Save, KeepRecovery, Discard]
        } else {
            &[Cancel, KeepRecovery, Discard]
        }
    }
}

// Single-line, bounded display only. Keep the trailing part of long paths.
// The ordinal outside this string distinguishes duplicate/truncated names.
fn caption(value: &str) -> String {
    let start = value.char_indices().rev().nth(95).map_or(0, |(i, _)| i);
    let mut out = String::new();
    if start != 0 {
        out.push('…');
    }
    out.extend(value[start..].chars().map(super::frame::display_char));
    out
}

/// A bounded display snapshot, without any document text.
pub struct TabStrip {
    entries: Vec<Entry>,
    active: Option<usize>,
    #[cfg(feature = "local-files")]
    pub(crate) binding: Option<StripBinding>,
}

impl TabStrip {
    pub(super) fn path(&self, index: usize) -> Option<&str> {
        Some(&self.entries.get(index)?.path)
    }
    pub(super) fn active(&self) -> Option<usize> {
        self.active
    }
    pub(super) fn active_file(&self) -> Option<(&str, bool)> {
        self.entries
            .get(self.active?)
            .map(|entry| (entry.path.as_str(), entry.dirty))
    }

    /// Synthetic data for the offline presenter. No file authority.
    pub fn preview(files: &[(&str, bool)], active: usize) -> Result<Self, Error> {
        if files.len() > LIMIT || active >= files.len() {
            return Err(Error::InvalidTabs);
        }
        Ok(Self {
            entries: files
                .iter()
                .map(|&(name, dirty)| Entry::new(name, dirty, false))
                .collect(),
            active: Some(active),
            #[cfg(feature = "local-files")]
            binding: None,
        })
    }

    #[cfg(feature = "local-files")]
    pub(crate) fn bound<'a>(
        paths: impl Iterator<Item = &'a std::path::Path>,
        active: Option<usize>,
        binding: StripBinding,
    ) -> Self {
        const { assert!(crate::workspace::RECOVERY_SLOTS <= LIMIT) };
        let entries = paths
            .zip(&binding.rows)
            .map(|(path, row)| {
                Entry::new(&path.to_string_lossy(), row.is_dirty(), row.has_recovery())
            })
            .collect();
        Self {
            entries,
            active,
            binding: Some(binding),
        }
    }
}

pub(super) enum Tabs {
    Absent,
    Open {
        strip: TabStrip,
        prompt: Option<(usize, TabDecision)>,
    },
    Waiting(Option<TabRequest>),
}

impl Workbench<'_> {
    /// Stable across reordering for a bound strip. Samples have no session.
    #[cfg(feature = "local-files")]
    pub fn tab_document(&self, index: usize) -> Option<crate::DocumentId> {
        let Tabs::Open { strip, .. } = &self.tabs else {
            return None;
        };
        Some(strip.binding.as_ref()?.rows.get(index)?.id())
    }

    /// Display files even when no Compose diagram is open.
    pub fn from_tabs(strip: TabStrip, width: u32, height: u32) -> Result<Self, Error> {
        let mut ui = Self::open(None, 0, width, height)?;
        ui.set_tabs(strip);
        Ok(ui)
    }

    /// Publish in session order, including after a failed worker operation.
    /// Replacing the snapshot retires every queued gesture and decision.
    pub fn set_tabs(&mut self, strip: TabStrip) {
        self.center = None;
        self.palette = None;
        self.source = None;
        self.pressed = None;
        self.cancel_drag();
        #[cfg(feature = "local-files")]
        if !match (&self.binding, &strip.binding) {
            (None, None) => true,
            (Some(view), Some(tabs)) => tabs
                .diagram
                .as_ref()
                .is_some_and(|d| view.matches(&tabs.command, d)),
            _ => false,
        } {
            self.facts = None;
            self.binding = None;
            self.links.clear();
            self.detail = None;
            self.frame.relayout(self.preferred);
            for p in &mut self.frame.panes {
                p.fit(0, 0);
            }
        }
        self.tabs = Tabs::Open {
            strip,
            prompt: None,
        };
        self.refresh();
    }

    /// At most one operation is outstanding. Input stays paused until the
    /// host publishes a fresh strip, including on cancellation or failure.
    pub fn take_tab_request(&mut self) -> Option<TabRequest> {
        match &mut self.tabs {
            Tabs::Waiting(request) => {
                let mut request = request.take()?;
                request.position = self.source_position();
                Some(request)
            }
            _ => None,
        }
    }
}

impl Tabs {
    #[cfg(feature = "local-files")]
    pub(super) fn editor_items(
        &self,
    ) -> impl Iterator<Item = (Key, &crate::workspace::controls::CommandItem)> {
        use crate::workspace::controls::Action;
        let items = match self {
            Self::Open {
                strip,
                prompt: None,
            } => strip.binding.as_ref().map(|b| b.edits.as_slice()),
            _ => None,
        };
        items.unwrap_or_default().iter().filter_map(|item| {
            Some((
                match item.action() {
                    Action::Undo => Key::Undo,
                    Action::Redo => Key::Redo,
                    Action::SelectAll => Key::SelectAll,
                    Action::Find => Key::Find,
                    Action::Next => Key::FindNext,
                    Action::Previous => Key::FindPrevious,
                    Action::ClearFind => Key::ClearFind,
                    Action::FindInFiles => Key::FindInFiles,
                    Action::NextResult => Key::NextResult,
                    Action::PreviousResult => Key::PreviousResult,
                    _ => return None,
                },
                item,
            ))
        })
    }

    #[cfg(feature = "local-files")]
    pub(super) fn editor_key(&mut self, key: Key, query: Option<crate::FindQuery>) -> bool {
        if matches!(key, Key::Find | Key::FindInFiles) != query.is_some() {
            return false;
        }
        let Some(action) = self
            .editor_items()
            .find_map(|(k, item)| (k == key && item.disabled().is_none()).then(|| item.action()))
        else {
            return false;
        };
        if let Self::Open {
            strip,
            prompt: None,
        } = self
            && let Some(i) = strip.active
        {
            self.submit(TabAction::Edit(i, action));
            if let Self::Waiting(Some(request)) = self {
                request.query = query;
            }
        }
        true
    }
    pub(super) fn count(&self) -> usize {
        match self {
            Self::Open { strip, .. } => strip.entries.len(),
            _ => 0,
        }
    }
    pub(super) fn has_prompt(&self) -> bool {
        matches!(
            self,
            Self::Open {
                prompt: Some(_),
                ..
            }
        )
    }
    pub(super) fn focus(&self, body: Option<Target>) -> Option<Target> {
        match self {
            Self::Absent => body,
            Self::Waiting(_) => None,
            Self::Open {
                prompt: Some((_, choice)),
                ..
            } => Some(Target::Decision(*choice)),
            Self::Open { strip, .. } => body
                .or_else(|| strip.active.map(Target::Tab))
                .or(Some(Target::Recovery(super::RecoveryControl::Open))),
        }
    }

    pub(super) fn dismiss(&mut self) {
        if let Self::Open { prompt, .. } = self {
            *prompt = None;
        }
    }

    pub(super) fn activate(&mut self, target: Target) {
        let Self::Open { strip, prompt } = self else {
            return;
        };
        let action = match (*prompt, target) {
            (None, Target::Save) => {
                let Some(i) = strip.active else { return };
                if !strip.entries[i].dirty {
                    return;
                }
                TabAction::Save(i)
            }
            (None, Target::Tab(i)) if strip.active != Some(i) => TabAction::Select(i),
            (None, Target::CloseTab(i)) => {
                let entry = &strip.entries[i];
                if entry.dirty || entry.recovery {
                    *prompt = Some((i, TabDecision::Cancel));
                    return;
                }
                TabAction::Close(i, TabDecision::KeepRecovery)
            }
            (Some((i, _)), Target::Decision(choice)) => {
                if choice == TabDecision::Cancel {
                    *prompt = None;
                    return;
                }
                TabAction::Close(i, choice)
            }
            _ => return,
        };
        self.submit(action);
    }

    pub(super) fn navigate(&mut self) {
        if let Self::Open {
            strip,
            prompt: None,
        } = self
            && let Some(i) = strip.active
        {
            self.submit(TabAction::Navigate(i));
        }
    }

    pub(super) fn submit(&mut self, action: TabAction) {
        self.submit_file(action, None);
    }

    pub(super) fn submit_file(&mut self, action: TabAction, copy: Option<super::source::CopyPlan>) {
        let Self::Open { strip: _strip, .. } = self else {
            return;
        };
        *self = Self::Waiting(Some(TabRequest {
            #[cfg(feature = "local-files")]
            query: None,
            #[cfg(feature = "local-files")]
            recovery: None,
            copy,
            action,
            position: None,
            #[cfg(feature = "local-files")]
            binding: _strip.binding.take(),
        }));
    }

    pub(super) fn handle_key(&mut self, key: Key) -> bool {
        let Self::Open { strip, prompt } = self else {
            return false;
        };
        let Some(active) = strip.active else {
            return false;
        };
        let target = if let Some((i, choice)) = prompt {
            match key {
                Key::Escape => Target::Decision(TabDecision::Cancel),
                Key::Enter => Target::Decision(*choice),
                Key::Tab | Key::Down | Key::BackTab | Key::Up => {
                    let choices = strip.entries[*i].choices();
                    let n = choices.len();
                    let current = choices.iter().position(|v| v == choice).unwrap_or(0);
                    let step = if matches!(key, Key::Up | Key::BackTab) {
                        n - 1
                    } else {
                        1
                    };
                    *choice = choices[(current + step) % n];
                    return true;
                }
                _ => return true,
            }
        } else {
            let n = strip.entries.len();
            match key {
                Key::NextTab => Target::Tab((active + 1) % n),
                Key::PreviousTab => Target::Tab((active + n - 1) % n),
                Key::CloseTab => Target::CloseTab(active),
                _ => return false,
            }
        };
        self.activate(target);
        true
    }
}
