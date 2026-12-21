//! Replacing the inactive bank of a document checkpoint.
use std::fs::File;
use std::io::{self, Read, Seek, Write};

const BLOCK: usize = 128 * 1024;
const MIN: usize = 1024 * 1024;

pub(super) fn write(file: &mut File, bytes: &[u8], remaining: u64) -> io::Result<()> {
    // journal_file excludes other readers and writers for the lifetime of
    // this Windows handle. Unix locks only exclude cooperating writers.
    if cfg!(windows) && bytes.len() >= MIN && remaining >= MIN as u64 {
        write_changed(file, bytes, remaining)?;
        Ok(())
    } else {
        file.write_all(bytes)
    }
}

fn write_changed(
    file: &mut (impl Read + Seek + Write),
    mut bytes: &[u8],
    mut remaining: u64,
) -> io::Result<usize> {
    // Compare against the *actual* inactive bank, including any damage,
    // never the last editor snapshot or a checksum. A matching read and
    // a replacement both leave the cursor at the start of the next block.
    let mut scratch = vec![0; BLOCK];
    let mut written = 0;
    while !bytes.is_empty() {
        let len = BLOCK.min(bytes.len());
        // Limit seek/write pairs on dense edits. Also write the entire
        // remaining suffix at once when growing past the previous end.
        if written >= 4 * BLOCK || remaining < len as u64 {
            file.write_all(bytes)?;
            return Ok(written + bytes.len());
        }
        let (block, tail) = bytes.split_at(len);
        file.read_exact(&mut scratch[..len])?;
        if scratch[..len] != *block {
            file.seek_relative(-(len as i64))?;
            file.write_all(block)?;
            written += len;
        }
        bytes = tail;
        remaining -= len as u64;
    }
    Ok(written)
}

#[test]
fn sparse_edit_rewrites_only_changed_blocks() {
    let mut bank = io::Cursor::new(vec![b'x'; 2 * MIN + 13]);
    let mut next = bank.get_ref().clone();
    for index in [8, MIN + 75, 2 * MIN + 12] {
        next[index] = b'y';
    }
    let written = write_changed(&mut bank, &next, next.len() as u64).unwrap();
    assert_eq!(written, 2 * BLOCK + 13);
    assert!(bank.into_inner() == next);
}

#[test]
fn changed_blocks_handle_growth_shrink_and_dense_replacements() {
    for len in [MIN - 1, MIN, MIN + 1, 2 * MIN + 7] {
        let mut bank = io::Cursor::new(vec![0; MIN + 5]);
        let old_len = bank.get_ref().len() as u64;
        let mut next = vec![0; len];
        next[BLOCK - 1..=BLOCK].fill(1);
        next[len - 1] = 1;
        write_changed(&mut bank, &next, old_len).unwrap();
        assert_eq!(bank.position(), len as u64);
        bank.get_mut().truncate(len);
        assert!(*bank.get_ref() == next);

        bank.rewind().unwrap();
        next.fill(2);
        assert_eq!(write_changed(&mut bank, &next, len as u64).unwrap(), len);
        assert!(bank.into_inner() == next);
    }
    let mut short = vec![0; BLOCK + 1];
    let mut bank = io::Cursor::new(short.as_mut_slice());
    let error = write_changed(&mut bank, &vec![1; MIN], (BLOCK + 1) as u64).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WriteZero);
}

#[test]
fn interrupted_comparison_preserves_the_other_generation_across_restart() {
    use super::{FileBuffer, FileError, RecoveryJournal, record, write_synced_with};
    use std::fs;

    let root = std::env::temp_dir();
    #[cfg(unix)]
    let root = root.canonicalize().unwrap();
    let root = root.join(format!("rustide-blocks-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let path = root.join("file");
    let saved = "x".repeat(MIN);
    fs::write(&path, &saved).unwrap();
    let mut file = FileBuffer::open(&path).unwrap();
    let store = root.join("private");
    let mut journal = RecoveryJournal::create(&store).unwrap();
    for mark in ["1", "2"] {
        file.replace(0..1, mark).unwrap();
        journal.checkpoint(&file).unwrap();
    }
    let previous = file.document.text().to_owned();
    file.replace(0..1, "3").unwrap();
    let slot = &mut journal.slots[0];
    let (target, generation) = slot.next_write().unwrap();
    let next = record::encode(&file, generation).unwrap();
    let bank = &mut slot.banks[target];
    let result = write_synced_with(bank, &next, |bank, bytes, remaining| {
        // Simulate a short second read after the generation has changed.
        bank.set_len((BLOCK + 1) as u64)?;
        write_changed(bank, bytes, remaining)?;
        Ok(())
    });
    assert!(matches!(result, Err(FileError::Io(e)) if e.kind() == io::ErrorKind::UnexpectedEof));
    bank.rewind().unwrap();
    let mut first = vec![0; BLOCK];
    bank.read_exact(&mut first).unwrap();
    assert!(first == next[..BLOCK]);
    drop((file, journal));

    let mut journal = RecoveryJournal::open(&store).unwrap();
    let preview = journal.inspect(0).unwrap().unwrap();
    assert!(preview.has_damage());
    assert!(preview.text() == previous && preview.saved_text() == saved);
    let mut restored = journal.restore(&preview, &path).unwrap();
    restored.replace(0..1, "3").unwrap();
    journal.checkpoint(&restored).unwrap();
    let preview = journal.inspect(0).unwrap().unwrap();
    assert!(!preview.has_damage());
    assert!(preview.text() == restored.document.text());
    assert!(fs::read(&path).unwrap() == saved.as_bytes());
    drop((restored, journal));
    fs::remove_dir_all(root).unwrap();
}
