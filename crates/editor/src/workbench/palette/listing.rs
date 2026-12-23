//! Build bounded display rows on the preparation thread. The worker retains
//! native names and search receipts separately from the displayed strings.
use super::{Key, Palette, Picker, Row, display_char};
use crate::workbench::Listing;
use crate::workspace::{EntryKind, SearchSource};
use std::path::Path;

fn caption(path: &Path, max: usize) -> String {
    let text = path.to_string_lossy();
    let start = text.char_indices().rev().nth(max - 1).map_or(0, |(i, _)| i);
    let mut label = if start == 0 {
        String::new()
    } else {
        "…".into()
    };
    label.extend(text[start..].chars().map(display_char));
    label
}

fn count(n: usize, singular: &str, plural: &str) -> String {
    format!("{n} {}", if n == 1 { singular } else { plural })
}

impl Palette {
    pub(in crate::workbench) fn listing(listing: &Listing) -> Option<Self> {
        let mut rows = Vec::new();
        let (title, context, summary) = match listing {
            Listing::Folder(path, entries) => {
                if !path.as_os_str().is_empty() {
                    rows.push(Row {
                        key: Key::Entry(0),
                        group: "Up",
                        label: "Parent folder".into(),
                        hint: String::new(),
                        disabled: None,
                    });
                }
                for (i, entry) in entries.iter().enumerate() {
                    let (group, disabled) = match entry.kind {
                        EntryKind::Directory => ("Folder", None),
                        EntryKind::File if !entry.multiple_links => ("File", None),
                        _ => ("Skipped", Some("Unsupported entry")),
                    };
                    rows.push(Row {
                        key: Key::Entry(i + 1),
                        group,
                        label: caption(Path::new(entry.path.file_name()?), 96),
                        hint: if entry.kind == EntryKind::Directory {
                            "Open".into()
                        } else {
                            String::new()
                        },
                        disabled,
                    });
                }
                let place = if path.as_os_str().is_empty() {
                    "Project root".into()
                } else {
                    caption(path, 32)
                };
                (
                    "Folder explorer",
                    count(entries.len(), "entry", "entries"),
                    format!("{place}   ·   Enter  Open"),
                )
            }
            Listing::Results(results) => {
                let page = results.page().ok()?;
                for (i, hit) in page.hits.iter().enumerate() {
                    rows.push(Row {
                        key: Key::Entry(i),
                        group: match hit.source {
                            SearchSource::Open(..) => "Buffer",
                            SearchSource::Disk(_) => "Disk",
                        },
                        label: caption(&hit.path, 96),
                        hint: format!("L{}   B{}", hit.line, hit.byte_column),
                        disabled: None,
                    });
                }
                let limit = if page.limit.is_some() {
                    "Partial   ·   "
                } else {
                    ""
                };
                (
                    "Search results",
                    count(page.hits.len(), "hit", "hits"),
                    format!(
                        "{limit}{}   ·   {} skipped   ·   Enter  Open",
                        count(page.searched_files, "file", "files"),
                        page.skipped_entries
                    ),
                )
            }
        };
        let mut picker = Picker::new(rows);
        picker.edge(false);
        if matches!(listing, Listing::Folder(path, _) if !path.as_os_str().is_empty()) {
            // Prefer the first usable child. With none, wrap back to Up.
            picker.step(true);
        }
        Some(Self {
            title,
            context,
            summary: Some(summary),
            field: None,
            picker,
            filter: String::new(),
            invalid: false,
            top: 0,
        })
    }
}
