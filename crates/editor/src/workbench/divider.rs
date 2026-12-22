//! A captured divider can only change pane geometry. It cannot activate a row.
use super::{Arc, Frame, Input, Key, PaneLayout, Rect, Workbench};

// Leave both compact card text and service range badges usable.
const MIN_SERVICES: u32 = 160;
const MIN_CANVAS: u32 = 288;
const STEP: u32 = 16;

/// The vertical separator's hit band and accessible range in logical units.
/// The value is the width of the services pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Divider {
    pub bounds: Rect,
    pub position: u32,
    pub minimum: u32,
    pub maximum: u32,
    pub default_position: u32,
}

impl Divider {
    pub(super) fn new(width: u32, height: u32, preferred: Option<u32>) -> Self {
        let default_position = width.div_ceil(4).clamp(182, 292);
        let maximum = width - MIN_CANVAS;
        let position = preferred
            .unwrap_or(default_position)
            .clamp(MIN_SERVICES, maximum);
        Self {
            bounds: Rect::new(position - 4, 56, 9, height - 92),
            position,
            minimum: MIN_SERVICES,
            maximum,
            default_position,
        }
    }
}

impl Frame {
    pub fn divider(&self) -> Divider {
        self.divider
    }

    pub fn hit_divider(&self, x: u32, y: u32) -> bool {
        self.keyboard_pane().is_some() && self.display.ready() && self.divider.bounds.contains(x, y)
    }
}

pub(super) struct Drag {
    pub(super) epoch: Arc<()>,
    grab: u32,
    start: Divider,
    panes: [PaneLayout; 2],
    visible_focus: bool,
}

impl Workbench<'_> {
    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub(super) fn start_drag(&mut self, grab: u32) {
        self.drag = Some(Drag {
            epoch: self.frame.epoch.clone(),
            grab,
            start: self.frame.divider(),
            panes: self.frame.panes,
            visible_focus: self.frame.focus().is_some(),
        });
        self.refresh();
    }

    pub(super) fn cancel_drag(&mut self) {
        if let Some(drag) = self.drag.take() {
            self.frame.divider = drag.start;
            self.frame.panes = drag.panes;
        }
    }

    pub(super) fn drag_event(&mut self, input: Input) {
        let x = match input {
            Input::Move { x } => i64::from(x),
            Input::Release { x, .. } => i64::from(x),
            _ => {
                self.cancel_drag();
                self.refresh();
                return;
            }
        };
        let drag = self.drag.as_ref().expect("captured gesture");
        let d = drag.start;
        let position = (i64::from(d.position) + x - i64::from(drag.grab))
            .clamp(i64::from(d.minimum), i64::from(d.maximum)) as u32;
        let release = matches!(input, Input::Release { .. });
        if !release && position == self.frame.divider.position {
            return;
        }
        // Derive every preview from the original view, avoiding drift across
        // compact/wide layout changes or dozens of coalesced motion events.
        self.frame.panes = drag.panes;
        let visible = drag.visible_focus;
        if release {
            if position != d.position {
                self.preferred = Some(position);
            }
            self.drag = None;
        }
        self.reflow(Some(position), visible);
        self.refresh();
    }

    pub(super) fn resize_key(&mut self, key: Key) {
        let d = self.frame.divider;
        self.preferred = match key {
            Key::ResizeLeft if d.position > d.minimum => {
                Some(d.position.saturating_sub(STEP).max(d.minimum))
            }
            Key::ResizeRight if d.position < d.maximum => Some((d.position + STEP).min(d.maximum)),
            Key::ResetDivider => None,
            _ => return,
        };
        self.reflow(self.preferred, self.frame.focus().is_some());
    }

    fn reflow(&mut self, preferred: Option<u32>, visible: bool) {
        self.frame.relayout(preferred);
        if visible {
            self.show_focus();
        }
    }
}
