#![forbid(unsafe_code)]

//! Startup probe only. The editing window belongs to M0.4a.
#[cfg(feature = "native")]
fn main() -> Result<(), String> {
    rustide_gpui_probe::application()?.run(|app| app.quit());
    Ok(())
}

// Exercise the same linker instructions without initializing a graphics stack.
#[cfg(not(feature = "native"))]
fn main() {
    println!("Manifest verification only. Native backend disabled.");
}
