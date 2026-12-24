//! One modal projection of the session's Compose view. The host owns all
//! source and plan mutations. Hand off the view with each request so that
//! painting, hit testing and evidence can never address different graphs.
mod draw;

use super::{Control as C, Frame, Input, Key, Target, Workbench};
use crate::{
    DocumentId,
    planning::{MapPosition as Point, OutlineKey, Plan},
    workbench::{Rect, SourcePosition, canvas::Camera, frame::display_char},
    workspace::diagram::{
        DiagramItem::{self, Dependency, Service},
        DiagramStatus, DiagramView, SourcePart,
    },
};

pub enum Job {
    Open(DocumentId, u64, SourcePosition),
    Refresh(Box<Scene>),
    Action(Box<Scene>, Action),
    Exit,
}
pub enum Action {
    Pick(DiagramItem),
    Navigate(OutlineKey),
    Move(usize, Point),
    Reset,
    Note(String),
    Save,
    Jump(SourcePart),
}

pub struct Scene {
    pub id: DocumentId,
    pub revision: u64,
    pub unsaved_source: bool,
    pub plan: Plan,
    pub view: DiagramView,
    pub dirty: bool,
    pub blocked: Option<&'static str>,
    pub message: Option<&'static str>,
}

const PARTS: [(SourcePart, &str); 8] = {
    use SourcePart::*;
    [
        (Condition, "Condition"),
        (Reference, "Reference"),
        (Declaration, "Declaration"),
        (DependsOn, "Depends on"),
        (Target, "Target"),
        (Required, "Required"),
        (Restart, "Restart"),
        (HealthCheck, "Health check"),
    ]
};
impl Scene {
    pub fn current(&self) -> bool {
        self.blocked.is_none() && self.view.status() == DiagramStatus::Current
    }
    fn parts(&self) -> impl DoubleEndedIterator<Item = (SourcePart, &'static str)> + '_ {
        PARTS
            .into_iter()
            .filter(|(p, _)| self.current() && self.view.evidence(*p).is_some())
    }
    fn service(&self) -> Option<usize> {
        match self.view.selected()? {
            Service(i) => Some(i),
            Dependency(_) => None,
        }
    }
}

#[derive(Default)]
enum Mode {
    #[default]
    Browse,
    Note(String),
    Leave,
}

#[derive(Clone, Copy)]
struct Drag {
    start: (u32, u32),
    node: Option<usize>,
    origin: Point,
    preview: Point,
}

#[derive(Default)]
pub(in crate::workbench) struct Screen {
    scene: Option<Box<Scene>>,
    job: Option<Job>,
    busy: bool,
    camera: Camera,
    drag: Option<Drag>,
    mode: Mode,
    submitted_note: Option<String>,
    confirm: bool,
    part: usize,
    message: Option<&'static str>,
}

impl Workbench<'_> {
    pub(in crate::workbench) fn open_diagram(&mut self) {
        if let (Some((id, rev)), Some(pos)) = (self.source_identity(), self.source_position()) {
            self.board = Some(super::Screen::Diagram(Box::new(Screen {
                job: Some(Job::Open(id, rev, pos)),
                busy: true,
                ..Screen::default()
            })));
        }
    }

    pub fn diagram_request(&mut self) -> Option<Job> {
        let super::Screen::Diagram(d) = self.board.as_mut()? else {
            return None;
        };
        d.job.take()
    }

    pub fn diagram_reply(&mut self, scene: Option<Box<Scene>>) {
        if let Some(super::Screen::Diagram(d)) = &mut self.board {
            d.busy = false;
            if let Some(note) = d.submitted_note.take()
                && let Some(problem) = scene.as_ref().and_then(|s| s.blocked.or(s.message))
            {
                d.mode = Mode::Note(note);
                d.confirm = false;
                d.message = Some(problem);
            }
            d.scene = scene;
            d.center(self.frame.size(), false);
            self.pressed = None;
            self.refresh();
        }
    }
}

fn pane((w, h): (u32, u32)) -> Rect {
    let side = (w * 29 / 100).clamp(160, 312);
    Rect::new(side, 108, w - side, h - 206)
}

impl Screen {
    fn center(&mut self, size: (u32, u32), force: bool) {
        let Some(d) = &self.scene else { return };
        let nodes = d.view.nodes();
        let (start, end) = match d.view.selected() {
            None => return,
            Some(Service(i)) => (
                i,
                d.view
                    .edges()
                    .iter()
                    .find(|e| e.from == i)
                    .and_then(|e| e.target),
            ),
            Some(Dependency(i)) => {
                let e = &d.view.edges()[i];
                (e.from, e.target)
            }
        };
        let a = nodes[start].position;
        let b = end.map_or(a, |i| nodes[i].position);
        let fits = |cam: Camera| [a, b].iter().all(|p| cam.bounds(pane(size), *p).is_some());
        if force || !fits(self.camera) {
            let mut cam = self.camera;
            cam.center = Point {
                x: (a.x + b.x) / 2,
                y: (a.y + b.y) / 2,
            };
            if fits(cam) {
                self.camera = cam;
            } else if force || self.camera.bounds(pane(size), a).is_none() {
                self.camera.center = a;
            }
        }
    }

