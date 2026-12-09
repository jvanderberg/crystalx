// SPDX-License-Identifier: MIT
//! Host callbacks imported from JavaScript when compiled to `wasm32`.
//!
//! Surface `0` is the terminal; any non-zero `surface_id` is the X11 top-level
//! window id rendered in its own browser tab (or inline when popups are
//! blocked).

#[cfg(target_arch = "wasm32")]
mod imp {
    #[link(wasm_import_module = "env")]
    extern "C" {
        fn js_now_ms() -> f64;
        fn js_ws_send(ptr: *const u8, len: usize);
        fn js_set_clipboard(ptr: *const u8, len: usize);
        fn js_bell();
        fn js_surface_open(surface_id: u32, title_ptr: *const u8, title_len: usize);
        fn js_surface_close(surface_id: u32);
        fn js_surface_title(surface_id: u32, title_ptr: *const u8, title_len: usize);
        fn js_surface_cursor(surface_id: u32, css_ptr: *const u8, css_len: usize);
        fn js_surface_focus(surface_id: u32);
    }

    pub fn now_ms() -> f64 {
        unsafe { js_now_ms() }
    }

    pub fn ws_send(data: &[u8]) {
        unsafe { js_ws_send(data.as_ptr(), data.len()) }
    }

    pub fn set_clipboard(text: &str) {
        unsafe { js_set_clipboard(text.as_ptr(), text.len()) }
    }

    pub fn bell() {
        unsafe { js_bell() }
    }

    pub fn surface_open(surface_id: u32, title: &str) {
        unsafe { js_surface_open(surface_id, title.as_ptr(), title.len()) }
    }

    pub fn surface_close(surface_id: u32) {
        unsafe { js_surface_close(surface_id) }
    }

    pub fn surface_title(surface_id: u32, title: &str) {
        unsafe { js_surface_title(surface_id, title.as_ptr(), title.len()) }
    }

    pub fn surface_cursor(surface_id: u32, css: &str) {
        unsafe { js_surface_cursor(surface_id, css.as_ptr(), css.len()) }
    }

    pub fn surface_focus(surface_id: u32) {
        unsafe { js_surface_focus(surface_id) }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    pub fn now_ms() -> f64 {
        0.0
    }
    pub fn ws_send(_data: &[u8]) {}
    pub fn set_clipboard(_text: &str) {}
    pub fn bell() {}
    pub fn surface_open(_surface_id: u32, _title: &str) {}
    pub fn surface_close(_surface_id: u32) {}
    pub fn surface_title(_surface_id: u32, _title: &str) {}
    pub fn surface_cursor(_surface_id: u32, _css: &str) {}
    pub fn surface_focus(_surface_id: u32) {}
}

pub use imp::*;
