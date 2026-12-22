use super::*;
use crate::{INITIAL, fit, preview};
use winit::dpi::PhysicalSize;

fn sample(value: &str) -> Label {
    Label {
        bounds: Rect {
            x: 20,
            y: 8,
            width: 222,
            height: 34,
        },
        text: value.into(),
        font: Font::Body,
        argb: 0xff182e33,
    }
}

#[test]
fn multilingual_labels_are_visible_and_clipped_at_every_scale() {
    let mut text = Text::load().unwrap();
    for scale in [1.0, 1.25, 1.5, 2.0, 3.0] {
        let w = (480.0 * scale) as u32;
        let h = (320.0 * scale) as u32;
        let view = Viewport::new(w, h, scale).unwrap();
        for value in [
            "café",
            "cafe\u{301}",
            "日本語",
            "مرحبا",
            "🙂",
            "\u{10ffff}",
            "long text ".repeat(10).as_str(),
        ] {
            let label = sample(value);
            let line = text.layout(&label, view);
            let mut pixels = vec![0xffff_ffff; (w * h) as usize];
            let missing = text.draw_label(&label, view, &mut pixels);
            assert_eq!(
                missing,
                usize::from(value == "\u{10ffff}"),
                "{value} at {scale}"
            );
            let mut changed = 0;
            let b = line.clip;
            for (i, &p) in pixels.iter().enumerate() {
                if p != 0xffff_ffff {
                    let x = i as u32 % w;
                    let y = i as u32 / w;
                    assert!(
                        (b.x..b.x + b.width).contains(&x) && (b.y..b.y + b.height).contains(&y)
                    );
                    changed += 1;
                }
            }
            assert!(changed > 5, "invisible {value} at {scale}");
            if value.len() < 32 {
                assert!(line.width() > 0. && line.width() <= b.width as f32);
                for x in 0..(line.width() as u32) {
                    let byte = line.hit((b.x + x) as f32).unwrap();
                    assert!(value.is_char_boundary(byte));
                    assert!(line.caret(byte).is_some());
                    if value == "cafe\u{301}" {
                        assert_ne!(byte, 4);
                    }
                }
                if value == "مرحبا" {
                    assert!(line.caret(0).unwrap() > line.caret(value.len()).unwrap());
                }
            }
        }
    }
}

#[test]
fn scaled_workbench_submits_every_label_and_rejects_a_scale_race() {
    let facts = preview::analysis().unwrap();
    let mut ui = preview::workbench(&facts, INITIAL).unwrap();
    let mut text = Text::load().unwrap();
    for factor in [100, 125, 150, 200, 300] {
        let scale = f64::from(factor) / 100.0;
        let size = PhysicalSize::new(INITIAL.width * factor / 100, INITIAL.height * factor / 100);
        assert!(fit(&mut ui, size, scale).unwrap().is_some());
        let view = ui.frame().viewport();
        assert_eq!(view.physical_size(), (size.width, size.height));
        let mut pixels = vec![0; (size.width * size.height) as usize];
        ui.frame().paint(&mut pixels).unwrap();
        let geometry = pixels.clone();
        assert!(
            preview::paint(&mut ui, &mut text, pixels.as_mut_slice(), |_| Ok((
                size, scale
            )))
            .unwrap()
        );
        assert!(pixels.iter().all(|&p| p >> 24 == 0));
        for label in ui.frame().labels() {
            let line = text.layout(label, view);
            let r = line.clip;
            assert!(
                line.width() <= r.width as f32 + 1.,
                "label {:?} at {scale}: {} > {}",
                label.text,
                line.width(),
                r.width
            );
            let ink = (r.y..r.y + r.height).any(|y| {
                (r.x..r.x + r.width).any(|x| {
                    let n = (y * size.width + x) as usize;
                    pixels[n] != (geometry[n] & 0xff_ffff)
                })
            });
            assert!(ink, "blank label {:?} at {scale}", label.text);
            let (_, index, caret) = text
                .hit(
                    ui.frame(),
                    f64::from(r.x) + 1.,
                    f64::from(r.y + r.height / 2),
                )
                .unwrap();
            assert!(label.text.is_char_boundary(index));
            assert!(caret.is_finite());
        }
        assert!(!preview::paint(&mut ui, &mut text, pixels, |_| Ok((size, scale + 0.25))).unwrap());
        assert!(ui.frame().hit(30, 130).is_none());
    }
}

#[test]
fn glyph_cache_is_bounded_across_size_changes() {
    let mut text = Text::load().unwrap();
    let mut pixels = vec![0; 1440 * 960];
    for percent in (100..=300).step_by(5) {
        let view = Viewport::new(
            480 * percent / 100,
            320 * percent / 100,
            f64::from(percent) / 100.,
        )
        .unwrap();
        text.draw_label(
            &sample("ABCDEFGHIJKLMNOPQRSTUVWX0123456789"),
            view,
            &mut pixels,
        );
        assert!(text.glyphs.image_cache.len() <= MAX_GLYPHS);
        assert_eq!(
            text.cached_bytes,
            text.glyphs
                .image_cache
                .values()
                .flatten()
                .map(|image| image.data.capacity())
                .sum::<usize>()
        );
        assert!(text.cached_bytes <= MAX_IMAGE_BYTES);
        assert!(text.glyphs.outline_command_cache.is_empty());
    }
}
