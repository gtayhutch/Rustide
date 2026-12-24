//! Project signed logical positions into a clipped workbench pane.
//! Pan and zoom affect the camera only. A drag is relative to its press.
use super::Rect;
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
