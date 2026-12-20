#![forbid(unsafe_code)]

//! Embed the process manifest in the executable that owns the window.
//! Host tools are selected by the MSVC linker, with no resource compiler helper.

use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo::rerun-if-changed=windows.manifest");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    assert_eq!(
        env::var("CARGO_CFG_TARGET_ENV").as_deref(),
        Ok("msvc"),
        "the Windows probe requires the MSVC manifest linker"
    );
    let path = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("Cargo package root"))
        .join("windows.manifest");
    let input = path.to_str().expect("manifest path must be Unicode");
    assert!(!input.contains(['\r', '\n']), "invalid manifest path");

    // Supply the privilege declaration exactly once. A missing input must fail the link.
    for arg in [
        "/MANIFEST:EMBED",
        "/MANIFESTUAC:NO",
        &format!("/MANIFESTINPUT:{input}"),
    ] {
        println!("cargo::rustc-link-arg-bin=rustide-gpui-probe={arg}");
    }
}
