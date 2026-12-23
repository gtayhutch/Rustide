//! Single-line layout and clipping for the fixed-font Windows preview.
pub(crate) mod source;
mod syntax;
#[cfg(test)]
mod tests;

use std::{fs::File, io::Read, path::Path};

use cosmic_text::{
    Align, Attrs, Buffer, CacheKey, Color, Cursor, Family, FontSystem, Metrics, Shaping,
    SwashCache, Weight, Wrap, fontdb,
};
use rustide_editor::workbench::{Font, Frame, Label, Rect, Viewport};

const MAX_FONT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_LABEL_BYTES: usize = 4096;
const MAX_GLYPHS: usize = 1024;
const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Default)]
struct RowStyle<'a> {
    scroll: i32,
    // Physical columns relative to the clip. A single glyph can span
    // several graphemes, only some of which may be selected.
    reverse: &'a [bool],
}

/// Find returns UTF-8 ranges. Require the same whole graphemes as pointer
/// and arrow navigation before the worker changes the editable selection.
pub(crate) fn selectable(text: &str, hit: std::ops::Range<usize>) -> bool {
    let Some(needle) = text.get(hit.clone()) else {
        return false;
    };
    if needle.is_empty() || needle.contains(['\r', '\n']) {
        return false;
    }
    let start = text[..hit.start].rfind(['\r', '\n']).map_or(0, |i| i + 1);
    let end = text[hit.end..]
        .find(['\r', '\n'])
        .map_or(text.len(), |i| i + hit.end);
    let row = &text[start..end];
    if row.len() > rustide_editor::workbench::MAX_LINE_BYTES {
        return false;
    }
    if row.is_ascii() {
        return true;
    }
    // Motion::Next advances only from an exact grapheme boundary. This
    // operation needs neither glyph shaping nor installed font access.
    let mut fonts = FontSystem::new_with_locale_and_db("en-US".into(), fontdb::Database::new());
    let mut buffer = Buffer::new_empty(Metrics::new(18., 26.));
    buffer.set_text(row, &Attrs::new(), Shaping::Advanced, None);
    [hit.start - start, hit.end - start]
        .into_iter()
        .all(|byte| {
            byte == row.len()
                || buffer
                    .cursor_motion(
                        &mut fonts,
                        Cursor::new(0, byte),
                        None,
                        cosmic_text::Motion::Next,
                    )
                    .is_some_and(|(next, _)| next.line == 0 && next.index > byte)
        })
}

pub struct Text {
    pub candidate: Option<Rect>,
    source: source::Cache,
    fonts: FontSystem,
    glyphs: SwashCache,
    cached_bytes: usize,
}

