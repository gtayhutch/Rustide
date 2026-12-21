use super::{Arc, Error, Input, Pending, Target};

/// Half-open physical pixel rectangle. Host label drawing clips to this box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub(super) fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub(super) fn inset(self, n: u32) -> Self {
        Self::new(
            self.x + n,
            self.y + n,
            self.width - 2 * n,
            self.height - 2 * n,
        )
    }

    fn contains(self, x: u32, y: u32) -> bool {
        x >= self.x && x - self.x < self.width && y >= self.y && y - self.y < self.height
    }
}

/// An opaque, rounded fill. Tiles are in painter's order.
pub struct Tile {
    pub bounds: Rect,
    pub radius: u32,
    pub argb: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Font {
    Heading,
    Body,
    Code,
    Caption,
}

/// A plain-text overlay. Never interpret labels as markup or commands.
pub struct Label {
    pub bounds: Rect,
    pub text: String,
    pub font: Font,
    pub argb: u32,
}

/// Pointer and accessibility targets share order, geometry and identity.
/// The service list has one selected row even when keyboard focus is elsewhere.
pub struct Item {
    pub bounds: Rect,
    pub target: Target,
    pub name: String,
    pub selected: bool,
}

pub struct Frame {
    pub(super) epoch: Arc<()>,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) focus: Option<Target>,
    pub(super) items: Vec<Item>,
    tiles: Vec<Tile>,
    labels: Vec<Label>,
}

impl Frame {
    pub(super) fn new(width: u32, height: u32) -> Result<Self, Error> {
        let mut frame = Self {
            epoch: Arc::new(()),
            width,
            height,
            focus: None,
            items: Vec::new(),
            tiles: Vec::new(),
            labels: Vec::new(),
        };
        frame.resize(width, height)?;
        Ok(frame)
    }

    pub(super) fn resize(&mut self, width: u32, height: u32) -> Result<(), Error> {
        if !(480..=4096).contains(&width)
            || !(320..=4096).contains(&height)
            || width * height > 3840 * 2160
        {
            return Err(Error::Size);
        }
        self.width = width;
        self.height = height;
        Ok(())
    }

    pub(super) fn reset(&mut self, focus: Option<Target>) {
        self.epoch = Arc::new(());
        self.focus = focus;
        self.items.clear();
        self.tiles.clear();
        self.labels.clear();
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    pub fn items(&self) -> &[Item] {
        &self.items
    }
    pub fn tiles(&self) -> &[Tile] {
        &self.tiles
    }
    pub fn labels(&self) -> &[Label] {
        &self.labels
    }
    pub fn focus(&self) -> Option<Target> {
        self.focus
    }

    pub fn hit(&self, x: u32, y: u32) -> Option<Target> {
        self.focus?;
        self.items
            .iter()
            .rev()
            .find(|r| r.bounds.contains(x, y))
            .map(|r| r.target)
    }

    pub(super) fn capture(&self, input: Input) -> Result<Pending, Error> {
        if self.focus.is_none() {
            return Err(Error::Inactive);
        }
        if let Input::Activate(id) = input
            && !self.items.iter().any(|item| item.target == id)
        {
            return Err(Error::Hidden);
        }
        Ok(Pending {
            epoch: self.epoch.clone(),
            input,
        })
    }

    pub(super) fn fill(&mut self, bounds: Rect, radius: u32, rgb: u32) {
        debug_assert!(
            bounds.x + bounds.width <= self.width && bounds.y + bounds.height <= self.height
        );
        self.tiles.push(Tile {
            bounds,
            radius: radius.min(bounds.width.min(bounds.height) / 2),
            argb: 0xff000000 | rgb,
        });
    }

    pub(super) fn label(&mut self, bounds: Rect, font: Font, rgb: u32, text: impl Into<String>) {
        debug_assert!(
            bounds.x + bounds.width <= self.width && bounds.y + bounds.height <= self.height
        );
        self.labels.push(Label {
            bounds,
            font,
            argb: 0xff000000 | rgb,
            text: text.into(),
        });
    }

    /// Paint the geometric layer into an exact row-major ARGB8888 buffer.
    /// Overlay the plain-text labels after painting. No host calls or allocation.
    pub fn paint(&self, pixels: &mut [u32]) -> Result<(), Error> {
        let stride = self.width as usize;
        if pixels.len() != stride * self.height as usize {
            return Err(Error::Buffer);
        }
        for tile in &self.tiles {
            let b = tile.bounds;
            let r = tile.radius;
            for dy in 0..b.height {
                let edge = dy.min(b.height - 1 - dy);
                // Integer circle test at pixel centers, doubled to avoid fractions.
                let mut cut = 0;
                if edge < r {
                    let y = 2 * (r - edge) - 1;
                    while cut < r && (2 * (r - cut) - 1).pow(2) + y * y > 4 * r * r {
                        cut += 1
                    }
                }
                let start = (b.y + dy) as usize * stride + b.x as usize;
                pixels[start + cut as usize..start + (b.width - cut) as usize].fill(tile.argb);
            }
        }
        Ok(())
    }
}
