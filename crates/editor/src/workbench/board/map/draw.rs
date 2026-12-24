use super::{Board, Control, NodeId, Plan, View, pane};
use crate::workbench::{
    Font, Frame, Item, Rect,
    board::draw::{TRACK, button},
    frame::display_char,
    tabs::shorten,
    theme::{CHROME_BUTTON, GREEN, INK, MUTED, ON_DARK, PAPER, PEACH, SELECTED, Swatch},
};
use std::collections::BTreeMap;

const SURFACE: Swatch = Swatch(0xe8efed, 0xe7edf8);
const LINE: Swatch = Swatch(0x728983, 0x202020);
const ACCENT: Swatch = Swatch(0x994310, 0x760000);
const ROW: u32 = 30;

fn text(s: &str, units: u32) -> String {
    shorten(
        &s.chars().map(display_char).collect::<String>(),
        (units / 9).max(2) as usize,
    )
}

impl Board {
    pub(in crate::workbench::board) fn draw_map(&mut self, f: &mut Frame, active: bool) {
        use Control::*;
        let Some(m) = &mut self.map else { return };
        let (w, h) = f.size();
        let p = &self.plan;
        let area = pane((w, h));
        if m.size != (w, h) {
            m.size = (w, h);
            m.reveal(p, (w, h));
        }
        let outline = m.outline();
        let Ok(rows) = outline.rows(p) else { return };
        let selected = rows.iter().position(|r| r.selected);
        let row = selected.map(|i| &rows[i]);
        let id = row.map(|r| r.node);
        let node = id.and_then(|id| p.node(id).ok());
        let source = outline.link_source(p).ok().flatten();
        let status = if self.failed {
            "Save failed"
        } else if self.dirty {
            "Unsaved"
        } else if p.generation() == 0 {
            "Sample"
        } else {
            "Saved"
        };
        f.label(Rect::new(14, 0, 110, 60), Font::Heading, PAPER, "Mind map");
        f.label(
            Rect::new(124, 0, 82, 60),
            Font::Caption,
            if self.dirty { PEACH } else { ON_DARK },
            status,
        );
        if w >= 760 {
            f.label(
                Rect::new(215, 0, w - 510, 60),
                Font::Caption,
                ON_DARK,
                format!(
                    "{} node{}    /    {} link{}",
                    p.nodes().len(),
                    if p.nodes().len() == 1 { "" } else { "s" },
                    p.map_links().len(),
                    if p.map_links().len() == 1 { "" } else { "s" }
                ),
            );
        }
        if !self.failed {
            if !p.nodes().any(|n| n.task == Some(self.selected)) && source.is_none() {
                button(
                    f,
                    Rect::new(w - 270, 13, 100, 34),
                    Place,
                    &format!("Place #{}", self.selected.number()),
                    CHROME_BUTTON,
                );
            }
            if self.dirty || p.generation() == 0 {
                button(f, Rect::new(w - 162, 13, 67, 34), Save, "Save", GREEN);
            }
            if source.is_none() {
                button(f, Rect::new(10, 67, 96, 34), New, "New note", GREEN);
            }
            if node.is_some() && row.is_some_and(|r| r.via.is_none()) {
                button(
                    f,
                    Rect::new(114, 67, 86, 34),
                    Link,
                    if source.is_some() { "Connect" } else { "Link" },
                    CHROME_BUTTON,
                );
                if source.is_none() && node.as_ref().is_some_and(|n| n.task.is_none()) {
                    button(
                        f,
                        Rect::new(208, 67, 103, 34),
                        Convert,
                        "Make task",
                        CHROME_BUTTON,
                    );
                }
            }
        }
        button(
            f,
            Rect::new(w - 87, 13, 76, 34),
            Map,
            "Board",
            CHROME_BUTTON,
        );
        if w >= 630 {
            f.label(
                Rect::new(w - 228, 60, 60, 48),
                Font::Body,
                INK,
                format!("{}%", m.camera.percent),
            );
        }
        button(
            f,
            Rect::new(w - 161, 67, 36, 34),
            ZoomOut,
            "−",
            CHROME_BUTTON,
        );
        button(
            f,
            Rect::new(w - 119, 67, 36, 34),
            ZoomIn,
            "+",
            CHROME_BUTTON,
        );
        button(
            f,
            Rect::new(w - 77, 67, 68, 34),
            Center,
            "Focus",
            CHROME_BUTTON,
        );

        f.fill(area, 0, SURFACE);
        f.fill(Rect::new(0, 108, area.x, 1), 0, LINE);
        f.label(
            Rect::new(14, 108, area.x - 18, ROW),
            Font::Caption,
            MUTED,
            format!(
                "OUTLINE    {} / {}",
                selected.map_or(0, |i| i + 1),
                rows.len()
            ),
        );
        let visible = (area.height / ROW - 1) as usize;
        let index = selected.unwrap_or(0);
        m.first = m
            .first
            .min(rows.len().saturating_sub(visible))
            .min(index)
            .max((index + 1).saturating_sub(visible));
        for (i, r) in rows.iter().enumerate().skip(m.first).take(visible) {
            let Ok(n) = p.node(r.node) else { continue };
            let b = Rect::new(
                6,
                108 + ROW * (1 + (i - m.first) as u32),
                area.x - 12,
                ROW - 2,
            );
            let (label, offset) = if let Some(l) = r.via {
                let arrow = if r.node == l.to() { "→" } else { "←" };
                (format!("{arrow} {} · {}", l.label(), n.title), 16)
            } else {
                let marker = if r.expanded {
                    "−"
                } else if p
                    .map_links()
                    .iter()
                    .any(|l| l.from() == r.node || l.to() == r.node)
                {
                    "+"
                } else {
                    "·"
                };
                let kind = n
                    .task
                    .map(|t| format!("#{} ", t.number()))
                    .unwrap_or_default();
                (format!("{marker}  {kind}{}", n.title), 0)
            };
            if r.selected {
                f.fill(b, 4, SELECTED);
            }
            let width = b.width - offset - 12;
            f.label(
                Rect::new(b.x + 6 + offset, b.y, width, b.height),
                Font::Body,
                if r.via.is_some() { GREEN } else { INK },
                text(&label, width),
            );
            f.items.push(Item {
                bounds: b,
                target: Row(i).target(),
                name: label.chars().map(display_char).collect(),
                selected: r.selected,
            });
        }
        let focus = selected
            .map(Row)
            .unwrap_or(if self.failed { Map } else { New });
        f.focus = active.then_some(focus.target());
        m.scene(f, p, area, row, source);
        f.fill(Rect::new(0, h - 56, w, 56), 0, INK);
        let detail = if self.failed {
            "Save refused. Inspect this copy before discarding.".to_owned()
        } else if !m.message.is_empty() {
            m.message.to_owned()
        } else if let Some(n) = source.and_then(|s| p.node(s).ok()) {
            format!(
                "From {}   /   Select destination, then Ctrl+L   ·   Esc cancels",
                text(n.title, 140)
            )
        } else if let Some(l) = row.and_then(|r| r.via) {
            let name = |id| p.node(id).map_or("", |n| n.title);
            format!(
                "{}   →   {}   →   {}",
                text(name(l.from()), 120),
                text(l.label(), 240),
                text(name(l.to()), 120)
            )
        } else if let Some(n) = node {
            let title = text(n.title, 180);
            if n.body.is_empty() || n.body == n.title {
                title
            } else {
                format!("{title}   /   {}", text(n.body, w - 220))
            }
        } else {
            "Ctrl+N   Add a note     ·     Ctrl+P   Place the selected card".to_owned()
        };
        f.label(Rect::new(14, h - 54, w - 28, 26), Font::Body, PAPER, detail);
        f.label(Rect::new(14,h-28,w-28,25),Font::Caption,ON_DARK,if w>=890 {
            "Arrows   Outline     Enter   Expand / follow     Shift+arrows   Move     Ctrl+arrows   Pan     Ctrl+L   Link     Ctrl+T   Make task     Esc   Board"
        }else{"Arrows   Outline     Enter   Expand / follow     Esc   Board"});
    }

