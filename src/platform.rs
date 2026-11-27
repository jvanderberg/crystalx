// SPDX-License-Identifier: MIT
//! What the window-system crate doesn't offer: where the pointer is when it
//! isn't over one of our windows (QueryPointer; xeyes follows it anywhere).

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
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub fn global_pointer() -> Option<(f64, f64)> {
        None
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
