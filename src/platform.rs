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

#[cfg(all(not(target_os = "macos"), not(target_arch = "wasm32")))]
mod imp {
    pub fn global_pointer() -> Option<(f64, f64)> {
        None
    }
    pub fn srgb_window(_w: &winit::window::Window) {}
}

#[cfg(target_arch = "wasm32")]
mod imp {
    pub fn global_pointer() -> Option<(f64, f64)> {
        None
    }
}

/// Mark the window's pixels as sRGB, what X programs mean by a colour, so
/// that the system puts them on the screen as they are, with no colour
/// conversion of each frame on the CPU.
#[cfg(not(target_arch = "wasm32"))]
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
    #[cfg(target_arch = "wasm32")]
    {
        crate::web_host::bell();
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
/// have: file, and face in it, best first.
#[cfg(all(not(target_os = "macos"), not(target_arch = "wasm32")))]
pub fn fonts_with(c: char) -> Vec<(std::path::PathBuf, u32)> {
    // fontconfig's fonts, best for monospace first, asked for once
    static OFFERED: std::sync::OnceLock<Vec<Offered>> = std::sync::OnceLock::new();
    let offered = OFFERED.get_or_init(|| {
        let format = "--format=%{file}\t%{index}\t%{outline}\t%{color}\t%{charset}\n";
        let out = std::process::Command::new("fc-match").args(["-s", format, "monospace"]).output();
        out.map(|o| parse_offered(&String::from_utf8_lossy(&o.stdout))).unwrap_or_default()
    });
    let c = c as u32;
    offered.iter().filter(|f| f.ranges.iter().any(|&(a, b)| a <= c && c <= b)).take(3).map(|f| f.file.clone()).collect()
}

/// A font fontconfig offers: its file and face, and its characters as
/// ranges.
#[cfg(all(not(target_arch = "wasm32"), any(not(target_os = "macos"), test)))]
struct Offered {
    file: (std::path::PathBuf, u32),
    ranges: Vec<(u32, u32)>,
}

/// fc-match -s's fonts (file, index, outline, color and charset, by tabs),
/// those that can be drawn from outlines.
#[cfg(all(not(target_arch = "wasm32"), any(not(target_os = "macos"), test)))]
fn parse_offered(text: &str) -> Vec<Offered> {
    let mut v: Vec<Offered> = Vec::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        let [file, index, outline, color, charset] = f[..] else { continue };
        // bitmap fonts (colour emoji among them) have no outlines to draw
        if file.is_empty() || outline != "True" || color == "True" {
            continue;
        }
        // a variable font's named instance is in the top 16 bits
        let Ok(index) = index.parse::<u32>() else { continue };
        let file = (file.into(), index & 0xffff);
        if v.iter().any(|o| o.file == file) {
            continue;
        }
        let range = |r: &str| {
            let (a, b) = r.split_once('-').unwrap_or((r, r));
            Some((u32::from_str_radix(a, 16).ok()?, u32::from_str_radix(b, 16).ok()?))
        };
        v.push(Offered { file, ranges: charset.split_whitespace().filter_map(range).collect() });
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offered_fonts() {
        let text = "/f/Mono.ttf\t0\tTrue\tFalse\t20-7e a0\n\
                    /f/Emoji.ttf\t0\tTrue\tTrue\t1f600-1f64f\n\
                    /f/Bitmap.pcf\t0\tFalse\tFalse\t20-7e\n\
                    /f/Var.ttf\t65537\tTrue\tFalse\t3040-309f\n\
                    /f/Var.ttf\t131073\tTrue\tFalse\t3040-309f\n";
        let v = parse_offered(text);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].file, ("/f/Mono.ttf".into(), 0));
        assert_eq!(v[0].ranges, [(0x20, 0x7e), (0xa0, 0xa0)]);
        assert_eq!(v[1].file, ("/f/Var.ttf".into(), 1));
    }
}
