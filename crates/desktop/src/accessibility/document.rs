use super::{Action, Error, Node, NodeId, Rect, Role, Text, Workbench, bounds};
use crate::text::source::{AccessibleLine, Cluster};
use accesskit::{TextDirection, TextPosition, TextSelection};
use rustide_editor::workbench::SourceRow;

// Bound both ordinary text and pathological changes of bidi direction.
const MAX_RUNS: usize = 4096;
const MAX_BYTES: usize = 256 * 1024;
const RUN_CHARACTERS: usize = u8::MAX as usize;

struct Run {
    id: NodeId,
    // Absolute document offsets. A summary has no selectable stops.
    stops: Vec<usize>,
}

pub(super) struct Editor {
    pub id: NodeId,
    runs: Vec<Run>,
}

impl Editor {
    pub fn build(
        ui: &Workbench<'_>,
        text: &mut Text,
        id: NodeId,
        nodes: &mut Vec<(NodeId, Node)>,
    ) -> Result<Self, Error> {
        let mut editor = Self {
            id,
            runs: Vec::new(),
        };
        let mut node = Node::new(Role::MultilineTextInput);
        node.set_label(ui.source_name().ok_or(Error::Hidden)?);
        if !ui.is_typing_view() {
            node.set_read_only();
        }
        let visible = ui.source_lines().ok_or(Error::Hidden)?;
        let rect = |n| {
            ui.source_bounds(n)
                .map(|r| bounds(ui.frame().viewport().physical_rect(r)))
        };
        let mut area = rect(visible.start).ok_or(Error::Hidden)?;
        area.y1 = rect(visible.end - 1).ok_or(Error::Hidden)?.y1;
        node.set_bounds(area);
        node.set_clips_children();
        let mut remaining = MAX_BYTES;
        for n in ui.source_window().ok_or(Error::Hidden)? {
            let row = ui.source_row(n).ok_or(Error::Hidden)?;
            if row.text.is_some() {
                remaining = remaining
                    .checked_sub(row.next - row.start)
                    .ok_or(Error::SourceLimit)?;
            }
            let from = nodes.len();
            editor.line(row, text.accessible_line(row), rect(n), nodes)?;
            let line = &mut nodes[from..];
            for i in 1..line.len() {
                let (left, right) = line.split_at_mut(i);
                left[i - 1].1.set_next_on_line(right[0].0);
                right[0].1.set_previous_on_line(left[i - 1].0);
            }
        }
        node.set_children(editor.runs.iter().map(|run| run.id).collect::<Vec<_>>());
        let position = ui.source_position().ok_or(Error::Hidden)?;
        if let (Some(anchor), Some(focus)) = (
            editor.position(position.anchor),
            editor.position(position.cursor),
        ) {
            let range = TextSelection { anchor, focus };
            if editor.selection(range).is_ok() {
                node.set_text_selection(range);
            }
        }
        if ui.composition().is_none() {
            node.add_action(Action::ScrollUp);
            node.add_action(Action::ScrollDown);
            if ui.frame().source_focused() && editor.runs.iter().any(|r| !r.stops.is_empty()) {
                node.add_action(Action::SetTextSelection);
            }
        }
        nodes.push((id, node));
        Ok(editor)
    }

