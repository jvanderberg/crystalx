// SPDX-License-Identifier: MIT
//! Wire helpers: little-endian reads that never panic, writers, and the
//! protocol's numbers. Only little-endian clients are served (every client
//! in practice); the set-up refuses others with a message.

// the protocol's tables are kept whole, used or not
#![allow(dead_code)]

pub fn g8(b: &[u8], o: usize) -> u8 {
    b.get(o).copied().unwrap_or(0)
}
pub fn g16(b: &[u8], o: usize) -> u16 {
    g8(b, o) as u16 | (g8(b, o + 1) as u16) << 8
}
pub fn g32(b: &[u8], o: usize) -> u32 {
    g16(b, o) as u32 | (g16(b, o + 2) as u32) << 16
}
pub fn gi16(b: &[u8], o: usize) -> i32 {
    g16(b, o) as i16 as i32
}
pub fn gi32(b: &[u8], o: usize) -> i32 {
    g32(b, o) as i32
}

/// Set bytes at an offset of a reply or event being built.
pub fn s8(v: &mut [u8], o: usize, x: u8) {
    v[o] = x;
}
pub fn s16(v: &mut [u8], o: usize, x: u16) {
    v[o..o + 2].copy_from_slice(&x.to_le_bytes());
}
pub fn s32(v: &mut [u8], o: usize, x: u32) {
    v[o..o + 4].copy_from_slice(&x.to_le_bytes());
}

pub fn p8(v: &mut Vec<u8>, x: u8) {
    v.push(x);
}
pub fn p16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}
pub fn p32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}
pub fn pad(v: &mut Vec<u8>) {
    while !v.len().is_multiple_of(4) {
        v.push(0);
    }
}
pub fn pad4(n: usize) -> usize {
    (n + 3) & !3
}

/// A protocol error: its code and the value it is about.
#[derive(Debug, Clone, Copy)]
pub struct XErr {
    pub code: u8,
    pub val: u32,
}
pub type XRes = Result<(), XErr>;
pub fn err(code: u8, val: u32) -> XErr {
    XErr { code, val }
}

pub const BAD_REQUEST: u8 = 1;
pub const BAD_VALUE: u8 = 2;
pub const BAD_WINDOW: u8 = 3;
pub const BAD_PIXMAP: u8 = 4;
pub const BAD_ATOM: u8 = 5;
pub const BAD_CURSOR: u8 = 6;
pub const BAD_FONT: u8 = 7;
pub const BAD_MATCH: u8 = 8;
pub const BAD_DRAWABLE: u8 = 9;
pub const BAD_ACCESS: u8 = 10;
pub const BAD_ALLOC: u8 = 11;
pub const BAD_COLOR: u8 = 12;
pub const BAD_GC: u8 = 13;
pub const BAD_ID_CHOICE: u8 = 14;
pub const BAD_NAME: u8 = 15;
pub const BAD_LENGTH: u8 = 16;
pub const BAD_IMPLEMENTATION: u8 = 17;

// events
pub const KEY_PRESS: u8 = 2;
pub const KEY_RELEASE: u8 = 3;
pub const BUTTON_PRESS: u8 = 4;
pub const BUTTON_RELEASE: u8 = 5;
pub const MOTION_NOTIFY: u8 = 6;
pub const ENTER_NOTIFY: u8 = 7;
pub const LEAVE_NOTIFY: u8 = 8;
pub const FOCUS_IN: u8 = 9;
pub const FOCUS_OUT: u8 = 10;
pub const EXPOSE: u8 = 12;
pub const NO_EXPOSE: u8 = 14;
pub const VISIBILITY_NOTIFY: u8 = 15;
pub const CREATE_NOTIFY: u8 = 16;
pub const DESTROY_NOTIFY: u8 = 17;
pub const UNMAP_NOTIFY: u8 = 18;
pub const MAP_NOTIFY: u8 = 19;
pub const REPARENT_NOTIFY: u8 = 21;
pub const CONFIGURE_NOTIFY: u8 = 22;
pub const PROPERTY_NOTIFY: u8 = 28;
pub const SELECTION_CLEAR: u8 = 29;
pub const SELECTION_REQUEST: u8 = 30;
pub const SELECTION_NOTIFY: u8 = 31;
pub const CLIENT_MESSAGE: u8 = 33;
pub const MAPPING_NOTIFY: u8 = 34;

// event masks
pub const KEY_PRESS_MASK: u32 = 1 << 0;
pub const KEY_RELEASE_MASK: u32 = 1 << 1;
pub const BUTTON_PRESS_MASK: u32 = 1 << 2;
pub const BUTTON_RELEASE_MASK: u32 = 1 << 3;
pub const ENTER_WINDOW_MASK: u32 = 1 << 4;
pub const LEAVE_WINDOW_MASK: u32 = 1 << 5;
pub const POINTER_MOTION_MASK: u32 = 1 << 6;
pub const BUTTON1_MOTION_MASK: u32 = 1 << 8;
pub const BUTTON_MOTION_MASK: u32 = 1 << 13;
pub const EXPOSURE_MASK: u32 = 1 << 15;
pub const VISIBILITY_CHANGE_MASK: u32 = 1 << 16;
pub const STRUCTURE_NOTIFY_MASK: u32 = 1 << 17;
pub const SUBSTRUCTURE_NOTIFY_MASK: u32 = 1 << 19;
pub const SUBSTRUCTURE_REDIRECT_MASK: u32 = 1 << 20;
pub const FOCUS_CHANGE_MASK: u32 = 1 << 21;
pub const PROPERTY_CHANGE_MASK: u32 = 1 << 22;
pub const OWNER_GRAB_BUTTON_MASK: u32 = 1 << 24;

