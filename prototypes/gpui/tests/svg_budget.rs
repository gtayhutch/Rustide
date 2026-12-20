#![forbid(unsafe_code)]
#![cfg(not(feature = "native"))]

//! Arithmetic fixture for the SVG allocation review. No parser, filter or image allocation.
//! The numbers model requested pixel and scratch payloads, not allocator overhead.

use std::mem::size_of;

// Pass the remaining allowance into a child. A rejected request leaves its parent
// unchanged. Only leave the child scope once its transient storage has been dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Remaining(usize);

impl Remaining {
    fn charge(self, bytes: usize) -> Option<Self> {
        self.0.checked_sub(bytes).map(Self)
    }

    fn plane(self, width: usize, height: usize, channels: usize) -> Option<Self> {
        if width == 0 || height == 0 || !matches!(channels, 1 | 4) {
            return None;
        }
        let bytes = width.checked_mul(height)?.checked_mul(channels)?;
        (bytes <= isize::MAX as usize).then_some(())?;
        self.charge(bytes)
    }

    // Conservative bound for a fresh, sequential pool. Maximum sizes are in pixels.
    // While one slot grows its replacement can coexist with the old allocation.
    fn filter_slots(self, count: usize, largest_pixels: usize) -> Option<Self> {
        if count == 0 {
            return (largest_pixels == 0).then_some(self);
        }
        let largest = largest_pixels.checked_mul(4)?;
        if largest > isize::MAX as usize {
            return None;
        }
        self.charge(largest.checked_mul(count)?)?.charge(largest)
    }

    // Only the convolution kernel's four scratch vectors. Its weights and the rest
    // of the filter plan are separate charges before reaching this step.
    fn convolution(self, width: usize, columns: usize, rows: usize) -> Option<Self> {
        if width == 0 || columns == 0 || rows == 0 {
            return None;
        }
        let stride = width.checked_add(columns - 1)?.checked_add(8)?;
        let cache = rows
            .checked_mul(stride)?
            .checked_mul(4 * size_of::<f32>())?;
        let held = rows.checked_mul(size_of::<Option<Option<usize>>>())?;
        let slots = rows.checked_mul(size_of::<usize>())?;
        let pixels = width.checked_next_multiple_of(8)?.checked_mul(4)?;
        [cache, held, slots, pixels]
            .into_iter()
            .try_fold(self, |left, bytes| {
                (bytes <= isize::MAX as usize).then_some(())?;
                left.charge(bytes)
            })
    }
}

#[test]
fn nested_surfaces_share_the_parent_allowance() {
    let parent = Remaining(144).plane(4, 4, 4).unwrap();
    let masked = parent.plane(4, 4, 4).unwrap().plane(4, 4, 1).unwrap();
    assert_eq!(masked, Remaining(0));
    assert_eq!(masked.plane(1, 1, 1), None);
    // A sibling after the mask is released can use the original allowance.
    assert_eq!(parent.plane(5, 4, 4), Some(Remaining(0)));
    assert_eq!(parent.plane(5, 5, 4), None);
}

#[test]
fn buffer_replacement_has_a_transient_cost() {
    // Two slots of sixteen pixels each would pass a steady-state 128-byte cap.
    assert_eq!(Remaining(128).filter_slots(2, 16), None);
    assert_eq!(Remaining(191).filter_slots(2, 16), None);
    assert_eq!(Remaining(192).filter_slots(2, 16), Some(Remaining(0)));
    assert_eq!(Remaining(7).filter_slots(0, 0), Some(Remaining(7)));
}

#[test]
fn convolution_rounds_rows_and_competes_with_live_slots() {
    // Width nine, three columns and two rows. Two 19-pixel float RGBA rows,
    // two bookkeeping entries of each kind, and a byte row rounded to 16 pixels.
    let scratch = 608 + 2 * (size_of::<Option<Option<usize>>>() + size_of::<usize>()) + 64;
    let admit = |limit| Remaining(limit).filter_slots(2, 16)?.convolution(9, 3, 2);
    assert_eq!(admit(192 + scratch), Some(Remaining(0)));
    assert_eq!(admit(192 + scratch - 1), None);
    assert_eq!(Remaining(scratch).convolution(9, 3, 3), None);
}

#[test]
fn reject_invalid_shapes_and_overflow_without_allocating() {
    let limit = Remaining(usize::MAX);
    assert_eq!(limit.plane(0, 3, 4), None);
    assert_eq!(limit.plane(usize::MAX, 2, 4), None);
    assert_eq!(limit.plane(isize::MAX as usize + 1, 1, 1), None);
    assert_eq!(limit.filter_slots(0, 1), None);
    assert_eq!(limit.filter_slots(usize::MAX, 2), None);
    assert_eq!(limit.filter_slots(2, usize::MAX), None);
    assert_eq!(limit.convolution(1, 0, 1), None);
    assert_eq!(limit.convolution(usize::MAX, 1, 1), None);
    assert_eq!(limit.convolution(1, 1, usize::MAX), None);
}
