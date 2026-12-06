// SPDX-License-Identifier: MIT
//! Detect optional prebuilt `web/crystalx.wasm` so `crystalx --web` can run
//! as a single self-contained binary on a target device.

use std::path::Path;

fn main() {
    println!("cargo:rustc-check-cfg=cfg(has_embedded_wasm)");
    println!("cargo:rerun-if-changed=web/crystalx.wasm");
    println!("cargo:rerun-if-changed=web/index.html");
    println!("cargo:rerun-if-changed=web/app.js");
    if Path::new("web/crystalx.wasm").is_file() {
        println!("cargo:rustc-cfg=has_embedded_wasm");
    }
}
