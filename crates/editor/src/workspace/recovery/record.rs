//! Version 1. Lengths are byte counts. The checksum detects accidental damage.
//! No path from a checkpoint is ever passed to filesystem operations.
#[cfg(test)]
use super::probe::{Checkpoint, mark};
use super::{FileBuffer, FileError, InvalidJournal, MAX_FILE_BYTES, validate};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"RSTREC01";
const PATH_LIMIT: usize = 64 * 1024;
// Magic, generation, disk ID, three u32 lengths, trailing CRC-32.
const OVERHEAD: usize = 8 + 8 + 16 + 12 + 4;
pub(super) const LIMIT: usize = OVERHEAD + PATH_LIMIT + 2 * MAX_FILE_BYTES;

#[derive(PartialEq)]
pub(super) struct Record<T = String> {
    pub generation: u64,
    pub id: [u8; 16],
    pub path: PathBuf,
    pub saved: T,
    pub local: T,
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

#[cfg(test)]
pub(super) fn encode(file: &FileBuffer, generation: u64) -> Result<Vec<u8>, FileError> {
    encode_text(file, file.document.text(), generation)
}

pub(super) fn encode_text(
    file: &FileBuffer,
    local: &str,
    generation: u64,
) -> Result<Vec<u8>, FileError> {
    #[cfg(test)]
    mark(Checkpoint::Encoding);
    let saved = file.document.saved.text();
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
    #[cfg(test)]
    super::probe::reach(super::probe::Phase::Encode(generation));
    bytes.extend_from_slice(local.as_bytes());
    #[cfg(test)]
    mark(Checkpoint::Payload);
    bytes.extend_from_slice(&crc32(&bytes).to_le_bytes());
    #[cfg(test)]
    mark(Checkpoint::Encoded);
    Ok(bytes)
}

fn take<const N: usize>(data: &mut &[u8]) -> Option<[u8; N]> {
    let (chunk, rest) = data.split_first_chunk()?;
    *data = rest;
    Some(*chunk)
}

fn text(data: &[u8]) -> Option<&str> {
    let s = std::str::from_utf8(data).ok()?;
    validate(s).ok()?;
    Some(s)
}

// Validate both slices before deciding what text the caller needs to retain.
pub(super) fn decode<'a, T>(bytes: &'a [u8], retain: impl Fn(&'a str) -> T) -> Option<Record<T>> {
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
    #[cfg(test)]
    super::probe::reach(super::probe::Phase::Validate(generation));
    if generation == 0
        || path_len > PATH_LIMIT
        || saved_len > MAX_FILE_BYTES
        || local_len > MAX_FILE_BYTES
        || data.len() != path_len + saved_len + local_len
        || crc32(body) != u32::from_le_bytes(*checksum)
    {
        return None;
    }
    #[cfg(test)]
    mark(Checkpoint::Verified);
    let path = decode_path(&data[..path_len])?;
    let (saved, local) = data[path_len..].split_at(saved_len);
    if !path.is_absolute() || path.file_name().is_none() || saved == local {
        return None;
    }
    let saved = text(saved)?;
    let local = text(local)?;
    #[cfg(test)]
    mark(Checkpoint::Decoded);
    Some(Record {
        generation,
        id,
        path,
        saved: retain(saved),
        local: retain(local),
    })
}

// IEEE CRC-32, reflected. A private directory is still required for trust.
pub(super) fn crc32(data: &[u8]) -> u32 {
    // Slicing by eight. Row k is a byte's contribution after k more
    // zero bytes. Generate the 8 KiB table at compile time.
    static TABLES: [[u32; 256]; 8] = {
        let mut tables = [[0; 256]; 8];
        let mut byte = 0;
        while byte < 256 {
            let mut n = byte as u32;
            let mut row = 0;
            while row < 8 {
                let mut bit = 0;
                while bit < 8 {
                    n = if n & 1 == 1 {
                        (n >> 1) ^ 0xedb88320
                    } else {
                        n >> 1
                    };
                    bit += 1;
                }
                tables[row][byte] = n;
                row += 1;
            }
            byte += 1;
        }
        tables
    };
    let (blocks, tail) = data.as_chunks::<8>();
    let mut crc = u32::MAX;
    for &block in blocks {
        let [a, b, c, d, e, f, g, h] = (u64::from_le_bytes(block) ^ u64::from(crc)).to_le_bytes();
        crc = TABLES[7][a as usize]
            ^ TABLES[6][b as usize]
            ^ TABLES[5][c as usize]
            ^ TABLES[4][d as usize]
            ^ TABLES[3][e as usize]
            ^ TABLES[2][f as usize]
            ^ TABLES[1][g as usize]
            ^ TABLES[0][h as usize];
    }
    !tail.iter().fold(crc, |crc, &byte| {
        TABLES[0][((crc as u8) ^ byte) as usize] ^ (crc >> 8)
    })
}

#[test]
fn checksum_matches_the_bitwise_format_at_every_byte_offset_and_tail_length() {
    // Independent of the lookups used for recovery, attempts and plans.
    fn bitwise(bytes: &[u8]) -> u32 {
        let mut crc = u32::MAX;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let low = crc & 1;
                crc >>= 1;
                if low == 1 {
                    crc ^= 0xedb88320;
                }
            }
        }
        !crc
    }
    let bytes: Vec<_> = (0u8..=255).cycle().take(4096 + 16).collect();
    for offset in 0..8 {
        for len in (0..=24).chain(4096..4104) {
            let data = &bytes[offset..offset + len];
            assert_eq!(crc32(data), bitwise(data));
        }
    }
}

#[test]
fn checksum_reference_and_short_or_hostile_headers() {
    assert_eq!(crc32(b"123456789"), 0xcbf43926);
    for size in 0..OVERHEAD {
        assert!(decode(&[0; OVERHEAD][..size], str::to_owned).is_none());
    }
    let mut header = [0xff; OVERHEAD];
    header[..8].copy_from_slice(MAGIC);
    let crc = crc32(&header[..OVERHEAD - 4]);
    header[OVERHEAD - 4..].copy_from_slice(&crc.to_le_bytes());
    assert!(decode(&header, str::to_owned).is_none());
}
