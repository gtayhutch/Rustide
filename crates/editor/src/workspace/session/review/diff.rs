//! Compare only the exact proposal slice. Row numbers are one-based within
//! that slice. Neither surrounding edits nor unrelated disk text are included.
use crate::agent::{Preview, ProposalId};
use std::ops::Range;

const MAX_CELLS: usize = 64 * 1024;

pub struct ReviewDiff {
    id: ProposalId,
    revision: u64,
    range: Range<usize>,
    before: String,
    after: String,
}

impl ReviewDiff {
    pub(super) fn capture(value: Preview<'_>) -> Self {
        Self {
            id: value.id,
            revision: value.revision,
            range: value.range,
            before: value.before.to_owned(),
            after: value.after.to_owned(),
        }
    }
}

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

impl ReviewDiff {
    pub fn id(&self) -> ProposalId {
        self.id
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn range(&self) -> Range<usize> {
        self.range.clone()
    }
    pub fn before(&self) -> &str {
        &self.before
    }
    pub fn after(&self) -> &str {
        &self.after
    }

    /// Build on the display side, outside the workspace worker. Preserve
    /// matching ends even when the middle exceeds the alignment work limit.
    pub fn rows(&self) -> Vec<DiffRow<'_>> {
        let left = lines(&self.before);
        let right = lines(&self.after);
        let prefix = left
            .iter()
            .zip(&right)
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
        align(&mut rows, &left[prefix..a], &right[prefix..b]);
        pair(&mut rows, &left[a..], &right[b..]);
        rows
    }
}

fn lines(mut text: &str) -> Vec<DiffLine<'_>> {
    let mut lines = Vec::new();
    while !text.is_empty() {
        let len = match text.find(['\r', '\n']) {
            Some(i) if text[i..].starts_with("\r\n") => i + 2,
            Some(i) => i + 1,
            None => text.len(),
        };
        let (line, rest) = text.split_at(len);
        lines.push(DiffLine {
            number: lines.len() + 1,
            text: line,
        });
        text = rest;
    }
    lines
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
fn align<'a>(rows: &mut Vec<DiffRow<'a>>, left: &[DiffLine<'a>], right: &[DiffLine<'a>]) {
    let width = right.len() + 1;
    let cells = (left.len() + 1).saturating_mul(width);
    if left.is_empty() || right.is_empty() || cells > MAX_CELLS {
        pair(rows, left, right);
        return;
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
}
