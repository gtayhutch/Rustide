//! Project signed logical positions into a clipped workbench pane.
//! Pan and zoom affect the camera only. A drag is relative to its press.
use super::{Frame, Rect, theme::Swatch};
use crate::planning::{MAX_COORDINATE, MapPosition as Point};

#[derive(Clone, Copy)]
pub(super) struct Camera {
    pub center: Point,
    pub percent: i32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            center: Point::default(),
            percent: 100,
        }
    }
}

impl Camera {
    pub fn zoom(&mut self, up: bool) {
        self.percent = (self.percent + if up { 25 } else { -25 }).clamp(50, 150);
    }

    pub fn translate(&self, at: Point, dx: i32, dy: i32) -> Point {
        let shift =
            |v: i32, d: i32| (v + d * 100 / self.percent).clamp(-MAX_COORDINATE, MAX_COORDINATE);
        Point {
            x: shift(at.x, dx),
            y: shift(at.y, dy),
        }
    }

    pub fn project(&self, pane: Rect, p: Point) -> (i32, i32) {
        let project =
            |start: u32, len: u32, d: i32| (start + len / 2) as i32 + d * self.percent / 100;
        (
            project(pane.x, pane.width, p.x - self.center.x),
            project(pane.y, pane.height, p.y - self.center.y),
        )
    }

    /// Keep labels and the corresponding hit target together. Cull nodes
    /// crossing a pane boundary rather than exposing a partial action.
    pub fn bounds(&self, pane: Rect, p: Point) -> Option<Rect> {
        let (x, y) = self.project(pane, p);
        let w = (192 * self.percent / 100).min(pane.width as i32 - 16);
        let h = (64 * self.percent / 100).min(pane.height as i32 - 16);
        let (x, y) = (x - w / 2, y - h / 2);
        (x >= pane.x as i32
            && y >= pane.y as i32
            && x + w <= (pane.x + pane.width) as i32
            && y + h <= (pane.y + pane.height) as i32)
            .then(|| Rect::new(x as u32, y as u32, w as u32, h as u32))
    }
}

pub(super) fn intersects(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
}

// Orthogonal segments terminate at the receiving box. All endpoints
// are inside the pane, including at the minimum zoom and client size.
pub(super) fn connector(
    f: &mut Frame,
    a: Rect,
    b: Rect,
    color: Swatch,
    obstacles: &[Option<Rect>],
) -> Option<[Rect; 3]> {
    let (x, y) = (a.x + a.width / 2, a.y + a.height / 2);
    let (u, v) = (b.x + b.width / 2, b.y + b.height / 2);
    let horizontal = x.abs_diff(u) >= a.width;
    let line = |x: u32, y: u32, u: u32, v: u32| {
        Rect::new(x.min(u), y.min(v), x.abs_diff(u) + 2, y.abs_diff(v) + 2)
    };
    let path = if horizontal {
        let mid = (x + u) / 2;
        [line(x, y, mid, y), line(mid, y, mid, v), line(mid, v, u, v)]
    } else {
        let mid = (y + v) / 2;
        [line(x, y, x, mid), line(x, mid, u, mid), line(u, mid, u, v)]
    };
    // A line passing under a third service looks like two different
    // dependencies. Omit ambiguous geometry, retaining its outline entry.
    if obstacles
        .iter()
        .flatten()
        .any(|&other| other != a && other != b && path.iter().any(|&r| intersects(r, other)))
    {
        return None;
    }
    for r in path {
        f.fill(r, 0, color);
    }
    if horizontal {
        for i in 0..5 {
            let tip = if x < u {
                b.x - 2 - i
            } else {
                b.x + b.width + i
            };
            f.fill(line(tip, v - i, tip, v + i), 0, color);
        }
    } else {
        for i in 0..5 {
            let tip = if y < v {
                b.y - 2 - i
            } else {
                b.y + b.height + i
            };
            f.fill(line(u - i, tip, u + i, tip), 0, color);
        }
    }
    Some(path)
}