    fn line(
        &mut self,
        row: SourceRow<'_>,
        line: Option<AccessibleLine<'_>>,
        rect: Option<Rect>,
        nodes: &mut Vec<(NodeId, Node)>,
    ) -> Result<(), Error> {
        // AccessKit accepts LF and CRLF. A lone CR has the same byte width as LF.
        let ending = match row.next - row.end {
            0 => "",
            1 => "\n",
            _ => "\r\n",
        };
        let Some(line) =
            line.filter(|l| l.clusters.iter().all(|c| c.bytes.len() <= u8::MAX.into()))
        else {
            let mut node = Node::new(Role::TextRun);
            let value = format!("Line unavailable{ending}");
            let mut lengths = vec![1u8; "Line unavailable".len()];
            if !ending.is_empty() {
                lengths.push(ending.len() as u8);
            }
            node.set_value(value);
            node.set_character_lengths(lengths);
            node.set_word_starts([0u8, 5]);
            if let Some(rect) = rect {
                node.set_bounds(rect);
            }
            return self.push(row.start, Vec::new(), node, nodes);
        };

        let mut first = 0;
        loop {
            // A run has a single text direction. Keep logical order across runs.
            let rest = &line.clusters[first..];
            let rtl = rest.first().is_some_and(|c| c.rtl);
            let count = rest
                .iter()
                .take(RUN_CHARACTERS)
                .take_while(|c| c.rtl == rtl)
                .count();
            let slice = &rest[..count];
            let last = count == rest.len();
            let suffix = if last { ending } else { "" };
            let start = slice.first().map_or(0, |c| c.bytes.start);
            let end = slice.last().map_or(0, |c| c.bytes.end);
            let mut node = Node::new(Role::TextRun);
            node.set_value(format!("{}{suffix}", &line.value[start..end]));
            let mut stops = Vec::with_capacity(count + 1);
            let mut lengths = Vec::with_capacity(count + 1);
            let mut words = Vec::new();
            for (i, c) in slice.iter().enumerate() {
                stops.push(row.start + c.bytes.start);
                lengths.push(c.bytes.len() as u8);
                if line.words.binary_search(&c.bytes.start).is_ok() {
                    words.push(i as u8);
                }
            }
            if last {
                // A hard break has a stop before it. Its far side belongs to
                // the next row, even for an empty final line.
                stops.push(row.end);
                if !ending.is_empty() {
                    lengths.push(ending.len() as u8);
                }
            }
            node.set_character_lengths(lengths);
            node.set_word_starts(words);
            geometry(&mut node, rect, line.scroll, slice, !suffix.is_empty());
            self.push(row.start + start, stops, node, nodes)?;
            if last {
                return Ok(());
            }
            first += count;
        }
    }

    fn push(
        &mut self,
        at: usize,
        stops: Vec<usize>,
        node: Node,
        nodes: &mut Vec<(NodeId, Node)>,
    ) -> Result<(), Error> {
        if self.runs.len() >= MAX_RUNS {
            return Err(Error::SourceLimit);
        }
        let suffix = u32::try_from(at + 1).map_err(|_| Error::SourceLimit)?;
        let id = NodeId(self.id.0 | u64::from(suffix));
        self.runs.push(Run { id, stops });
        nodes.push((id, node));
        Ok(())
    }

    fn position(&self, byte: usize) -> Option<TextPosition> {
        self.runs.iter().find_map(|run| {
            let character_index = run.stops.binary_search(&byte).ok()?;
            Some(TextPosition {
                node: run.id,
                character_index,
            })
        })
    }

    pub fn selection(&self, range: TextSelection) -> Result<(usize, usize), Error> {
        let resolve = |p: TextPosition| {
            let index = self.runs.iter().position(|run| run.id == p.node)?;
            Some((index, *self.runs[index].stops.get(p.character_index)?))
        };
        let (a, anchor) = resolve(range.anchor).ok_or(Error::InvalidSelection)?;
        let (b, cursor) = resolve(range.focus).ok_or(Error::InvalidSelection)?;
        if self.runs[a.min(b)..=a.max(b)]
            .iter()
            .any(|r| r.stops.is_empty())
        {
            return Err(Error::InvalidSelection);
        }
        Ok((anchor, cursor))
    }
}

fn geometry(node: &mut Node, rect: Option<Rect>, scroll: f32, slice: &[Cluster], newline: bool) {
    let rtl = slice.first().is_some_and(|c| c.rtl);
    node.set_text_direction(if rtl {
        TextDirection::RightToLeft
    } else {
        TextDirection::LeftToRight
    });
    // Margin rows are readable, but have no on-screen rectangle.
    let Some(mut rect) = rect else { return };
    let left = slice
        .iter()
        .map(|c| c.left)
        .reduce(f32::min)
        .unwrap_or_default();
    let right = slice
        .iter()
        .map(|c| c.right)
        .reduce(f32::max)
        .unwrap_or_default();
    rect.x0 += f64::from(left - scroll);
    rect.x1 = rect.x0 + f64::from(right - left);
    node.set_bounds(rect);
    let mut positions = Vec::new();
    let mut widths = Vec::new();
    for c in slice {
        positions.push(if rtl { right - c.right } else { c.left - left });
        widths.push(c.right - c.left);
    }
    if newline {
        positions.push(right - left);
        widths.push(0.);
    }
    node.set_character_positions(positions);
    node.set_character_widths(widths);
}
