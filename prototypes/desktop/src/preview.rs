//! Synthetic data and the synchronous transfer of a single workbench frame.
use std::ops::DerefMut;

use rustide_editor::{
    Document,
    compose::{Analysis, Input},
    workbench::{Error, PaintResult, TabStrip, Workbench},
};
use winit::dpi::PhysicalSize;

const COMPOSE: &str = include_str!("../../../crates/editor/examples/fixtures/services.yaml");

pub fn analysis() -> Result<Analysis, &'static str> {
    let document = Document::new(COMPOSE);
    Input::new("compose.yaml", &document.snapshot())
        .map_err(|_| "invalid preview path")?
        .analyze()
        .map_err(|_| "invalid preview data")
}

pub fn workbench(facts: &Analysis, size: PhysicalSize<u32>) -> Result<Workbench<'_>, &'static str> {
    let files = [
        ("src/main.rs", true),
        ("compose.yaml", true),
        ("src/routes.rs", false),
        ("tests/checkout.rs", false),
    ];
    let mut ui =
        Workbench::new(facts, size.width, size.height).map_err(|_| "workbench creation failed")?;
    ui.set_tabs(TabStrip::preview(&files, 1).map_err(|_| "invalid preview tabs")?);
    ui.invalidate_surface();
    Ok(ui)
}

/// The callback consumes the buffer and samples the client size after submission.
/// A resize during submission needs a fresh frame. A failed submission stops the host.
pub fn paint<B: DerefMut<Target = [u32]>>(
    ui: &mut Workbench<'_>,
    mut pixels: B,
    submit: impl FnOnce(B) -> Result<PhysicalSize<u32>, &'static str>,
) -> Result<bool, &'static str> {
    let (width, height) = ui.frame().size();
    // Transfers are synchronous. Even a clean view must redraw on OS exposure.
    let attempt = match ui.take_repaint(&mut pixels) {
        Ok(Some(attempt)) => attempt,
        Ok(None) => ui
            .begin_paint(&mut pixels)
            .map_err(|_| "workbench redraw failed")?,
        Err(_) => return Err("workbench paint failed"),
    };
    for pixel in &mut *pixels {
        *pixel &= 0x00ff_ffff;
    }
    let submitted = submit(pixels);
    // softbuffer does not check the native copy result. This only confirms submission.
    let result = if submitted == Ok(PhysicalSize::new(width, height)) {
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