pub const POINTER_EVENTS: u32 = BUTTON_PRESS_MASK
    | BUTTON_RELEASE_MASK
    | ENTER_WINDOW_MASK
    | LEAVE_WINDOW_MASK
    | POINTER_MOTION_MASK
    | (0x1f << 8)
    | BUTTON_MOTION_MASK;

// predefined atoms
pub const ATOM_PRIMARY: u32 = 1;
pub const ATOM_ATOM: u32 = 4;
pub const ATOM_CARDINAL: u32 = 6;
pub const ATOM_FONT: u32 = 18;
pub const ATOM_INTEGER: u32 = 19;
pub const ATOM_STRING: u32 = 31;
pub const ATOM_WINDOW: u32 = 33;
pub const ATOM_WM_HINTS: u32 = 35;
pub const ATOM_WM_ICON_NAME: u32 = 37;
pub const ATOM_WM_NAME: u32 = 39;
pub const ATOM_WM_NORMAL_HINTS: u32 = 40;
pub const ATOM_WM_SIZE_HINTS: u32 = 41;
pub const ATOM_WM_TRANSIENT_FOR: u32 = 68;

pub const PREDEFINED_ATOMS: [&str; 68] = [
    "PRIMARY", "SECONDARY", "ARC", "ATOM", "BITMAP", "CARDINAL", "COLORMAP", "CURSOR",
    "CUT_BUFFER0", "CUT_BUFFER1", "CUT_BUFFER2", "CUT_BUFFER3", "CUT_BUFFER4", "CUT_BUFFER5",
    "CUT_BUFFER6", "CUT_BUFFER7", "DRAWABLE", "FONT", "INTEGER", "PIXMAP", "POINT", "RECTANGLE",
    "RESOURCE_MANAGER", "RGB_COLOR_MAP", "RGB_BEST_MAP", "RGB_BLUE_MAP", "RGB_DEFAULT_MAP",
    "RGB_GRAY_MAP", "RGB_GREEN_MAP", "RGB_RED_MAP", "STRING", "VISUALID", "WINDOW", "WM_COMMAND",
    "WM_HINTS", "WM_CLIENT_MACHINE", "WM_ICON_NAME", "WM_ICON_SIZE", "WM_NAME", "WM_NORMAL_HINTS",
    "WM_SIZE_HINTS", "WM_ZOOM_HINTS", "MIN_SPACE", "NORM_SPACE", "MAX_SPACE", "END_SPACE",
    "SUPERSCRIPT_X", "SUPERSCRIPT_Y", "SUBSCRIPT_X", "SUBSCRIPT_Y", "UNDERLINE_POSITION",
    "UNDERLINE_THICKNESS", "STRIKEOUT_ASCENT", "STRIKEOUT_DESCENT", "ITALIC_ANGLE", "X_HEIGHT",
    "QUAD_WIDTH", "WEIGHT", "POINT_SIZE", "RESOLUTION", "COPYRIGHT", "NOTICE", "FONT_NAME",
    "FAMILY_NAME", "FULL_NAME", "CAP_HEIGHT", "WM_CLASS", "WM_TRANSIENT_FOR",
];

// fixed resource ids of the server's own (client 0)
pub const ROOT: u32 = 0x100;
pub const COLORMAP: u32 = 0x101;
pub const VISUAL: u32 = 0x102;
pub const SERVER_WIN: u32 = 0x103; // the server's own window, for the clipboard
pub const PF_A1: u32 = 0x110;
pub const PF_A8: u32 = 0x111;
pub const PF_RGB24: u32 = 0x112;
pub const PF_ARGB32: u32 = 0x113;
/// the screen's palette, on a static visual (depth 2 or 4)
pub const PF_INDEXED: u32 = 0x114;

pub const CLIENT_SHIFT: u32 = 21;
pub const ID_MASK: u32 = (1 << CLIENT_SHIFT) - 1;

// extensions' major opcodes and first errors
pub const EXT_BIGREQ: u8 = 128;
pub const EXT_RENDER: u8 = 129;
pub const EXT_HIDPI: u8 = 130;
pub const EXT_XKB: u8 = 131;
pub const EXT_COMPRESS: u8 = 132;
pub const EXT_INDEXED: u8 = 133;
pub const RENDER_FIRST_ERROR: u8 = 140;
pub const XKB_FIRST_ERROR: u8 = 145;
/// INDEXED-IMAGE's one error, BadPalette
pub const INDEXED_FIRST_ERROR: u8 = 146;
pub const XKB_FIRST_EVENT: u8 = 64;

pub const MAX_REQ_WORDS: u32 = 65535;
pub const MAX_BIGREQ_WORDS: u32 = 4 << 20; // 16 MB

/// An event of 32 bytes with its code and the rest zero.
pub fn event(code: u8) -> [u8; 32] {
    let mut e = [0u8; 32];
    e[0] = code;
    e
}
