#![forbid(unsafe_code)]

use std::{env, path::PathBuf};

fn main() {
    assert_eq!(
        env::var("TARGET").as_deref(),
        Ok("x86_64-pc-windows-msvc"),
        "This prototype has only been reviewed for Windows x64 MSVC"
    );
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../gpui/windows.manifest");
    let input = manifest.to_str().expect("manifest path must be Unicode");
    assert!(!input.contains(['\r', '\n']), "invalid manifest path");
    println!("cargo:rerun-if-changed={input}");
    for arg in [
        "/MANIFEST:EMBED",
        "/MANIFESTUAC:NO",
        &format!("/MANIFESTINPUT:{input}"),
    ] {
        println!("cargo:rustc-link-arg-bin=rustide-desktop={arg}");
    }
}
