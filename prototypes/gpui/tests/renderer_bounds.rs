#![forbid(unsafe_code)]

//! Independent arithmetic checks for the pinned D3D11 source review.
//! Run only with --no-default-features. No GPU, application or shader imports.
#![cfg(not(feature = "native"))]

const BUFFER_BYTES: usize = 256 * 1024 * 1024;
const STRIDES: [usize; 8] = [160, 112, 64, 112, 96, 56, 40, 112];

fn capacity(len: usize, stride: usize) -> Option<usize> {
    if stride == 0 || len.checked_mul(stride)? > BUFFER_BYTES {
        return None;
    }
    Some(len.checked_next_power_of_two()?.min(BUFFER_BYTES / stride))
}

#[test]
fn growth_is_clamped_after_rounding_for_every_reflected_stride() {
    for stride in STRIDES {
        let limit = BUFFER_BYTES / stride;
        for n in (0..24)
            .map(|shift| 1usize << shift)
            .filter(|n| *n <= limit)
            .chain([limit - 1, limit])
        {
            let allocated = capacity(n, stride).unwrap();
            assert!(n <= allocated && allocated * stride <= BUFFER_BYTES);
            assert!(u32::try_from(allocated * stride).is_ok());
        }
        assert_eq!(capacity(limit + 1, stride), None);
        assert_eq!(capacity(usize::MAX, stride), None);
    }
}

fn draw(start: u32, count: u32, uploaded: u32) -> bool {
    start.checked_add(count).is_some_and(|end| end <= uploaded)
}

#[test]
fn allocated_tail_is_not_part_of_a_shorter_upload() {
    // WRITE_DISCARD invalidates the old contents. Capacity alone cannot
    // establish which elements a later, smaller scene initialized.
    for allocated in 1..=32 {
        for uploaded in 0..=allocated {
            for first in 0..=allocated {
                for count in 0..=allocated {
                    if draw(first, count, uploaded) {
                        assert!(draw(first, count, allocated));
                        assert!((0..count).all(|i| first + i < uploaded));
                    }
                }
            }
        }
    }
    assert!(draw(4, 1, 64));
    assert!(!draw(4, 1, 4));
    assert!(!draw(u32::MAX, 1, u32::MAX));
}

#[test]
fn reverse_quad_indices_and_zero_draw() {
    for count in 0u32..=128 {
        let indices = (0..count).map(|i| (count - 1) - i);
        assert!(indices.eq((0..count).rev()));
    }
}

fn tile(
    paint: u32,
    paints: u32,
    base: u32,
    first: u32,
    count: u32,
    local: u32,
    uploaded: u32,
) -> bool {
    paint < paints
        && draw(first, count, local)
        && base
            .checked_add(first)
            .is_some_and(|start| draw(start, count, uploaded))
}

#[test]
fn paths_need_local_and_rebased_ranges_even_when_some_tiles_are_clipped() {
    // Three curves in one path and two in the next. Discarding a tile
    // does not compact the underlying curves. An empty solid tile is valid.
    assert!(tile(0, 2, 0, 1, 2, 3, 5));
    assert!(tile(1, 2, 3, 0, 2, 2, 5));
    assert!(tile(1, 2, 3, 2, 0, 2, 5));
    assert!(!tile(2, 2, 0, 0, 0, 3, 5));
    assert!(!tile(0, 2, 0, 2, 2, 3, 5));
    assert!(!tile(1, 2, 3, 0, 2, 2, 4));
    assert!(!tile(1, 2, u32::MAX, 1, 0, 2, 5));
    assert_eq!(capacity(6_710_886, 40), Some(6_710_886));
    assert_eq!(capacity(6_710_887, 40), None);
}

fn atlas(width: usize, height: usize, bytes_per_pixel: usize, bytes: usize) -> bool {
    (1..=16384).contains(&width)
        && (1..=16384).contains(&height)
        && matches!(bytes_per_pixel, 1 | 4)
        && width * height * bytes_per_pixel <= bytes
}

#[test]
fn atlas_must_reject_incomplete_pixels_before_publishing_a_tile() {
    // Packed and dedicated polychrome examples from the source report.
    // This checks only the byte counts. The retry test needs GPUI and WARP.
    for (width, height, required) in [(2, 2, 16), (513, 1, 2052)] {
        assert!(!atlas(width, height, 4, required - 1));
        assert!(atlas(width, height, 4, required));
    }
    for bpp in [1, 4] {
        let required = 16384 * 16384 * bpp;
        assert!(atlas(16384, 16384, bpp, required));
        assert!(!atlas(16384, 16384, bpp, required - 1));
        assert!(!atlas(0, 1, bpp, required));
        assert!(!atlas(16385, 1, bpp, required));
    }
}
