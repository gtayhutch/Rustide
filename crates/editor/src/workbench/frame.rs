use super::{
    Arc, Divider, Error, Input, Pane, PaneLayout, Pending, Target, layout, surface::Display,
};

/// Sanitize untrusted, single-line display text without changing the document.
pub(super) fn display_char(c: char) -> char {
    match c {
        '\u{061c}'
        | '\u{200b}'..='\u{200f}'
        | '\u{2028}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}'
        | '\u{feff}' => '�',
        _ if c.is_control() => '�',
        _ => c,
    }
}

/// Half-open rectangle. Layout uses logical units until mapped by the viewport.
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

    pub(super) fn contains(self, x: u32, y: u32) -> bool {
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
    /// Plain preformatted display cells. Preserve spaces and clip to bounds.
    Source,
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
/// A selected service can be outside the visible rows after pointer scrolling.
pub struct Item {
    pub bounds: Rect,
    pub target: Target,
    pub name: String,
    pub selected: bool,
}

/// Layout, rasterization and hit testing use the same rounded edges.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    physical: (u32, u32),
    logical: (u32, u32),
    scale: f64,
}

impl Viewport {
    /// One full ARGB surface, including 5120 by 2880, without a staging bitmap.
    pub const MAX_BYTES: u64 = 60 * 1024 * 1024;

    pub fn new(width: u32, height: u32, scale: f64) -> Result<Self, Error> {
        Self::for_client(width, height, scale)?.ok_or(Error::Size)
    }

    /// A minimized or temporarily undersized client can wait for a resize.
    /// An invalid scale or an over-budget allocation must fail before drawing.
    pub fn for_client(width: u32, height: u32, scale: f64) -> Result<Option<Self>, Error> {
        if !(1.0..=5.0).contains(&scale)
            || u64::from(width) * u64::from(height) > Self::MAX_BYTES / 4
        {
            return Err(Error::Size);
        }
        let units = |n| (f64::from(n) / scale).round() as u32;
        let logical = (units(width), units(height));
        if logical.0 < 480 || logical.1 < 320 {
            return Ok(None);
        }
        Ok(Some(Self {
            physical: (width, height),
            logical,
            scale,
        }))
    }

    pub fn physical_size(self) -> (u32, u32) {
        self.physical
    }
    pub fn logical_size(self) -> (u32, u32) {
        self.logical
    }
    pub fn scale(self) -> f64 {
        self.scale
    }

    /// Map both endpoints, never independently round a position and a width.
    pub fn physical_rect(self, rect: Rect) -> Rect {
        fn edge(n: u32, units: u32, pixels: u32) -> u32 {
            ((u64::from(n.min(units)) * u64::from(pixels) + u64::from(units / 2))
                / u64::from(units)) as u32
        }
        let x = |n| edge(n, self.logical.0, self.physical.0);
        let y = |n| edge(n, self.logical.1, self.physical.1);
        let (left, top) = (x(rect.x), y(rect.y));
        Rect::new(
            left,
            top,
            x(rect.x.saturating_add(rect.width)) - left,
            y(rect.y.saturating_add(rect.height)) - top,
        )
    }

    /// Invert the half-open edge rule, including fractional-scale boundaries.
    pub fn logical_point(self, x: f64, y: f64) -> Option<(u32, u32)> {
        fn index(p: f64, units: u32, pixels: u32) -> Option<u32> {
            if !(0.0..f64::from(pixels)).contains(&p) {
                return None;
            }
            let end = (p as u64 + 1) * u64::from(units);
            Some(((end - u64::from(units / 2) - 1) / u64::from(pixels)) as u32)
        }
        Some((
            index(x, self.logical.0, self.physical.0)?,
            index(y, self.logical.1, self.physical.1)?,
        ))
    }
}

pub struct Frame {
    viewport: Viewport,
    pub(super) epoch: Arc<()>,
    pub(super) display: Display,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) focus: Option<Target>,
    pub(super) high_contrast: bool,
    pub(super) panes: [PaneLayout; 2],
    pub(super) divider: Divider,
    pub(super) items: Vec<Item>,
    // Pointer tolerance around diagram strokes is not a set of controls.
    // The outline owns keyboard focus and the accessible relationship.
    #[cfg(feature = "local-files")]
    pub(super) routes: Vec<([Rect; 3], Target)>,
    tiles: Vec<Tile>,
    labels: Vec<Label>,
}

/// Opaque identity of a view. Retain it alongside any derived control map.
pub struct FrameStamp(pub(super) Arc<()>);

impl Frame {
    pub fn stamp(&self) -> Result<FrameStamp, Error> {
        if self.focus.is_none() {
            return Err(Error::Inactive);
        }
        if !self.display.ready() {
            return Err(Error::Unpresented);
        }
        Ok(FrameStamp(self.epoch.clone()))
    }

    pub fn is_current(&self, stamp: &FrameStamp) -> bool {
        Arc::ptr_eq(&self.epoch, &stamp.0) && self.display.ready() && self.focus.is_some()
    }

    /// The focused document can retain focus while its caret is scrolled off screen.
    pub fn source_focused(&self) -> bool {
        matches!(self.focus, Some(Target::SourceLine(_)))
    }

