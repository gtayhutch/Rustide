#![forbid(unsafe_code)]
#![windows_subsystem = "windows"]

use std::{num::NonZeroU32, rc::Rc};

use softbuffer::{Context, Surface};
use winit::{
    application::ApplicationHandler,
    dpi::PhysicalSize,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, EventLoop, OwnedDisplayHandle},
    platform::windows::WindowAttributesExtWindows,
    window::{Window, WindowId},
};

fn main() -> Result<(), &'static str> {
    let event_loop = EventLoop::new().map_err(|_| "could not initialize the event loop")?;
    let mut app = App::default();
    event_loop
        .run_app(&mut app)
        .map_err(|_| "window event loop failed")?;
    app.failure.map_or(Ok(()), Err)
}

#[derive(Default)]
struct App {
    client: Option<Client>,
    failure: Option<&'static str>,
}

impl App {
    fn shutdown(&mut self, event_loop: &ActiveEventLoop) {
        self.client = None;
        event_loop.exit();
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.client.is_some() || event_loop.exiting() {
            return;
        }
        match Client::open(event_loop) {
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
        match event {
            WindowEvent::CloseRequested | WindowEvent::Destroyed => self.shutdown(event_loop),
            WindowEvent::Resized(_) => client.window.request_redraw(),
            WindowEvent::RedrawRequested => {
                if let Err(error) = client.paint() {
                    self.failure = Some(error);
                    self.shutdown(event_loop);
                }
            }
            _ => {}
        }
    }
}

// Keep the window alive through surface teardown, all on the event-loop thread.
struct Client {
    surface: Surface<OwnedDisplayHandle, Rc<Window>>,
    window: Rc<Window>,
}

impl Client {
    fn open(event_loop: &ActiveEventLoop) -> Result<Self, &'static str> {
        let attributes = Window::default_attributes()
            .with_title("Rustide")
            .with_visible(false)
            .with_drag_and_drop(false)
            .with_inner_size(PhysicalSize::new(800, 520))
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
        if !client.paint()? {
            return Err("initial window had no drawable area");
        }
        client.window.set_visible(true);
        client.window.request_redraw();
        Ok(client)
    }

    fn paint(&mut self) -> Result<bool, &'static str> {
        let Some(size) = frame_size(self.window.inner_size())? else {
            return Ok(false);
        };
        self.surface
            .resize(size.width, size.height)
            .map_err(|_| "surface resize failed")?;
        let mut pixels = self
            .surface
            .buffer_mut()
            .map_err(|_| "surface buffer unavailable")?;
        pixels.fill(0x00f4_f6f8);
        self.window.pre_present_notify();
        pixels.present().map_err(|_| "frame submission failed")?;
        Ok(true)
    }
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
    Ok(Some(PhysicalSize::new(width, height)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_client_defers_drawing_until_restored() {
        for (width, height) in [(0, 0), (0, 320), (480, 0)] {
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
