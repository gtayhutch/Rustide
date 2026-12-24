//! Translate Windows events for presentation, diagram navigation and the caret.
use super::{Text, Workbench, preview};
use rustide_editor::workbench::{CaretCommand, Input, PointAction, Target};
use std::time::{Duration, Instant};
use winit::{
    dpi::PhysicalPosition,
    event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent},
    keyboard::{Key, ModifiersState, NamedKey},
};

type Point = PhysicalPosition<f64>;

#[derive(Default)]
pub(super) struct Controls {
    pub(super) keys: ModifiersState,
    pointer: Option<Point>,
    drag: Option<Point>,
    last: Option<(Instant, Point, u8)>,
}

pub(super) fn movement(key: &Key, ctrl: bool) -> Option<CaretCommand> {
    use CaretCommand::*;
    use NamedKey as N;
    let Key::Named(key) = key else { return None };
    Some(match (key, ctrl) {
        (N::ArrowLeft, false) => Left,
        (N::ArrowRight, false) => Right,
        (N::ArrowLeft, true) => WordLeft,
        (N::ArrowRight, true) => WordRight,
        (N::Home, false) => Home,
        (N::End, false) => End,
        (N::Home, true) => DocumentStart,
        (N::End, true) => DocumentEnd,
        (N::ArrowUp, false) => Up,
        (N::ArrowDown, false) => Down,
        (N::PageUp, false) => PageUp,
        (N::PageDown, false) => PageDown,
        _ => return None,
    })
}

fn close(a: Point, b: Point, scale: f64) -> bool {
    (a.x - b.x).abs() <= 4. * scale && (a.y - b.y).abs() <= 4. * scale
}

impl Controls {
    /// Wheel scrolling can hide the caret while the document still has focus.
    /// Only navigation gets this exception, never an edit or confirmation.
    pub(super) fn reveal_key(&self, ui: &Workbench<'_>, key: &Key) -> bool {
        ui.frame().source_focused()
            && ui.frame().focus().is_none()
            && !self.keys.alt_key()
            && !self.keys.super_key()
            && movement(key, self.keys.control_key()).is_some()
    }

    /// Presentation shortcuts never enqueue text, file commands or approvals.
    pub(super) fn view_key(&mut self, ui: &mut Workbench<'_>, key: &Key, repeat: bool) -> bool {
        use NamedKey as N;
        use rustide_editor::workbench::Key as Command;
        let Key::Named(key) = key else { return false };
        if self.keys.control_key() || self.keys.alt_key() || self.keys.super_key() {
            return false;
        }
        let shift = self.keys.shift_key();
        if *key == N::F8 {
            if !repeat && !shift && ui.frame().stamp().is_ok() && ui.composition().is_none() {
                self.cancel_gesture();
                ui.set_high_contrast(!ui.frame().high_contrast());
                return true;
            }
            return false;
        }
        // Leave Tab, arrows and Escape to typing and modal controls elsewhere.
        if ui.frame().keyboard_pane().is_none() {
            return false;
        }
        let command = match (key, shift) {
            (N::Tab, false) if !repeat => Command::Tab,
            (N::Tab, true) if !repeat => Command::BackTab,
            (N::Escape, false) => Command::Escape,
            (N::ArrowDown, false) => Command::Down,
            (N::ArrowUp, false) => Command::Up,
            (N::PageDown, false) => Command::PageDown,
            (N::PageUp, false) => Command::PageUp,
            (N::Home, false) => Command::Home,
            (N::End, false) => Command::End,
            (N::ArrowLeft, true) => Command::ResizeLeft,
            (N::ArrowRight, true) => Command::ResizeRight,
            (N::Home, true) => Command::ResetDivider,
            _ => return false,
        };
        ui.capture(Input::Key(command))
            .and_then(|p| ui.dispatch(p))
            .is_ok()
    }

    pub(super) fn point(&self, ui: &Workbench<'_>) -> Option<(u32, u32)> {
        let p = self.pointer?;
        ui.frame().viewport().logical_point(p.x, p.y)
    }

    fn switch(&mut self, ui: &mut Workbench<'_>, tab: usize) -> bool {
        if ui.is_typing_view() {
            return false;
        }
        if ui.capture(Input::Cancel).is_err() {
            return false;
        }
        let Ok(page) = preview::source(tab) else {
            return false;
        };
        self.drag = None;
        self.last = None;
        ui.set_source(page);
        true
    }

    pub(super) fn cancel_gesture(&mut self) {
        self.drag = None;
        self.last = None;
    }

