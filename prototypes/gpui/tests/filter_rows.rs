#![forbid(unsafe_code)]
#![cfg(not(feature = "native"))]

//! Independent byte-range checks for filtra rows.
//! These tests use scalar array copies and arithmetic only.

const RGBA: usize = 4;
const BLOCK: usize = 8 * RGBA;

// A missing source represents transparent pixels. A present source must cover
// exactly this segment. Reject a mismatched pair before writing any output.
fn copy_segment(input: Option<&[u8]>, output: &mut [u8]) -> Option<()> {
    if !output.len().is_multiple_of(RGBA) || input.is_some_and(|row| row.len() != output.len()) {
        return None;
    }
    for (index, part) in output.chunks_mut(BLOCK).enumerate() {
        let mut block = [0; BLOCK];
        if let Some(row) = input {
            let start = index * BLOCK;
            block[..part.len()].copy_from_slice(&row[start..start + part.len()]);
        }
        part.copy_from_slice(&block[..part.len()]);
    }
    Some(())
}

#[test]
fn partial_segments_preserve_both_neighbors() {
    for width in 0..=65 {
        let len = width * RGBA;
        let input = (0..len).map(|i| (i % 251) as u8).collect::<Vec<_>>();
        for offset in 0..BLOCK {
            let start = offset + 1;
            let mut row = vec![0xff; start + len + BLOCK];
            for src in [Some(input.as_slice()), None] {
                copy_segment(src, &mut row[start..start + len]).unwrap();
                if let Some(pixels) = src {
                    assert_eq!(&row[start..start + len], pixels);
                } else {
                    assert!(row[start..start + len].iter().all(|&b| b == 0));
                }
                assert!(row[..start].iter().all(|&b| b == 0xff));
                assert!(row[start + len..].iter().all(|&b| b == 0xff));
            }
        }
    }
}

#[test]
fn reject_different_lengths_and_partial_pixels_before_copying() {
    let mut output = [7; 36];
    for input in [&[1; 32][..], &[1; 40][..]] {
        assert_eq!(copy_segment(Some(input), &mut output), None);
    }
    assert_eq!(copy_segment(None, &mut output[..35]), None);
    assert_eq!(output, [7; 36]);
}

// The blur pass pads to eight pixels or, for horizontal doubling, a pair
// of eight-pixel blocks starting on an even coordinate.
#[derive(Debug, PartialEq, Eq)]
struct BlurRow {
    staging: usize,
    skipped: usize,
    direct: usize,
    copied: usize,
}

fn blur_row(x: i32, width: usize, doubling: bool, budget: usize) -> Option<BlurRow> {
    let skipped = if doubling && x.rem_euclid(2) == 1 {
        RGBA
    } else {
        0
    };
    let bytes = width.checked_mul(RGBA)?;
    let group = if doubling { 2 * BLOCK } else { BLOCK };
    let staging = bytes
        .checked_add(skipped)?
        .checked_next_multiple_of(group)?;
    if staging > budget || staging > isize::MAX as usize {
        return None;
    }
    let direct = if skipped == 0 {
        bytes / BLOCK * BLOCK
    } else {
        0
    };
    let copied = bytes - direct;
    (skipped.checked_add(copied)? <= staging).then_some(BlurRow {
        staging,
        skipped,
        direct,
        copied,
    })
}

#[test]
fn an_odd_start_can_require_another_pair_of_blocks() {
    assert_eq!(
        blur_row(-1, 16, true, 128),
        Some(BlurRow {
            staging: 128,
            skipped: 4,
            direct: 0,
            copied: 64
        })
    );
    assert_eq!(blur_row(-1, 16, true, 127), None);
    assert_eq!(blur_row(0, 16, true, 64).unwrap().direct, 64);
    assert_eq!(blur_row(1, usize::MAX, true, usize::MAX), None);
    assert_eq!(blur_row(1, usize::MAX / 4, true, usize::MAX), None);
}

#[test]
fn blur_copy_ranges_fit_for_all_output_widths_of_the_probe() {
    for width in 1..=8192 {
        for x in [-3, -2, 0, 1] {
            for doubling in [false, true] {
                let row = blur_row(x, width, doubling, usize::MAX).unwrap();
                assert_eq!(row.direct + row.copied, width * RGBA);
                assert!(row.direct.is_multiple_of(BLOCK));
                assert!(row.skipped + row.copied <= row.staging);
                assert!(blur_row(x, width, doubling, row.staging - 1).is_none());
            }
        }
    }
}
