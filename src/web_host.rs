// SPDX-License-Identifier: MIT
//! Host callbacks imported from JavaScript when compiled to `wasm32`.

#[cfg(target_arch = "wasm32")]
mod imp {
    #[link(wasm_import_module = "env")]
    extern "C" {
        fn js_now_ms() -> f64;
        fn js_ws_send(ptr: *const u8, len: usize);
        fn js_set_cursor(ptr: *const u8, len: usize);
        fn js_set_clipboard(ptr: *const u8, len: usize);
        fn js_set_title(ptr: *const u8, len: usize);
        fn js_bell();
    }

    pub fn now_ms() -> f64 {
        unsafe { js_now_ms() }
    }

    pub fn ws_send(data: &[u8]) {
        unsafe { js_ws_send(data.as_ptr(), data.len()) }
    }

    pub fn set_cursor(css: &str) {
        unsafe { js_set_cursor(css.as_ptr(), css.len()) }
    }

    pub fn set_clipboard(text: &str) {
        unsafe { js_set_clipboard(text.as_ptr(), text.len()) }
    }

    pub fn set_title(title: &str) {
        unsafe { js_set_title(title.as_ptr(), title.len()) }
    }

    pub fn bell() {
        unsafe { js_bell() }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    pub fn now_ms() -> f64 {
        0.0
    }
    pub fn ws_send(_data: &[u8]) {}
    pub fn set_cursor(_css: &str) {}
    pub fn set_clipboard(_text: &str) {}
    pub fn set_title(_title: &str) {}
    pub fn bell() {}
}

pub use imp::*;
