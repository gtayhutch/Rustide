use super::super::draw::button;
use super::{C, Dependency, Frame, Mode, Scene, Screen, Service, SourcePart, display_char, pane};
use crate::workbench::{
    Font, Item, Rect,
    canvas::{connector, intersects},
    tabs::shorten,
    theme::{CHROME_BUTTON, GREEN, INK, MUTED, ON_DARK, PAPER, SELECTED, Swatch},
};

const WASH: Swatch = Swatch(0xe7eeeb, 0xe7edf8);
const WHITE: Swatch = Swatch(0xffffff, 0xffffff);
const WARN: Swatch = Swatch(0x983615, 0x770c00);
const GOLD: Swatch = Swatch(0xffbc88, 0xffed92);

fn text(s: &str, width: u32) -> String {
    shorten(
        &s.chars().map(display_char).collect::<String>(),
        (width / 9).max(3) as usize,
    )
}
fn item(f: &mut Frame, c: C, bounds: Rect, name: String, selected: bool) {
    f.items.push(Item {
        bounds,
        target: c.target(),
        name,
        selected,
    });
}

impl Screen {
    pub(in crate::workbench) fn draw(&self, f: &mut Frame, active: bool) {
        let (w, _) = f.size();
        f.label(Rect::new(16, 0, 113, 60), Font::Heading, PAPER, "Compose");
        let Some(d) = &self.scene else {
            let msg = if self.busy {
                "Checking configuration..."
            } else {
                button(
                    f,
                    Rect::new(w - 102, 13, 86, 34),
                    C::Editor,
                    "Editor",
                    CHROME_BUTTON,
                );
                "Diagram unavailable. Check the tab and private plan."
            };
            f.label(Rect::new(18, 84, w - 36, 40), Font::Body, INK, msg);
            return;
        };
        let status = if d.blocked.is_some() || d.view.is_stale() {
            "STALE"
        } else if !d.current() {
            "No analysis"
        } else if d.dirty {
            if w < 560 {
                "Unsaved plan"
            } else {
                "Unsaved notes / layout"
            }
        } else if d.unsaved_source {
            if w < 560 {
                "Unsaved tab"
            } else {
                "Found in unsaved tab"
            }
        } else {
            "Found in source"
        };
        f.label(
            Rect::new(132, 0, w - 342, 60),
            Font::Body,
            if d.current() && !d.dirty {
                ON_DARK
            } else {
                GOLD
            },
            status,
        );
        if !matches!(self.mode, Mode::Browse) {
            self.prompt(f, active);
            return;
        }
        button(
            f,
            Rect::new(w - 102, 13, 86, 34),
            C::Editor,
            "Editor",
            CHROME_BUTTON,
        );
        if d.dirty {
            if d.current() {
                button(f, Rect::new(w - 204, 13, 92, 34), C::Save, "Save", GREEN);
            }
        } else {
            button(
                f,
                Rect::new(w - 204, 13, 92, 34),
                C::Refresh,
                "Refresh",
                CHROME_BUTTON,
            );
        }
        let area = pane(f.size());
        self.toolbar(f, d);
        self.outline(f, d, area, active);
        self.graph(f, d, area);
        self.detail(f, d);
    }

    fn prompt(&self, f: &mut Frame, active: bool) {
        let (w, _) = f.size();
        let (heading, action, label) = if let Mode::Note(note) = &self.mode {
            f.fill(Rect::new(16, 123, w - 32, 46), 6, WASH);
            f.label(
                Rect::new(26, 123, w - 52, 46),
                Font::Body,
                INK,
                format!("{}|", text(note, w - 70)),
            );
            f.label(
                Rect::new(16, 173, w - 32, 32),
                Font::Caption,
                MUTED,
                self.message
                    .unwrap_or("Private annotation · 128 bytes · Empty clears the note"),
            );
            ("Your service note", C::Create, "Apply")
        } else {
            (
                "Discard unsaved notes and positions?",
                C::Discard,
                "Discard",
            )
        };
        f.label(Rect::new(16, 76, w - 32, 38), Font::Heading, INK, heading);
        button(f, Rect::new(16, 218, 102, 36), C::Back, "Cancel", INK);
        button(
            f,
            Rect::new(132, 218, 112, 36),
            action,
            label,
            if action == C::Discard { WARN } else { GREEN },
        );
        let focus = if matches!(self.mode, Mode::Note(_)) != self.confirm {
            action
        } else {
            C::Back
        };
        f.focus = active.then_some(focus.target());
    }

