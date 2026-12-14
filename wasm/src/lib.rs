// SPDX-License-Identifier: MIT
//! C-ABI WebAssembly entry points for crystalX in the browser. Zero
//! `wasm-bindgen` required: JavaScript instantiates the `.wasm` module
//! directly and reads each surface's RGBA framebuffer out of linear memory.
//!
//! Surface `0` is the terminal; each non-zero surface id is a top-level X11
//! window. Browser JS owns tab/window chrome and placement.

use crystalx::web_app::WebApp;
use std::cell::RefCell;

thread_local! {
    static APP: RefCell<Option<WebApp>> = const { RefCell::new(None) };
}

fn with_app<R>(f: impl FnOnce(&mut WebApp) -> R) -> Option<R> {
    APP.with(|cell| cell.borrow_mut().as_mut().map(f))
}

#[no_mangle]
pub extern "C" fn wasm_alloc(len: usize) -> *mut u8 {
    if len == 0 {
        return std::ptr::null_mut();
    }
    let mut buf = Vec::<u8>::with_capacity(len);
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr
}

/// # Safety
/// `ptr` must have been allocated by [`wasm_alloc`] with `len`.
#[no_mangle]
pub unsafe extern "C" fn wasm_free(ptr: *mut u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        drop(Vec::from_raw_parts(ptr, 0, len));
    }
}

#[no_mangle]
pub extern "C" fn wasm_init(w: f64, h: f64, scale: i32) {
    APP.with(|cell| {
        *cell.borrow_mut() = Some(WebApp::new(w, h, scale));
    });
}

/// # Safety
/// `ptr` must be valid for reads of `len` bytes in Wasm linear memory.
#[no_mangle]
pub unsafe extern "C" fn wasm_ws_msg(ptr: *const u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    let slice = std::slice::from_raw_parts(ptr, len);
    with_app(|a| a.on_ws_msg(slice));
}

#[no_mangle]
pub extern "C" fn wasm_ws_closed() {
    with_app(|a| a.on_ws_closed());
}

#[no_mangle]
pub extern "C" fn wasm_surface_resize(sid: u32, w: f64, h: f64) {
    with_app(|a| a.resize_surface(sid, w, h));
}

#[no_mangle]
pub extern "C" fn wasm_surface_close(sid: u32) {
    with_app(|a| a.close_surface(sid));
}

#[no_mangle]
pub extern "C" fn wasm_surface_mouse_move(sid: u32, x: f64, y: f64) {
    with_app(|a| a.on_mouse_move(sid, x, y));
}

#[no_mangle]
pub extern "C" fn wasm_surface_mouse_button(sid: u32, btn: u8, pressed: u8, mods: u8) {
    with_app(|a| a.on_mouse_button(sid, btn, pressed != 0, mods));
}

#[no_mangle]
pub extern "C" fn wasm_surface_select(sid: u32, mode: u8, mods: u8) -> u32 {
    with_app(|a| u32::from(a.on_select_click(sid, mode, mods))).unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn wasm_surface_copy(sid: u32) -> u32 {
    with_app(|a| if a.copy_selection(sid) { 1 } else { 0 }).unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn wasm_surface_wheel(sid: u32, dx: f64, dy: f64, mods: u8) {
    with_app(|a| a.on_wheel(sid, dx, dy, mods));
}

/// # Safety
/// `code_ptr`/`key_ptr` must be null or valid for `code_len`/`key_len` bytes.
#[no_mangle]
pub unsafe extern "C" fn wasm_surface_key(
    sid: u32,
    code_ptr: *const u8,
    code_len: usize,
    key_ptr: *const u8,
    key_len: usize,
    pressed: u8,
    repeat: u8,
    mods: u8,
) {
    let code = if code_ptr.is_null() {
        ""
    } else {
        std::str::from_utf8(std::slice::from_raw_parts(code_ptr, code_len)).unwrap_or("")
    };
    let key = if key_ptr.is_null() {
        ""
    } else {
        std::str::from_utf8(std::slice::from_raw_parts(key_ptr, key_len)).unwrap_or("")
    };
    with_app(|a| a.on_key(sid, code, key, pressed != 0, repeat != 0, mods));
}

/// # Safety
/// `ptr` must be valid for reads of `len` bytes in Wasm linear memory.
#[no_mangle]
pub unsafe extern "C" fn wasm_surface_paste(sid: u32, ptr: *const u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    if let Ok(text) = std::str::from_utf8(std::slice::from_raw_parts(ptr, len)) {
        with_app(|a| a.on_paste(sid, text));
    }
}

/// # Safety
/// `ptr` must be valid for reads of `len` bytes in Wasm linear memory.
#[no_mangle]
pub unsafe extern "C" fn wasm_clipboard(ptr: *const u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    if let Ok(text) = std::str::from_utf8(std::slice::from_raw_parts(ptr, len)) {
        with_app(|a| a.on_clipboard(text));
    }
}

#[no_mangle]
pub extern "C" fn wasm_surface_focus(sid: u32, focused: u8) {
    with_app(|a| a.on_focus(sid, focused != 0));
}

#[no_mangle]
pub extern "C" fn wasm_surface_mark_dirty(sid: u32) {
    with_app(|a| a.mark_dirty(sid));
}

#[no_mangle]
pub extern "C" fn wasm_surface_render(sid: u32) -> u32 {
    with_app(|a| if a.render_surface(sid) { 1 } else { 0 }).unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn wasm_surface_fb_ptr(sid: u32) -> *const u8 {
    with_app(|a| a.fb_ptr(sid)).unwrap_or(std::ptr::null())
}

#[no_mangle]
pub extern "C" fn wasm_surface_fb_w(sid: u32) -> u32 {
    with_app(|a| a.fb_w(sid)).unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn wasm_surface_fb_h(sid: u32) -> u32 {
    with_app(|a| a.fb_h(sid)).unwrap_or(0)
}