impl Text {
    /// Fixed local files only. Never resolve names from the document or scan folders.
    pub fn load() -> Result<Self, &'static str> {
        let mut db = fontdb::Database::new();
        for name in [
            "consola.ttf",
            "segoeui.ttf",
            "segoeuib.ttf",
            "YuGothR.ttc",
            "seguiemj.ttf",
        ] {
            let path = Path::new(r"C:\Windows\Fonts").join(name);
            let required = matches!(name, "consola.ttf" | "segoeui.ttf");
            let file = match File::open(path) {
                Ok(file) => file,
                Err(e) if !required && e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return Err("could not open a fixed system font"),
            };
            let meta = file.metadata().map_err(|_| "could not inspect font")?;
            if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_FONT_BYTES {
                return Err("invalid font file size");
            }
            let mut bytes = Vec::with_capacity(meta.len() as usize);
            file.take(meta.len() + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| "font read failed")?;
            if bytes.len() as u64 != meta.len() {
                return Err("font changed during read");
            }
            let before = db.faces().count();
            db.load_font_data(bytes);
            if db.faces().count() == before {
                return Err("could not parse a fixed font");
            }
        }
        db.set_sans_serif_family("Segoe UI");
        db.set_monospace_family("Consolas");
        Ok(Self {
            candidate: None,
            source: source::Cache::default(),
            fonts: FontSystem::new_with_locale_and_db("en-US".into(), db),
            glyphs: SwashCache::new(),
            cached_bytes: 0,
        })
    }

    fn layout(&mut self, label: &Label, view: Viewport) -> Line {
        let clip = view.physical_rect(label.bounds);
        let (family, size, weight) = match label.font {
            Font::Source => ("Consolas", 18.18, Weight::NORMAL),
            Font::Code => ("Consolas", 16.0, Weight::NORMAL),
            Font::Heading => ("Segoe UI", 21.0, Weight::BOLD),
            Font::Body => ("Segoe UI", 15.0, Weight::NORMAL),
            Font::Caption => ("Segoe UI", 13.0, Weight::NORMAL),
        };
        let px = size * view.scale() as f32;
        let attrs = Attrs::new().family(Family::Name(family)).weight(weight);
        let mut buffer = Buffer::new_empty(Metrics::new(px, clip.height.max(1) as f32));
        buffer.set_wrap(Wrap::None);
        let text = if label.text.len() <= MAX_LABEL_BYTES {
            &label.text
        } else {
            "…"
        };
        buffer.set_text(text, &attrs, Shaping::Advanced, Some(Align::Left));
        buffer.shape_until_scroll(&mut self.fonts, false);
        let mut line = Line { buffer, clip };
        let width = line.width();
        if width > clip.width as f32 && label.font != Font::Source {
            let fit = (clip.width as f32 / width).max(0.8);
            line.buffer
                .set_metrics(Metrics::new(px * fit, clip.height.max(1) as f32));
            line.buffer.shape_until_scroll(&mut self.fonts, false);
        }
        line
    }

    /// Return the label index, UTF-8 byte boundary and physical caret x.
    pub fn hit(&mut self, frame: &Frame, x: f64, y: f64) -> Option<(usize, usize, f32)> {
        let view = frame.viewport();
        let (lx, ly) = view.logical_point(x, y)?;
        let (index, label) = frame.labels().iter().enumerate().rev().find(|(_, label)| {
            let b = label.bounds;
            (b.x..b.x + b.width).contains(&lx) && (b.y..b.y + b.height).contains(&ly)
        })?;
        let line = self.layout(label, view);
        let byte = line.hit(x as f32)?;
        Some((index, byte, line.caret(byte)?))
    }

    /// Cap both the number of keys and retained image payloads. Never cache outlines.
    fn cache(&mut self, key: CacheKey) -> bool {
        if self.glyphs.image_cache.contains_key(&key) {
            return true;
        }
        let Some(image) = self.glyphs.get_image_uncached(&mut self.fonts, key) else {
            return false;
        };
        let bytes = image.data.capacity();
        if image.data.is_empty() || bytes > MAX_IMAGE_BYTES {
            return false;
        }
        if self.glyphs.image_cache.len() >= MAX_GLYPHS
            || self.cached_bytes + bytes > MAX_IMAGE_BYTES
        {
            self.glyphs.image_cache.clear();
            self.cached_bytes = 0;
        }
        self.cached_bytes += bytes;
        self.glyphs.image_cache.insert(key, Some(image));
        true
    }

    pub fn draw(&mut self, frame: &Frame, pixels: &mut [u32]) {
        for label in frame.labels() {
            self.draw_label(label, frame.viewport(), pixels);
        }
    }

    fn draw_label(&mut self, label: &Label, view: Viewport, pixels: &mut [u32]) -> usize {
        let line = self.layout(label, view);
        let stride = view.physical_size().0 as usize;
        self.draw_buffer(
            &line.buffer,
            line.clip,
            RowStyle::default(),
            |_| Color(label.argb),
            stride,
            pixels,
        )
    }

    fn draw_buffer(
        &mut self,
        buffer: &Buffer,
        b: Rect,
        style: RowStyle<'_>,
        ink: impl Fn(usize) -> Color,
        stride: usize,
        pixels: &mut [u32],
    ) -> usize {
        let mut missing = 0;
        let scroll = style.scroll;
        let mut put = |x: i32, y: i32, color: Color| {
            if x >= 0 && y >= 0 && (x as u32) < b.width && (y as u32) < b.height {
                let i = (b.y + y as u32) as usize * stride + (b.x + x as u32) as usize;
                let ink = if style.reverse.get(x as usize) == Some(&true) {
                    color.0 | 0x00ff_ffff
                } else {
                    color.0
                };
                pixels[i] = blend(pixels[i], ink);
            }
        };
        for run in buffer.layout_runs() {
            for glyph in run.glyphs {
                if run.text[glyph.start..glyph.end]
                    .chars()
                    .all(char::is_whitespace)
                {
                    continue;
                }
                let g = glyph.physical((-(scroll as f32), run.line_y), 1.0);
                let color = ink(glyph.start);
                if glyph.glyph_id != 0 && self.cache(g.cache_key) {
                    self.glyphs
                        .with_pixels(&mut self.fonts, g.cache_key, color, |x, y, c| {
                            put(g.x + x, g.y + y, c);
                        });
                } else {
                    missing += 1;
                    let w = (glyph.font_size * 0.6).round() as i32;
                    let h = (glyph.font_size * 0.8).round() as i32;
                    for y in 0..h {
                        for x in 0..w {
                            if x == 0 || y == 0 || x == w - 1 || y == h - 1 || x == y * w / h {
                                put(
                                    glyph.x as i32 + x - scroll,
                                    (b.height as i32 - h) / 2 + y,
                                    color,
                                );
                            }
                        }
                    }
                }
            }
        }
        missing
    }
}

struct Line {
    buffer: Buffer,
    clip: Rect,
}

impl Line {
    fn width(&self) -> f32 {
        self.buffer.layout_runs().next().map_or(0., |r| r.line_w)
    }

    fn caret(&self, index: usize) -> Option<f32> {
        let run = self.buffer.layout_runs().next()?;
        if !run.text.is_char_boundary(index) {
            return None;
        }
        Some(self.clip.x as f32 + run.cursor_position(&Cursor::new(0, index))?)
    }

    fn hit(&self, x: f32) -> Option<usize> {
        let x = x - self.clip.x as f32;
        if !(0.0..=self.width()).contains(&x) {
            return None;
        }
        self.buffer
            .hit(x, self.clip.height as f32 / 2.0)
            .map(|c| c.index)
    }
}

fn blend(bg: u32, fg: u32) -> u32 {
    let a = fg >> 24;
    let channel = |shift: u32| {
        let src = (fg >> shift) & 255;
        let dst = (bg >> shift) & 255;
        (src * a + dst * (255 - a) + 127) / 255
    };
    0xff00_0000 | channel(16) << 16 | channel(8) << 8 | channel(0)
}