    pub(in crate::workbench::board) fn draw_convert(&self, f: &mut Frame, id: NodeId) {
        let Ok(n) = self.plan.node(id) else { return };
        let (w, h) = f.size();
        let width = (w - 40).min(680);
        let x = (w - width) / 2;
        f.label(
            Rect::new(x, 0, width, 60),
            Font::Heading,
            PAPER,
            "Create a task?",
        );
        f.label(
            Rect::new(x, 75, width, 38),
            Font::Heading,
            INK,
            text(n.title, width),
        );
        f.label(
            Rect::new(x, 115, width, 38),
            Font::Body,
            MUTED,
            if n.body.is_empty() {
                "The card goal will use the note title.".to_owned()
            } else {
                format!("Goal    {}", text(n.body, width - 60))
            },
        );
        f.label(
            Rect::new(x, 158, width, 36),
            Font::Body,
            INK,
            "This note will become one Backlog card.",
        );
        f.label(
            Rect::new(x, 194, width, 32),
            Font::Caption,
            MUTED,
            "Its position and links stay on the map. Save the plan to keep it.",
        );
        button(
            f,
            Rect::new(x, h - 70, 100, 36),
            Control::Back,
            "Cancel",
            CHROME_BUTTON,
        );
        button(
            f,
            Rect::new(x + width - 134, h - 70, 134, 36),
            Control::Confirm,
            "Create task",
            GREEN,
        );
    }
}

