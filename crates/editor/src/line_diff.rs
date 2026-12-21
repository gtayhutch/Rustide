//! Keep proposal slices and physical file comparisons on the same bounded
//! line matcher. A file has a final empty display line after a terminator.
//! A review includes only the selected bytes.

const MAX_CELLS: usize = 64 * 1024;
const MAX_LCS_BYTES: usize = 16 * 1024 * 1024;
const MAX_ROWS: usize = 8192;
const _: () = assert!(MAX_ROWS <= u16::MAX as usize);
const PAGE_WORDS: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiffKind {
    Equal,
    Changed,
    Inserted,
    Deleted,
}

#[derive(Clone, Copy)]
pub struct DiffLine<'a> {
    pub number: usize,
    /// Includes the original line ending, if present.
    pub text: &'a str,
}

pub struct DiffRow<'a> {
    pub kind: DiffKind,
    pub before: Option<DiffLine<'a>>,
    pub after: Option<DiffLine<'a>>,
}

fn split(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let len = match text
            .as_bytes()
            .iter()
            .position(|&b| matches!(b, b'\r' | b'\n'))
        {
            Some(i) if text[i..].starts_with("\r\n") => i + 2,
            Some(i) => i + 1,
            None => text.len(),
        };
        let (line, rest) = text.split_at(len);
        text = rest;
        Some(line)
    })
}

fn physical(text: &str) -> impl Iterator<Item = &str> {
    let trailing = (text.is_empty() || text.ends_with(['\r', '\n'])).then_some("");
    split(text).chain(trailing)
}

fn numbered<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<DiffLine<'a>> {
    lines
        .enumerate()
        .map(|(i, text)| DiffLine {
            number: i + 1,
            text,
        })
        .collect()
}

#[cfg(feature = "local-files")]
pub(crate) fn review_rows<'a>(left: &'a str, right: &'a str) -> Vec<DiffRow<'a>> {
    compare(&numbered(split(left)), &numbered(split(right))).0
}

fn compare<'a>(left: &[DiffLine<'a>], right: &[DiffLine<'a>]) -> (Vec<DiffRow<'a>>, bool) {
    let prefix = left
        .iter()
        .zip(right)
        .take_while(|(l, r)| l.text == r.text)
        .count();
    let suffix = left[prefix..]
        .iter()
        .rev()
        .zip(right[prefix..].iter().rev())
        .take_while(|(l, r)| l.text == r.text)
        .count();
    let mut rows = Vec::new();
    pair(&mut rows, &left[..prefix], &right[..prefix]);
    let (a, b) = (left.len() - suffix, right.len() - suffix);
    let aligned = align(&mut rows, &left[prefix..a], &right[prefix..b]);
    pair(&mut rows, &left[a..], &right[b..]);

    (rows, aligned)
}

fn pair<'a>(rows: &mut Vec<DiffRow<'a>>, left: &[DiffLine<'a>], right: &[DiffLine<'a>]) {
    for i in 0..left.len().max(right.len()) {
        let before = left.get(i).copied();
        let after = right.get(i).copied();
        let kind = match (before, after) {
            (Some(l), Some(r)) if l.text == r.text => DiffKind::Equal,
            (Some(_), Some(_)) => DiffKind::Changed,
            (None, _) => DiffKind::Inserted,
            (_, None) => DiffKind::Deleted,
        };
        rows.push(DiffRow {
            kind,
            before,
            after,
        });
    }
}

