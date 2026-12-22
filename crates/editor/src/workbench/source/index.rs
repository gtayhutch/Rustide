//! Seek by physical line, UTF-8 offset or display column. The sparse table
//! costs one fixed-size entry per ~512 bytes even for a file of blank lines.
//! Only preparation walks the document. Painting never scans a long prefix.
use crate::Snapshot;
use std::sync::Arc;

const STRIDE: usize = 512;

// Share the previous sparse marks without holding an extra text snapshot.
// Only a validated single replacement can produce an incremental update.
#[cfg(feature = "local-files")]
#[derive(Clone)]
pub(crate) struct Update {
    marks: Arc<Vec<Mark>>,
    len: usize,
    rows: usize,
    widest: usize,
    changed: std::ops::Range<usize>,
}

#[cfg(feature = "local-files")]
impl Index {
    pub(super) fn update(&self, changed: std::ops::Range<usize>) -> Update {
        Update {
            marks: self.marks.clone(),
            len: self.text().len(),
            rows: self.rows,
            widest: self.widest,
            changed,
        }
    }
}

#[cfg(feature = "local-files")]
impl Update {
    pub(super) fn apply(self, snapshot: Snapshot) -> Index {
        let text = snapshot.text();
        let delta = text.len() as isize - self.len as isize;
        // Start before a possible CR at the splice. Resume copying after
        // an unaffected line break, where columns and tab stops agree.
        let prefix = self
            .marks
            .partition_point(|m| m.at < self.changed.start)
            .max(1);
        let suffix = self.marks.partition_point(|m| m.start <= self.changed.end);
        let mut marks = Vec::with_capacity(text.len() / STRIDE + 1);
        marks.extend_from_slice(&self.marks[..prefix]);
        let mut at = marks[prefix - 1];
        let stop = self
            .marks
            .get(suffix)
            .map_or(text.len(), |m| m.at.strict_add_signed(delta));
        let mut widest = self.widest;
        let mut next = at.at + STRIDE;
        for c in text[at.at..stop].chars() {
            at.advance(text, c);
            widest = widest.max(at.column);
            if at.at >= next {
                marks.push(at);
                next = at.at + STRIDE;
            }
        }
        let mut rows = at.row + 1;
        if let Some(m) = self.marks.get(suffix) {
            let lines = at.row as isize - m.row as isize;
            rows = self.rows.strict_add_signed(lines);
            for old in &self.marks[suffix..] {
                let byte = old.at.strict_add_signed(delta);
                if byte >= next {
                    if byte - next > STRIDE {
                        return Index::new(snapshot);
                    }
                    marks.push(Mark {
                        at: byte,
                        start: old.start.strict_add_signed(delta),
                        row: old.row.strict_add_signed(lines),
                        column: old.column,
                    });
                    next = byte + STRIDE;
                }
            }
        }
        if text.len() > next + STRIDE {
            return Index::new(snapshot);
        }
        // Marks remain at least one stride apart. The caret view uses
        // shaped widths and needs only an upper bound for legacy columns.
        Index {
            text: Contents::Text(snapshot.text),
            marks: Arc::new(marks),
            rows,
            widest,
        }
    }
}

#[derive(Default, Clone, Copy)]
pub(super) struct Mark {
    pub at: usize,
    pub row: usize,
    pub start: usize,
    pub column: usize,
}

impl Mark {
    pub fn advance(&mut self, text: &str, c: char) {
        self.at += c.len_utf8();
        match c {
            '\r' if text.as_bytes().get(self.at) == Some(&b'\n') => (),
            '\r' | '\n' => {
                self.row += 1;
                self.start = self.at;
                self.column = 0;
            }
            '\u{feff}' if self.at == 3 => (),
            '\t' => self.column += 4 - self.column % 4,
            _ => self.column += 1,
        }
    }
}

// A recovery page and both sparse indexes share the same immutable
// receipt. No second pair of full-size strings is needed for comparison.
pub(in crate::workbench) enum Contents {
    Text(Arc<String>),
    #[cfg(feature = "local-files")]
    Saved(Arc<crate::workspace::Recovery>),
    #[cfg(feature = "local-files")]
    Draft(Arc<crate::workspace::Recovery>),
}

