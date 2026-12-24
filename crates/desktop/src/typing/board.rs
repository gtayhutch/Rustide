//! One synthetic board in the project worker's existing private store.
use super::{Host, Reply, Workbench, controls::Controls, project::modal};
use rustide_editor::{
    planning::{CheckState, MoveResult, Plan, PlanError, Stage},
    workbench::{Input, Key, board::Request},
    workspace::{RecoveryWorker, Session},
};
use winit::{
    event::{ElementState, MouseButton, WindowEvent},
    keyboard::{Key as Logical, ModifiersState},
};

// Only the explicit Board command can prepare this sample. No plan is
// published on opening, and no sample task starts a review or opens a file.
fn load(s: &mut Session) -> Result<(Box<Plan>, bool), PlanError> {
    let mut p = s.plan()?;
    if p.has_interrupted_write() {
        return Err(PlanError::RecoveryRequired);
    }
    if p.needs_migration() {
        return Err(PlanError::MigrationRequired);
    }
    // A saved service annotation may predate the very first board visit.
    let sample = p.tasks().is_empty();
    if sample {
        for (stage, title, goal, check) in [
            (
                Stage::Backlog,
                "Startup notes",
                "Describe what happens on a cold start.",
                "Include the retry policy",
            ),
            (
                Stage::Backlog,
                "Cache limits",
                "Set a cap for cached responses.",
                "Check eviction at the limit",
            ),
            (
                Stage::Ready,
                "Service logs",
                "Keep private data out of logs.",
                "Test redaction",
            ),
            (
                Stage::Ready,
                "Retry limits",
                "Bound the total startup delay.",
                "Check the timeout",
            ),
            (
                Stage::InProgress,
                "Health probe",
                "Add a database health check.",
                "Check the failure path",
            ),
            (
                Stage::Review,
                "Database startup",
                "Wait for a healthy database.",
                "Review the condition",
            ),
        ] {
            let id = p.create(title, goal)?;
            let mut task = p.task_mut(id)?;
            task.add_check(check)?;
            if stage == Stage::Review {
                task.set_blocker(Some("Waiting for probe results"))?;
                task.set_check(0, CheckState::Verified)?;
                task.add_check("Test a cold start")?;
                task.set_check(1, CheckState::Unresolved("No probe result yet".into()))?;
                task.add_check("Review the startup log")?;
            }
            if stage != Stage::Backlog {
                let focus = p.focus_card(id)?;
                let end = p.column(stage).len();
                if !matches!(
                    p.move_card(focus.drop_at(stage, end))?,
                    MoveResult::Moved(_)
                ) {
                    return Err(PlanError::InvalidDrop);
                }
            }
        }
    }
    Ok((Box::new(p), sample))
}

pub(super) fn resolve(worker: &RecoveryWorker, job: Request) -> Result<Reply, &'static str> {
    worker
        .submit(move |s| match job {
            Request::Load => match load(s) {
                Ok((plan, sample)) => Reply::Board(Some(plan), false, sample),
                Err(_) => Reply::Board(None, false, false),
            },
            Request::Save(mut p) => {
                let failed = s.save_plan(&mut p).is_err();
                Reply::Board(Some(p), failed, false)
            }
        })
        .map_err(|_| "planning worker unavailable")?
        .recv()
        .map_err(|_| "planning worker stopped")
}

