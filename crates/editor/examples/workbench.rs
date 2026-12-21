#![forbid(unsafe_code)]
//! Replay a source jump without a display, file access or a running service.
//! Pass --svg or --compact to print a static preview of the synthetic frame.

use rustide_editor::Document;
use rustide_editor::compose::Input as Source;
use rustide_editor::workbench::{Font, Frame, Input, Key, Rect, Target, Workbench};

const COMPOSE: &str = "\
services:
  api-gateway:
    depends_on:
      postgres:
        condition: service_healthy
      redis:
        condition: service_started
      migrations:
        condition: service_completed_successfully
      telemetry:
        condition: service_started
  postgres:
    healthcheck:
      test: [CMD, pg_isready]
  redis:
    image: redis
  migrations:
    depends_on:
      - postgres
  telemetry:
    image: collector
  worker:
    depends_on:
      - redis
  web:
    depends_on:
      - api-gateway
";

fn main() {
    let mode = std::env::args_os().nth(1);
    let (w, h) = if mode.as_deref() == Some("--compact".as_ref()) {
        (590, 600)
    } else {
        (1160, 680)
    };
    let document = Document::new(COMPOSE);
    let input = Source::new("compose.yaml", &document.snapshot()).unwrap();
    let facts = input.analyze().unwrap();
    let mut ui = Workbench::new(&facts, w, h).unwrap();
    for key in [Key::Tab, Key::Down] {
        let event = ui.capture(Input::Key(key)).unwrap();
        assert!(ui.dispatch(event).unwrap().is_none());
    }
    let frame = ui.frame();
    assert_eq!(frame.focus(), Some(Target::Dependency(0)));
    let mut pixels = vec![0; (w * h) as usize];
    frame.paint(&mut pixels).unwrap();
    if mode
        .as_deref()
        .is_some_and(|arg| arg == "--svg" || arg == "--compact")
    {
        svg(frame);
        return;
    }
    let key = ui.capture(Input::Key(Key::Enter)).unwrap();
    let source = ui.dispatch(key).unwrap().unwrap();
    assert_eq!(source.evidence().resolve(&input), Some("postgres"));
    assert!(!document.is_dirty());
    println!(
        "{} services, {} dependencies, {w} × {h} pixels. Selected the reference on line {}.",
        facts.services().len(),
        facts.dependencies().len(),
        source.evidence().line()
    );
}

// This presenter uses only bounded display data. No scripts, external
// assets, paths, native calls or document contents enter the preview.
fn svg(frame: &Frame) {
    let (w, h) = frame.size();
    println!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" width="{w}" height="{h}" role="img" aria-label="Rustide Compose explorer">"#
    );
    for tile in frame.tiles() {
        let Rect {
            x,
            y,
            width,
            height,
        } = tile.bounds;
        println!(
            r##"<rect x="{x}" y="{y}" width="{width}" height="{height}" rx="{}" fill="#{:06x}"/>"##,
            tile.radius,
            tile.argb & 0xffffff
        );
    }
    for run in frame.labels() {
        let Rect {
            x,
            y,
            width,
            height,
        } = run.bounds;
        let (size, weight, family) = match run.font {
            Font::Caption => (12, 500, "Segoe UI, sans-serif"),
            Font::Body => (15, 500, "Segoe UI, sans-serif"),
            Font::Heading => (21, 700, "Segoe UI, sans-serif"),
            Font::Code => (16, 600, "Consolas, monospace"),
        };
        let text = run
            .text
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        println!(
            r##"<svg x="{x}" y="{y}" width="{width}" height="{height}" overflow="hidden"><text y="{}" font-family="{family}" font-weight="{weight}" font-size="{size}" fill="#{:06x}">{text}</text></svg>"##,
            (height + size * 2 / 3) / 2,
            run.argb & 0xffffff
        );
    }
    println!("</svg>");
}
