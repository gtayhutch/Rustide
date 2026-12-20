//! Cancellable traversal and literal matching. No external search process.

use super::{
    DiskMatch, Job, MAX_SEARCH_BYTES, MAX_SEARCH_FILES, MAX_SEARCH_HITS, Matches, Reply, SearchHit,
    SearchLimit, SearchPage, SearchSource,
};
use crate::workspace::{
    Entry, EntryKind, FileError, MAX_DIRECTORY_ENTRIES, MAX_SCAN_ENTRIES,
    identity::{Anchor, Info},
    storage::DiskFile,
};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const CHUNK: usize = 64 * 1024;

pub(super) fn run(job: &Job) -> Reply {
    let mut scan = Scan {
        job,
        page: SearchPage::default(),
        disk_matches: Vec::new(),
        remaining: MAX_SEARCH_BYTES,
    };
    job.explorer.resolve(Path::new(""), true)?;
    scan.visit()?;
    job.request.check()?;
    job.explorer.resolve(Path::new(""), true)?;
    Ok(Matches {
        page: Arc::new(scan.page),
        disk: scan.disk_matches,
        query: job.query.clone(),
    })
}

struct Scan<'a> {
    job: &'a Job,
    page: SearchPage,
    disk_matches: Vec<DiskMatch>,
    remaining: usize,
}

