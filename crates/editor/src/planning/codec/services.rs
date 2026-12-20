//! V5 service annotations. These are developer-owned values, never extracted
//! configuration or permission to access a file.
use super::{Damaged, Limit, Reader, Writer};
use crate::compose::MAX_NAME_BYTES;
use crate::planning::{
    MAX_PATH, MAX_SERVICE_ANNOTATIONS, MAX_TEXT, MapPosition, PlanError, ServiceAnnotation,
};
use std::collections::BTreeSet;
use std::path::Path;

// u16 count. Per entry three u16 lengths, a position tag and up to two i32s.
pub(super) const LIMIT: usize =
    2 + MAX_SERVICE_ANNOTATIONS * (6 + MAX_PATH + MAX_NAME_BYTES + MAX_TEXT + 1 + 8);

pub(super) fn encode(entries: &[ServiceAnnotation]) -> Result<Vec<u8>, PlanError> {
    if entries.len() > MAX_SERVICE_ANNOTATIONS {
        return Err(Limit);
    }
    let mut out = Writer::<LIMIT>(Vec::new());
    out.count(entries.len())?;
    for entry in entries {
        out.text(entry.path().to_str().ok_or(Damaged)?)?;
        out.text(entry.service())?;
        if let Some(point) = entry.position() {
            out.put(&[1])?;
            out.put(&point.x.to_le_bytes())?;
            out.put(&point.y.to_le_bytes())?;
        } else {
            out.put(&[0])?;
        }
        out.text(entry.note())?;
    }
    Ok(out.0)
}

pub(super) fn read_annotations(
    input: &mut Reader<'_>,
) -> Result<Vec<ServiceAnnotation>, PlanError> {
    let start = input.0.len();
    let count = input.count(MAX_SERVICE_ANNOTATIONS)?;
    let mut entries = Vec::with_capacity(count);
    let mut keys = BTreeSet::new();
    for _ in 0..count {
        let path = Path::new(input.string(MAX_PATH)?);
        let service = input.string(MAX_NAME_BYTES)?;
        if !keys.insert((path, service)) {
            return Err(Damaged);
        }
        let position = match input.byte()? {
            0 => None,
            1 => Some(MapPosition {
                x: i32::from_le_bytes(input.take()?),
                y: i32::from_le_bytes(input.take()?),
            }),
            _ => return Err(Damaged),
        };
        let note = input.string(MAX_TEXT)?;
        let entry = ServiceAnnotation::checked(path, service, position, note)
            .map_err(|_| Damaged)?
            .ok_or(Damaged)?;
        entries.push(entry);
    }
    if start - input.0.len() > LIMIT {
        return Err(Damaged);
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::planning::{MAX_COORDINATE, MindMap, codec};

    fn decode(bytes: &[u8]) -> Result<Vec<ServiceAnnotation>, PlanError> {
        let mut input = Reader(bytes);
        let entries = read_annotations(&mut input)?;
        input.0.is_empty().then_some(entries).ok_or(Damaged)
    }

    #[test]
    fn a_v5_snapshot_requires_both_sections_and_exact_lengths() {
        let entry = ServiceAnnotation::checked(Path::new("compose.yaml"), "db", None, "🧭")
            .unwrap()
            .unwrap();
        let annotations = [entry];
        let mut bytes =
            codec::encode(&[], &[], &MindMap::default(), &annotations, &[], [3; 16]).unwrap();
        // V5 ends before the v6 link count.
        bytes.truncate(bytes.len() - 2);
        let read = |data: &[u8]| codec::decode(data, 5, [3; 16]);
        assert!(read(&bytes).unwrap().annotations == annotations);
        for end in 0..bytes.len() {
            assert!(matches!(read(&bytes[..end]), Err(Damaged)));
        }
        let len = u32::from_le_bytes(bytes[..4].try_into().unwrap());
        for invalid in [0, len - 1, len + 1, u32::MAX] {
            let mut bad = bytes.clone();
            bad[..4].copy_from_slice(&invalid.to_le_bytes());
            assert!(matches!(read(&bad), Err(Damaged)));
        }
        let mut extra = bytes;
        extra.push(0);
        assert!(matches!(read(&extra), Err(Damaged)));
    }

    #[test]
    fn reject_invalid_keys_tags_coordinates_text_and_repeated_keys() {
        let mut fixture = vec![1, 0, 1, 0, b'p', 1, 0, b's', 1];
        fixture.extend(2i32.to_le_bytes());
        fixture.extend((-2i32).to_le_bytes());
        fixture.extend([1, 0, b'n']);
        let entries = decode(&fixture).unwrap();
        assert_eq!(encode(&entries).unwrap(), fixture);
        for (offset, byte) in [
            (1, 2),
            (3, 255),
            (4, b'.'),
            (7, b'/'),
            (8, 2),
            (12, 127),
            (16, 0),
            (18, 255),
            (19, 255),
            (19, 0),
        ] {
            let mut bad = fixture.clone();
            bad[offset] = byte;
            assert!(matches!(decode(&bad), Err(Damaged)), "byte {offset}");
        }
        let mut duplicate = fixture.clone();
        duplicate[0] = 2;
        duplicate.extend(&fixture[2..]);
        *duplicate.last_mut().unwrap() = b'x';
        assert!(matches!(decode(&duplicate), Err(Damaged)));
    }

    #[test]
    fn independent_annotation_budget_fits_every_entry_at_its_limits() {
        let path = "p".repeat(MAX_PATH);
        let note = "é".repeat(MAX_TEXT / 2);
        let point = MapPosition {
            x: MAX_COORDINATE,
            y: -MAX_COORDINATE,
        };
        let entries = (0..MAX_SERVICE_ANNOTATIONS)
            .map(|i| {
                let service = format!("{i:0MAX_NAME_BYTES$}");
                ServiceAnnotation::checked(Path::new(&path), &service, Some(point), &note)
                    .unwrap()
                    .unwrap()
            })
            .collect::<Vec<_>>();
        let bytes = encode(&entries).unwrap();
        assert_eq!(bytes.len(), LIMIT);
        assert!(decode(&bytes).unwrap() == entries);
    }
}
