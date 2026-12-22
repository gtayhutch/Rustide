#![forbid(unsafe_code)]
#![windows_subsystem = "windows"]

mod preview;

use std::{num::NonZeroU32, rc::Rc};

use rustide_editor::workbench::Workbench;
use softbuffer::{Context, Surface};
use winit::{
    application::ApplicationHandler,
    dpi::PhysicalSize,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, EventLoop, OwnedDisplayHandle},
    platform::windows::WindowAttributesExtWindows,
    window::{Window, WindowId},
};

const INITIAL: PhysicalSize<u32> = PhysicalSize::new(1040, 610);

fn main() -> Result<(), &'static str> {
    // One immutable synthetic analysis outlives the entire event loop.
    let facts = preview::analysis()?;
    let mut app = App {
        workbench: preview::workbench(&facts, INITIAL)?,
        client: None,
        failure: None,
    };
    let event_loop = EventLoop::new().map_err(|_| "could not initialize the event loop")?;
    event_loop
        .run_app(&mut app)
        .map_err(|_| "window event loop failed")?;
    app.failure.map_or(Ok(()), Err)
}

struct App<'a> {
    workbench: Workbench<'a>,
    client: Option<Client>,
    failure: Option<&'static str>,
}

impl App<'_> {
    fn shutdown(&mut self, event_loop: &ActiveEventLoop) {
        self.client = None;
        event_loop.exit();
    }
}

impl ApplicationHandler for App<'_> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.client.is_some() || event_loop.exiting() {
            return;
        }
        match Client::open(event_loop, &mut self.workbench) {
            Ok(client) => self.client = Some(client),
            Err(error) => {
                self.failure = Some(error);
                self.shutdown(event_loop);
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(client) = &mut self.client else {
            return;
        };
        if client.window.id() != id {
            return;
        }
        let result = match event {
            WindowEvent::CloseRequested | WindowEvent::Destroyed => {
                return self.shutdown(event_loop);
            }
            WindowEvent::Resized(size) => {
                client.window.request_redraw();
                fit(&mut self.workbench, size).map(|_| ())
            }
            WindowEvent::Focused(active) => {
                self.workbench.set_active(active);
                client.window.request_redraw();
                Ok(())
            }
            WindowEvent::RedrawRequested => client.paint(&mut self.workbench).map(|_| ()),
            _ => return,
        };
        if let Err(error) = result {
            self.failure = Some(error);
            self.shutdown(event_loop);
        }
    }
}

// Keep the window alive through surface teardown, all on the event-loop thread.
struct Client {
    surface: Surface<OwnedDisplayHandle, Rc<Window>>,
    window: Rc<Window>,
}

