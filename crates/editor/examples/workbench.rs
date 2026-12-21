#![forbid(unsafe_code)]
//! Replay a source jump without a display, file access or a running service.
//! Static previews include --svg, --compact, --scrolled, --divider,
//! --resized, --tabs, --close, --source, --conflict, --compare, --copy,
//! --palette, --recovery, --draft-compare, --draft-disk and --rescue.

use rustide_editor::Document;
use rustide_editor::compose::Input as Source;
use rustide_editor::workbench::{Font, Frame, Input, Key, Pane, Rect, TabStrip, Target, Workbench};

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

const LONG: &str = "\
services:
  web:
    image: local
  gateway:
    image: local
  identity:
    image: local
  search:
    image: local
  catalog:
    image: local
  pricing:
    image: local
  checkout:
    depends_on:
      cart:
        condition: service_started
      catalog:
        condition: service_started
      orders:
        condition: service_started
      pricing:
        condition: service_started
      inventory:
        condition: service_healthy
      payments:
        condition: service_healthy
      shipping:
        condition: service_started
      tax:
        condition: service_started
      fraud-check:
        condition: service_started
      audit:
        condition: service_started
      notifications:
        condition: service_started
      redis:
        condition: service_started
  cart:
    image: local
  orders:
    image: local
  inventory:
    healthcheck:
      test: [CMD, ready]
  payments:
    healthcheck:
      test: [CMD, ready]
  shipping:
    image: local
  tax:
    image: local
  fraud-check:
    image: local
  audit:
    image: local
  notifications:
    image: local
  redis:
    image: local
  reports:
    image: local
  worker:
    image: local
  scheduler:
    image: local
  metrics:
    image: local
  tracing:
    image: local
";

fn scroll_example(ui: &mut Workbench<'_>) {
    for input in [
        Input::Scroll {
            x: 50,
            y: 180,
            rows: 4,
        },
        Input::Activate(Target::Service(6)),
        Input::Key(Key::Tab),
        Input::Key(Key::PageDown),
        Input::Scroll {
            x: 750,
            y: 240,
            rows: 3,
        },
        Input::Key(Key::PageDown),
    ] {
        let pending = ui.capture(input).unwrap();
        assert!(ui.dispatch(pending).unwrap().is_none());
    }
    assert_eq!(ui.frame().pane(Pane::Services).visible(), 4..14);
    assert_eq!(ui.frame().pane(Pane::Dependencies).visible(), 3..7);
    assert_eq!(ui.frame().focus(), Some(Target::Dependency(6)));
}

