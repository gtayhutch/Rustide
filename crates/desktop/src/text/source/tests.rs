use super::*;
use crate::{INITIAL, preview};
use rustide_editor::{
    Document,
    workbench::{CaretCommand::*, Error, MAX_LINE_BYTES, PointAction, SourceInput},
};
use winit::dpi::PhysicalSize;

fn page(s: &str) -> Workbench<'static> {
    let data =
        SourceInput::caret_example(&[("sample", false)], 0, Document::new(s).snapshot()).unwrap();
    Workbench::from_source(data, 680, 360).unwrap()
}

fn paint(ui: &mut Workbench<'_>, text: &mut Text) -> Vec<u32> {
    let view = ui.frame().viewport();
    let (w, h) = view.physical_size();
    let mut pixels = vec![0; (w * h) as usize];
    assert!(
        preview::paint(ui, text, pixels.as_mut_slice(), |_| Ok((
            PhysicalSize::new(w, h),
            view.scale()
        )))
        .unwrap()
    );
    pixels
}

#[test]
fn contrast_reverses_selected_ink_including_long_rows_without_moving_the_caret() {
    let mut text = Text::load().unwrap();
    for value in ["MMM".to_owned(), "x".repeat(MAX_LINE_BYTES + 1)] {
        let mut ui = page(&value);
        ui.navigate_source(End, true, &mut text).unwrap();
        for scale in [1., 1.25, 1.5, 2.] {
            let w = (680. * scale) as u32;
            ui.resize_scaled(w, (360. * scale) as u32, scale).unwrap();
            let normal = paint(&mut ui, &mut text);
            let caret = text.candidate.unwrap();
            ui.set_high_contrast(true);
            let high = paint(&mut ui, &mut text);
            assert_eq!(ui.source_position().unwrap().selection(), 0..value.len());
            assert_eq!(text.candidate, Some(caret));
            let clip = ui
                .frame()
                .viewport()
                .physical_rect(ui.source_bounds(0).unwrap());
            assert!(caret.x > clip.x);
            let mut ink = 0;
            let mut paper = 0;
            for y in clip.y..clip.y + clip.height {
                let row = &high[(y * w) as usize..];
                assert_eq!(row[caret.x as usize], 0);
                let selection = &row[clip.x as usize..caret.x as usize];
                paper += selection.iter().filter(|&&p| p == 0x00347c).count();
                ink += selection
                    .iter()
                    .filter(|&&p| p & 0xff > 230 && p >> 16 > 200)
                    .count();
            }
            assert!(
                ink > 4 && paper > 4,
                "scale {scale}, ink {ink}, paper {paper}"
            );
            ui.set_high_contrast(false);
            assert!(normal == paint(&mut ui, &mut text));
        }
    }
}

#[test]
fn graphemes_and_crlf_are_atomic_in_both_directions() {
    let mut text = Text::load().unwrap();
    for parts in [
        vec![
            "a",
            "e\u{301}",
            "👨‍👩‍👧‍👦",
            "👍🏽",
            "🇺🇸",
            "\t",
            "日",
            "本",
            "\r\n",
            "\r",
            "x",
            "\n",
        ],
        vec!["a", " ", "م", "ر", "ح", "ب", "ا", " ", "b", "\r\n"],
    ] {
        let mut ui = page(&parts.concat());
        let mut at = 0;
        for part in &parts {
            ui.navigate_source(Right, true, &mut text).unwrap();
            at += part.len();
            assert_eq!(ui.source_position().unwrap().selection(), 0..at, "{part:?}");
        }
        ui.navigate_source(Right, false, &mut text).unwrap();
        for part in parts.iter().rev() {
            ui.navigate_source(Left, false, &mut text).unwrap();
            at -= part.len();
            assert_eq!(ui.source_position().unwrap().cursor, at);
        }
    }
    let mut empty = page("");
    for cmd in [
        Up,
        Left,
        WordLeft,
        WordRight,
        Right,
        Down,
        Home,
        End,
        PageUp,
        PageDown,
        DocumentEnd,
        DocumentStart,
    ] {
        empty.navigate_source(cmd, true, &mut text).unwrap();
        assert_eq!(empty.source_position().unwrap().selection(), 0..0);
    }
}

