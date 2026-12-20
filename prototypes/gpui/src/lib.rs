#![forbid(unsafe_code)]

//! Keep the native constructor behind the desktop probe's feature boundary.

/// Create the windowed application on the main thread. Report Windows startup
/// failures to the caller without exposing native handles or panicking.
#[cfg(feature = "native")]
pub fn application() -> Result<gpui::Application, String> {
    #[cfg(target_os = "windows")]
    {
        let platform = gpui_platform_windows::WindowsPlatform::new(false)
            .map_err(|_| "Windows platform initialization failed".to_owned())?;
        Ok(gpui::Application::with_platform(std::rc::Rc::new(platform)))
    }
    #[cfg(not(target_os = "windows"))]
    {
        Ok(gpui_platform::application())
    }
}
