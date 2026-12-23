//! Resolve only entries that the session put on this particular page.
use super::{
    Action, FileError, Session, SourceInput, SourceNotice, TabAction, TabRequest, ViewState,
};
use crate::workbench::Listing;
use crate::workspace::{
    CommandResult, Entry, EntryKind, SearchResults, SearchTicket,
    identity::Info,
    session::{State, search::Destination},
};
use std::{
    fs,
    ops::Range,
    path::{Path, PathBuf},
};

impl Session {
    fn bind_browser(&mut self, request: &TabRequest) -> Result<(), FileError> {
        self.check_strip(request)?;
        let id = self.active.ok_or(FileError::StaleView)?;
        if let TabAction::Edit(i, action) = request.action() {
            let binding = request.binding.as_ref().ok_or(FileError::StaleView)?;
            if binding.rows.get(i).is_none_or(|r| r.id() != id)
                || !binding
                    .edits
                    .iter()
                    .any(|item| item.action() == action && item.disabled().is_none())
            {
                return Err(FileError::StaleView);
            }
        }
        let p = request.position.ok_or(FileError::StaleView)?;
        self.set_view(
            &self.tab(id)?,
            ViewState {
                anchor: p.anchor,
                cursor: p.cursor,
                top_byte: p.top_byte,
                horizontal_columns: p.horizontal_columns,
            },
        )
    }

    /// Submit only after applying the observed caret and checking the strip.
    /// Poll outside this worker so idle checkpoints continue during a scan.
    pub fn start_editor_search(&mut self, request: TabRequest) -> Result<SearchTicket, FileError> {
        if !matches!(request.action(), TabAction::Edit(_, Action::FindInFiles)) {
            return Err(FileError::StaleView);
        }
        self.bind_browser(&request)?;
        self.search_workspace(request.query.ok_or(FileError::StaleView)?.text())
    }

    pub fn editor_results(&self, results: Result<SearchResults, FileError>) -> SourceInput {
        let mut input = self.source_input();
        match results {
            Ok(page) if self.is_current_search(&page) => input.show_listing(Listing::Results(page)),
            Err(FileError::StaleSearch) => input.notice = Some(SourceNotice::SearchCancelled),
            _ => input.notice = Some(SourceNotice::SearchFailed),
        }
        input
    }

    fn folder_page(&self, path: &Path) -> Result<Listing, FileError> {
        let entries = self.explorer.list(path)?;
        Ok(Listing::Folder(path.to_owned(), entries))
    }

    fn visit_entry(&mut self, entry: &Entry) -> Result<Option<Listing>, FileError> {
        let expected = entry.id.ok_or(FileError::StaleView)?;
        let folder = entry.kind == EntryKind::Directory;
        let path = self.explorer.resolve(&entry.path, folder)?;
        if folder {
            let check = || {
                if Info::at(&path, &fs::symlink_metadata(&path)?)?.id != expected {
                    return Err(FileError::StaleView);
                }
                Ok(())
            };
            check()?;
            let page = self.folder_page(&entry.path)?;
            check()?;
            return Ok(Some(page));
        }
        if entry.kind != EntryKind::File || entry.multiple_links {
            return Err(FileError::UnsupportedMetadata);
        }
        let named = Info::named_file(&path)?;
        if named.links != 1 || named.id != expected {
            return Err(FileError::StaleView);
        }
        if let Some(item) = self.open.iter().find(|i| i.file.path() == path) {
            if item.file.file_id() != expected {
                return Err(FileError::StaleView);
            }
            let id = item.file.document().id();
            self.select_tab(id)?;
        } else {
            self.check_room(&path)?;
            let file = self.explorer.open_file(&entry.path)?;
            if file.file_id() != expected || self.open.iter().any(|i| i.file.file_id() == expected)
            {
                return Err(FileError::StaleView);
            }
            self.attach(file, State::Clean);
        }
        Ok(None)
    }

    pub(super) fn browse(
        &mut self,
        request: TabRequest,
        selectable: impl FnOnce(&str, Range<usize>) -> bool,
    ) -> (Result<(), FileError>, SourceInput) {
        let mut matched = None;
        let result = (|| {
            self.bind_browser(&request)?;
            let direction = match request.action() {
                TabAction::Explore => return self.folder_page(&PathBuf::new()).map(Some),
                TabAction::Results => return Ok(Some(Listing::Results(self.current_results()?))),
                TabAction::Entry(index) => match request
                    .binding
                    .as_ref()
                    .and_then(|b| b.listing.as_deref())
                    .ok_or(FileError::StaleView)?
                {
                    Listing::Folder(path, entries) => {
                        if index == 0 {
                            return self
                                .folder_page(path.parent().ok_or(FileError::StaleView)?)
                                .map(Some);
                        }
                        return self
                            .visit_entry(entries.get(index - 1).ok_or(FileError::StaleView)?);
                    }
                    Listing::Results(page) => Destination::Row(page, index),
                },
                TabAction::Edit(_, Action::NextResult) => Destination::Next,
                TabAction::Edit(_, Action::PreviousResult) => Destination::Previous,
                _ => return Err(FileError::StaleView),
            };
            let CommandResult::SearchHit { index, .. } =
                self.navigate_checked(direction, selectable)?
            else {
                return Err(FileError::StaleSearch);
            };
            matched = Some(index + 1);
            Ok(None)
        })();
        let mut input = self.source_input();
        input.reveal = matched.is_some();
        let result = result.map(|page| {
            if let Some(page) = page {
                input.show_listing(page)
            }
        });
        input.notice = match &result {
            Ok(()) => matched.map(SourceNotice::WorkspaceHit),
            Err(FileError::SessionFull) => Some(SourceNotice::TabLimit),
            Err(FileError::StaleSearch) if request.action() == TabAction::Results => {
                Some(SourceNotice::SearchFailed)
            }
            Err(FileError::StaleSearch) => Some(SourceNotice::StaleResult),
            Err(FileError::Find(_)) => Some(SourceNotice::MatchUnavailable),
            Err(_) => Some(SourceNotice::OpenFailed),
        };
        (result, input)
    }
}

impl SourceInput {
    fn show_listing(&mut self, listing: Listing) {
        if let Some(binding) = &mut self.strip.binding {
            binding.listing = Some(Box::new(listing));
        }
    }
}
