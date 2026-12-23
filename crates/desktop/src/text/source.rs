//! Use one layout for drawing, grapheme edges, pointer hits and selection ink.
#[cfg(test)]
mod tests;
use super::*;
use cosmic_text::Motion;
use rustide_editor::workbench::{CaretStop, SourceMetrics, SourceRow, Target, Workbench};
use std::{collections::VecDeque, ops::Range};

pub(crate) struct Cluster {
    pub bytes: Range<usize>,
    pub left: f32,
    pub right: f32,
    pub rtl: bool,
}

pub(crate) struct AccessibleLine<'a> {
    pub value: &'a str,
    pub clusters: &'a [Cluster],
    pub words: Vec<usize>,
    pub scroll: f32,
}

impl Cluster {
    fn edge(&self, trailing: bool) -> f32 {
        if self.rtl == trailing {
            self.left
        } else {
            self.right
        }
    }
}

struct Shaped {
    buffer: Buffer,
    clusters: Vec<Cluster>,
    summary: bool,
}

impl Shaped {
    fn new(fonts: &mut FontSystem, text: &str, scale: f32, summary: Option<usize>) -> Self {
        let mut buffer = Buffer::new_empty(Metrics::new(18.18 * scale, 26.0 * scale));
        buffer.set_tab_width(4);
        buffer.set_wrap(Wrap::None);
        buffer.set_text(
            text,
            &Attrs::new().family(Family::Name("Consolas")),
            Shaping::Advanced,
            Some(Align::Left),
        );
        buffer.shape_until_scroll(fonts, false);

        // The existing shaper exposes Unicode grapheme boundaries via Motion::Next.
        // A row excludes its terminator. Never infer stops from scalar or glyph count.
        let mut offsets = vec![0];
        if text.is_ascii() {
            offsets.extend(1..=text.len());
        } else {
            let mut cursor = Cursor::new(0, 0);
            while cursor.index < text.len() {
                let Some((next, _)) = buffer.cursor_motion(fonts, cursor, None, Motion::Next)
                else {
                    break;
                };
                if next.index <= cursor.index || next.line != 0 {
                    break;
                }
                offsets.push(next.index);
                cursor = next;
            }
        }
        let mut clusters: Vec<_> = offsets
            .windows(2)
            .map(|pair| Cluster {
                bytes: pair[0]..pair[1],
                left: f32::INFINITY,
                right: 0.,
                rtl: false,
            })
            .collect();
        if let Some(run) = buffer.layout_runs().next() {
            if let Some(len) = summary {
                clusters = vec![Cluster {
                    bytes: 0..len,
                    left: 0.,
                    right: run.line_w,
                    rtl: false,
                }];
            } else {
                for glyph in run.glyphs {
                    // A ligature can cover multiple graphemes. Conversely, several
                    // fallback glyphs can belong to just one joined emoji.
                    let from = clusters.partition_point(|c| c.bytes.end <= glyph.start);
                    let to = clusters.partition_point(|c| c.bytes.start < glyph.end);
                    if to <= from {
                        continue;
                    }
                    let count = to - from;
                    let advance = glyph.w / count as f32;
                    for (i, c) in clusters[from..to].iter_mut().enumerate() {
                        c.rtl = glyph.level.is_rtl();
                        let part = if c.rtl { count - 1 - i } else { i };
                        let left = glyph.x + part as f32 * advance;
                        c.left = c.left.min(left);
                        c.right = c.right.max(left + advance);
                    }
                }
            }
        }
        let mut last = 0.;
        for c in &mut clusters {
            if !c.left.is_finite() {
                c.left = last;
                c.right = last;
            }
            last = c.edge(true);
        }
        Self {
            buffer,
            clusters,
            summary: summary.is_some(),
        }
    }

    fn x(&self, stop: CaretStop) -> f32 {
        let n = self.clusters.partition_point(|c| c.bytes.end <= stop.byte);
        if n > 0 && (stop.trailing || n == self.clusters.len()) {
            self.clusters[n - 1].edge(true)
        } else {
            self.clusters.get(n).map_or(0., |c| c.edge(false))
        }
    }

    fn under(&self, x: f32) -> Option<&Cluster> {
        self.clusters
            .iter()
            .find(|c| x >= c.left && x < c.right)
            .or_else(|| {
                self.clusters.iter().min_by(|a, b| {
                    let distance = |c: &Cluster| (x - c.left).abs().min((x - c.right).abs());
                    distance(a).total_cmp(&distance(b))
                })
            })
    }

