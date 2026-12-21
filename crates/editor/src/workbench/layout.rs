//! One bounded page per pane. Only visible rows generate paint or hit targets.
use super::{Font, Frame, Item, Pane, PaneLayout, Rect, Target, Workbench};
use crate::compose::Condition;
use std::ops::Range;

const INK: u32 = 0x182e33;
const LIGHT: u32 = 0xf8f9f6;
const MUTED: u32 = 0x4e6468;
const LINE: u32 = 0xcbd5d2;
const TEAL: u32 = 0x09675f;
const FOCUS: u32 = 0xc3491f;
const WIRE: u32 = 0x72938f;

const WIDE: u32 = 840;

pub(super) fn panes(w: u32, h: u32) -> [PaneLayout; 2] {
    let split = (w / 4).clamp(182, 292);
    let services = Rect::new(0, 56, split, h - 92);
    let details = Rect::new(split + 1, 56, w - split - 1, h - 92);
    [
        PaneLayout::new(services, 110, 40, 6),
        if w >= WIDE {
            PaneLayout::new(details, 112, 76, 20)
        } else {
            PaneLayout::new(details, 190, 62, 12)
        },
    ]
}

fn counter(range: &Range<usize>, len: usize) -> String {
    if range.len() == len {
        return len.to_string();
    }
    format!("{}–{} / {len}", range.start + 1, range.end)
}

fn heading(f: &mut Frame, x: u32, width: u32, title: &str, count: String) {
    let w = count.chars().count() as u32 * 8 + 16;
    let compact = w + 80 > width;
    let left = if compact { x } else { x + width - w };
    if !compact {
        f.label(
            Rect::new(x, 74, width - w - 4, 22),
            Font::Caption,
            MUTED,
            title,
        );
    }
    f.fill(Rect::new(left, 74, w, 22), 7, 0xdce8e4);
    f.label(
        Rect::new(left + 8, 74, w - 12, 22),
        Font::Caption,
        MUTED,
        count,
    );
}

fn chrome(f: &mut Frame, split: u32) {
    let (w, h) = f.size();
    f.fill(Rect::new(0, 0, w, h), 0, 0xeff3f0);
    f.fill(Rect::new(0, 0, w, 56), 0, INK);
    // Three staggered bars form the workbench mark.
    for (i, len) in [22, 15, 9].into_iter().enumerate() {
        f.fill(Rect::new(20 + i as u32 * 7, 17, 5, len), 2, 0xffac7e);
    }
    f.label(Rect::new(54, 10, 100, 36), Font::Heading, LIGHT, "Rustide");
    f.fill(Rect::new(154, 16, 1, 24), 0, 0x466065);
    f.label(
        Rect::new(176, 10, 190, 36),
        Font::Body,
        LIGHT,
        "Compose explorer",
    );
    f.label(
        Rect::new(w - 102, 12, 90, 32),
        Font::Caption,
        0x9bdbbf,
        "OFFLINE",
    );
    f.fill(Rect::new(0, 56, split, h - 92), 0, LIGHT);
    f.fill(Rect::new(split, 56, 1, h - 92), 0, LINE);
    f.fill(Rect::new(0, h - 36, w, 36), 0, 0xe0e9e5);
}

fn footer(f: &mut Frame) {
    let (w, h) = f.size();
    if f.focus.is_none() {
        f.label(
            Rect::new(18, h - 33, w - 36, 30),
            Font::Caption,
            MUTED,
            "Input paused",
        );
        return;
    }
    let mut x = 16;
    let enter = if f.focus().is_some() {
        "Open source"
    } else {
        "Show focus"
    };
    for (key, action, cap, label) in [
        ("Tab", "Switch pane", 35, 76),
        ("↑ ↓", "Move", 33, 37),
        ("Enter", enter, 44, 76),
        ("PgUp / PgDn", "Page", 84, 34),
        ("Esc", "Services", 34, 56),
        ("Home / End", "First / last", 82, 64),
    ] {
        if x + cap + label + 14 > w {
            break;
        }
        f.fill(Rect::new(x, h - 29, cap, 22), 5, LIGHT);
        f.label(
            Rect::new(x + 7, h - 29, cap - 8, 22),
            Font::Caption,
            INK,
            key,
        );
        f.label(
            Rect::new(x + cap + 7, h - 29, label, 22),
            Font::Caption,
            MUTED,
            action,
        );
        x += cap + label + 25;
    }
}

fn control(f: &mut Frame, item: Item, fill: u32, stroke: u32) {
    let b = item.bounds;
    let focused = f.focus == Some(item.target);
    f.fill(b, 10, if focused { FOCUS } else { stroke });
    f.fill(b.inset(if focused { 2 } else { 1 }), 9, fill);
    f.items.push(item);
}

fn card(f: &mut Frame, item: Item, title: &str, caption: &str, accent: u32) {
    let b = item.bounds;
    let root = item.target == Target::Declaration;
    let (fill, stroke, fg, sub) = if root {
        (INK, INK, LIGHT, 0xa9dcd0)
    } else {
        (0xffffff, LINE, INK, MUTED)
    };
    control(f, item, fill, stroke);
    f.fill(Rect::new(b.x + 13, b.y + 14, 4, b.height - 28), 2, accent);
    let mid = b.y + b.height / 2;
    f.label(
        Rect::new(b.x + 28, mid - 24, b.width - 40, 26),
        Font::Code,
        fg,
        title,
    );
    f.label(
        Rect::new(b.x + 28, mid + 2, b.width - 40, 22),
        Font::Caption,
        sub,
        caption,
    );
}