impl Scan<'_> {
    fn visit(&mut self) -> Result<(), FileError> {
        let job = self.job;
        // Open text is authoritative even if the file disappeared from disk.
        for file in &job.open {
            job.request.check()?;
            let Some(doc) = &file.snapshot else {
                self.page.skipped_entries += 1;
                continue;
            };
            if !self.charge(doc.text().len()) {
                return Ok(());
            }
            self.search(
                &file.path,
                SearchSource::Open(doc.id(), doc.revision()),
                doc.text(),
            )?;
            if self.page.limit.is_some() {
                return Ok(());
            }
        }

        let mut folders = vec![PathBuf::new()];
        let mut entries_left = MAX_SCAN_ENTRIES;
        while let Some(folder) = folders.pop() {
            job.request.check()?;
            let listing =
                job.explorer
                    .list_checked(&folder, entries_left.min(MAX_DIRECTORY_ENTRIES), || {
                        job.request.check()
                    });
            let entries = match listing {
                Ok(entries) => entries,
                Err(FileError::ScanLimit) => {
                    self.page.limit = Some(SearchLimit::Entries);
                    break;
                }
                Err(FileError::Io(_)) if !folder.as_os_str().is_empty() => {
                    self.page.skipped_entries += 1;
                    continue;
                }
                Err(error) => return Err(error),
            };
            entries_left -= entries.len();
            let first_child = folders.len();
            for entry in entries {
                job.request.check()?;
                if excluded(&entry.path) {
                    self.page.skipped_entries += 1;
                    continue;
                }
                match entry.kind {
                    EntryKind::Directory => folders.push(entry.path),
                    EntryKind::File
                        if job.open.iter().any(|file| {
                            file.path == entry.path
                                || Some(file.id) == entry.id
                                || (cfg!(windows)
                                    && file.path.as_os_str().eq_ignore_ascii_case(&entry.path))
                        }) =>
                    {
                        continue;
                    }
                    EntryKind::File if !entry.multiple_links => {
                        match self.disk(&entry) {
                            Err(FileError::ScanLimit) => {
                                self.page.limit = Some(SearchLimit::Entries)
                            }
                            Err(
                                FileError::Io(_)
                                | FileError::UnsupportedText
                                | FileError::TooLarge
                                | FileError::NotRegular
                                | FileError::MultipleLinks,
                            ) => self.page.skipped_entries += 1,
                            other => other?,
                        }
                        if self.page.limit.is_some() {
                            return Ok(());
                        }
                    }
                    _ => self.page.skipped_entries += 1,
                }
            }
            // Pop children in native sorted order, after this folder's files.
            folders[first_child..].reverse();
        }
        Ok(())
    }

    fn charge(&mut self, bytes: usize) -> bool {
        if bytes > self.remaining {
            self.page.limit = Some(SearchLimit::Bytes);
            return false;
        }
        self.remaining -= bytes;
        true
    }

    fn disk(&mut self, entry: &Entry) -> Result<(), FileError> {
        let job = self.job;
        let path = job.explorer.resolve(&entry.path, false)?;
        let (mut handle, before) = DiskFile::search_handle(&path)?;
        let info = Info::of(&handle)?;
        if Some(info.id) != entry.id || info.links != 1 {
            return Err(FileError::NotRegular);
        }
        let len = before.len() as usize;
        if !self.charge(len) {
            return Ok(());
        }
        let mut bytes = vec![0; len];
        for chunk in bytes.chunks_mut(CHUNK) {
            job.request.check()?;
            handle.read_exact(chunk)?;
            if chunk.contains(&0) {
                return Err(FileError::UnsupportedText);
            }
        }
        job.request.check()?;
        job.explorer.validate_path(&path)?;
        let after = std::fs::symlink_metadata(&path)?;
        if !after.is_file()
            || crate::workspace::storage::is_link(&after)
            || after.len() != before.len()
            || after.modified()? != before.modified()?
            || Info::at(&path, &after)?.id != info.id
            || Info::of(&handle)?.links != 1
        {
            return Err(FileError::NotRegular);
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| FileError::UnsupportedText)?;
        let first = self.page.hits.len();
        self.search(&entry.path, SearchSource::Disk(info.id), text)?;
        if self.page.hits.len() == first {
            return Ok(());
        }
        job.request.check()?;
        if self.disk_matches.len() == MAX_SEARCH_FILES {
            self.page.hits.truncate(first);
            self.page.limit = Some(SearchLimit::Files);
            return Ok(());
        }
        match Anchor::checked(&path, &handle) {
            Ok(anchor) if !anchor.has_multiple_links() => {
                self.disk_matches.push(DiskMatch { anchor, bytes })
            }
            // Never deliver a row without its matching identity and bytes.
            _ => {
                self.page.hits.truncate(first);
                self.page.limit = None;
                self.page.skipped_entries += 1;
            }
        }
        Ok(())
    }

    fn search(&mut self, path: &Path, source: SearchSource, text: &str) -> Result<(), FileError> {
        self.page.searched_files += 1;
        let path: Arc<Path> = path.into();
        let query = self.job.query.text();
        let mut start = 0;
        let mut line = 1;
        let mut line_start = 0;
        while start < text.len() {
            self.job.request.check()?;
            // Own matches starting in this chunk. Look ahead just far enough
            // for the last possible start, even across a UTF-8 boundary.
            let end = text.floor_char_boundary((start + CHUNK).min(text.len()));
            let lookahead = text.ceil_char_boundary((end + query.len() - 1).min(text.len()));
            let mut counted = start;
            let mut next = end;
            for (offset, _) in text[start..lookahead].match_indices(query) {
                let pos = start + offset;
                if pos >= end {
                    break;
                }
                if self.page.hits.len() == MAX_SEARCH_HITS {
                    self.page.limit = Some(SearchLimit::Hits);
                    return Ok(());
                }
                advance(text, counted, pos, &mut line, &mut line_start);
                counted = pos;
                next = end.max(pos + query.len());
                self.page.hits.push(SearchHit {
                    path: path.clone(),
                    source,
                    range: pos..pos + query.len(),
                    line,
                    byte_column: pos - line_start + 1,
                });
            }
            // Preserve non-overlapping match_indices semantics across windows.
            advance(text, counted, next, &mut line, &mut line_start);
            start = next;
        }
        Ok(())
    }
}

fn advance(text: &str, from: usize, to: usize, line: &mut usize, line_start: &mut usize) {
    for (offset, _) in text[from..to].match_indices('\n') {
        *line += 1;
        *line_start = from + offset + 1;
    }
}

fn excluded(path: &Path) -> bool {
    let Some(name) = path.file_name() else {
        return true;
    };
    [".git", ".hg", ".svn", "target", "node_modules"]
        .iter()
        .any(|s| name.eq_ignore_ascii_case(s))
        || name
            .to_str()
            .is_some_and(|s| s.starts_with(".rustide-") && s.ends_with(".tmp"))
}