impl Contents {
    pub(super) fn text(&self) -> &str {
        match self {
            Self::Text(s) => s,
            #[cfg(feature = "local-files")]
            Self::Saved(r) => r.saved_text(),
            #[cfg(feature = "local-files")]
            Self::Draft(r) => r.text(),
        }
    }
}

pub(super) struct Index {
    text: Contents,
    marks: Arc<Vec<Mark>>,
    pub rows: usize,
    pub widest: usize,
}

impl Index {
    pub(super) fn new(snapshot: Snapshot) -> Self {
        Self::build(snapshot.text)
    }
    pub(super) fn text(&self) -> &str {
        self.text.text()
    }
    pub(super) fn build(contents: Arc<String>) -> Self {
        Self::from_contents(Contents::Text(contents))
    }
    pub(super) fn from_contents(contents: Contents) -> Self {
        let text = contents.text();
        let mut marks = Vec::with_capacity(text.len() / STRIDE + 1);
        let mut mark = Mark::default();
        marks.push(mark);
        let mut next = STRIDE;
        let mut widest = 0;
        for c in text.chars() {
            mark.advance(text, c);
            widest = widest.max(mark.column);
            if mark.at >= next {
                marks.push(mark);
                next = mark.at + STRIDE;
            }
        }
        Self {
            text: contents,
            marks: Arc::new(marks),
            rows: mark.row + 1,
            widest,
        }
    }

    /// Last indexed position at or before the requested coordinate.
    fn seek(&self, before: impl Fn(Mark) -> bool) -> Mark {
        self.marks[self.marks.partition_point(|&m| before(m)) - 1]
    }

    pub(super) fn locate(&self, byte: usize) -> Mark {
        let mut mark = self.seek(|m| m.at <= byte);
        let text = self.text();
        for c in text[mark.at..byte].chars() {
            mark.advance(text, c);
        }
        mark
    }

    pub(super) fn start(&self, row: usize) -> usize {
        let mut mark = self.seek(|m| m.row <= row);
        if mark.row < row {
            let text = self.text();
            for c in text[mark.at..].chars() {
                mark.advance(text, c);
                if mark.row == row {
                    break;
                }
            }
        }
        mark.start
    }

    pub(super) fn row(&self, row: usize, column: usize) -> Mark {
        let mark = self.seek(|m| (m.row, m.column) <= (row, column));
        if mark.row == row {
            return mark;
        }
        let start = self.start(row);
        Mark {
            start,
            at: start,
            row,
            column: 0,
        }
    }
}

#[cfg(all(test, feature = "local-files"))]
#[test]
fn incremental_splices_agree_with_fresh_indexes_across_strides() {
    use crate::Document;
    let mut doc = Document::new(&"α\tA\r\n日\rx\n🙂".repeat(900));
    let mut index = Index::new(doc.snapshot());
    for step in 0..180 {
        let replace = ["x", "\r\n", "e\u{301}", "\t界", "", "\r", "\n"][step % 7];
        let len = doc.text().len();
        let from = doc.text().floor_char_boundary((step * 511) % (len + 1));
        let to = doc.text().ceil_char_boundary((from + step % 15).min(len));
        let change = index.update(from..to);
        doc.replace(from..to, replace).unwrap();
        index = change.apply(doc.snapshot());
        let check = Index::new(doc.snapshot());
        assert_eq!(index.rows, check.rows);
        assert!(index.marks.len() <= doc.text().len() / STRIDE + 1);
        for row in (0..index.rows).step_by(79).chain([index.rows - 1]) {
            assert_eq!(index.start(row), check.start(row));
        }
        for byte in
            (0..doc.text().len())
                .step_by(97)
                .chain([from, from + replace.len(), doc.text().len()])
        {
            let at = doc.text().floor_char_boundary(byte);
            let a = index.locate(at);
            let b = check.locate(at);
            assert_eq!((a.start, a.row, a.column), (b.start, b.row, b.column));
        }
    }
}