    fn nearest(&self, x: f32) -> CaretStop {
        let Some(c) = self.under(x) else {
            return CaretStop::default();
        };
        let trailing = (x >= (c.left + c.right) * 0.5) != c.rtl;
        CaretStop {
            byte: if trailing { c.bytes.end } else { c.bytes.start },
            trailing,
        }
    }

    fn step(
        &mut self,
        fonts: &mut FontSystem,
        byte: usize,
        forward: bool,
        word: bool,
    ) -> CaretStop {
        let mut target = byte;
        if word && !self.summary {
            let direction = if forward {
                Motion::NextWord
            } else {
                Motion::PreviousWord
            };
            if let Some((cursor, _)) =
                self.buffer
                    .cursor_motion(fonts, Cursor::new(0, byte), None, direction)
            {
                target = cursor.index;
            }
        }
        // Snap word boundaries outward, even for a word ending in a combining mark.
        let stop = if forward {
            self.clusters
                .iter()
                .find(|c| c.bytes.end > byte && c.bytes.end >= target)
                .map(|c| c.bytes.end)
        } else {
            self.clusters
                .iter()
                .rev()
                .find(|c| c.bytes.start < byte && c.bytes.start <= target)
                .map(|c| c.bytes.start)
        };
        CaretStop {
            byte: stop.unwrap_or(byte),
            trailing: forward,
        }
    }
}

pub(super) struct Cache {
    scale: f32,
    scroll: i32,
    limit: usize,
    lines: VecDeque<(String, Shaped)>,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            scale: 1.,
            scroll: 0,
            limit: 2,
            lines: VecDeque::new(),
        }
    }
}

impl Cache {
    fn line(&mut self, fonts: &mut FontSystem, row: SourceRow<'_>) -> &mut Shaped {
        let len = row.end - row.start;
        // Keep source offsets identical when substituting directional controls.
        // Preserve tab stops and the joiners used by emoji and complex scripts.
        let key = match row.text {
            Some(raw) => raw
                .chars()
                .map(|c| match c {
                    '\t' => c,
                    '\u{061c}' | '\u{0080}'..='\u{009f}' => '¿',
                    '\u{200b}'
                    | '\u{200e}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}'
                    | '\u{2060}'..='\u{206f}'
                    | '\u{feff}' => '�',
                    c if c.is_control() => '?',
                    c => c,
                })
                .collect(),
            None => format!("⟨ Long line · {len} bytes ⟩"),
        };
        let summary = row.text.is_none();
        if let Some(i) = self
            .lines
            .iter()
            .position(|(s, line)| s == &key && line.summary == summary)
        {
            if i > 0
                && let Some(line) = self.lines.remove(i)
            {
                self.lines.push_front(line);
            }
        } else {
            let shaped = Shaped::new(fonts, &key, self.scale, summary.then_some(len));
            self.lines.truncate(self.limit - 1);
            self.lines.push_front((key, shaped));
        }
        &mut self.lines[0].1
    }
}

impl SourceMetrics for Text {
    fn x(&mut self, row: SourceRow<'_>, stop: CaretStop) -> f32 {
        self.source.line(&mut self.fonts, row).x(stop) / self.source.scale
    }

    fn nearest(&mut self, row: SourceRow<'_>, x: f32) -> CaretStop {
        let x = x * self.source.scale;
        self.source.line(&mut self.fonts, row).nearest(x)
    }

    fn step(&mut self, row: SourceRow<'_>, byte: usize, forward: bool, word: bool) -> CaretStop {
        self.source
            .line(&mut self.fonts, row)
            .step(&mut self.fonts, byte, forward, word)
    }

    fn word(&mut self, row: SourceRow<'_>, x: f32) -> Range<usize> {
        let x = x * self.source.scale;
        let line = self.source.line(&mut self.fonts, row);
        let Some(cluster) = line.under(x) else {
            return 0..0;
        };
        let single = cluster.bytes.clone();
        if line.summary
            || line.buffer.lines[0].text()[single.clone()]
                .chars()
                .all(char::is_whitespace)
        {
            return single;
        }
        let start = line.step(&mut self.fonts, single.end, false, true).byte;
        let end = line.step(&mut self.fonts, start, true, true).byte;
        // PreviousWord falls back to byte zero before the first word. Only
        // accept that edge if walking back from the word end agrees with it.
        if start <= single.start
            && end >= single.end
            && line.step(&mut self.fonts, end, false, true).byte == start
            && line.buffer.lines[0].text()[start..end]
                .chars()
                .any(char::is_alphanumeric)
        {
            start..end
        } else {
            single
        }
    }
}

