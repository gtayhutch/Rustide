//! Translate Windows events for the read-only source demonstration.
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
