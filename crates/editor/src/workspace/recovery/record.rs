//! Version 1. Lengths are byte counts. The checksum detects accidental damage.
//! No path from a checkpoint is ever passed to filesystem operations.
use super::{FileBuffer, FileError, InvalidJournal, MAX_FILE_BYTES, validate};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"RSTREC01";
const PATH_LIMIT: usize = 64 * 1024;
// Magic, generation, disk ID, three u32 lengths, trailing CRC-32.
const OVERHEAD: usize = 8 + 8 + 16 + 12 + 4;
pub(super) const LIMIT: usize = OVERHEAD + PATH_LIMIT + 2 * MAX_FILE_BYTES;

#[derive(PartialEq)]
pub(super) struct Record {
    pub generation: u64,
    pub id: [u8; 16],
    pub path: PathBuf,
    pub saved: String,
    pub local: String,
}

#[cfg(windows)]
fn encode_path(path: &Path) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect()
}

#[cfg(windows)]
fn decode_path(raw: &[u8]) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let (pairs, rest) = raw.as_chunks::<2>();
    let wide: Vec<_> = pairs.iter().copied().map(u16::from_le_bytes).collect();
    (rest.is_empty() && !wide.contains(&0)).then(|| std::ffi::OsString::from_wide(&wide).into())
}

#[cfg(not(windows))]
fn encode_path(path: &Path) -> Vec<u8> {
    path.as_os_str().as_encoded_bytes().to_vec()
}

#[cfg(unix)]
fn decode_path(raw: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    (!raw.contains(&0)).then(|| std::ffi::OsStr::from_bytes(raw).into())
}

#[cfg(not(any(unix, windows)))]
fn decode_path(_: &[u8]) -> Option<PathBuf> {
    None
}

#[cfg(all(test, unix))]
#[test]
fn unix_path_bytes_round_trip_even_when_a_volume_rejects_the_name() {
    use std::os::unix::ffi::OsStrExt;
    let bytes = b"/project/draft-\xff";
    let path = Path::new(std::ffi::OsStr::from_bytes(bytes));
    assert_eq!(encode_path(path), bytes);
    assert_eq!(decode_path(bytes).unwrap().as_os_str(), path.as_os_str());
    assert!(decode_path(b"/project/\0").is_none());
}

pub(super) fn encode(file: &FileBuffer, generation: u64) -> Result<Vec<u8>, FileError> {
    let saved = file.document.saved.text();
    let local = file.document.text();
    validate(saved)?;
    validate(local)?;
    let path = encode_path(file.path());
    if path.len() > PATH_LIMIT {
        return Err(InvalidJournal);
    }
    let mut bytes = Vec::with_capacity(OVERHEAD + path.len() + saved.len() + local.len());
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&generation.to_le_bytes());
    bytes.extend_from_slice(&file.file_id().encoded());
    for len in [path.len(), saved.len(), local.len()] {
        bytes.extend_from_slice(&(len as u32).to_le_bytes());
    }
    bytes.extend_from_slice(&path);
    bytes.extend_from_slice(saved.as_bytes());
    bytes.extend_from_slice(local.as_bytes());
    bytes.extend_from_slice(&crc32(&bytes).to_le_bytes());
    Ok(bytes)
}

fn take<const N: usize>(data: &mut &[u8]) -> Option<[u8; N]> {
    let (chunk, rest) = data.split_first_chunk()?;
    *data = rest;
    Some(*chunk)
}

fn text(data: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(data).ok()?;
    validate(s).ok()?;
    Some(s.to_owned())
}

pub(super) fn decode(bytes: &[u8]) -> Option<Record> {
    if !(OVERHEAD..=LIMIT).contains(&bytes.len()) {
        return None;
    }
    let (body, checksum) = bytes.split_last_chunk()?;
    let mut data = body.strip_prefix(MAGIC)?;
    let generation = u64::from_le_bytes(take(&mut data)?);
    let id = take(&mut data)?;
    let path_len = u32::from_le_bytes(take(&mut data)?) as usize;
    let saved_len = u32::from_le_bytes(take(&mut data)?) as usize;
    let local_len = u32::from_le_bytes(take(&mut data)?) as usize;
    if generation == 0
        || path_len > PATH_LIMIT
        || saved_len > MAX_FILE_BYTES
        || local_len > MAX_FILE_BYTES
        || data.len() != path_len + saved_len + local_len
        || crc32(body) != u32::from_le_bytes(*checksum)
    {
        return None;
    }
    let path = decode_path(&data[..path_len])?;
    let (saved, local) = data[path_len..].split_at(saved_len);
    if !path.is_absolute() || path.file_name().is_none() || saved == local {
        return None;
    }
    Some(Record {
        generation,
        id,
        path,
        saved: text(saved)?,
        local: text(local)?,
    })
}

// IEEE CRC-32, reflected. A private directory is still required for trust.
pub(super) fn crc32(data: &[u8]) -> u32 {
    const TABLE: [u32; 256] = {
        let mut table = [0u32; 256];
        let mut i = 0;
        while i < table.len() {
            let mut n = i as u32;
            let mut bit = 0;
            while bit < 8 {
                n = if n & 1 == 1 {
                    (n >> 1) ^ 0xedb88320
                } else {
                    n >> 1
                };
                bit += 1;
            }
            table[i] = n;
            i += 1;
        }
        table
    };
    !data.iter().fold(u32::MAX, |crc, &byte| {
        TABLE[((crc as u8) ^ byte) as usize] ^ (crc >> 8)
    })
}

#[test]
fn checksum_reference_and_short_or_hostile_headers() {
    assert_eq!(crc32(b"123456789"), 0xcbf43926);
    for size in 0..OVERHEAD {
        assert!(decode(&[0; OVERHEAD][..size]).is_none());
    }
    let mut header = [0xff; OVERHEAD];
    header[..8].copy_from_slice(MAGIC);
    let crc = crc32(&header[..OVERHEAD - 4]);
    header[OVERHEAD - 4..].copy_from_slice(&crc.to_le_bytes());
    assert!(decode(&header).is_none());
}
