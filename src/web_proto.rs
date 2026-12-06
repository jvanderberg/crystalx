// SPDX-License-Identifier: MIT
//! Binary WebSocket framing between crystalX in the browser (Wasm) and the
//! device daemon (`crystalx --web`). Each WebSocket binary message carries
//! one framed message starting with a 1-byte type tag followed by little-endian
//! fields.

// Browser -> Device
pub const C_OPEN_TERM: u8 = 0x01; // [u32 term_id][u16 cols][u16 rows]
pub const C_TERM_INPUT: u8 = 0x02; // [u32 term_id][bytes...]
pub const C_TERM_RESIZE: u8 = 0x03; // [u32 term_id][u16 cols][u16 rows]
pub const C_CLOSE_TERM: u8 = 0x04; // [u32 term_id]
pub const C_X11_DATA: u8 = 0x05; // [u32 conn_id][bytes...]
pub const C_X11_CLOSE: u8 = 0x06; // [u32 conn_id]

// Device -> Browser
pub const S_HELLO: u8 = 0x80; // [16-byte MIT-MAGIC-COOKIE-1][optional UTF-8 host label]
pub const S_TERM_OPENED: u8 = 0x81; // [u32 term_id][u32 display]
pub const S_TERM_OUTPUT: u8 = 0x82; // [u32 term_id][bytes...]
pub const S_TERM_CLOSED: u8 = 0x83; // [u32 term_id]
pub const S_X11_OPEN: u8 = 0x84; // [u32 conn_id][u32 display]
pub const S_X11_DATA: u8 = 0x85; // [u32 conn_id][bytes...]
pub const S_X11_CLOSE: u8 = 0x86; // [u32 conn_id]

pub fn read_u16(b: &[u8], off: usize) -> Option<u16> {
    let s: [u8; 2] = b.get(off..off + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(s))
}

pub fn read_u32(b: &[u8], off: usize) -> Option<u32> {
    let s: [u8; 4] = b.get(off..off + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(s))
}

pub fn msg_u32(tag: u8, id: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(5);
    v.push(tag);
    v.extend_from_slice(&id.to_le_bytes());
    v
}

pub fn msg_u32_u32(tag: u8, a: u32, b: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity(9);
    v.push(tag);
    v.extend_from_slice(&a.to_le_bytes());
    v.extend_from_slice(&b.to_le_bytes());
    v
}

pub fn msg_u32_u16_u16(tag: u8, id: u32, a: u16, b: u16) -> Vec<u8> {
    let mut v = Vec::with_capacity(9);
    v.push(tag);
    v.extend_from_slice(&id.to_le_bytes());
    v.extend_from_slice(&a.to_le_bytes());
    v.extend_from_slice(&b.to_le_bytes());
    v
}

pub fn msg_u32_bytes(tag: u8, id: u32, data: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(5 + data.len());
    v.push(tag);
    v.extend_from_slice(&id.to_le_bytes());
    v.extend_from_slice(data);
    v
}
