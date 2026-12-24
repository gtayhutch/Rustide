//! Resolve opaque colors at layout time, before rasterization and glyph blending.
use super::{Frame, Rect, Target, Workbench};

/// Every draw call must specify a contrasting alternative. Both are RGB.
#[derive(Clone, Copy)]
pub(super) struct Swatch(pub u32, pub u32);

impl Swatch {
    pub(super) fn argb(self, high: bool) -> u32 {
        0xff00_0000 | if high { self.1 } else { self.0 }
    }
}

pub(super) const INK: Swatch = Swatch(0x182e33, 0x000000);
pub(super) const GREEN: Swatch = Swatch(0x09675f, 0x002565);
pub(super) const PAPER: Swatch = Swatch(0xf9faf7, 0xffffff);
pub(super) const MUTED: Swatch = Swatch(0x526965, 0x182238);
pub(super) const SELECTED: Swatch = Swatch(0xd9efe7, 0xffed92);
pub(super) const CHROME_BUTTON: Swatch = Swatch(0x2c4f52, 0x172442);
pub(super) const ON_DARK: Swatch = Swatch(0xa4e1c8, 0xffffff);
pub(super) const PEACH: Swatch = Swatch(0xffac7e, 0xffdf45);

impl Frame {
    pub fn high_contrast(&self) -> bool {
        self.high_contrast
    }

    fn outline(&mut self, b: Rect, width: u32, color: Swatch) {
        let Rect {
            x,
            y,
            width: w,
            height: h,
        } = b;
        if w < 2 * width || h < 2 * width {
            return;
        }
        for side in [
            Rect::new(x, y, w, width),
            Rect::new(x, y + h - width, w, width),
            Rect::new(x, y, width, h),
            Rect::new(x + w - width, y, width, h),
        ] {
            self.fill(side, 0, color);
        }
    }
}

impl Workbench<'_> {
    /// Change presentation without dispatching a command or dismissing a prompt.
    /// As with any new frame, retire earlier pointer presses and captured actions.
    pub fn set_high_contrast(&mut self, high: bool) {
        if self.frame.high_contrast != high {
            #[cfg(feature = "local-files")]
            self.cancel_board_action();
            self.frame.high_contrast = high;
            self.pressed = None;
            self.cancel_drag();
            self.refresh();
        }
    }

    pub(super) fn draw_focus(&mut self) {
        let f = &mut self.frame;
        if f.high_contrast {
            // Keep adjacent controls distinct even when their fills coincide.
            for i in 0..f.items.len() {
                let item = &f.items[i];
                if !matches!(item.target, Target::SourceLine(_)) && f.focus != Some(item.target) {
                    f.outline(item.bounds, 1, Swatch(0x707070, 0x707070));
                }
            }
        }
        let Some(target) = f.focus else { return };
        // The document owns focus as a unit, including when the caret is out
        // of view. A hidden diagram row keeps pane focus but cannot be invoked.
        let bounds = if f.source_focused() {
            self.source.as_ref().map(|s| s.viewport(f.size()).bounds())
        } else {
            f.items
                .iter()
                .find(|i| i.target == target)
                .map(|i| i.bounds)
                .or_else(|| f.keyboard_pane().map(|p| f.pane(p).bounds()))
        };
        if let Some(b) = bounds
            && b.width >= 8
            && b.height >= 8
        {
            f.outline(b, 2, Swatch(0x003bb5, 0x000000));
            f.outline(
                b.inset(2),
                if f.high_contrast { 2 } else { 1 },
                Swatch(0xffffff, 0xffdc00),
            );
        }
    }
}