impl Client {
    fn open(event_loop: &ActiveEventLoop, ui: &mut Workbench<'_>) -> Result<Self, &'static str> {
        let attributes = Window::default_attributes()
            .with_title("Rustide")
            .with_visible(false)
            .with_drag_and_drop(false)
            .with_inner_size(INITIAL)
            .with_min_inner_size(PhysicalSize::new(480, 320))
            .with_max_inner_size(PhysicalSize::new(3840, 2160));
        // Window creation must be the first COM user on this fresh main thread.
        // winit 0.30.13's taskbar code assumes COM initialization succeeded.
        let window = Rc::new(
            event_loop
                .create_window(attributes)
                .map_err(|_| "window creation failed")?,
        );
        let context = Context::new(event_loop.owned_display_handle())
            .map_err(|_| "display context creation failed")?;
        let surface =
            Surface::new(&context, Rc::clone(&window)).map_err(|_| "surface creation failed")?;
        let mut client = Self { surface, window };
        ui.set_active(client.window.has_focus());
        if !client.paint(ui)? {
            return Err("initial window had no stable drawable area");
        }
        client.window.set_visible(true);
        client.window.request_redraw();
        Ok(client)
    }

    fn paint(&mut self, ui: &mut Workbench<'_>) -> Result<bool, &'static str> {
        // Resize events can lag the actual client area, including on restore.
        let Some(size) = fit(ui, self.window.inner_size())? else {
            return Ok(false);
        };
        self.surface
            .resize(size.width, size.height)
            .map_err(|_| "surface resize failed")?;
        let pixels = self
            .surface
            .buffer_mut()
            .map_err(|_| "surface buffer unavailable")?;
        let stable = preview::paint(ui, pixels, |buffer| {
            self.window.pre_present_notify();
            buffer.present().map_err(|_| "frame submission failed")?;
            Ok(self.window.inner_size())
        })?;
        if !stable {
            self.window.request_redraw();
        }
        Ok(stable)
    }
}

fn fit(
    ui: &mut Workbench<'_>,
    size: PhysicalSize<u32>,
) -> Result<Option<PhysicalSize<NonZeroU32>>, &'static str> {
    let extent = frame_size(size)?;
    if extent.is_none() {
        ui.invalidate_surface();
    } else if ui.frame().size() != (size.width, size.height) {
        ui.resize(size.width, size.height)
            .map_err(|_| "workbench resize failed")?;
    }
    Ok(extent)
}

fn frame_size(size: PhysicalSize<u32>) -> Result<Option<PhysicalSize<NonZeroU32>>, &'static str> {
    let (Some(width), Some(height)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
    else {
        return Ok(None);
    };
    // Apply the editor frame budget even if the OS bypasses the resize limits.
    if size.width > 4096 || size.height > 4096 || size.width * size.height > 3840 * 2160 {
        return Err("window exceeds the prototype frame budget");
    }
    if size.width < 480 || size.height < 320 {
        return Ok(None);
    }
    Ok(Some(PhysicalSize::new(width, height)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustide_editor::workbench::{Error, Input, Key, Pane, Target};

    const ENTER: Input = Input::Key(Key::Enter);

    fn render(ui: &mut Workbench<'_>, size: PhysicalSize<u32>) -> Vec<u32> {
        let mut pixels = vec![u32::MAX; (size.width * size.height) as usize];
        assert!(preview::paint(ui, pixels.as_mut_slice(), |_| Ok(size)).unwrap());
        pixels
    }

    #[test]
    fn native_pixels_match_the_workbench_on_resize_and_clean_exposure() {
        let facts = preview::analysis().unwrap();
        let mut ui = preview::workbench(&facts, INITIAL).unwrap();
        for size in [
            INITIAL,
            PhysicalSize::new(480, 320),
            PhysicalSize::new(900, 690),
        ] {
            assert!(fit(&mut ui, size).unwrap().is_some());
            assert_eq!(ui.capture(ENTER).err(), Some(Error::Unpresented));
            let pixels = render(&mut ui, size);
            let frame = ui.frame();
            let tabs: Vec<_> = frame
                .items()
                .iter()
                .filter_map(|item| match item.target {
                    Target::Tab(i) => Some((i, item.selected)),
                    _ => None,
                })
                .collect();
            assert_eq!(tabs, [(0, false), (1, true), (2, false), (3, false)]);
            let left = frame.pane(Pane::Services);
            let right = frame.pane(Pane::Dependencies);
            assert_eq!((left.total(), right.total()), (7, 4));
            assert_eq!(left.bounds().width + 1, right.bounds().x);
            assert_eq!(right.bounds().x + right.bounds().width, size.width);
            assert_eq!(right.bounds().height + 92, size.height);
            let mut expected = vec![0; pixels.len()];
            frame.paint(&mut expected).unwrap();
            assert!(
                pixels
                    .iter()
                    .zip(expected)
                    .all(|(&p, argb)| p == argb & 0x00ff_ffff)
            );
            assert!(pixels.contains(&0x70c5a5)); // active tab
            assert!(pixels.contains(&0xb04421)); // unsaved marker
            let old = ui.capture(ENTER).unwrap();
            assert!(render(&mut ui, size) == pixels);
            assert_eq!(ui.dispatch(old).err(), Some(Error::Stale));
        }
    }

    #[test]
    fn a_changed_client_or_failed_submission_cannot_confirm_the_frame() {
        let facts = preview::analysis().unwrap();
        let mut ui = preview::workbench(&facts, INITIAL).unwrap();
        let mut pixels = vec![0; (INITIAL.width * INITIAL.height) as usize];
        let changed = PhysicalSize::new(INITIAL.height, INITIAL.width);
        assert_eq!(
            preview::paint(&mut ui, pixels.as_mut_slice(), |_| Ok(changed)),
            Ok(false)
        );
        assert_eq!(ui.capture(ENTER).err(), Some(Error::Unpresented));
        fit(&mut ui, changed).unwrap();
        render(&mut ui, changed);
        assert!(ui.capture(ENTER).is_ok());
        assert_eq!(
            preview::paint(&mut ui, pixels, |_| Err("copy failed")),
            Err("copy failed")
        );
        assert_eq!(ui.capture(ENTER).err(), Some(Error::Unpresented));
        assert!(preview::paint(&mut ui, vec![0; 8], |_| panic!("short buffer submitted")).is_err());
        assert_eq!(ui.capture(ENTER).err(), Some(Error::Unpresented));
    }

    #[test]
    fn restore_and_focus_changes_require_new_paint() {
        let facts = preview::analysis().unwrap();
        let mut ui = preview::workbench(&facts, INITIAL).unwrap();
        let original = render(&mut ui, INITIAL);
        assert!(fit(&mut ui, PhysicalSize::new(0, 0)).unwrap().is_none());
        fit(&mut ui, INITIAL).unwrap();
        assert_eq!(ui.capture(ENTER).err(), Some(Error::Unpresented));
        assert!(render(&mut ui, INITIAL) == original);
        ui.set_active(false);
        render(&mut ui, INITIAL);
        assert_eq!(ui.capture(ENTER).err(), Some(Error::Inactive));
        ui.set_active(true);
        assert_eq!(ui.capture(ENTER).err(), Some(Error::Unpresented));
        render(&mut ui, INITIAL);
        assert!(ui.capture(ENTER).is_ok());
    }

    #[test]
    fn empty_client_defers_drawing_until_restored() {
        for (width, height) in [(0, 0), (0, 320), (480, 0), (479, 320), (480, 319)] {
            assert_eq!(frame_size(PhysicalSize::new(width, height)), Ok(None));
        }
        let restored = frame_size(PhysicalSize::new(480, 320)).unwrap().unwrap();
        assert_eq!((restored.width.get(), restored.height.get()), (480, 320));
    }

    #[test]
    fn rejects_oversized_frames_before_allocating() {
        assert!(frame_size(PhysicalSize::new(3840, 2160)).is_ok());
        assert!(frame_size(PhysicalSize::new(4096, 4096)).is_err());
        assert!(frame_size(PhysicalSize::new(u32::MAX, 1)).is_err());
    }
}
