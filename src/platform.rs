// SPDX-License-Identifier: MIT
//! What the window-system crate doesn't offer: where the pointer is when it
//! isn't over one of our windows (QueryPointer; xeyes follows it anywhere),
//! the alert sound, and fonts to draw what the built-in faces can't.

use std::sync::atomic::{AtomicBool, Ordering};

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Ask the system (only when showing real windows: not when headless).
pub fn enable_global_pointer(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

/// The pointer in X root coordinates (points from the top left of the main
/// screen), if this platform can say.
pub fn global_pointer() -> Option<(f64, f64)> {
    if !ENABLED.load(Ordering::Relaxed) {
        return None;
    }
    imp::global_pointer()
}

#[cfg(target_os = "macos")]
mod imp {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventCreate(source: *const std::ffi::c_void) -> *const std::ffi::c_void;
        fn CGEventGetLocation(e: *const std::ffi::c_void) -> CGPoint;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFRelease(p: *const std::ffi::c_void);
    }
    pub fn global_pointer() -> Option<(f64, f64)> {
        // SAFETY: CGEventCreate(NULL) makes an event holding the current
        // pointer location; it is released after reading it.
        unsafe {
            let e = CGEventCreate(std::ptr::null());
            if e.is_null() {
                return None;
            }
            let p = CGEventGetLocation(e);
            CFRelease(e);
            Some((p.x, p.y))
        }
    }
    pub use super::objc::srgb_window;
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub fn global_pointer() -> Option<(f64, f64)> {
        None
    }
    pub fn srgb_window(_w: &winit::window::Window) {}
}

/// Mark the window's pixels as sRGB, what X programs mean by a colour, so
/// that the system puts them on the screen as they are, with no colour
/// conversion of each frame on the CPU.
pub fn srgb_window(w: &winit::window::Window) {
    imp::srgb_window(w)
}

#[cfg(target_os = "macos")]
mod objc {
    use std::ffi::{c_char, c_void};
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

    type Id = *mut c_void;
    #[link(name = "objc")]
    extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Id;
        fn objc_msgSend();
    }

    pub fn srgb_window(w: &winit::window::Window) {
        let Ok(h) = w.window_handle() else { return };
        let RawWindowHandle::AppKit(a) = h.as_raw() else { return };
        // SAFETY: objc_msgSend is called through the exact types of the
        // methods it sends: -[NSView window], +[NSColorSpace
        // sRGBColorSpace] (each returning an object) and -[NSWindow
        // setColorSpace:] (taking one); a nil window or colour space is
        // checked before use.
        unsafe {
            let send0: unsafe extern "C" fn(Id, Id) -> Id = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let send1: unsafe extern "C" fn(Id, Id, Id) = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
            let win = send0(a.ns_view.as_ptr(), sel_registerName(c"window".as_ptr()));
            let cs = send0(objc_getClass(c"NSColorSpace".as_ptr()), sel_registerName(c"sRGBColorSpace".as_ptr()));
            if !win.is_null() && !cs.is_null() {
                send1(win, sel_registerName(c"setColorSpace:".as_ptr()), cs);
            }
        }
    }
}

/// The system's alert sound (Bell).
pub fn beep() {
    #[cfg(target_os = "macos")]
    {
        #[link(name = "AppKit", kind = "framework")]
        extern "C" {
            fn NSBeep();
        }
        // SAFETY: NSBeep takes nothing and plays the alert sound.
        unsafe { NSBeep() }
    }
}

/// Fonts of the system's to draw a character the built-in faces don't
/// have: file, and face in it, best first. Some may not have c either.
#[cfg(target_os = "macos")]
pub fn fonts_with(_c: char) -> Vec<(std::path::PathBuf, u32)> {
    // all part of macOS: Japanese and Chinese, symbols, and most of the
    // rest of Unicode's first plane (Korean among it)
    [
        "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc",
        "/System/Library/Fonts/Apple Symbols.ttf",
        "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
    ]
    .into_iter()
    .map(|f| (f.into(), 0))
    .collect()
}

/// Fonts of the system's to draw a character the built-in faces don't
/// have: file, and face in it, best first. Some may not have c either.
#[cfg(not(target_os = "macos"))]
pub fn fonts_with(c: char) -> Vec<(std::path::PathBuf, u32)> {
    // fontconfig's choice of a monospace font with c, if it is installed
    let pattern = format!("monospace:charset={:x}", c as u32);
    let out = std::process::Command::new("fc-match").args(["--format=%{file}\n%{index}\n", &pattern]).output();
    let Ok(out) = out else { return Vec::new() };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    match (lines.next(), lines.next().and_then(|i| i.parse().ok())) {
        (Some(file), Some(index)) if out.status.success() && !file.is_empty() => vec![(file.into(), index)],
        _ => Vec::new(),
    }
}