    fn toolbar(&self, f: &mut Frame, d: &Scene) {
        let (w, _) = f.size();
        if let Some((part, name)) = d.parts().nth(self.part)
            && let Some(e) = d.view.evidence(part)
        {
            let width = (w - 309).min(255);
            let mut title = format!("{name} · Line {}", e.line());
            if width >= 250 {
                title.push_str(&format!(" · Byte {}", e.byte_column()));
            }
            button(f, Rect::new(12, 68, width, 32), C::Evidence, &title, INK);
            if !d.dirty {
                button(
                    f,
                    Rect::new(20 + width, 68, 122, 32),
                    C::ShowSource,
                    "Show source",
                    GREEN,
                );
            }
        } else {
            f.label(
                Rect::new(14, 64, w - 175, 40),
                Font::Body,
                WARN,
                "No current source evidence",
            );
        }
        if w >= 715 {
            f.label(
                Rect::new(416, 65, w - 573, 38),
                Font::Caption,
                MUTED,
                format!(
                    "Services  {}    Links  {}    Zoom  {}%",
                    d.view.nodes().len(),
                    d.view.edges().len(),
                    self.camera.percent
                ),
            );
        }
        button(f, Rect::new(w - 164, 68, 34, 32), C::ZoomOut, "−", INK);
        button(f, Rect::new(w - 124, 68, 34, 32), C::ZoomIn, "+", INK);
        button(f, Rect::new(w - 84, 68, 74, 32), C::Center, "Center", INK);
    }

    fn outline(&self, f: &mut Frame, d: &Scene, area: Rect, active: bool) {
        let rows = d.view.outline();
        let n = ((area.height - 34) / 32) as usize;
        let index = rows.iter().position(|r| r.selected).unwrap_or(0);
        let first = index
            .saturating_sub(n / 2)
            .min(rows.len().saturating_sub(n));
        let width = area.x - 24;
        f.label(
            Rect::new(12, area.y, width, 30),
            Font::Caption,
            MUTED,
            format!(
                "OUTLINE    {} / {}",
                usize::from(!rows.is_empty()) + index,
                rows.len()
            ),
        );
        for (i, row) in rows.iter().enumerate().skip(first).take(n) {
            let b = Rect::new(6, area.y + 32 + (i - first) as u32 * 32, area.x - 12, 31);
            let title = match row.item {
                Service(j) => {
                    let prefix = if row.expanded {
                        "−"
                    } else if row.expandable {
                        "+"
                    } else {
                        " "
                    };
                    format!("{prefix}  {}", d.view.nodes()[j].name)
                }
                Dependency(j) => {
                    let issue = if d.view.edges()[j].issue.is_some() {
                        " !"
                    } else {
                        ""
                    };
                    let target = d
                        .view
                        .analysis()
                        .map_or("", |a| a.dependencies()[j].target());
                    format!("    → {target}{issue}")
                }
            };
            if row.selected {
                f.fill(b, 4, SELECTED);
            }
            f.label(
                Rect::new(12, b.y, width, 31),
                Font::Body,
                INK,
                text(&title, width),
            );
            if d.current() {
                item(f, C::Row(i), b, row.label.clone(), row.selected);
                if row.selected {
                    f.focus = active.then_some(C::Row(i).target());
                }
            }
        }
    }

    fn graph(&self, f: &mut Frame, d: &Scene, area: Rect) {
        f.fill(area, 0, WASH);
        let mut camera = self.camera;
        if let Some(drag) = self.drag
            && drag.node.is_none()
        {
            camera.center = drag.preview;
        }
        item(f, C::Canvas, area, "Pan diagram".into(), false);
        let nodes = d.view.nodes();
        if nodes.is_empty() {
            f.label(
                Rect::new(area.x + 16, area.y + 12, area.width - 32, 36),
                Font::Body,
                INK,
                "No service graph available",
            );
            return;
        }
        let mut boxes = vec![None; nodes.len()];
        let focus = match d.view.selected() {
            Some(Service(i)) => Some(i),
            Some(Dependency(i)) => Some(d.view.edges()[i].from),
            None => None,
        };
        let priority = self.drag.and_then(|drag| drag.node).or(focus);
        for i in priority
            .into_iter()
            .chain((0..nodes.len()).filter(|i| Some(*i) != priority))
        {
            let p = self
                .drag
                .filter(|drag| drag.node == Some(i))
                .map_or(nodes[i].position, |drag| drag.preview);
            if let Some(b) = camera.bounds(area, p)
                && !boxes.iter().flatten().any(|other| intersects(b, *other))
            {
                boxes[i] = Some(b);
            }
        }
        // Paint the selected relationship last. Each stroke carries its own
        // evidence index. Coincident routes remain distinct in the outline.
        for highlight in [false, true] {
            for (i, e) in d.view.edges().iter().enumerate() {
                let selected = d.view.selected() == Some(Dependency(i));
                if selected != highlight {
                    continue;
                }
                let (Some(a), Some(b)) = (boxes[e.from], e.target.and_then(|j| boxes[j])) else {
                    continue;
                };
                if a == b {
                    continue;
                }
                let color = if selected {
                    INK
                } else if e.issue.is_some() {
                    WARN
                } else {
                    GREEN
                };
                let Some(path) = connector(f, a, b, color, &boxes) else {
                    continue;
                };
                if d.current() {
                    let hit = path.map(|r| Rect::new(r.x - 4, r.y - 4, r.width + 8, r.height + 8));
                    f.routes.push((hit, C::Pick(Dependency(i)).target()));
                }
            }
        }
        for (i, b) in boxes.into_iter().enumerate() {
            let Some(b) = b else { continue };
            let node = &nodes[i];
            let selected = d.view.selected() == Some(Service(i));
            f.fill(b, 7, if selected { GREEN } else { WHITE });
            let fg = if selected { PAPER } else { INK };
            let detailed = b.height >= 48 && b.width >= 134;
            let x = b.x + 10;
            let title = text(&node.name, b.width - 20);
            let h = if detailed { b.height - 23 } else { b.height };
            f.label(Rect::new(x, b.y, b.width - 20, h), Font::Body, fg, title);
            if detailed {
                let count = d.view.edges().iter().filter(|e| e.from == i).count();
                let suffix = if !node.note.is_empty() {
                    " · Note"
                } else if node.manual {
                    " · Moved"
                } else {
                    ""
                };
                f.label(
                    Rect::new(x, b.y + h - 3, b.width - 20, 22),
                    Font::Caption,
                    fg,
                    format!("Depends on {count}{suffix}"),
                );
            }
            if d.current() {
                item(f, C::Pick(Service(i)), b, node.name.clone(), selected);
            }
        }
    }