pub(super) fn draw(ui: &mut Workbench<'_>) {
    let f = &mut ui.frame;
    let (w, _) = f.size();
    let list = *f.pane(Pane::Services);
    let details = *f.pane(Pane::Dependencies);
    let split = list.bounds().width;
    let wide = w >= WIDE;
    let facts = ui.facts;
    let services = facts.services();
    let current = &services[ui.selected];
    let rows = list.visible();
    let links = details.visible();
    let height = details.row_height();
    chrome(f, split);
    for pane in [Pane::Services, Pane::Dependencies] {
        if let Some(thumb) = f.pane(pane).thumb() {
            f.fill(
                thumb,
                2,
                if f.keyboard_pane() == Some(pane) {
                    TEAL
                } else {
                    WIRE
                },
            );
        }
    }
    heading(
        f,
        16,
        split - 32,
        "SERVICES",
        counter(&rows, services.len()),
    );
    heading(
        f,
        split + 22,
        w - split - 44,
        "DEPENDENCIES",
        counter(&links, ui.links.len()),
    );
    for (row, i) in rows.enumerate() {
        let b = Rect::new(10, list.row_y(row, false), split - 20, list.row_height());
        let name = services[i].name();
        let selected = i == ui.selected;
        let fill = if selected { 0xd9efe7 } else { LIGHT };
        control(
            f,
            Item {
                bounds: b,
                target: Target::Service(i),
                selected,
                name: name.into(),
            },
            fill,
            fill,
        );
        let color = if selected { TEAL } else { MUTED };
        f.fill(Rect::new(24, b.y + 15, 10, 10), 3, color);
        if !selected {
            f.fill(Rect::new(26, b.y + 17, 6, 6), 1, LIGHT)
        }
        f.label(
            Rect::new(46, b.y + 4, b.width - 44, 32),
            Font::Code,
            color,
            name,
        );
    }

    let canvas = w - split;
    let mid = split + canvas / 2;
    let center = details.center();
    let root = if wide {
        let cw = ((canvas - 136) / 2).min(254);
        Rect::new(mid - 48 - cw, center - 40, cw, 80)
    } else {
        Rect::new(split + 16, 110, canvas - 32, 60)
    };
    let count = links.len() as u32;
    if count > 0 {
        let first = details.row_y(0, wide);
        let last = details.row_y(count as usize - 1, wide);
        if wide {
            f.fill(Rect::new(mid - 48, center - 1, 49, 2), 0, WIRE);
            let stem = last - first;
            f.fill(
                Rect::new(mid - 1, first + height / 2 - 1, 2, stem + 2),
                0,
                WIRE,
            );
        } else {
            f.fill(
                Rect::new(
                    split + 32,
                    root.y + root.height,
                    2,
                    last + height / 2 - (root.y + root.height),
                ),
                0,
                WIRE,
            );
        }
    }
    let line = current.declaration().line();
    card(
        f,
        Item {
            bounds: root,
            target: Target::Declaration,
            selected: false,
            name: format!("Open {} declaration, line {line}", current.name()),
        },
        current.name(),
        &format!("Declaration  ·  Line {line}"),
        0x8ad4bc,
    );
    if count == 0 {
        let (x, y) = if wide {
            (mid + 16, center - 14)
        } else {
            (split + 20, root.y + root.height + 20)
        };
        f.label(
            Rect::new(x, y, w - x - 12, 28),
            Font::Body,
            MUTED,
            "No declared dependencies",
        );
    }

    for (row, n) in links.enumerate() {
        let i = ui.links[n];
        let link = &facts.dependencies()[i];
        let y = details.row_y(row, wide);
        let x = if wide { mid + 48 } else { split + 58 };
        let from = if wide { mid } else { split + 32 };
        let cy = y + height / 2;
        f.fill(Rect::new(from, cy - 1, x - from, 2), 0, WIRE);
        f.fill(Rect::new(x - 9, cy - 3, 6, 6), 3, TEAL);
        let b = Rect::new(x, y, if wide { root.width } else { w - x - 16 }, height);
        let (condition, accent) = match link.condition() {
            Condition::ServiceHealthy => ("After health check", TEAL),
            Condition::ServiceStarted => ("After startup", 0x556ea8),
            Condition::ServiceCompletedSuccessfully => ("After completion", 0x915896),
        };
        let detail = if facts.service(link.target()).is_none() {
            format!("Missing target · Line {}", link.target_source().line())
        } else if matches!(link.required(), Some((false, _))) {
            format!("Optional · {condition}")
        } else {
            format!("{condition} · Line {}", link.target_source().line())
        };
        let item = Item {
            bounds: b,
            target: Target::Dependency(i),
            selected: false,
            name: format!("Open {} reference, {detail}", link.target()),
        };
        card(f, item, link.target(), &detail, accent);
    }
    footer(f);
}
