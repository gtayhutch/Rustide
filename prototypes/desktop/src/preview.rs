//! Synthetic data and the synchronous transfer of a single workbench frame.
use crate::text::Text;
use std::ops::DerefMut;

use rustide_editor::{
    Document,
    compose::{Analysis, Input},
    workbench::{Error, PaintResult, SourceInput, SourcePage, TabStrip, Workbench},
};
use winit::dpi::PhysicalSize;

const COMPOSE: &str = include_str!("../../../crates/editor/examples/fixtures/services.yaml");

const SAMPLE: &str = concat!(
    "Accents     café   cafe\u{301}   naïve\r\n",
    "Emoji       A👨‍👩‍👧‍👦B   👍🏽   🙂\r\n",
    "Japanese    日本語のテキスト\r\n",
    "Mixed       hello مرحبا world\r\n",
    "Tabs\tone\ttwo\tthree\r\n",
    "Words       double click a word or drag to select\r\n",
    "Short\r\n",
    "Columns     move up through the shorter line and back down\r\n",
    "CRLF        the next line is empty\r\n",
);

pub fn source(tab: usize) -> Result<SourcePage, Error> {
    let tabs = [
        ("unicode.txt", false),
        ("empty.txt", false),
        ("pages.txt", false),
    ];
    let sample = match tab {
        0 => SAMPLE.to_owned(),
        1 => String::new(),
        2 => {
            let mut s = "Page through the numbered rows with PgUp and PgDn.\n".to_string();
            for n in 2..=80 {
                if n == 3 {
                    s.push_str(&"0123456789".repeat(20));
                } else if n == 4 {
                    s.push_str(&"x".repeat(4096));
                } else {
                    s.push_str(&format!(
                        "Row {n:02}    The quick brown fox jumps over the lazy dog."
                    ));
                }
                s.push('\n');
            }
            s
        }
        _ => return Err(Error::InvalidTabs),
    };
    SourceInput::caret_example(&tabs, tab, Document::new(&sample).snapshot())
}

pub fn analysis() -> Result<Analysis, &'static str> {
    let document = Document::new(COMPOSE);
    Input::new("compose.yaml", &document.snapshot())
        .map_err(|_| "invalid preview path")?
        .analyze()
        .map_err(|_| "invalid preview data")
}

pub fn workbench(facts: &Analysis, size: PhysicalSize<u32>) -> Result<Workbench<'_>, &'static str> {
    let files = [
        ("src/café.rs", true),
        ("compose.yaml", true),
        ("src/日本語.rs", false),
        ("tests/مرحبا 🙂", false),
    ];
    let mut ui =
        Workbench::new(facts, size.width, size.height).map_err(|_| "workbench creation failed")?;
    ui.set_tabs(TabStrip::preview(&files, 1).map_err(|_| "invalid preview tabs")?);
    ui.invalidate_surface();
    Ok(ui)
}

/// The callback consumes the buffer and samples the client size and display scale.
/// A change needs a fresh frame. A failed submission stops the host.
pub fn paint<B: DerefMut<Target = [u32]>>(
    ui: &mut Workbench<'_>,
    text: &mut Text,
    mut pixels: B,
    submit: impl FnOnce(B) -> Result<(PhysicalSize<u32>, f64), &'static str>,
) -> Result<bool, &'static str> {
    let view = ui.frame().viewport();
    let (width, height) = view.physical_size();
    // Transfers are synchronous. Even a clean view must redraw on OS exposure.
    let attempt = match ui.take_repaint(&mut pixels) {
        Ok(Some(attempt)) => attempt,
        Ok(None) => ui
            .begin_paint(&mut pixels)
            .map_err(|_| "workbench redraw failed")?,
        Err(_) => return Err("workbench paint failed"),
    };
    text.draw(ui.frame(), &mut pixels);
    text.draw_source(ui, &mut pixels);
    for pixel in &mut *pixels {
        *pixel &= 0x00ff_ffff;
    }
    let submitted = submit(pixels);
    // softbuffer does not check the native copy result. This only confirms submission.
    let result = if submitted == Ok((PhysicalSize::new(width, height), view.scale())) {
        PaintResult::FullClient { width, height }
    } else {
        PaintResult::Failed
    };
    let completion = ui.finish_paint(attempt, result);
    submitted?;
    match completion {
        Ok(()) => Ok(true),
        Err(Error::Unpresented) if result == PaintResult::Failed => Ok(false),
        Err(_) => Err("unexpected workbench paint completion"),
    }
}