    fn detail(&self, f: &mut Frame, d: &Scene) {
        let (w, h) = f.size();
        let view = &d.view;
        f.fill(Rect::new(0, h - 98, w, 98), 0, WHITE);
        let row = view.outline().iter().find(|r| r.selected);
        let mut detail = String::new();
        let mut width = w - 28;
        let mut title = row.map_or_else(|| "Compose configuration".into(), |r| r.label.clone());
        match view.selected() {
            Some(Service(i)) => {
                let n = &view.nodes()[i];
                if d.current() {
                    button(f, Rect::new(w - 96, h - 87, 82, 34), C::New, "Note", GREEN);
                    width -= 96;
                    if n.manual {
                        button(
                            f,
                            Rect::new(w - 186, h - 87, 82, 34),
                            C::Reset,
                            "Reset",
                            INK,
                        );
                        width -= 90;
                    }
                }
                let placement = if n.manual {
                    "Your position"
                } else {
                    "Auto layout"
                };
                detail = format!("{placement}  ({}, {})", n.position.x, n.position.y);
                if !n.note.is_empty() {
                    detail.push_str("   ·   Your note  ");
                    detail.push_str(&n.note);
                }
            }
            Some(Dependency(i)) => {
                let e = &view.edges()[i];
                let from = &view.nodes()[e.from].name;
                title = format!("{from}    {}", title.replace("─▶", "→"));
                detail = if let Some(issue) = e.issue {
                    issue.to_string()
                } else if e.target == Some(e.from) {
                    "Self-dependency · Outline only".into()
                } else if view.evidence(SourcePart::Condition).is_some() {
                    "Explicit startup condition".into()
                } else {
                    "Default startup condition · No condition token".into()
                };
                if d.current()
                    && e.target.is_some_and(|i| i != e.from)
                    && !f
                        .routes
                        .iter()
                        .any(|(_, t)| *t == C::Pick(Dependency(i)).target())
                {
                    detail.push_str(" · Route hidden");
                }
            }
            None => {}
        }
        if !d.current() {
            title = d
                .blocked
                .map(str::to_owned)
                .or_else(|| view.error().map(ToString::to_string))
                .unwrap_or_else(|| "Refresh required".into());
            detail = if let Some(a) = view.analysis() {
                format!(
                    "STALE · revision {} · Source actions disabled",
                    a.source().revision()
                )
            } else {
                "No previous result · Check the editor".into()
            };
        }
        f.label(
            Rect::new(14, h - 94, width, 31),
            Font::Body,
            if d.current() { INK } else { WARN },
            text(&title, width),
        );
        f.label(
            Rect::new(14, h - 62, width, 27),
            Font::Body,
            INK,
            text(&detail, width),
        );
        let help = if !d.current() && d.dirty {
            "Unsaved annotations retained · Esc to review discard"
        } else if !d.current() {
            "Esc  Editor    F5  Refresh"
        } else if d.dirty {
            "Ctrl+S  Save annotations    Esc  Leave"
        } else {
            "Arrows  Explore    Tab  Evidence    F12  Show source    Shift+arrows  Move    Ctrl+arrows  Pan    Esc  Editor"
        };
        f.label(
            Rect::new(14, h - 32, w - 28, 28),
            Font::Caption,
            MUTED,
            self.message.or(d.message).unwrap_or(help),
        );
    }
}