    pub(super) fn new(width: u32, height: u32) -> Result<Self, Error> {
        let viewport = Viewport::new(width, height, 1.0)?;
        let divider = Divider::new(width, height, None);
        Ok(Self {
            viewport,
            epoch: Arc::new(()),
            display: Display::Offline,
            width,
            height,
            focus: None,
            high_contrast: false,
            panes: layout::panes(width, height, divider.position),
            divider,
            items: Vec::new(),
            #[cfg(feature = "local-files")]
            routes: Vec::new(),
            tiles: Vec::new(),
            labels: Vec::new(),
        })
    }

    pub fn viewport(&self) -> Viewport {
        self.viewport
    }

    pub(super) fn resize(
        &mut self,
        width: u32,
        height: u32,
        scale: f64,
        preferred: Option<u32>,
    ) -> Result<(), Error> {
        self.viewport = Viewport::new(width, height, scale)?;
        (self.width, self.height) = self.viewport.logical_size();
        self.relayout(preferred);
        Ok(())
    }

    pub(super) fn relayout(&mut self, preferred: Option<u32>) {
        self.divider = Divider::new(self.width, self.height, preferred);
        let mut panes = layout::panes(self.width, self.height, self.divider.position);
        for (next, old) in panes.iter_mut().zip(self.panes) {
            next.fit(old.total(), old.visible().start);
        }
        self.panes = panes;
    }

    pub(super) fn reset(&mut self, focus: Option<Target>) {
        self.epoch = Arc::new(());
        if self.display == Display::Presented {
            self.display = Display::AwaitingPaint;
        }
        self.focus = focus;
        self.items.clear();
        #[cfg(feature = "local-files")]
        self.routes.clear();
        self.tiles.clear();
        self.labels.clear();
    }

    /// Logical layout dimensions. Paint receipts use the physical size.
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
    pub fn pane(&self, pane: Pane) -> &PaneLayout {
        &self.panes[pane as usize]
    }

    pub(super) fn pane_mut(&mut self, pane: Pane) -> &mut PaneLayout {
        &mut self.panes[pane as usize]
    }

    /// Keyboard ownership survives scrolling the focused row out of view.
    pub fn keyboard_pane(&self) -> Option<Pane> {
        self.focus.and_then(|target| match target {
            Target::Service(_) => Some(Pane::Services),
            Target::Declaration | Target::Dependency(_) => Some(Pane::Dependencies),
            Target::Tab(_)
            | Target::Palette
            | Target::Recovery(_)
            | Target::Filter
            | Target::DismissPalette
            | Target::Command(_)
            | Target::CloseTab(_)
            | Target::Decision(_)
            | Target::SourceLine(_)
            | Target::File(_)
            | Target::Save => None,
        })
    }

    /// Visible focus only. A hidden row cannot be invoked.
    pub fn focus(&self) -> Option<Target> {
        self.focus
            .filter(|&target| self.items.iter().any(|item| item.target == target))
    }

    pub fn hit(&self, x: u32, y: u32) -> Option<Target> {
        self.focus?;
        if !self.display.ready() {
            return None;
        }
        let target = self
            .items
            .iter()
            .rev()
            .find(|r| r.bounds.contains(x, y))
            .map(|r| r.target)?;
        #[cfg(feature = "local-files")]
        if target == Target::Command(super::Key::Board(super::board::Control::Canvas))
            && let Some((_, edge)) = self
                .routes
                .iter()
                .rev()
                .find(|(path, _)| path.iter().any(|r| r.contains(x, y)))
        {
            return Some(*edge);
        }
        Some(target)
    }

    pub(super) fn capture(&self, input: Input) -> Result<Pending, Error> {
        let stamp = self.stamp()?;
        if matches!(input, Input::Text(_))
            && !matches!(
                self.focus,
                Some(
                    Target::Command(_)
                        | Target::Filter
                        | Target::Recovery(super::RecoveryControl::Path)
                )
            )
        {
            return Err(Error::Hidden);
        }
        if let Input::Activate(id) = input
            && !self.items.iter().any(|item| item.target == id)
        {
            return Err(Error::Hidden);
        }
        Ok(Pending {
            epoch: stamp.0,
            event: super::Event::Input(input),
        })
    }

    pub(super) fn fill(&mut self, bounds: Rect, radius: u32, color: super::theme::Swatch) {
        debug_assert!(
            bounds.x + bounds.width <= self.width && bounds.y + bounds.height <= self.height
        );
        self.tiles.push(Tile {
            bounds,
            radius: radius.min(bounds.width.min(bounds.height) / 2),
            argb: color.argb(self.high_contrast),
        });
    }

    pub(super) fn label(
        &mut self,
        bounds: Rect,
        font: Font,
        color: super::theme::Swatch,
        text: impl Into<String>,
    ) {
        debug_assert!(
            bounds.x + bounds.width <= self.width && bounds.y + bounds.height <= self.height
        );
        self.labels.push(Label {
            bounds,
            font,
            argb: color.argb(self.high_contrast),
            text: text.into(),
        });
    }

    /// Paint the geometric layer into an exact row-major ARGB8888 buffer.
    /// Overlay the plain-text labels after painting. No host calls or allocation.
    pub fn paint(&self, pixels: &mut [u32]) -> Result<(), Error> {
        let (width, height) = self.viewport.physical_size();
        let stride = width as usize;
        if pixels.len() != stride * height as usize {
            return Err(Error::Buffer);
        }
        for tile in &self.tiles {
            let b = self.viewport.physical_rect(tile.bounds);
            let r = ((tile.radius as f64 * self.viewport.scale()).round() as u32)
                .min(b.width.min(b.height) / 2);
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