fn key(logical: &Logical, keys: ModifiersState, repeat: bool) -> Option<Key> {
    if repeat {
        return None;
    }
    use rustide_editor::workbench::board::Control as C;
    if keys.is_empty() {
        match logical {
            Logical::Named(winit::keyboard::NamedKey::F5) => return Some(Key::Board(C::Refresh)),
            Logical::Named(winit::keyboard::NamedKey::F12) => {
                return Some(Key::Board(C::ShowSource));
            }
            _ => {}
        }
    }
    if keys == ModifiersState::CONTROL
        && let Logical::Character(c) = logical
    {
        return Some(Key::Board(match c.as_str() {
            "m" | "M" => C::Map,
            "n" | "N" => C::New,
            "t" | "T" => C::Convert,
            "p" | "P" => C::Place,
            "l" | "L" => C::Link,
            "r" | "R" => C::Reset,
            "0" => C::Center,
            "=" | "+" => C::ZoomIn,
            "-" => C::ZoomOut,
            "s" | "S" => return Some(Key::Save),
            _ => return None,
        }));
    }
    if keys == ModifiersState::SHIFT || keys == ModifiersState::CONTROL {
        use winit::keyboard::NamedKey as N;
        let delta = match logical {
            Logical::Named(N::ArrowUp) => Some((0, -1)),
            Logical::Named(N::ArrowDown) => Some((0, 1)),
            Logical::Named(N::ArrowLeft) => Some((-1, 0)),
            Logical::Named(N::ArrowRight) => Some((1, 0)),
            _ => None,
        };
        if let Some((x, y)) = delta {
            return Some(Key::Board(if keys.shift_key() {
                C::Nudge(x, y)
            } else {
                C::Pan(x, y)
            }));
        }
    }
    if keys.is_empty()
        || keys == ModifiersState::SHIFT
            && *logical == Logical::Named(winit::keyboard::NamedKey::Tab)
    {
        return modal(logical, keys.shift_key(), false);
    }
    None
}

impl Host {
    pub(super) fn board_input(
        &mut self,
        event: &WindowEvent,
        controls: &mut Controls,
        ui: &mut Workbench<'_>,
    ) -> bool {
        let input = match event {
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } if event.state == ElementState::Pressed => {
                let named = key(&event.logical_key, controls.keys, event.repeat);
                if named == Some(Key::Backspace) && !self.waiting() && !self.closing {
                    ui.erase_board_char(crate::text::selectable);
                    return true;
                }
                named.map(Input::Key).or_else(|| {
                    if controls.keys.intersects(
                        ModifiersState::CONTROL | ModifiersState::ALT | ModifiersState::SUPER,
                    ) {
                        return None;
                    }
                    let mut chars = event.text.as_deref()?.chars();
                    let c = chars.next()?;
                    (chars.next().is_none() && !c.is_control()).then_some(Input::Text(c))
                })
            }
            WindowEvent::KeyboardInput { .. } | WindowEvent::Ime(_) => None,
            WindowEvent::MouseInput {
                button: MouseButton::Left,
                state,
                ..
            } => {
                let (x, y) = controls.point(ui).unwrap_or((u32::MAX, u32::MAX));
                Some(if *state == ElementState::Pressed {
                    Input::Press { x, y }
                } else {
                    Input::Release { x, y }
                })
            }
            _ => return false,
        };
        if let Some(input) = input
            && !self.waiting()
            && !self.closing
        {
            controls.cancel_gesture();
            let _ = self.files.dispatch(ui, input);
        }
        true
    }
}

#[test]
fn map_shortcuts_leave_altgr_and_repeated_actions_alone() {
    use rustide_editor::workbench::board::Control;
    use winit::keyboard::NamedKey;
    let ctrl = ModifiersState::CONTROL;
    for (letter, c) in [
        ("m", Control::Map),
        ("l", Control::Link),
        ("t", Control::Convert),
        ("p", Control::Place),
        ("0", Control::Center),
        ("=", Control::ZoomIn),
        ("-", Control::ZoomOut),
    ] {
        let logical = Logical::Character(letter.into());
        assert_eq!(key(&logical, ctrl, false), Some(Key::Board(c)));
        assert_eq!(key(&logical, ctrl | ModifiersState::ALT, false), None);
        assert_eq!(key(&logical, ctrl, true), None);
    }
    let right = Logical::Named(NamedKey::ArrowRight);
    assert_eq!(
        key(&right, ctrl, false),
        Some(Key::Board(Control::Pan(1, 0)))
    );
    assert_eq!(
        key(&right, ModifiersState::SHIFT, false),
        Some(Key::Board(Control::Nudge(1, 0)))
    );
    assert_eq!(
        key(&right, ModifiersState::empty(), false),
        Some(Key::Right)
    );
}
