//! One bounded page per pane. Only visible rows generate paint or hit targets.
use super::{Font, Frame, Item, Pane, PaneLayout, Rect, Target, Workbench};
use crate::compose::Condition;
use crate::workbench::theme::{GREEN, INK, PEACH, SELECTED, Swatch};
use std::ops::Range;

const LIGHT: Swatch = Swatch(0xf8f9f6, 0xffffff);
const MUTED: Swatch = Swatch(0x4e6468, 0x000000);
const LINE: Swatch = Swatch(0xcbd5d2, 0x364257);
const FOCUS: Swatch = Swatch(0xc3491f, 0x790e00);
const WIRE: Swatch = Swatch(0x72938f, 0x364257);

const WIDE_CANVAS: u32 = 630;

pub(super) fn panes(w: u32, h: u32, split: u32) -> [PaneLayout; 2] {
    let services = Rect::new(0, 56, split, h - 92);
    let details = Rect::new(split + 1, 56, w - split - 1, h - 92);
    [
        PaneLayout::new(services, 110, 40, 6),
        if w - split >= WIDE_CANVAS {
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
    f.fill(Rect::new(left, 74, w, 22), 7, Swatch(0xdce8e4, 0xe5ecf8));
    f.label(
        Rect::new(left + 8, 74, w - 12, 22),
        Font::Caption,
        MUTED,
        count,
    );
}

fn chrome(f: &mut Frame, split: u32, dragging: bool, tabs: &super::tabs::Tabs) {
    let (w, h) = f.size();
    f.fill(Rect::new(0, 0, w, h), 0, Swatch(0xeff3f0, 0xf1f4fa));
    f.fill(Rect::new(0, 0, w, 56), 0, INK);
    if !tabs.header(f) {
        // Three staggered bars form the workbench mark.
        for (i, len) in [22, 15, 9].into_iter().enumerate() {
            f.fill(Rect::new(20 + i as u32 * 7, 17, 5, len), 2, PEACH);
        }
        f.label(Rect::new(54, 10, 100, 36), Font::Heading, LIGHT, "Rustide");
        f.fill(Rect::new(154, 16, 1, 24), 0, Swatch(0x466065, 0x000000));
        f.label(
            Rect::new(176, 10, 190, 36),
            Font::Body,
            LIGHT,
            "Compose explorer",
        );
        f.label(
            Rect::new(w - 102, 12, 90, 32),
            Font::Caption,
            Swatch(0x9bdbbf, 0xffffff),
            "OFFLINE",
        );
    }
    f.fill(Rect::new(0, 56, split, h - 92), 0, LIGHT);
    let b = f.divider().bounds;
    let center = b.y + b.height / 2;
    if dragging {
        f.fill(Rect::new(split - 1, b.y, 3, b.height), 0, FOCUS);
    } else {
        f.fill(Rect::new(split, b.y, 1, b.height), 0, LINE);
    }
    f.fill(
        Rect::new(b.x, center - 21, b.width, 42),
        4,
        if dragging { FOCUS } else { WIRE },
    );
    for y in [center - 6, center, center + 6] {
        f.fill(Rect::new(split - 2, y, 5, 2), 1, LIGHT);
    }
    f.fill(Rect::new(0, h - 36, w, 36), 0, Swatch(0xe0e9e5, 0xe5ecf8));
}

fn footer(f: &mut Frame, dragging: bool) {
    let (w, h) = f.size();
    if dragging {
        let split = f.divider().position;
        f.fill(Rect::new(0, h - 36, w, 36), 0, INK);
        f.label(
            Rect::new(16, h - 33, 160, 30),
            Font::Body,
            LIGHT,
            format!("Services   {split} px"),
        );
        f.label(
            Rect::new(180, h - 33, 200, 30),
            Font::Body,
            LIGHT,
            format!("Dependencies   {} px", w - split - 1),
        );
        if w >= 650 {
            f.label(
                Rect::new(w - 256, h - 33, 136, 30),
                Font::Caption,
                Swatch(0xa9dcd0, 0xffffff),
                "Release to set width",
            );
        }
        f.fill(Rect::new(w - 105, h - 29, 34, 22), 5, LIGHT);
        f.label(Rect::new(w - 98, h - 29, 26, 22), Font::Caption, INK, "Esc");
        f.label(
            Rect::new(w - 62, h - 29, 56, 22),
            Font::Caption,
            LIGHT,
            "Cancel",
        );
        return;
    }
    if f.focus.is_none() {
        f.label(
            Rect::new(18, h - 33, w - 36, 30),
            Font::Caption,
            MUTED,
            "Input paused",
        );
        return;
    }
    f.launcher();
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
        ("Shift + ← →", "Resize", 84, 45),
        ("PgUp / PgDn", "Page", 84, 34),
        ("Esc", "Services", 34, 56),
        ("Home / End", "First / last", 82, 64),
        ("Shift + Home", "Reset width", 94, 72),
    ] {
        if x + cap + label + 14 > w - 141 {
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

fn control(f: &mut Frame, item: Item, fill: Swatch, stroke: Swatch) {
    let b = item.bounds;
    if f.focus == Some(item.target) || f.high_contrast() {
        f.fill(b, 0, fill);
    } else {
        f.fill(b, 10, stroke);
        f.fill(b.inset(1), 9, fill);
    }
    f.items.push(item);
}

fn card(f: &mut Frame, item: Item, title: &str, caption: &str, accent: Swatch) {
    let b = item.bounds;
    let root = item.target == Target::Declaration;
    let (fill, stroke, fg, sub) = if root {
        (INK, INK, LIGHT, Swatch(0xa9dcd0, 0xffffff))
    } else {
        (Swatch(0xffffff, 0xffffff), LINE, INK, MUTED)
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
    let dragging = ui.is_dragging();
    let f = &mut ui.frame;
    // A slow save must not replace the document with a blank waiting page.
    // No old approval targets remain actionable during the transaction.
    if let Some(source) = &ui.source
        && (source.saving() || source.searching())
    {
        source.draw(f, &ui.tabs);
        f.items.clear();
        return;
    }
    if ui.tabs.foreground(f) {
        return;
    }
    if let Some(source) = &ui.source {
        source.draw(f, &ui.tabs);
        return;
    }
    let Some(facts) = ui.facts else {
        ui.tabs.empty_body(f);
        return;
    };
    let (w, _) = f.size();
    let list = *f.pane(Pane::Services);
    let details = *f.pane(Pane::Dependencies);
    let split = list.bounds().width;
    let wide = w - split >= WIDE_CANVAS;
    let services = facts.services();
    let current = &services[ui.selected];
    let rows = list.visible();
    let links = details.visible();
    let height = details.row_height();
    chrome(f, split, dragging, &ui.tabs);
    for pane in [Pane::Services, Pane::Dependencies] {
        if let Some(thumb) = f.pane(pane).thumb() {
            f.fill(
                thumb,
                2,
                if f.keyboard_pane() == Some(pane) {
                    GREEN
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
        let fill = if selected { SELECTED } else { LIGHT };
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
        let color = if selected { GREEN } else { MUTED };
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
        Swatch(0x8ad4bc, 0x7affff),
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
        f.fill(Rect::new(x - 9, cy - 3, 6, 6), 3, GREEN);
        let b = Rect::new(x, y, if wide { root.width } else { w - x - 16 }, height);
        let (condition, accent) = match link.condition() {
            Condition::ServiceHealthy => ("After health check", GREEN),
            Condition::ServiceStarted => ("After startup", Swatch(0x556ea8, 0x001c52)),
            Condition::ServiceCompletedSuccessfully => {
                ("After completion", Swatch(0x915896, 0x67005a))
            }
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
    footer(f, dragging);
}