    fn press(&mut self, ui: &mut Workbench<'_>, text: &mut Text, now: Instant) -> bool {
        let Some(p) = self.pointer else { return false };
        let view = ui.frame().viewport();
        let Some((x, y)) = view.logical_point(p.x, p.y) else {
            return false;
        };
        if let Some(Target::Tab(i)) = ui.frame().hit(x, y) {
            return self.switch(ui, i);
        }
        let Some((row, x)) = text.source_point(ui, p.x, p.y) else {
            return false;
        };
        let clicks = match self.last {
            Some((time, prev, n))
                if n < 3
                    && now.saturating_duration_since(time) <= Duration::from_millis(500)
                    && close(prev, p, view.scale()) =>
            {
                n + 1
            }
            _ => 1,
        };
        let action = if self.keys.shift_key() {
            PointAction::Extend
        } else {
            match clicks {
                2 => PointAction::Word,
                3 => PointAction::Line,
                _ => PointAction::Place,
            }
        };
        if ui
            .navigate_source(CaretCommand::Point { row, x, action }, false, text)
            .is_err()
        {
            return false;
        }
        self.last = Some((now, p, clicks));
        self.drag = Some(p);
        true
    }

    pub(super) fn input(
        &mut self,
        event: &WindowEvent,
        ui: &mut Workbench<'_>,
        text: &mut Text,
    ) -> bool {
        match event {
            WindowEvent::ModifiersChanged(state) => self.keys = state.state(),
            WindowEvent::Focused(_)
            | WindowEvent::ScaleFactorChanged { .. }
            | WindowEvent::Resized(_) => *self = Self::default(),
            WindowEvent::CursorLeft { .. } => {
                self.pointer = None;
                self.drag = None;
                self.last = None;
                return ui.board_motion(None);
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } if event.state == ElementState::Pressed
                && !self.keys.alt_key()
                && !self.keys.super_key() =>
            {
                self.drag = None;
                self.last = None;
                if self.keys.control_key()
                    && !event.repeat
                    && let Key::Character(s) = &event.logical_key
                {
                    let tab = match s.as_str() {
                        "1" => 0,
                        "2" => 1,
                        "3" => 2,
                        _ => return false,
                    };
                    return self.switch(ui, tab);
                }
                if let Some(cmd) = movement(&event.logical_key, self.keys.control_key()) {
                    return ui.navigate_source(cmd, self.keys.shift_key(), text).is_ok();
                }
            }
            WindowEvent::MouseInput {
                button: MouseButton::Left,
                state,
                ..
            } => {
                self.drag = None;
                if *state == ElementState::Pressed {
                    return self.press(ui, text, Instant::now());
                }
            }
            WindowEvent::CursorMoved { position: p, .. } => {
                self.pointer = Some(*p);
                if ui.board_open() {
                    return ui.board_motion(self.point(ui));
                }
                if let Some(origin) = self.drag
                    && (self.last.is_none() || !close(origin, *p, ui.frame().viewport().scale()))
                {
                    self.last = None;
                    if let Some((row, x)) = text.source_point(ui, p.x, p.y) {
                        return ui
                            .navigate_source(
                                CaretCommand::Point {
                                    row,
                                    x,
                                    action: PointAction::Extend,
                                },
                                false,
                                text,
                            )
                            .is_ok();
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                self.drag = None;
                self.last = None;
                let Some(p) = self.pointer else { return false };
                let view = ui.frame().viewport();
                let Some((x, y)) = view.logical_point(p.x, p.y) else {
                    return false;
                };
                let units = match delta {
                    MouseScrollDelta::LineDelta(_, n) => -f64::from(*n) * 120.,
                    MouseScrollDelta::PixelDelta(p) => -p.y * 120. / (26. * view.scale()),
                }
                .round() as i32;
                if let Ok(pending) = ui.capture(Input::SourceWheel { x, y, units }) {
                    return ui.dispatch(pending).is_ok();
                }
            }
            _ => {}
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustide_editor::workbench::SourceMetrics;
    use winit::event::DeviceId;

    #[test]
    fn contrast_requires_a_fresh_plain_key_and_preserves_keyboard_ownership() {
        use NamedKey as N;
        let facts = preview::analysis().unwrap();
        let mut ui = Workbench::new(&facts, 900, 540).unwrap();
        let mut controls = Controls::default();
        let toggle = Key::Named(N::F8);
        for modifier in [
            ModifiersState::ALT,
            ModifiersState::CONTROL,
            ModifiersState::SHIFT,
            ModifiersState::SUPER,
        ] {
            controls.keys = modifier;
            assert!(!controls.view_key(&mut ui, &toggle, false));
        }
        controls.keys = ModifiersState::empty();
        assert!(!controls.view_key(&mut ui, &toggle, true));
        ui.set_active(false);
        assert!(!controls.view_key(&mut ui, &toggle, false));
        ui.set_active(true);
        assert!(!ui.frame().high_contrast());
        assert!(controls.view_key(&mut ui, &Key::Named(N::Tab), false));
        assert!(controls.view_key(&mut ui, &toggle, false));
        assert!(ui.frame().high_contrast());
        assert_eq!(ui.frame().focus(), Some(Target::Declaration));
        assert!(controls.view_key(&mut ui, &Key::Named(N::ArrowDown), false));
        assert!(matches!(ui.frame().focus(), Some(Target::Dependency(_))));
        controls.keys = ModifiersState::SHIFT;
        assert!(controls.view_key(&mut ui, &Key::Named(N::Tab), false));
        assert_eq!(ui.frame().focus(), Some(Target::Service(0)));
        ui.invalidate_surface();
        controls.keys = ModifiersState::empty();
        assert!(!controls.view_key(&mut ui, &toggle, false));
    }

    #[test]
    fn hidden_caret_keeps_document_focus_and_only_navigation_can_reveal_it() {
        let mut ui = Workbench::from_source(preview::source(2).unwrap(), 680, 360).unwrap();
        let mut text = Text::load().unwrap();
        let mut controls = Controls::default();
        let down = Key::Named(NamedKey::ArrowDown);
        ui.set_high_contrast(true);
        let wheel = ui
            .capture(Input::SourceWheel {
                x: 200,
                y: 200,
                units: 1200,
            })
            .unwrap();
        ui.dispatch(wheel).unwrap();
        assert!(ui.frame().focus().is_none());
        assert!(ui.frame().source_focused());
        assert!(controls.reveal_key(&ui, &down));
        assert!(!controls.reveal_key(&ui, &Key::Named(NamedKey::Enter)));
        assert!(!controls.reveal_key(&ui, &Key::Character("x".into())));
        assert!(!controls.view_key(&mut ui, &Key::Named(NamedKey::Tab), false));
        let mut pixels = vec![0; 680 * 360];
        ui.frame().paint(&mut pixels).unwrap();
        assert_eq!(pixels[110 * 680 + 190], 0xffffdc00);
        ui.set_active(false);
        ui.frame().paint(&mut pixels).unwrap();
        assert!(!pixels.contains(&0xffffdc00));
        assert!(!controls.reveal_key(&ui, &down));
        ui.set_active(true);
        ui.navigate_source(movement(&down, false).unwrap(), false, &mut text)
            .unwrap();
        assert!(matches!(ui.frame().focus(), Some(Target::SourceLine(_))));
    }

    #[test]
    fn clicks_drag_and_focus_loss_have_separate_lifetimes() {
        let mut ui = Workbench::from_source(preview::source(0).unwrap(), 1040, 610).unwrap();
        let mut text = Text::load().unwrap();
        let mut controls = Controls::default();
        let now = Instant::now();
        let pointer = |x| WindowEvent::CursorMoved {
            device_id: DeviceId::dummy(),
            position: Point::new(x, 127.),
        };
        let press = WindowEvent::MouseInput {
            device_id: DeviceId::dummy(),
            state: ElementState::Pressed,
            button: MouseButton::Left,
        };
        let release = WindowEvent::MouseInput {
            device_id: DeviceId::dummy(),
            state: ElementState::Released,
            button: MouseButton::Left,
        };
        let row = ui.source_row(0).unwrap();
        let next = row.next;
        let stop = |n| rustide_editor::workbench::CaretStop {
            byte: n,
            trailing: false,
        };
        let x = 108. + f64::from(text.x(row, stop(2)));
        let end = 108. + f64::from(text.x(row, stop(6)));
        controls.input(&pointer(x), &mut ui, &mut text);
        for (i, range) in [2..2, 0..7, 0..next].into_iter().enumerate() {
            assert!(controls.press(
                &mut ui,
                &mut text,
                now + Duration::from_millis(i as u64 * 120)
            ));
            controls.input(&release, &mut ui, &mut text);
            assert_eq!(ui.source_position().unwrap().selection(), range);
        }
        assert!(controls.input(&press, &mut ui, &mut text));
        assert!(controls.input(&pointer(end), &mut ui, &mut text));
        assert_eq!(ui.source_position().unwrap().selection(), 2..6);
        controls.input(&WindowEvent::Focused(false), &mut ui, &mut text);
        assert!(!controls.input(&pointer(x), &mut ui, &mut text));
        assert_eq!(ui.source_position().unwrap().selection(), 2..6);
    }
}
