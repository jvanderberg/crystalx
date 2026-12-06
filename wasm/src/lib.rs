// SPDX-License-Identifier: MIT
//! C-ABI WebAssembly entry points for crystalX in the browser. Zero
//! `wasm-bindgen` required: JavaScript instantiates the `.wasm` module
//! directly and reads the RGBA framebuffer out of linear memory.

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
    let mut buf = Vec::<u8>::with_capacity(len.max(1));
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr
}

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

#[no_mangle]
pub extern "C" fn wasm_resize(w: f64, h: f64, scale: i32) {
    with_app(|a| a.resize(w, h, scale));
}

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
pub extern "C" fn wasm_mouse_move(x: f64, y: f64) {
    with_app(|a| a.on_mouse_move(x, y));
}

#[no_mangle]
pub extern "C" fn wasm_mouse_button(btn: u8, pressed: u8, mods: u8) {
    with_app(|a| a.on_mouse_button(btn, pressed != 0, mods));
}

#[no_mangle]
pub extern "C" fn wasm_wheel(dx: f64, dy: f64, mods: u8) {
    with_app(|a| a.on_wheel(dx, dy, mods));
}

#[no_mangle]
pub unsafe extern "C" fn wasm_key(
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
    with_app(|a| a.on_key(code, key, pressed != 0, repeat != 0, mods));
}

#[no_mangle]
pub unsafe extern "C" fn wasm_paste(ptr: *const u8, len: usize) {
    if ptr.is_null() || len == 0 {
        return;
    }
    if let Ok(text) = std::str::from_utf8(std::slice::from_raw_parts(ptr, len)) {
        with_app(|a| a.on_paste(text));
    }
}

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
pub extern "C" fn wasm_focus(focused: u8) {
    with_app(|a| a.on_focus(focused != 0));
}

#[no_mangle]
pub extern "C" fn wasm_new_tab() {
    with_app(|a| a.open_terminal());
}

#[no_mangle]
pub extern "C" fn wasm_render() -> u32 {
    with_app(|a| if a.render() { 1 } else { 0 }).unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn wasm_fb_ptr() -> *const u8 {
    with_app(|a| a.fb_ptr()).unwrap_or(std::ptr::null())
}

#[no_mangle]
pub extern "C" fn wasm_fb_w() -> u32 {
    with_app(|a| a.fb_w()).unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn wasm_fb_h() -> u32 {
    with_app(|a| a.fb_h()).unwrap_or(0)
}