impl View {
    fn scene(
        &self,
        f: &mut Frame,
        p: &Plan,
        area: Rect,
        row: Option<&crate::planning::OutlineRow<'_>>,
        source: Option<NodeId>,
    ) {
        let selected = row.map(|r| r.node);
        let highlight = |l: &crate::planning::MapLink| match row.and_then(|r| r.via) {
            Some(active) => active == l,
            None => selected == Some(l.from()) || selected == Some(l.to()),
        };
        f.items.push(Item {
            bounds: area,
            target: Control::Canvas.target(),
            name: "Pan map".into(),
            selected: false,
        });
        if p.nodes().len() == 0 {
            f.label(
                Rect::new(
                    area.x + 20,
                    area.y + area.height / 2 - 32,
                    area.width - 40,
                    32,
                ),
                Font::Heading,
                INK,
                "Start with a note",
            );
            f.label(
                Rect::new(area.x + 20, area.y + area.height / 2, area.width - 40, 32),
                Font::Body,
                MUTED,
                "Or place a card from the board.",
            );
            return;
        }
        let mut camera = self.camera;
        if let Some(g) = &self.gesture
            && g.node.is_none()
        {
            camera.center = g.preview;
        }
        // The selected node wins collisions. Hidden labels have no hit region.
        let mut visible = BTreeMap::new();
        for n in p
            .nodes()
            .filter(|n| Some(n.id) == selected)
            .chain(p.nodes().filter(|n| Some(n.id) != selected))
        {
            let position = match &self.gesture {
                Some(g) if g.node.as_ref().is_some_and(|(id, _)| *id == n.id) => g.preview,
                _ => n.position,
            };
            if let Some(b) = camera.bounds(area, position)
                && !visible.values().any(|&r| intersects(b, r))
            {
                visible.insert(n.id, b);
            }
        }
        for highlighted in [false, true] {
            for l in p.map_links() {
                if highlight(l) == highlighted
                    && let (Some(&a), Some(&b)) = (visible.get(&l.from()), visible.get(&l.to()))
                {
                    connector(f, a, b, if highlighted { ACCENT } else { LINE });
                }
            }
        }
        // Labels are optional on dense routes. The outline always retains
        // every connection, including parallel edges and offscreen targets.
        let mut labels = Vec::new();
        for link in p.map_links().iter().filter(|l| highlight(l)) {
            if labels.len() == 4 {
                break;
            }
            let (Some(a), Some(b)) = (visible.get(&link.from()), visible.get(&link.to())) else {
                continue;
            };
            let label = text(link.label(), 126);
            let width = 16 + label.chars().count() as u32 * 8;
            let mid = (a.x + b.x + a.width) / 2;
            let r = Rect::new(mid - width / 2, (a.y + b.y + a.height) / 2 - 12, width, 24);
            if r.x < area.x
                || r.x + width > area.x + area.width
                || visible.values().chain(&labels).any(|&n| intersects(n, r))
            {
                continue;
            }
            f.fill(r, 4, ACCENT);
            f.label(
                Rect::new(r.x + 8, r.y, width - 10, 24),
                Font::Caption,
                PAPER,
                label,
            );
            labels.push(r);
        }
        for (id, b) in visible {
            let Ok(n) = p.node(id) else { continue };
            let active = Some(id) == selected;
            let (kind, color) = if let Some(task) = n.task.and_then(|t| p.task(t).ok()) {
                let (stage, color) = TRACK[task.stage() as usize];
                (format!("#{}   {stage}", task.id().number()), color)
            } else {
                ("Note".into(), GREEN)
            };
            f.fill(b, 6, if active { INK } else { LINE });
            f.fill(
                b.inset(if active { 3 } else { 1 }),
                5,
                if active { SELECTED } else { PAPER },
            );
            let x = b.x + 10;
            let width = b.width - 20;
            let top = if b.height >= 54 { b.height / 2 - 1 } else { 0 };
            if top > 0 {
                let caption = if source == Some(id) {
                    "Link source"
                } else {
                    &kind
                };
                f.label(
                    Rect::new(x, b.y + 3, width, top - 3),
                    Font::Caption,
                    color,
                    caption,
                );
            }
            f.label(
                Rect::new(x, b.y + top, width, b.height - top - 2),
                Font::Body,
                INK,
                text(n.title, width),
            );
            f.items.push(Item {
                bounds: b,
                target: Control::Node(id).target(),
                name: format!(
                    "{kind} {}",
                    n.title.chars().map(display_char).collect::<String>()
                ),
                selected: active,
            });
        }
    }
}

