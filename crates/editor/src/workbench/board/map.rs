//! Transient map state lives with the board's working copy. Each switch
//! of editing surface retires previous gestures and reacquires model focus.
mod draw;
use super::{Board, Control, Effect, Input, Key, Page, Plan, form::Draft};
use crate::planning::{MapPosition as Point, NodeDrag, NodeId, Outline, OutlineKey, TaskId};
use crate::workbench::{Rect, canvas::Camera};

pub(super) struct View {
    outline: Outline,
    camera: Camera,
    size: (u32, u32),
    gesture: Option<Gesture>,
    first: usize,
    message: &'static str,
}

struct Gesture {
    origin: (u32, u32),
    start: Point,
    preview: Point,
    node: Option<(NodeId, NodeDrag)>,
}

fn pane((w, h): (u32, u32)) -> Rect {
    let x = (w / 3).clamp(180, 300);
    Rect::new(x, 108, w - x, h - 164)
}

impl View {
    fn outline(&self) -> &Outline {
        match &self.gesture {
            Some(Gesture {
                node: Some((_, drag)),
                ..
            }) => drag.outline(),
            _ => &self.outline,
        }
    }

    // A focused connection highlights its other endpoint but grants no node action.
    fn selection(&self, p: &Plan) -> Option<(NodeId, bool)> {
        self.outline()
            .rows(p)
            .ok()?
            .into_iter()
            .find(|r| r.selected)
            .map(|r| (r.node, r.via.is_some()))
    }
    pub(super) fn selected(&self, p: &Plan) -> Option<NodeId> {
        self.selection(p).map(|s| s.0)
    }

    fn current(&self, p: &Plan) -> Option<NodeId> {
        self.selection(p).filter(|s| !s.1).map(|s| s.0)
    }

    fn task(&self, p: &Plan) -> Option<TaskId> {
        p.node(self.current(p)?).ok()?.task
    }

    fn refocus(&mut self, p: &mut Plan, id: Option<NodeId>) {
        self.gesture = None;
        self.outline = id
            .and_then(|id| p.focus_node(id).ok())
            .unwrap_or_else(|| p.outline());
        self.message = "";
    }

    pub(super) fn cancel(&mut self, p: &mut Plan) {
        // Cancelling a highlighted edge must not turn it into authority to
        // convert its remote endpoint. Return to the expanded parent.
        let id = self.current(p).or_else(|| {
            self.outline()
                .rows(p)
                .ok()?
                .into_iter()
                .find(|r| r.expanded)
                .map(|r| r.node)
        });
        self.refocus(p, id);
    }

    fn center(&mut self, p: &Plan) {
        if let Some(node) = self.selected(p).and_then(|id| p.node(id).ok()) {
            self.camera.center = node.position;
        }
    }

    pub(super) fn reveal(&mut self, p: &Plan, size: (u32, u32)) {
        if let Some(node) = self.selected(p).and_then(|id| p.node(id).ok())
            && self.camera.bounds(pane(size), node.position).is_none()
        {
            self.camera.center = node.position;
        }
    }

    fn free_position(p: &Plan) -> Point {
        let positions: std::collections::BTreeSet<_> =
            p.nodes().map(|n| (n.position.x, n.position.y)).collect();
        for i in 0..=positions.len() as i32 {
            let (x, y) = ((i % 3) * 240, (i / 3) * 104);
            if !positions.contains(&(x, y)) {
                return Point { x, y };
            }
        }
        Point::default()
    }

    pub(super) fn create(
        &mut self,
        p: &mut Plan,
        link: bool,
        title: &str,
        body: &str,
    ) -> Result<(), &'static str> {
        if link {
            self.outline.finish_link(p, title).map_err(
                |_| "Link refused. Check for duplicates, limits or cancelled selection.",
            )?;
        } else {
            let at = Self::free_position(p);
            self.outline
                .add_note(p, title, body, at)
                .map_err(|_| "Note refused. Check the title and map limits.")?;
        }
        self.message = "";
        Ok(())
    }

    fn navigate(&mut self, p: &Plan, key: OutlineKey, size: (u32, u32)) {
        if self.outline.key(p, key).is_ok() {
            self.reveal(p, size);
        }
    }
}