impl Text {
    /// Borrow the displayed text and geometry, including substitutions and
    /// horizontal scroll. Word starts use the same motion as Ctrl+Left.
    pub(crate) fn accessible_line(&mut self, row: SourceRow<'_>) -> Option<AccessibleLine<'_>> {
        let mut byte = row.text?.len();
        let scroll = self.source.scroll as f32;
        let line = self.source.line(&mut self.fonts, row);
        if line.clusters.last().map_or(0, |c| c.bytes.end) != byte {
            return None;
        }
        let mut words = Vec::new();
        while byte > 0 {
            let start = line.step(&mut self.fonts, byte, false, true).byte;
            if start >= byte {
                return None;
            }
            words.push(start);
            byte = start;
        }
        words.reverse();
        let value = line.buffer.lines.first()?.text();
        (value.len() == row.end - row.start).then_some(AccessibleLine {
            value,
            clusters: &line.clusters,
            words,
            scroll,
        })
    }

    pub fn source_point(&self, ui: &Workbench<'_>, x: f64, y: f64) -> Option<(usize, f32)> {
        let view = ui.frame().viewport();
        let (_, ly) = view.logical_point(x, y)?;
        for n in ui.source_lines()? {
            let b = ui.source_bounds(n)?;
            if (b.y..b.y + b.height).contains(&ly) {
                let clip = view.physical_rect(b);
                let offset = (x - clip.x as f64) as f32;
                let point = if offset < 0. {
                    0.
                } else {
                    (offset + self.source.scroll as f32) / self.source.scale
                };
                return Some((n, point));
            }
        }
        None
    }

    pub fn draw_source(&mut self, ui: &Workbench<'_>, pixels: &mut [u32]) {
        self.candidate = None;
        let Some((current, caret)) = ui.source_caret() else {
            return;
        };
        let Some(visible) = ui.source_lines() else {
            return;
        };
        let Some(position) = ui.source_position() else {
            return;
        };
        let selected = position.selection();
        let frame = ui.frame();
        let high = frame.high_contrast();
        let highlight = if high { 0xff00347c } else { 0xffffcb9f };
        let view = frame.viewport();
        let scale = view.scale() as f32;
        let stride = view.physical_size().0 as usize;
        let mut cache = std::mem::take(&mut self.source);
        if cache.scale != scale {
            cache = Cache {
                scale,
                ..Cache::default()
            };
        }
        cache.limit = visible.len() + 2;
        cache.lines.truncate(cache.limit);
        let width = (2. * scale).round() as i32;
        if let (Some(bounds), Some(row)) = (ui.source_bounds(current), ui.source_row(current)) {
            let x = cache.line(&mut self.fonts, row).x(caret).round() as i32;
            let span = view.physical_rect(bounds).width as i32 - width;
            cache.scroll = cache.scroll.clamp((x - span).max(0), x);
        }
        let scroll = cache.scroll;
        let language = syntax::Language::for_path(ui.source_name().unwrap_or_default());
        let mut inks = [Color(0xff182e33); rustide_editor::workbench::MAX_LINE_BYTES];
        // At most one visible row of selection coverage, reused across lines.
        let mut reverse = Vec::new();
        for n in ui.source_window().unwrap_or_default() {
            let Some(row) = ui.source_row(n) else {
                continue;
            };
            let shaped = cache.line(&mut self.fonts, row);
            let Some(bounds) = ui.source_bounds(n) else {
                continue;
            };
            let clip = view.physical_rect(bounds);
            let columns = |x: i32, end: i32| {
                let column = |p: i32| (p - scroll).clamp(0, clip.width as i32) as usize;
                column(x)..column(end.max(x))
            };
            let fill = |pixels: &mut [u32], x: i32, end: i32, color: u32| {
                let range = columns(x, end);
                if range.is_empty() {
                    return;
                }
                let inset = if high { 0 } else { (3. * scale).round() as u32 };
                for y in clip.y + inset..clip.y + clip.height - inset {
                    let at = y as usize * stride + clip.x as usize;
                    pixels[at + range.start..at + range.end].fill(color);
                }
            };
            reverse.clear();
            if selected.start < row.next && selected.end > row.start {
                if high {
                    reverse.resize(clip.width as usize, false);
                }
                let mut select = |left: i32, right: i32| {
                    fill(pixels, left, right, highlight);
                    if high {
                        reverse[columns(left, right)].fill(true);
                    }
                };
                for c in &shaped.clusters {
                    if row.start + c.bytes.start < selected.end
                        && row.start + c.bytes.end > selected.start
                    {
                        select(c.left.round() as i32, c.right.round() as i32);
                    }
                }
                if row.next > row.end && selected.end > row.end {
                    let end = shaped
                        .x(CaretStop {
                            byte: row.end - row.start,
                            trailing: true,
                        })
                        .round() as i32;
                    select(end, end + width * 3);
                }
            }
            let ink = if shaped.summary {
                0xffa63c19
            } else {
                0xff182e33
            };
            let colored = if let (Some(lang), Some(line)) = (language, row.text) {
                lang.paint(line, &mut inks);
                &inks[..line.len()]
            } else {
                &[]
            };
            self.draw_buffer(
                &shaped.buffer,
                clip,
                RowStyle {
                    scroll,
                    reverse: &reverse,
                },
                |i| {
                    let normal = colored.get(i).copied().unwrap_or(Color(ink));
                    if !high {
                        normal
                    } else if shaped.summary {
                        Color(0xff790e00)
                    } else {
                        syntax::high_contrast(normal)
                    }
                },
                stride,
                pixels,
            );
            if n == current && matches!(frame.focus(), Some(Target::SourceLine(_))) {
                let x = shaped.x(caret).round() as i32;
                let mut area = Rect {
                    x: clip.x + (x - scroll).clamp(0, (clip.width as i32 - width).max(0)) as u32,
                    y: clip.y,
                    width: width as u32,
                    height: clip.height,
                };
                if let Some(mark) = ui.composition().filter(|m| !m.text().is_empty()) {
                    area.x = self.draw_mark(mark, clip, area, view, high, pixels);
                } else if high {
                    // A reverse selection may start directly under the caret.
                    let on_selection = reverse.get((area.x - clip.x) as usize) == Some(&true);
                    fill(
                        pixels,
                        x,
                        x + width,
                        if on_selection { 0xffffffff } else { 0xff000000 },
                    );
                } else {
                    fill(pixels, x, x + width, 0xff09675f);
                }
                self.candidate = Some(area);
            }
        }
        self.source = cache;
    }

    // Use a temporary shaped overlay. Never insert into the document row
    // cache or let marked text become a hit target. All coordinates here
    // and at the Windows candidate window boundary are physical pixels.
    fn draw_mark(
        &mut self,
        mark: &rustide_editor::workbench::Preedit,
        clip: Rect,
        caret: Rect,
        view: Viewport,
        high: bool,
        pixels: &mut [u32],
    ) -> u32 {
        let scale = view.scale() as f32;
        let shaped = Shaped::new(&mut self.fonts, mark.text(), scale, None);
        let advance = shaped
            .clusters
            .iter()
            .map(|c| c.right.ceil() as u32)
            .max()
            .unwrap_or(0);
        let width = (advance + caret.width).min(clip.width);
        if width < caret.width || clip.height == 0 {
            return caret.x;
        }
        let area = Rect {
            x: caret.x.min(clip.x + clip.width - width),
            width,
            ..clip
        };
        let (a, b) = mark
            .cursor()
            .unwrap_or((mark.text().len(), mark.text().len()));
        let edge = |byte| {
            shaped
                .x(CaretStop {
                    byte,
                    trailing: byte > 0,
                })
                .round() as u32
        };
        let cursor = edge(a);
        let offset = cursor.saturating_sub(width - caret.width);
        let start = cursor - offset;
        let end = edge(b).saturating_sub(offset).min(width);
        let stride = view.physical_size().0 as usize;
        let line = ((if high { 2. } else { 1. }) * scale).round() as u32;
        let ink = if high { 0xff000000 } else { 0xff182e33 };
        for dy in 0..area.height {
            let i = (area.y + dy) as usize * stride + area.x as usize;
            let row = &mut pixels[i..i + width as usize];
            if dy >= area.height.saturating_sub(line) {
                row.fill(if high { ink } else { 0xff087765 });
            } else {
                row.fill(if high { 0xffffed92 } else { 0xfff6f1da });
                row[start.min(end) as usize..start.max(end) as usize].fill(if high {
                    0xff80dcff
                } else {
                    0xffb8e3da
                });
                if mark.cursor().is_some() && a == b {
                    row[start as usize..(start + caret.width) as usize].fill(if high {
                        ink
                    } else {
                        0xff09675f
                    });
                }
            }
        }
        self.draw_buffer(
            &shaped.buffer,
            area,
            RowStyle {
                scroll: offset as i32,
                ..RowStyle::default()
            },
            |_| Color(ink),
            stride,
            pixels,
        );
        area.x + start
    }
}