#[test]
fn visual_column_survives_short_lines_tabs_and_pages() {
    let mut text = Text::load().unwrap();
    let mut ui = page(&format!(
        "\tab\r\nx\r\n    ab\r\n{}",
        "    ab\r\n".repeat(60)
    ));
    ui.navigate_source(End, false, &mut text).unwrap();
    ui.navigate_source(Down, true, &mut text).unwrap();
    assert_eq!(ui.source_position().unwrap().selection(), 3..6);
    ui.navigate_source(Down, true, &mut text).unwrap();
    assert_eq!(ui.source_position().unwrap().selection(), 3..14);
    let page = ui.source_lines().unwrap().len();
    ui.navigate_source(PageDown, true, &mut text).unwrap();
    assert_eq!(ui.source_position().unwrap().selection(), 3..14 + page * 8);
    assert_eq!(ui.source_lines().unwrap().start, page);
    ui.navigate_source(PageUp, true, &mut text).unwrap();
    assert_eq!(ui.source_lines().unwrap().start, 0);
    assert_eq!(ui.source_position().unwrap().cursor, 14);
    ui.navigate_source(Up, true, &mut text).unwrap();
    ui.navigate_source(Up, true, &mut text).unwrap();
    assert_eq!(ui.source_position().unwrap().selection(), 3..3);
    ui.navigate_source(Home, true, &mut text).unwrap();
    assert_eq!(ui.source_position().unwrap().selection(), 0..3);
    ui.navigate_source(DocumentEnd, true, &mut text).unwrap();
    assert_eq!(ui.source_caret().unwrap().0, 63);
    assert_eq!(ui.source_position().unwrap().anchor, 3);
    ui.navigate_source(DocumentStart, false, &mut text).unwrap();
    assert_eq!(ui.source_position().unwrap().cursor, 0);
}

#[test]
fn a_leading_symbol_does_not_capture_the_following_word() {
    let mut text = Text::load().unwrap();
    for prefix in ["👨‍👩‍👧‍👦", ".", "🙂"] {
        let ui = page(&format!("{prefix}word"));
        let row = ui.source_row(0).unwrap();
        assert_eq!(text.word(row, 1.), 0..prefix.len());
        assert_eq!(
            text.word(row, text.source.lines[0].1.clusters[1].left + 1.),
            prefix.len()..row.end
        );
    }
    let ui = page("hello مرحبا world");
    let row = ui.source_row(0).unwrap();
    let edge = |byte| CaretStop {
        byte,
        trailing: false,
    };
    let x = (text.x(row, edge(8)) + text.x(row, edge(10))) / 2.;
    assert_eq!(text.word(row, x), 6..16);
}

#[test]
fn word_and_line_selection_include_only_the_intended_bytes() {
    let mut text = Text::load().unwrap();
    let mut ui = page("go cafe\u{301} now\r\nnext");
    let row = ui.source_row(0).unwrap();
    let x = text.x(
        row,
        CaretStop {
            byte: 5,
            trailing: false,
        },
    );
    ui.navigate_source(
        Point {
            row: 0,
            x,
            action: PointAction::Word,
        },
        false,
        &mut text,
    )
    .unwrap();
    assert_eq!(ui.source_position().unwrap().selection(), 3..9);
    ui.navigate_source(WordRight, true, &mut text).unwrap();
    assert_eq!(ui.source_position().unwrap().selection(), 3..13);
    ui.navigate_source(WordLeft, true, &mut text).unwrap();
    assert_eq!(ui.source_position().unwrap().selection(), 3..10);
    ui.navigate_source(
        Point {
            row: 0,
            x,
            action: PointAction::Line,
        },
        false,
        &mut text,
    )
    .unwrap();
    assert_eq!(ui.source_position().unwrap().selection(), 0..15);
    ui.navigate_source(Left, false, &mut text).unwrap();
    assert_eq!(ui.source_position().unwrap().selection(), 0..0);
    ui.navigate_source(
        Point {
            row: 0,
            x,
            action: PointAction::Place,
        },
        false,
        &mut text,
    )
    .unwrap();
    ui.navigate_source(
        Point {
            row: 1,
            x: 0.,
            action: PointAction::Extend,
        },
        false,
        &mut text,
    )
    .unwrap();
    assert_eq!(ui.source_position().unwrap().selection(), 5..15);
    ui.navigate_source(Left, true, &mut text).unwrap();
    assert_eq!(ui.source_position().unwrap().selection(), 5..13);
}