fn main() {
    let mode = std::env::args_os().nth(1);
    let disk_preview = mode.as_deref() == Some("--draft-disk".as_ref());
    if disk_preview || mode.as_deref() == Some("--draft-compare".as_ref()) {
        use rustide_editor::workbench::SourceInput;
        let saved = "\
services:
  gateway:
    image: gateway:1.8
    ports:
      - \"8080:80\"
    depends_on:
      postgres:
        condition: service_started
  postgres:
    image: postgres:17
    healthcheck:
      test: [CMD, pg_isready]
      interval: 30s
      retries: 3
";
        let draft = saved
            .replace("gateway:1.8", "gateway:1.9")
            .replace("service_started", "service_healthy")
            .replace("interval: 30s", "interval: 10s\n      timeout: 5s");
        let name = "deploy/compose.yaml";
        let page = if disk_preview {
            let disk = saved
                .replace("gateway:1.8", "gateway:2.0")
                .replace("postgres:17", "postgres:18")
                .replace("retries: 3", "retries: 5");
            SourceInput::draft_disk_preview(name, saved.to_owned(), draft, disk)
        } else {
            SourceInput::draft_comparison_preview(name, saved.to_owned(), draft)
        }
        .unwrap()
        .prepare()
        .unwrap();
        let ui = Workbench::from_source(page, 1040, 610).unwrap();
        svg(ui.frame());
        return;
    }
    if mode.as_deref() == Some("--rescue".as_ref()) {
        let page =
            rustide_editor::workbench::SourceInput::rescue_preview("drafts/compose.recovered.yaml")
                .unwrap()
                .prepare()
                .unwrap();
        let ui = Workbench::from_source(page, 1040, 610).unwrap();
        svg(ui.frame());
        return;
    }
    if mode.as_deref() == Some("--recovery".as_ref()) {
        let page = rustide_editor::workbench::SourceInput::recovery_preview()
            .prepare()
            .unwrap();
        let ui = Workbench::from_source(page, 1040, 610).unwrap();
        svg(ui.frame());
        return;
    }
    if mode
        .as_deref()
        .is_some_and(|arg| arg == "--compare" || arg == "--copy")
    {
        use rustide_editor::workbench::SourceInput;
        let name = "deploy/compose.yaml";
        let local = Document::new(COMPOSE).snapshot();
        let input = if mode.as_deref() == Some("--compare".as_ref()) {
            let disk = COMPOSE
                .replace("condition: service_healthy", "condition: service_started")
                .replace("      telemetry:\n        condition: service_started\n", "")
                .replace(
                    "    healthcheck:",
                    "    image: postgres:17\n    healthcheck:",
                );
            SourceInput::comparison_preview(name, local, Some(disk.into_bytes()))
        } else {
            SourceInput::copy_preview(name, local, "deploy/compose.yaml.copy").unwrap()
        };
        let ui = Workbench::from_source(input.prepare().unwrap(), 1040, 610).unwrap();
        svg(ui.frame());
        return;
    }
    let dragging = mode.as_deref() == Some("--divider".as_ref());
    let resized = mode.as_deref() == Some("--resized".as_ref());
    let scrolled = dragging || resized || mode.as_deref() == Some("--scrolled".as_ref());
    let close = mode.as_deref() == Some("--close".as_ref());
    let conflict = mode.as_deref() == Some("--conflict".as_ref());
    let palette = mode.as_deref() == Some("--palette".as_ref());
    let source = palette || conflict || mode.as_deref() == Some("--source".as_ref());
    let tabs = source || close || mode.as_deref() == Some("--tabs".as_ref());
    let (w, h) = if scrolled || tabs {
        (1040, 610)
    } else if mode.as_deref() == Some("--compact".as_ref()) {
        (590, 600)
    } else {
        (1160, 680)
    };
    let document = Document::new(if scrolled { LONG } else { COMPOSE });
    let input = Source::new("compose.yaml", &document.snapshot()).unwrap();
    let facts = input.analyze().unwrap();
    let mut ui = Workbench::new(&facts, w, h).unwrap();
    if scrolled {
        scroll_example(&mut ui);
        if dragging || resized {
            let x = ui.frame().divider().position;
            for input in [Input::Press { x, y: 310 }, Input::Move { x: 420 }] {
                let event = ui.capture(input).unwrap();
                assert!(ui.dispatch(event).unwrap().is_none());
            }
            if resized {
                for input in [
                    Input::Release { x: 420, y: 310 },
                    Input::Key(Key::ResizeLeft),
                ] {
                    let event = ui.capture(input).unwrap();
                    assert!(ui.dispatch(event).unwrap().is_none());
                }
            }
            assert_eq!(
                ui.frame().divider().position,
                if dragging { 420 } else { 404 }
            );
            assert_eq!(ui.frame().focus(), Some(Target::Dependency(6)));
        }
    } else {
        for key in [Key::Tab, Key::Down] {
            let event = ui.capture(Input::Key(key)).unwrap();
            assert!(ui.dispatch(event).unwrap().is_none());
        }
        assert_eq!(ui.frame().focus(), Some(Target::Dependency(0)));
    }
    if tabs {
        let files = [
            ("src/main.rs", true),
            ("compose.yaml", true),
            ("src/routes.rs", false),
            ("tests/checkout.rs", false),
        ];
        ui.set_tabs(TabStrip::preview(&files, 1).unwrap());
        if source {
            use rustide_editor::workbench::{SourceInput, SourceNotice};
            let event = ui.capture(Input::Key(Key::Enter)).unwrap();
            let jump = ui.dispatch(event).unwrap().unwrap();
            assert_eq!(jump.evidence().resolve(&input), Some("postgres"));
            let notice = conflict.then_some(SourceNotice::Conflict {
                tab: 2,
                missing: false,
            });
            let page = SourceInput::example(
                &files,
                1,
                document.snapshot(),
                jump.evidence().range(),
                notice,
            )
            .unwrap()
            .prepare()
            .unwrap();
            ui.set_source(page);
            if palette {
                for input in [
                    Input::Key(Key::ShowPalette),
                    Input::Text('f'),
                    Input::Text('i'),
                    Input::Key(Key::Down),
                ] {
                    let event = ui.capture(input).unwrap();
                    assert!(ui.dispatch(event).unwrap().is_none());
                }
            }
        }
        if close {
            let event = ui.capture(Input::Key(Key::CloseTab)).unwrap();
            assert!(ui.dispatch(event).unwrap().is_none());
        }
    }
    let frame = ui.frame();
    let mut pixels = vec![0; (w * h) as usize];
    frame.paint(&mut pixels).unwrap();
    if tabs
        || scrolled
        || mode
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
            Font::Source => (16, 500, "Consolas, monospace"),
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
        let cells = if run.font == Font::Source {
            format!(r#" xml:space="preserve" textLength="{width}" lengthAdjust="spacingAndGlyphs""#)
        } else {
            String::new()
        };
        println!(
            r##"<svg x="{x}" y="{y}" width="{width}" height="{height}" overflow="hidden"><text y="{}" font-family="{family}" font-weight="{weight}" font-size="{size}" fill="#{:06x}"{cells}>{text}</text></svg>"##,
            (height + size * 2 / 3) / 2,
            run.argb & 0xffffff
        );
    }
    println!("</svg>");
}
