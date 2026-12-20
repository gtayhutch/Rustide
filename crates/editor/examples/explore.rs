#![forbid(unsafe_code)]

//! List just the selected level. Never parse files or execute project code.

use rustide_editor::workspace::{EntryKind, Explorer};
use std::io::{self, Write};
use std::process::ExitCode;

fn list() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let root = args
        .next()
        .ok_or("Usage: explore <folder> [relative-subfolder]")?;
    let relative = args.next().unwrap_or_default();
    if args.next().is_some() {
        return Err("Expected one folder and at most one relative subfolder.".into());
    }
    let entries = Explorer::open(root)?.list(relative)?;
    let mut output = io::stdout().lock();
    for entry in entries {
        let label = match entry.kind {
            EntryKind::Directory => "folder",
            EntryKind::File => "file",
            EntryKind::Link => "link",
            EntryKind::Other => "other",
        };
        // Debug formatting escapes terminal control characters in names.
        writeln!(output, "{label:6}  {:?}", entry.path)?;
    }
    Ok(())
}

fn main() -> ExitCode {
    match list() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