impl Board {
    pub(super) fn open_map(&mut self, id: Option<NodeId>, size: (u32, u32)) {
        self.cancel();
        let mut map = View {
            outline: self.plan.outline(),
            camera: Camera::default(),
            size,
            gesture: None,
            first: 0,
            message: "",
        };
        if let Some(id) = id {
            map.refocus(&mut self.plan, Some(id));
        }
        // Keep both ends of short connections on screen when returning
        // from the board. Large plans open at the selected node.
        let area = pane(size);
        if let Some(first) = self.plan.nodes().next() {
            let mut low = first.position;
            let mut high = low;
            for n in self.plan.nodes() {
                low.x = low.x.min(n.position.x);
                low.y = low.y.min(n.position.y);
                high.x = high.x.max(n.position.x);
                high.y = high.y.max(n.position.y);
            }
            map.camera.center = Point {
                x: (low.x + high.x) / 2,
                y: (low.y + high.y) / 2,
            };
            if map.camera.bounds(area, low).is_none() || map.camera.bounds(area, high).is_none() {
                map.center(&self.plan);
            }
        }
        self.map = Some(map);
        self.grid();
    }

    pub(super) fn map_dragging(&self) -> bool {
        self.map.as_ref().is_some_and(|m| m.gesture.is_some())
    }

    pub(super) fn map_press(&mut self, c: Control, origin: (u32, u32)) {
        let Some(map) = &mut self.map else { return };
        if !matches!(self.page, Page::Grid) {
            return;
        }
        if map.gesture.is_some() {
            map.cancel(&mut self.plan);
            return;
        }
        map.message = "";
        let (node, start) = if let Control::Node(id) = c {
            let Ok(n) = self.plan.node(id) else { return };
            let start = n.position;
            if self.failed || map.outline.link_source(&self.plan).ok().flatten().is_some() {
                if let Ok(rows) = map.outline.rows(&self.plan)
                    && let Some(i) = rows.iter().position(|r| r.via.is_none() && r.node == id)
                {
                    let _ = map.outline.point(&self.plan, i);
                }
                return;
            }
            let Ok(drag) = self.plan.drag_node(id) else {
                return;
            };
            (Some((id, drag)), start)
        } else {
            (None, map.camera.center)
        };
        map.gesture = Some(Gesture {
            origin,
            node,
            start,
            preview: start,
        });
    }

    pub(super) fn map_motion(&mut self, size: (u32, u32), p: (u32, u32)) {
        let Some(map) = &mut self.map else { return };
        let Some(g) = &mut map.gesture else { return };
        let area = pane(size);
        if !area.contains(p.0, p.1) {
            g.preview = g.start;
            return;
        }
        let (dx, dy) = (
            p.0 as i32 - g.origin.0 as i32,
            p.1 as i32 - g.origin.1 as i32,
        );
        g.preview = if dx.abs().max(dy.abs()) < 5 {
            g.start
        } else if g.node.is_some() {
            let next = map.camera.translate(g.start, dx, dy);
            if map.camera.bounds(area, next).is_some() {
                next
            } else {
                g.start
            }
        } else {
            map.camera.translate(g.start, -dx, -dy)
        };
    }

    pub(super) fn map_release(&mut self, size: (u32, u32), p: (u32, u32)) {
        self.map_motion(size, p);
        let Some(map) = &mut self.map else { return };
        let Some(g) = map.gesture.take() else { return };
        if let Some((id, drag)) = g.node {
            let moved = g.preview != g.start;
            let ok = !moved || (!self.failed && drag.drop_at(&mut self.plan, g.preview).is_ok());
            map.refocus(&mut self.plan, Some(id));
            if !ok {
                map.message = "Move refused.";
            }
            self.dirty |= moved && ok;
        } else {
            map.camera.center = g.preview;
        }
    }