#[test]
fn pointer_and_ink_share_grapheme_edges_at_all_scales() {
    let mut text = Text::load().unwrap();
    let mut ui = page("e\u{301}A👨‍👩‍👧‍👦B\t日本語\r\nhello مرحبا world\r\n");
    for scale in [1., 1.25, 1.5, 2., 3.] {
        let w = (680. * scale) as u32;
        ui.resize_scaled(w, (360. * scale) as u32, scale).unwrap();
        paint(&mut ui, &mut text);
        for n in 0..=2 {
            let row = ui.source_row(n).unwrap();
            let clip = ui
                .frame()
                .viewport()
                .physical_rect(ui.source_bounds(n).unwrap());
            let y = (clip.y + clip.height / 2) as f64;
            let line = text.source.line(&mut text.fonts, row);
            if n == 0 {
                assert_eq!(line.clusters.len(), 8);
            }
            if n == 1 {
                let leading = line.x(CaretStop {
                    byte: 6,
                    trailing: false,
                });
                let trailing = line.x(CaretStop {
                    byte: 6,
                    trailing: true,
                });
                assert!(leading > trailing + 10. * scale as f32);
            }
            let mut checks = Vec::new();
            for c in &line.clusters {
                for (trailing, fraction) in [(false, 0.2), (true, 0.8)] {
                    let edge = c.edge(trailing);
                    let expected = if trailing { c.bytes.end } else { c.bytes.start };
                    let x = c.edge(false) * (1. - fraction) + c.edge(true) * fraction;
                    checks.push((x, expected, edge));
                }
            }
            if n == 2 {
                checks.push((75., 0, 0.));
            }
            for (x, expected, edge) in checks {
                let (row, offset) = text.source_point(&ui, clip.x as f64 + x as f64, y).unwrap();
                let base = ui.source_row(row).unwrap().start;
                ui.navigate_source(
                    Point {
                        row,
                        x: offset,
                        action: PointAction::Place,
                    },
                    false,
                    &mut text,
                )
                .unwrap();
                assert_eq!(
                    ui.source_position().unwrap().cursor,
                    base + expected,
                    "row {n} x {x} at {scale}"
                );
                let pixels = paint(&mut ui, &mut text);
                let at = y as usize * w as usize + clip.x as usize + edge.round() as usize;
                assert_eq!(
                    pixels[at], 0x09675f,
                    "row {n}, byte {expected}, scale {scale}"
                );
            }
        }
    }
}

#[test]
fn sparse_lookups_skip_unbounded_lines_and_cache_only_the_window() {
    let mut text = Text::load().unwrap();
    let long = "a".repeat(16 * 1024 * 1024 - 3);
    let mut ui = page(&format!("{long}\r\nz"));
    assert!(ui.source_row(0).unwrap().text.is_none());
    ui.navigate_source(Right, false, &mut text).unwrap();
    assert_eq!(ui.source_position().unwrap().cursor, long.len());
    ui.navigate_source(Right, false, &mut text).unwrap();
    assert_eq!(ui.source_position().unwrap().cursor, long.len() + 2);
    ui.navigate_source(Left, true, &mut text).unwrap();
    assert_eq!(
        ui.source_position().unwrap().selection(),
        long.len()..long.len() + 2
    );
    paint(&mut ui, &mut text);
    assert!(text.source.lines.iter().all(|(k, _)| k.len() < 80));
    let mut ui = page(&"x".repeat(MAX_LINE_BYTES));
    assert!(ui.source_row(0).unwrap().text.is_some());
    ui.navigate_source(End, false, &mut text).unwrap();
    paint(&mut ui, &mut text);
    assert!(text.source.scroll > 0);
    let b = ui.source_bounds(0).unwrap();
    let (_, x) = text
        .source_point(&ui, f64::from(b.x + b.width - 2), f64::from(b.y + 5))
        .unwrap();
    assert_eq!(
        text.nearest(ui.source_row(0).unwrap(), x).byte,
        MAX_LINE_BYTES
    );
    ui.navigate_source(Home, false, &mut text).unwrap();
    paint(&mut ui, &mut text);
    assert_eq!(text.source.scroll, 0);
    let mut many =
        Workbench::from_source(preview::source(2).unwrap(), INITIAL.width, INITIAL.height).unwrap();
    paint(&mut many, &mut text);
    many.navigate_source(DocumentEnd, false, &mut text).unwrap();
    paint(&mut many, &mut text);
    assert!(text.source.lines.len() <= many.source_lines().unwrap().len() + 2);
    assert!(
        !text
            .source
            .lines
            .iter()
            .any(|(s, _)| s.starts_with("Row 40"))
    );
}

#[test]
fn input_rejects_unpainted_frames_blur_and_invisible_rows() {
    let mut text = Text::load().unwrap();
    let mut ui = page("word");
    ui.invalidate_surface();
    assert_eq!(
        ui.navigate_source(Right, false, &mut text),
        Err(Error::Unpresented)
    );
    paint(&mut ui, &mut text);
    assert_eq!(
        ui.navigate_source(
            Point {
                row: 2,
                x: 3.,
                action: PointAction::Place
            },
            false,
            &mut text
        ),
        Err(Error::Hidden)
    );
    ui.set_active(false);
    assert_eq!(
        ui.navigate_source(Right, false, &mut text),
        Err(Error::Inactive)
    );
    assert_eq!(ui.source_position().unwrap().cursor, 0);
}