    fn queue(&mut self, job: Job) {
        self.job = Some(job);
        self.busy = true;
        self.drag = None;
        self.mode = Mode::Browse;
        self.message = None;
    }

    fn send(&mut self, action: Action) {
        if let Some(d) = self.scene.take() {
            if matches!(action, Action::Pick(_) | Action::Navigate(_)) {
                self.part = 0;
            }
            self.queue(Job::Action(d, action));
        }
    }

    pub(super) fn cancel(&mut self) {
        self.drag = None;
        self.confirm = false;
        if matches!(self.mode, Mode::Leave) {
            self.mode = Mode::Browse;
        }
    }

    pub(super) fn close(&mut self) -> bool {
        self.cancel();
        if self.busy {
            return false;
        }
        if matches!(self.mode, Mode::Note(_)) {
            self.message = Some("Apply or cancel the note before closing.");
            return false;
        }
        if self.scene.as_ref().is_some_and(|d| d.dirty) {
            self.mode = Mode::Leave;
            return false;
        }
        self.queue(Job::Exit);
        true
    }

    pub(super) fn erase(&mut self, selectable: fn(&str, std::ops::Range<usize>) -> bool) {
        if let Mode::Note(text) = &mut self.mode
            && let Some((at, _)) = text
                .char_indices()
                .rev()
                .find(|(i, _)| selectable(text, *i..text.len()))
        {
            text.truncate(at);
            self.message = None;
        }
    }

    pub(super) fn motion(&mut self, size: (u32, u32), point: Option<(u32, u32)>) -> bool {
        let Some(drag) = &mut self.drag else {
            return false;
        };
        if let Some((x, y)) = point.filter(|(x, y)| pane(size).contains(*x, *y)) {
            let (a, b) = drag.start;
            let sign = if drag.node.is_some() { 1 } else { -1 };
            drag.preview = self.camera.translate(
                drag.origin,
                (x as i32 - a as i32) * sign,
                (y as i32 - b as i32) * sign,
            );
        } else {
            self.drag = None;
        }
        true
    }

    fn press(&mut self, f: &Frame, x: u32, y: u32) -> Option<Target> {
        self.drag = None;
        let t = f.hit(x, y)?;
        let Some(d) = self.scene.as_ref() else {
            return Some(t);
        };
        let (node, origin) = match t {
            Target::Command(Key::Board(C::Canvas)) => (None, self.camera.center),
            Target::Command(Key::Board(C::Pick(Service(i)))) if d.current() => {
                (Some(i), d.view.nodes()[i].position)
            }
            _ => return Some(t),
        };
        self.drag = Some(Drag {
            start: (x, y),
            node,
            origin,
            preview: origin,
        });
        None
    }

    fn release_drag(&mut self, f: &Frame, x: u32, y: u32) {
        self.motion(f.size(), Some((x, y)));
        let Some(drag) = self.drag.take() else { return };
        if let Some(i) = drag.node {
            if drag.start.0.abs_diff(x).max(drag.start.1.abs_diff(y)) < 4 {
                self.send(Action::Pick(Service(i)));
            } else if self.camera.bounds(pane(f.size()), drag.preview).is_some() {
                self.send(Action::Move(i, drag.preview));
            }
        } else {
            self.camera.center = drag.preview;
        }
    }

