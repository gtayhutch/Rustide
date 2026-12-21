//! Seek by physical line, UTF-8 offset or display column. The sparse table
//! costs one fixed-size entry per ~512 bytes even for a file of blank lines.
//! Only preparation walks the document. Painting never scans a long prefix.
use crate::Snapshot;
use std::sync::Arc;

const STRIDE: usize = 512;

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
    marks: Vec<Mark>,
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
            marks,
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
