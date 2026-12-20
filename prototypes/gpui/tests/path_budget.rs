#![forbid(unsafe_code)]
#![cfg(not(feature = "native"))]

//! Counterexamples and proposed preflight checks for the path review.
//! No GPUI types or allocations. Small limits exercise boundaries only.

const GPU_BYTES: usize = 256 * 1024 * 1024;

// A restricted fill with only lines and quadratic segments. Count one possible
// closing line per contour, including the last, and both extrema per quadratic.
fn fill_bound(lines: usize, contours: usize, quadratics: usize) -> Option<usize> {
    lines
        .checked_add(contours)?
        .checked_add(quadratics.checked_mul(3)?)
}

#[test]
fn count_expansion_before_accepting_input() {
    assert_eq!(fill_bound(4, 2, 3), Some(15));
    assert_eq!(fill_bound(usize::MAX, 1, 0), None);
    assert_eq!(fill_bound(0, 1, usize::MAX), None);
}

// Counts apply to one path on a tiny two-row grid with four columns.
// Check a whole row span before changing any counter or traversing its cells
// for insertion. Throw away the path on a refusal.
#[derive(Debug, Default, PartialEq, Eq)]
struct Grid {
    cells: [[usize; 4]; 2],
    spans: usize,
    listings: usize,
}

impl Grid {
    fn charge(&mut self, row: usize, first: usize, count: usize) -> Option<()> {
        let spans = self.spans.checked_add(1)?;
        let listings = self.listings.checked_add(count)?;
        if count == 0 || spans > 4 || listings > 8 {
            return None;
        }
        let covered = self
            .cells
            .get_mut(row)?
            .get_mut(first..first.checked_add(count)?)?;
        if covered.iter().any(|&n| n >= 2) {
            return None;
        }
        for n in covered {
            *n += 1;
        }
        self.spans = spans;
        self.listings = listings;
        Some(())
    }
}

#[test]
fn a_grid_cap_is_independent_of_both_span_and_listing_limits() {
    let mut wide = Grid::default();
    wide.charge(0, 0, 4).unwrap();
    wide.charge(1, 0, 4).unwrap();
    assert_eq!(wide.charge(1, 3, 1), None);
    assert_eq!((wide.spans, wide.listings), (2, 8));

    let mut narrow = Grid::default();
    for column in 0..4 {
        narrow.charge(0, column, 1).unwrap();
    }
    assert_eq!(narrow.charge(1, 0, 1), None);
    assert_eq!((narrow.spans, narrow.listings), (4, 4));
}

#[test]
fn reject_a_dense_cell_or_invalid_span_before_charging_even_the_first_cell() {
    let mut grid = Grid::default();
    grid.charge(0, 2, 1).unwrap();
    grid.charge(0, 2, 1).unwrap();
    for (row, first, count) in [
        (0, 0, 3),
        (0, 3, 2),
        (2, 0, 1),
        (1, usize::MAX, 2),
        (1, 0, 0),
    ] {
        assert_eq!(grid.charge(row, first, count), None);
    }
    assert_eq!(grid.cells, [[0, 0, 2, 0], [0; 4]]);
    assert_eq!((grid.spans, grid.listings), (2, 2));
}

// Keys and the requested output-curve capacity coexist before merging.
// This excludes all other storage and allocator overhead.
fn listing_bytes(count: usize) -> Option<usize> {
    count.checked_mul(8 + 40)
}

#[test]
fn reservations_can_exceed_a_buffer_sized_cpu_budget_before_merging() {
    let n = GPU_BYTES / 48;
    assert_eq!(listing_bytes(n), Some(GPU_BYTES - 16));
    assert_eq!(listing_bytes(n + 1), Some(GPU_BYTES + 32));
    assert!((n + 1) * 40 < GPU_BYTES);
    assert_eq!(listing_bytes(usize::MAX), None);
}

// Rebase only after checking all three totals. Treat this as a conservative
// preflight, even when the same underlying path is drawn repeatedly.
fn append(scene: [usize; 3], path: [usize; 3]) -> Option<[u32; 3]> {
    let mut next = [0; 3];
    for (i, stride) in [56, 40, 112].into_iter().enumerate() {
        let total = scene[i].checked_add(path[i])?;
        if total.checked_mul(stride)? > GPU_BYTES {
            return None;
        }
        next[i] = u32::try_from(total).ok()?;
    }
    Some(next)
}

#[test]
fn several_individually_small_paths_must_fit_the_frame_together() {
    let full = [56, 40, 112].map(|stride| GPU_BYTES / stride);
    let room = full.map(|n| n - 1);
    assert_eq!(append(room, [1; 3]).unwrap().map(|n| n as usize), full);
    for i in 0..3 {
        let mut more = [1; 3];
        more[i] = 2;
        assert_eq!(append(room, more), None);
        more[i] = usize::MAX;
        assert_eq!(append(room, more), None);
        assert_eq!(append([0; 3], more), None);
    }
}

// Lower bound for the key and curve arrays at merge, on a thread that
// previously processed a larger path. These are capacities in elements.
// Initializing fewer keys does not release any retained allocation.
fn merge_payload(retained_keys: usize, listings: usize) -> Option<usize> {
    let key_bytes = retained_keys.max(listings).checked_mul(8)?;
    key_bytes.checked_add(listings.checked_mul(40)?)
}

#[test]
fn a_small_follow_up_path_still_pays_for_retained_scratch() {
    assert_eq!(merge_payload(0, 8), listing_bytes(8));
    assert_eq!(merge_payload(8, 1), Some(104));
    assert_eq!(merge_payload(8, 0), Some(64));
    assert_eq!(merge_payload(usize::MAX, 1), None);
    assert_eq!(merge_payload(usize::MAX / 8, 1), None);
    // With a 96-byte fixture limit one listing fits after scratch release.
    assert!(merge_payload(8, 1).unwrap() > 96);
    assert!(merge_payload(0, 1).unwrap() <= 96);
}