    pub(super) fn map_input(
        &mut self,
        input: Input,
        choice: Option<Control>,
        size: (u32, u32),
    ) -> Effect {
        use Control::*;
        let Some(m) = &mut self.map else {
            return Effect::Stay;
        };
        let p = &mut self.plan;
        if let Page::Convert(id) = self.page {
            match (input, choice) {
                (Input::Key(Key::Tab | Key::BackTab), _) => {
                    self.focus = if self.focus == Back { Confirm } else { Back }
                }
                (_, Some(Back)) => self.grid(),
                (_, Some(Confirm)) => {
                    if !self.failed && m.current(p) == Some(id) {
                        match m.outline.convert(p) {
                            Ok(task) => {
                                self.dirty = true;
                                self.selected = task;
                                m.message =
                                    "Task created in Backlog. Return to the board to inspect it.";
                            }
                            Err(_) => m.message = "Conversion refused. The note is unchanged.",
                        }
                    }
                    self.grid();
                }
                _ => {}
            }
            return Effect::Stay;
        }
        m.message = "";
        let action = match input {
            Input::Key(Key::Board(c)) => Some(c),
            Input::Key(Key::Save) => Some(Save),
            Input::Key(Key::Enter) if matches!(choice, Some(Row(_))) => None,
            _ => choice,
        };
        let source = m.outline.link_source(p).ok().flatten();
        match action {
            Some(Back) if source.is_some() => m.outline.cancel_link(),
            Some(Back | Map) => {
                if let Some(task) = m.task(p) {
                    self.selected = task;
                }
                self.map = None;
                self.cancel();
                self.grid();
            }
            Some(Row(i)) => {
                if m.outline.point(p, i).is_ok() {
                    m.reveal(p, size);
                }
            }
            Some(Center) => m.center(p),
            Some(ZoomOut | ZoomIn) => {
                m.camera.zoom(action == Some(ZoomIn));
                m.reveal(p, size);
            }
            Some(Pan(dx, dy)) => {
                m.camera.center =
                    m.camera
                        .translate(m.camera.center, i32::from(dx) * 80, i32::from(dy) * 80)
            }
            Some(Save) if !self.failed && (self.dirty || p.generation() == 0) => {
                m.cancel(p);
                return Effect::Save;
            }
            Some(Link) if !self.failed => match (source, m.current(p)) {
                (_, None) => m.message = "Select a node first.",
                (None, Some(_)) => {
                    let _ = m.outline.start_link(p);
                }
                (Some(a), Some(b)) if a == b => m.message = "Choose a different destination.",
                _ => {
                    self.page = Page::New(Draft::link());
                    self.focus = Field(0);
                }
            },
            Some(New | Convert | Place | Nudge(..)) if source.is_some() => {
                m.message = "Finish the link or cancel with Esc."
            }
            Some(New) if !self.failed => {
                self.page = Page::New(Draft::default());
                self.focus = Field(0);
            }
            Some(Place) if !self.failed => {
                let at = View::free_position(p);
                if m.outline.place_task(p, self.selected, at).is_ok() {
                    self.dirty = true;
                    m.reveal(p, size);
                } else {
                    m.message = "Placement refused. Check the map limit or existing card.";
                }
            }
            Some(Convert) if !self.failed => {
                if let Some(id) = m.current(p)
                    && m.task(p).is_none()
                {
                    self.page = Page::Convert(id);
                    self.focus = Back;
                } else {
                    m.message = "Select a note to create a task.";
                }
            }
            Some(Nudge(dx, dy)) if !self.failed => {
                if let Some(n) = m.current(p).and_then(|id| p.node(id).ok()) {
                    let pos = Point {
                        x: n.position.x + i32::from(dx) * 16,
                        y: n.position.y + i32::from(dy) * 16,
                    };
                    if m.outline.move_node(p, pos).is_ok() {
                        self.dirty = true;
                        m.reveal(p, size);
                    } else {
                        m.message = "Map boundary reached.";
                    }
                }
            }
            _ => {
                let k = match input {
                    Input::Key(Key::Up) => OutlineKey::Up,
                    Input::Key(Key::Down) => OutlineKey::Down,
                    Input::Key(Key::Left) => OutlineKey::Left,
                    Input::Key(Key::Right) => OutlineKey::Right,
                    Input::Key(Key::Home) => OutlineKey::Home,
                    Input::Key(Key::End) => OutlineKey::End,
                    Input::Key(Key::Enter) => OutlineKey::Enter,
                    Input::SourceWheel { x, y, units } if units != 0 => {
                        if pane(size).contains(x, y) {
                            m.camera.zoom(units < 0);
                            m.reveal(p, size);
                            return Effect::Stay;
                        }
                        if units < 0 {
                            OutlineKey::Up
                        } else {
                            OutlineKey::Down
                        }
                    }
                    _ => return Effect::Stay,
                };
                m.navigate(p, k, size);
            }
        }
        Effect::Stay
    }
}