// Match common lines with a bounded longest-common-subsequence table.
// Between matches, pair changes in order and pad the shorter column.
fn align<'a>(rows: &mut Vec<DiffRow<'a>>, left: &[DiffLine<'a>], right: &[DiffLine<'a>]) -> bool {
    let width = right.len() + 1;
    let cells = (left.len() + 1).saturating_mul(width);
    if left.is_empty() || right.is_empty() {
        pair(rows, left, right);
        return true;
    }
    // Each table entry compares at most the smaller line's byte count.
    // Even a few hundred rows can represent many megabytes of repeated text.
    let work = |a: &[DiffLine<'_>], b: usize| {
        a.iter()
            .map(|line| line.text.len())
            .sum::<usize>()
            .saturating_mul(b)
    };
    if cells > MAX_CELLS || work(left, right.len()).min(work(right, left.len())) > MAX_LCS_BYTES {
        pair(rows, left, right);
        return false;
    }
    let mut lengths = vec![0u32; cells];
    for i in (0..left.len()).rev() {
        for j in (0..right.len()).rev() {
            let p = i * width + j;
            lengths[p] = if left[i].text == right[j].text {
                lengths[p + width + 1] + 1
            } else {
                lengths[p + width].max(lengths[p + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let (mut a, mut b) = (0, 0);
    while i < left.len() && j < right.len() {
        let p = i * width + j;
        if left[i].text == right[j].text {
            pair(rows, &left[a..i], &right[b..j]);
            pair(rows, &left[i..=i], &right[j..=j]);
            i += 1;
            j += 1;
            (a, b) = (i, j);
        } else if lengths[p + width] >= lengths[p + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    pair(rows, &left[a..], &right[b..]);

    true
}

enum Mapping {
    // Original one-based line numbers, with zero for padding.
    Matched(Vec<[u16; 2]>),
    // Store only column lengths for newline-dense documents.
    Physical(usize, usize),
}

/// Detached row indices and change flags. Both inputs are already limited
/// to 16 MiB by the editor. Preparation happens away from the UI thread.
pub(crate) struct Alignment {
    mapping: Mapping,
    aligned: bool,
    changes: Vec<u64>,
    pages: Vec<usize>,
    changed: usize,
}

impl Alignment {
    pub(crate) fn new(local: &str, disk: &str) -> Self {
        let left = numbered(physical(local).take(MAX_ROWS + 1));
        let right = numbered(physical(disk).take(MAX_ROWS + 1));
        if left.len() > MAX_ROWS || right.len() > MAX_ROWS {
            return Self::by_number(local, disk);
        }
        let (rows, aligned) = compare(&left, &right);
        let mut changes = vec![0u64; rows.len().div_ceil(64)];
        let mut pairs = Vec::with_capacity(rows.len());
        for (i, row) in rows.into_iter().enumerate() {
            if row.kind != DiffKind::Equal {
                changes[i / 64] |= 1 << (i % 64);
            }
            pairs.push([
                row.before.map_or(0, |line| line.number as u16),
                row.after.map_or(0, |line| line.number as u16),
            ]);
        }
        Self::indexed(Mapping::Matched(pairs), aligned, changes)
    }

    fn by_number(local: &str, disk: &str) -> Self {
        let mut left = physical(local);
        let mut right = physical(disk);
        let (mut a, mut b) = (0, 0);
        // Reserve at most one bit per byte plus the final empty line.
        let mut changes = Vec::with_capacity((local.len().max(disk.len()) + 1).div_ceil(64));
        loop {
            let (l, r) = (left.next(), right.next());
            if l.is_none() && r.is_none() {
                break;
            }
            let i = a.max(b);
            if i % 64 == 0 {
                changes.push(0u64)
            }
            if l != r {
                changes[i / 64] |= 1 << (i % 64);
            }
            a += usize::from(l.is_some());
            b += usize::from(r.is_some());
        }
        Self::indexed(Mapping::Physical(a, b), false, changes)
    }

    fn indexed(mapping: Mapping, aligned: bool, changes: Vec<u64>) -> Self {
        let changed = changes.iter().map(|word| word.count_ones() as usize).sum();
        // A sparse file can have millions of unchanged rows between matches.
        // Index just the pages containing at least one set bit.
        let pages = changes
            .chunks(PAGE_WORDS)
            .enumerate()
            .filter(|(_, words)| words.iter().any(|&word| word != 0))
            .map(|(page, _)| page)
            .collect();
        Self {
            mapping,
            aligned,
            changes,
            pages,
            changed,
        }
    }

    pub(crate) fn len(&self) -> usize {
        match &self.mapping {
            Mapping::Matched(rows) => rows.len(),
            Mapping::Physical(a, b) => *a.max(b),
        }
    }

    pub(crate) fn changed(&self) -> usize {
        self.changed
    }
    pub(crate) fn aligned(&self) -> bool {
        self.aligned
    }

    /// Zero-based physical row in each column. A blank pad has no source.
    pub(crate) fn row(&self, index: usize) -> (Option<usize>, Option<usize>, bool) {
        if index >= self.len() {
            return (None, None, false);
        }
        let (local, disk) = match &self.mapping {
            Mapping::Matched(rows) => {
                let [a, b] = rows[index];
                ((a as usize).checked_sub(1), (b as usize).checked_sub(1))
            }
            Mapping::Physical(a, b) => {
                ((index < *a).then_some(index), (index < *b).then_some(index))
            }
        };
        (
            local,
            disk,
            self.changes[index / 64] & (1 << (index % 64)) != 0,
        )
    }

    /// Skip the current row, wrap at the end, and never revisit text.
    /// An out-of-range cursor starts at the first (or last) change.
    pub(crate) fn next(&self, index: usize, forward: bool) -> Option<usize> {
        if self.changed == 0 {
            return None;
        }
        let start = if index >= self.len() {
            if forward { 0 } else { self.len() - 1 }
        } else if forward {
            (index + 1) % self.len()
        } else {
            index.checked_sub(1).unwrap_or(self.len() - 1)
        };
        let word = start / 64;
        let bit = start % 64;
        // Binary-search the page directory and visit at most two pages.
        let occupied = |pages: std::ops::Range<usize>| {
            pages
                .flat_map(|i| {
                    let first = self.pages[i] * PAGE_WORDS;
                    first..(first + PAGE_WORDS).min(self.changes.len())
                })
                .filter(|&i| self.changes[i] != 0)
        };
        let count = self.pages.len();
        if forward {
            let remaining = self.changes[word] & (u64::MAX << bit);
            if remaining != 0 {
                return Some(word * 64 + remaining.trailing_zeros() as usize);
            }
            let first = self.pages.partition_point(|&page| page < word / PAGE_WORDS);
            let next = occupied(first..count)
                .find(|&i| i > word)
                .or_else(|| occupied(0..count).next())?;
            Some(next * 64 + self.changes[next].trailing_zeros() as usize)
        } else {
            let remaining = self.changes[word] & (u64::MAX >> (63 - bit));
            if remaining != 0 {
                return Some(word * 64 + 63 - remaining.leading_zeros() as usize);
            }
            let end = self
                .pages
                .partition_point(|&page| page <= word / PAGE_WORDS);
            let prev = occupied(0..end)
                .rfind(|&i| i < word)
                .or_else(|| occupied(0..count).next_back())?;
            Some(prev * 64 + 63 - self.changes[prev].leading_zeros() as usize)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_lines_include_empty_eof_but_proposals_keep_their_slice_semantics() {
        for text in ["", "\n", "a\r", "x\r\ny\nz\r"] {
            let lines = physical(text).collect::<Vec<_>>();
            assert_eq!(lines.last().copied(), Some(""));
            assert_eq!(lines.concat(), text);
            let same = Alignment::new(text, text);
            assert_eq!(same.len(), lines.len());
            assert_eq!(same.changed(), 0);
            assert_eq!(same.next(0, false), None);
            assert_eq!(same.next(usize::MAX, true), None);
            assert!(same.aligned());
            for i in 0..same.len() {
                assert_eq!(same.row(i), (Some(i), Some(i), false));
            }
            #[cfg(feature = "local-files")]
            assert_eq!(review_rows(text, text).len() + 1, lines.len());
        }
        let compare = Alignment::new("\u{feff}一\r\nb\rc", "一\r\nb\nc");
        assert_eq!(compare.changed(), 2);
        assert_eq!(compare.row(0), (Some(0), Some(0), true));
        assert_eq!(compare.row(1), (Some(1), Some(1), true));
        assert_eq!(compare.row(2), (Some(2), Some(2), false));
    }

    #[test]
    fn preserves_internal_matches_and_wraps_in_both_directions() {
        let compare = Alignment::new("a\nremoved\nx\ny\nz\n", "a\nx\ny\nadded\nz\n");
        assert!(compare.aligned());
        assert_eq!(compare.changed(), 2);
        assert_eq!(compare.len(), 7);
        assert_eq!(compare.row(1), (Some(1), None, true));
        assert_eq!(compare.row(2), (Some(2), Some(1), false));
        assert_eq!(compare.row(4), (None, Some(3), true));
        assert_eq!(compare.row(6), (Some(5), Some(5), false));
        assert_eq!(compare.next(usize::MAX, true), Some(1));
        assert_eq!(compare.next(usize::MAX, false), Some(4));
        assert_eq!(compare.next(1, true), Some(4));
        assert_eq!(compare.next(4, true), Some(1));
        assert_eq!(compare.next(1, false), Some(4));
        assert_eq!(compare.next(4, false), Some(1));
    }

    #[test]
    fn dense_fallback_indexes_only_changes_across_word_boundaries() {
        let mut disk = "\n".repeat(100_000);
        let local = disk.clone();
        let changed = [0, 1, 63, 64, 65, 127, 128, 4096, 8191, 99_999];
        for i in changed.into_iter().rev() {
            disk.insert(i, 'x');
        }
        let compare = Alignment::new(&local, &disk);
        assert!(!compare.aligned());
        assert_eq!(compare.len(), 100_001);
        assert_eq!(compare.changed(), changed.len());
        for i in [
            0, 1, 2, 62, 63, 64, 65, 66, 127, 128, 4095, 4096, 8191, 8192, 99_999, 100_000,
        ] {
            assert_eq!(compare.row(i), (Some(i), Some(i), changed.contains(&i)));
            assert_eq!(
                compare.next(i, true),
                changed.iter().copied().find(|&j| j > i).or(Some(0))
            );
            assert_eq!(
                compare.next(i, false),
                changed
                    .iter()
                    .rev()
                    .copied()
                    .find(|&j| j < i)
                    .or(Some(99_999))
            );
        }
        let short = Alignment::new(&local, "");
        assert_eq!(short.row(100_000), (Some(100_000), None, true));
    }

    #[test]
    fn large_lines_bound_the_alignment_work_and_single_changes_wrap() {
        let prefix = "x".repeat(8192);
        let left = format!("{prefix}1\n").repeat(80);
        let right = format!("{prefix}2\n").repeat(80);
        let compare = Alignment::new(&left, &right);
        assert!(!compare.aligned());
        assert_eq!(compare.changed(), 80);
        assert_eq!(compare.row(80), (Some(80), Some(80), false));
        let single = Alignment::new("same\n", "same\nextra\n");
        assert_eq!(single.changed(), 1);
        assert_eq!(single.next(1, false), Some(1));
        assert_eq!(single.next(1, true), Some(1));
        assert_eq!(single.row(2), (Some(1), Some(2), false));
    }
}
