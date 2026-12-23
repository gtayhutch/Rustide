//! Resolve one immutable result before changing tabs, selection or the cursor.
use super::{Matches, Request, SearchHit, SearchResults, SearchSource};
use crate::workspace::{
    CommandResult, DiskFile, FileBuffer, FileError, Session, identity::Info, session::State,
};
use std::path::Path;
use std::sync::Arc;

pub(in crate::workspace::session) enum Destination<'a> {
    Next,
    Previous,
    Row(&'a SearchResults, usize),
}

enum Target {
    Existing(usize),
    New(Box<FileBuffer>),
}

impl Session {
    pub(in crate::workspace::session) fn has_search_hits(&self) -> bool {
        self.search
            .as_ref()
            .and_then(|worker| worker.current.as_ref())
            .is_some_and(|request| request.matches().is_ok_and(|m| !m.page.hits.is_empty()))
    }

    pub(in crate::workspace::session) fn navigate_search(
        &mut self,
        destination: Destination<'_>,
    ) -> Result<CommandResult, FileError> {
        self.navigate_checked(destination, |_, _| true)
    }

    pub(in crate::workspace::session) fn navigate_checked(
        &mut self,
        destination: Destination<'_>,
        selectable: impl FnOnce(&str, std::ops::Range<usize>) -> bool,
    ) -> Result<CommandResult, FileError> {
        let worker = self.search.as_ref().ok_or(FileError::StaleSearch)?;
        let request = worker.current.clone().ok_or(FileError::StaleSearch)?;
        let matches = request.matches()?;
        let count = matches.page.hits.len();
        if count == 0 {
            return Err(FileError::StaleSearch);
        }
        let index = match destination {
            Destination::Next => worker.selected.map_or(0, |i| (i + 1) % count),
            Destination::Previous => worker
                .selected
                .unwrap_or(0)
                .checked_sub(1)
                .unwrap_or(count - 1),
            Destination::Row(results, row) => {
                if !Arc::ptr_eq(&request, &results.request) {
                    return Err(FileError::StaleSearch);
                }
                row
            }
        };
        let hit = matches.page.hits.get(index).ok_or(FileError::StaleSearch)?;
        let target = match self.resolve_hit(&request, &matches, hit) {
            Ok(target) => target,
            Err(FileError::SessionFull) => return Err(FileError::SessionFull),
            Err(_) => {
                request.cancel();
                return Err(FileError::StaleSearch);
            }
        };

        let file = match &target {
            Target::Existing(i) => &self.open[*i].file,
            Target::New(file) => file.as_ref(),
        };
        if !selectable(file.document().text(), hit.range.clone()) {
            return Err(FileError::Find(crate::FindError::InvalidSelection));
        }
        // Cancellation can race the disk read. Serialize only this in-memory
        // commit with cancel, never the read itself. No fallible work remains.
        #[cfg(test)]
        crate::workspace::recovery::probe::pause_at(
            crate::workspace::recovery::probe::Point::BeforeCommit,
        );
        let _guard = request
            .delivery
            .lock()
            .map_err(|_| FileError::WorkerStopped)?;
        request.check()?;
        let i = match target {
            Target::Existing(i) => i,
            Target::New(file) => {
                let i = self.open.len();
                self.push_tab(*file, State::Clean);
                i
            }
        };
        let item = &mut self.open[i];
        item.file.document.end_typing();
        item.view.anchor = hit.range.start;
        item.view.cursor = hit.range.end;
        let id = item.file.document().id();
        self.activate(Some(id));
        self.invalidate_commands();
        if let Some(worker) = &mut self.search {
            worker.selected = Some(index);
        }
        Ok(CommandResult::SearchHit { id, index })
    }

    fn resolve_hit(
        &self,
        request: &Request,
        matches: &Matches,
        hit: &SearchHit,
    ) -> Result<Target, FileError> {
        request.check()?;
        let read = |path: &Path| DiskFile::for_navigation(path, &|| request.check());
        let path = self.explorer.resolve(&hit.path, false)?;
        let (target, expected) = match hit.source {
            SearchSource::Open(id, rev) => {
                let i = self.index(id)?;
                let file = &self.open[i].file;
                if file.path() != path || file.document().revision() != rev {
                    return Err(FileError::StaleSearch);
                }
                // Compare disk with the saved baseline, never with dirty text.
                file.check_disk_with(read)?;
                (Target::Existing(i), file.file_id())
            }
            SearchSource::Disk(id) => {
                let proof = matches
                    .disk
                    .iter()
                    .find(|p| p.anchor.id == id)
                    .ok_or(FileError::StaleSearch)?;
                let target =
                    if let Some(i) = self.open.iter().position(|item| item.file.path() == path) {
                        // An earlier result already opened this exact document.
                        self.open[i].file.check_disk_with(read)?;
                        Target::Existing(i)
                    } else {
                        self.check_room(&path)?;
                        if self.open.iter().any(|f| f.file.file_id() == id) {
                            return Err(FileError::AlreadyOpen);
                        }
                        Target::New(Box::new(self.explorer.open_file_with(&hit.path, read)?))
                    };
                let file = match &target {
                    Target::Existing(i) => &self.open[*i].file,
                    Target::New(file) => file.as_ref(),
                };
                if file.file_id() != id || file.document().text().as_bytes() != proof.bytes {
                    return Err(FileError::StaleSearch);
                }
                (target, id)
            }
        };
        let file = match &target {
            Target::Existing(i) => &self.open[*i].file,
            Target::New(file) => file.as_ref(),
        };
        if file.document().text().get(hit.range.clone()) != Some(matches.query.text()) {
            return Err(FileError::StaleSearch);
        }
        self.explorer.validate_path(&path)?;
        let named = Info::named_file(&path)?;
        if named.id != expected || named.links != 1 {
            return Err(FileError::StaleSearch);
        }
        Ok(target)
    }
}
