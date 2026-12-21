use super::*;
use std::io::Cursor;

const BINDING: Binding = Binding {
    project: [1; 16],
    store: [2; 16],
    file: [3; 16],
};

fn row(number: u64) -> Pending {
    Pending {
        task: TaskId::from_record(BINDING.store, 1, 7).unwrap(),
        key: ([4; 16], number),
        revision: 0,
        outcome: OUTCOMES[number as usize % OUTCOMES.len()],
    }
}

fn read(bytes: &[u8]) -> Result<Record, FileError> {
    read_pair::<SIZE, _>(
        &mut Cursor::new(bytes),
        |b| Record::copy(b, BINDING),
        |r| r.generation,
    )
    .map(|(r, _)| r)
}

#[test]
fn partial_creation_and_either_torn_copy_never_invent_an_outcome() {
    let old = Record {
        generation: 63,
        entries: (1..=63).map(row).collect(),
    };
    let new = Record {
        generation: 64,
        entries: (1..=64).map(row).collect(),
    };
    let before = old.encode(BINDING);
    let after = new.encode(BINDING);
    let mut bytes = before.repeat(2);
    for end in [0, 1, SIZE / 2, SIZE - 1] {
        assert!(read(&bytes[..end]).is_err());
        assert!(read(&bytes[..SIZE + end]).unwrap() == old);
    }
    // Exercise every prefix, including updates where part of a checksum
    // or the entire second copy is still from the preceding generation.
    for end in 0..=SIZE {
        bytes[..end].copy_from_slice(&after[..end]);
        let expected = if bytes[..SIZE] == after { &new } else { &old };
        assert!(&read(&bytes).unwrap() == expected);
    }
    for end in 0..=SIZE {
        bytes[SIZE..SIZE + end].copy_from_slice(&after[..end]);
        assert!(read(&bytes).unwrap() == new);
    }
    bytes.push(0);
    assert!(read(&bytes).is_err());
}

#[test]
fn a_valid_checksum_cannot_admit_foreign_duplicate_or_inconsistent_results() {
    let old = Record {
        generation: 2,
        entries: vec![row(1), row(2)],
    };
    let good = old.encode(BINDING);
    let rejects = |bad: Vec<u8>| assert!(read(&[good.clone(), bad].concat()).is_err());
    for offset in [0, 8, 24, 40, 64, 64 + ENTRY - 1] {
        let mut bad = good.clone();
        bad[offset] = 255;
        if offset == 64 {
            bad[offset..offset + 8].fill(0)
        }
        let crc = crc32(&bad[..SIZE - 4]);
        bad[SIZE - 4..].copy_from_slice(&crc.to_le_bytes());
        rejects(bad);
    }
    for (generation, entries) in [
        (2, vec![row(1)]),
        (4, vec![row(1)]),
        (3, vec![row(0)]),
        (3, vec![row(1), row(1)]),
        (3, vec![row(2), row(1)]),
    ] {
        rejects(
            Record {
                generation,
                entries,
            }
            .encode(BINDING),
        )
    }
    let mut damaged = good.repeat(2);
    damaged[84] ^= 1;
    assert!(read(&damaged).unwrap() == old);
    damaged[SIZE + 84] ^= 1;
    assert!(read(&damaged).is_err());
}
