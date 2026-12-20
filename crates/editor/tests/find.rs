#![forbid(unsafe_code)]

use rustide_editor::{
    Document, FindDirection as D, FindError, FindMatch, FindQuery, MAX_FIND_QUERY_BYTES,
};

#[test]
fn literal_navigation_uses_byte_ranges_and_wraps_both_ways() {
    let s = Document::new("🧭\r\nA🧭\r\na").snapshot();
    let q = FindQuery::new("🧭\r\n").unwrap();
    let hit = |selection, direction| q.search(&s, selection, direction).unwrap().unwrap();
    assert_eq!(
        hit(0..0, D::FromSelection),
        FindMatch {
            range: 0..6,
            wrapped: false
        }
    );
    assert_eq!(hit(0..6, D::Next).range, 7..13);
    assert_eq!(
        hit(7..13, D::Next),
        FindMatch {
            range: 0..6,
            wrapped: true
        }
    );
    assert_eq!(
        hit(0..6, D::Previous),
        FindMatch {
            range: 7..13,
            wrapped: true
        }
    );
    assert_eq!(hit(7..13, D::Previous).range, 0..6);
    assert_eq!(hit(6..7, D::Next).range, 7..13);
    assert_eq!(hit(6..7, D::Previous).range, 0..6);
    assert_eq!(hit(14..14, D::FromSelection).range, 0..6);
    assert_eq!(s.revision(), 0);
}

#[test]
fn overlapping_unicode_matches_are_reachable_in_both_directions() {
    let s = Document::new("ééé").snapshot();
    let q = FindQuery::new("éé").unwrap();
    let hit = |range, direction| q.search(&s, range, direction).unwrap().unwrap();
    assert_eq!(hit(0..4, D::Next).range, 2..6);
    assert_eq!(hit(2..6, D::Previous).range, 0..4);
    assert!(hit(2..6, D::Next).wrapped);
    assert!(hit(0..4, D::Previous).wrapped);
}

#[test]
fn invalid_offsets_and_queries_are_rejected_without_copying_private_text_into_errors() {
    let s = Document::new("a🧭b").snapshot();
    let q = FindQuery::new("a").unwrap();
    for selection in [2..5, 0..usize::MAX, std::ops::Range { start: 5, end: 1 }] {
        assert_eq!(
            q.search(&s, selection, D::Next),
            Err(FindError::InvalidSelection)
        );
    }
    assert!(matches!(FindQuery::new(""), Err(FindError::EmptyQuery)));
    let max = "é".repeat(MAX_FIND_QUERY_BYTES / 2);
    assert!(FindQuery::new(&max).is_ok());
    let error = FindQuery::new(&format!("{max}private")).err().unwrap();
    assert_eq!(error, FindError::QueryTooLong);
    assert!(!format!("{error:?} {error}").contains("private"));
}

#[test]
fn exact_case_line_endings_and_normalization_are_not_interchangeable() {
    let s = Document::new("É\r\ne\u{301}.*").snapshot();
    for needle in ["é", "É\ne", "[a-z]"] {
        let q = FindQuery::new(needle).unwrap();
        assert_eq!(q.search(&s, 0..0, D::FromSelection), Ok(None));
    }
    let q = FindQuery::new(".*").unwrap();
    assert_eq!(q.search(&s, 0..0, D::Next).unwrap().unwrap().range, 7..9);
    assert_eq!(
        q.search(&Document::new("").snapshot(), 0..0, D::Previous),
        Ok(None)
    );
}

#[test]
fn every_caret_and_selection_agrees_with_a_small_overlapping_match_oracle() {
    for text in ["", "a", "aaaaa", "ababa", "aba🧭aba", "🧭🧭🧭", "\r\n\r\n"] {
        let s = Document::new(text).snapshot();
        let offsets: Vec<_> = (0..=text.len())
            .filter(|&i| text.is_char_boundary(i))
            .collect();
        for needle in ["a", "aa", "aba", "🧭", "🧭🧭", "\r\n", "missing"] {
            let q = FindQuery::new(needle).unwrap();
            let hits: Vec<_> = offsets
                .iter()
                .copied()
                .filter(|&i| text[i..].starts_with(needle))
                .map(|i| i..i + needle.len())
                .collect();
            for &start in &offsets {
                for &end in offsets.iter().filter(|&&i| i >= start) {
                    let current = &text[start..end] == needle;
                    for dir in [D::FromSelection, D::Next, D::Previous] {
                        let (near, wrap) = match dir {
                            D::FromSelection => {
                                (hits.iter().find(|h| h.start >= start), hits.first())
                            }
                            D::Next => (
                                hits.iter().find(|h| {
                                    if current {
                                        h.start > start
                                    } else {
                                        h.start >= end
                                    }
                                }),
                                hits.first(),
                            ),
                            D::Previous => (
                                hits.iter()
                                    .rev()
                                    .find(|h| if current { h.end < end } else { h.end <= start }),
                                hits.last(),
                            ),
                        };
                        let expected = near.or(wrap).map(|range| FindMatch {
                            range: range.clone(),
                            wrapped: near.is_none(),
                        });
                        assert_eq!(q.search(&s, start..end, dir).unwrap(), expected);
                    }
                }
            }
        }
    }
}

#[test]
fn a_dense_document_at_the_limit_returns_one_hit_and_never_a_partial_search() {
    let n = rustide_editor::MAX_FIND_DOCUMENT_BYTES;
    let mut doc = Document::new(&"x".repeat(n));
    let q = FindQuery::new("x").unwrap();
    let last = q
        .search(&doc.snapshot(), 0..0, D::Previous)
        .unwrap()
        .unwrap();
    assert_eq!(last.range, n - 1..n);
    assert!(last.wrapped);
    doc.replace(n..n, "x").unwrap();
    assert_eq!(
        q.search(&doc.snapshot(), 0..0, D::Next),
        Err(FindError::DocumentTooLarge)
    );
}