fn intersects(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
}

// Orthogonal segments terminate at the receiving box. All endpoints
// are inside the pane, including at the minimum zoom and client size.
fn connector(f: &mut Frame, a: Rect, b: Rect, color: Swatch) {
    let (x, y) = (a.x + a.width / 2, a.y + a.height / 2);
    let (u, v) = (b.x + b.width / 2, b.y + b.height / 2);
    let horizontal = x.abs_diff(u) >= a.width;
    let mut line = |x: u32, y: u32, u: u32, v: u32| {
        f.fill(
            Rect::new(x.min(u), y.min(v), x.abs_diff(u) + 2, y.abs_diff(v) + 2),
            0,
            color,
        )
    };
    if horizontal {
        let mid = (x + u) / 2;
        line(x, y, mid, y);
        line(mid, y, mid, v);
        line(mid, v, u, v);
        for i in 0..5 {
            let tip = if x < u {
                b.x - 2 - i
            } else {
                b.x + b.width + i
            };
            line(tip, v - i, tip, v + i);
        }
    } else {
        let mid = (y + v) / 2;
        line(x, y, x, mid);
        line(x, mid, u, mid);
        line(u, mid, u, v);
        for i in 0..5 {
            let tip = if y < v {
                b.y - 2 - i
            } else {
                b.y + b.height + i
            };
            line(u - i, tip, u + i, tip);
        }
    }
}