    pub(super) fn input(
        &mut self,
        f: &Frame,
        input: Input,
        held: Option<Target>,
    ) -> Option<Target> {
        if self.busy {
            return None;
        }
        let mut choice = match input {
            Input::Press { x, y } if held.is_none() => return self.press(f, x, y),
            Input::Release { x, y } if self.drag.is_some() => {
                self.release_drag(f, x, y);
                return None;
            }
            Input::Release { x, y } if held == f.hit(x, y) => match held {
                Some(Target::Command(Key::Board(c))) => Some(c),
                _ => None,
            },
            Input::Activate(t @ Target::Command(Key::Board(c)))
                if f.items().iter().any(|i| i.target == t) =>
            {
                Some(c)
            }
            Input::Key(Key::Board(c)) => Some(c),
            Input::Key(Key::Escape) => Some(C::Back),
            Input::Key(Key::Save) => Some(C::Save),
            _ => None,
        };
        self.drag = None;
        self.message = None;
        if !matches!(self.mode, Mode::Browse) {
            if let Input::Key(Key::Tab | Key::BackTab) = input {
                self.confirm = !self.confirm;
            }
            if input == Input::Key(Key::Enter) {
                choice = Some(match self.mode {
                    Mode::Leave if self.confirm => C::Discard,
                    Mode::Note(_) if !self.confirm => C::Create,
                    _ => C::Back,
                });
            }
            match (&mut self.mode, choice, input) {
                (_, Some(C::Back), _) => self.mode = Mode::Browse,
                (Mode::Leave, Some(C::Discard), _) => self.queue(Job::Exit),
                (Mode::Note(s), Some(C::Create), _) => {
                    if !self.scene.as_ref().is_some_and(|d| d.current()) {
                        self.message = Some("Evidence changed. Cancel to return to the diagram.");
                    } else if !s.is_empty() && s.trim().is_empty() {
                        self.message = Some("Enter a note or clear the whole field.");
                    } else {
                        let note = std::mem::take(s);
                        self.submitted_note = Some(note.clone());
                        self.send(Action::Note(note))
                    }
                }
                (Mode::Note(s), _, Input::Text(c)) if !c.is_control() => {
                    if s.len() + c.len_utf8() <= 128 && display_char(c) == c {
                        s.push(c);
                    } else {
                        self.message = Some("Use visible text within 128 bytes.");
                    }
                }
                _ => {}
            }
        } else {
            self.browse(f.size(), choice, input);
        }
        None
    }

    fn browse(&mut self, size: (u32, u32), choice: Option<C>, input: Input) {
        if matches!(choice, Some(C::Back | C::Editor)) {
            self.close();
            return;
        }
        let Some(d) = self.scene.as_ref() else { return };
        if d.dirty && matches!(choice, Some(C::Refresh | C::ShowSource)) {
            self.message = Some("Save annotations or leave with Esc to discard.");
            return;
        }
        match choice {
            Some(C::Refresh) => {
                self.part = 0;
                if let Some(scene) = self.scene.take() {
                    self.queue(Job::Refresh(scene));
                }
            }
            Some(C::Center) => self.center(size, true),
            Some(c @ (C::ZoomIn | C::ZoomOut)) => {
                self.camera.zoom(c == C::ZoomIn);
                self.center(size, true);
            }
            Some(C::Pan(x, y)) => {
                self.camera.center =
                    self.camera
                        .translate(self.camera.center, x as i32 * 72, y as i32 * 72)
            }
            _ if !d.current() => {}
            Some(C::Save) if d.dirty => self.send(Action::Save),
            Some(C::ShowSource) => {
                let part = d.parts().nth(self.part).map(|(p, _)| p);
                if let Some(p) = part {
                    self.send(Action::Jump(p));
                }
            }
            Some(C::Row(i)) => {
                if let Some(r) = d.view.outline().get(i) {
                    if r.selected && r.expandable {
                        self.send(Action::Navigate(OutlineKey::Enter));
                    } else {
                        self.send(Action::Pick(r.item));
                    }
                }
            }
            Some(C::Pick(item)) => self.send(Action::Pick(item)),
            Some(C::New) if let Some(i) = d.service() => {
                self.mode = Mode::Note(d.view.nodes()[i].note.clone());
                self.confirm = false;
            }
            Some(C::Reset) if d.service().is_some_and(|i| d.view.nodes()[i].manual) => {
                self.send(Action::Reset)
            }
            Some(C::Nudge(x, y)) if let Some(i) = d.service() => {
                let p = d.view.nodes()[i].position;
                self.send(Action::Move(
                    i,
                    self.camera.translate(p, x as i32 * 16, y as i32 * 16),
                ));
            }
            _ if choice == Some(C::Evidence)
                || matches!(input, Input::Key(Key::Tab | Key::BackTab)) =>
            {
                let n = d.parts().count().max(1);
                self.part = (self.part
                    + if input == Input::Key(Key::BackTab) {
                        n - 1
                    } else {
                        1
                    })
                    % n;
            }
            _ => {
                use OutlineKey::*;
                let key = match input {
                    Input::Key(Key::Up) => Up,
                    Input::Key(Key::Down) => Down,
                    Input::Key(Key::Left) => Left,
                    Input::Key(Key::Right) => Right,
                    Input::Key(Key::Home) => Home,
                    Input::Key(Key::End) => End,
                    Input::Key(Key::Enter) => Enter,
                    Input::Scroll { x, y, rows } if pane(size).contains(x, y) => {
                        self.camera.center =
                            self.camera
                                .translate(self.camera.center, 0, rows.clamp(-20, 20) * 40);
                        return;
                    }
                    _ => return,
                };
                self.send(Action::Navigate(key));
            }
        }
    }
}
