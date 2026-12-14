// SPDX-License-Identifier: MIT
//! Chrome-free multi-surface crystalX front end for WebAssembly.
//!
//! Surface `0` (`TERM_SURFACE`) renders the terminal edge-to-edge; each
//! top-level X11 window gets its own surface id (`win_id != 0`) so the browser
//! host (`web/app.js`) can present terminals and X11 apps in native browser
//! tabs without any in-canvas tab bar.

use crate::keymap;
use crate::proto::ROOT;
use crate::server::{ClientSink, FeCmd, Server};
use crate::ui::{self, Canvas, Kit, SANS, WHEEL_STEP};
use crate::web_host;
use crate::web_proto::*;
use crate::web_term::{CellSize, WebTerm, BG as TERM_BG, MOD_ALT, MOD_CTRL, MOD_META, MOD_SHIFT};
use crate::window::Cursor;
use std::collections::HashMap;

pub const TERM_SURFACE: u32 = 0;

const PAD: f64 = 6.0;
const FONT_PT: f32 = 13.0;
const TERM_ID: u32 = 1;
const MIN_W: f64 = 240.0;
const MIN_H: f64 = 120.0;
const MAX_DIM: f64 = 8192.0;
const MAX_WHEEL_DELTA: f64 = 4000.0;

const X_BG: u32 = 0x0d0f12;
const DIM_TEXT: u32 = 0x8f98a8;

fn clamp_dim(v: f64, min: f64) -> Option<f64> {
    if !v.is_finite() {
        return None;
    }
    Some(v.clamp(min, MAX_DIM))
}

/// Whether a key event is the letter `letter` (lowercase ASCII): by the
/// layout's key, or by the physical key when the layout doesn't put a Latin
/// letter there (Cyrillic, Greek...), so shortcuts work in any layout.
fn is_key(key: &str, code: &str, letter: char) -> bool {
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() => c.eq_ignore_ascii_case(&letter),
        _ => code.strip_prefix("Key").is_some_and(|k| k.eq_ignore_ascii_case(letter.encode_utf8(&mut [0; 4]))),
    }
}

fn mod_bits(m: u8) -> u16 {
    ((m & MOD_SHIFT) != 0) as u16
        | (((m & MOD_CTRL) != 0) as u16) << 2
        | (((m & MOD_ALT) != 0) as u16) << 3
        | (((m & MOD_META) != 0) as u16) << 6
}

struct WasmSink {
    conn_id: u32,
}

impl ClientSink for WasmSink {
    fn send(&mut self, data: Vec<u8>) -> bool {
        if !data.is_empty() {
            web_host::ws_send(&msg_u32_bytes(C_X11_DATA, self.conn_id, &data));
        }
        true
    }
    fn shutdown(&mut self) {
        web_host::ws_send(&msg_u32(C_X11_CLOSE, self.conn_id));
    }
}

struct SurfaceBuf {
    logical_w: f64,
    logical_h: f64,
    frame: Vec<u32>,
    rgba: Vec<u8>,
    frame_size: (i32, i32),
    dirty: bool,
}

impl SurfaceBuf {
    fn new(w: f64, h: f64) -> Self {
        SurfaceBuf {
            logical_w: clamp_dim(w, MIN_W).unwrap_or(800.0),
            logical_h: clamp_dim(h, MIN_H).unwrap_or(600.0),
            frame: Vec::new(),
            rgba: Vec::new(),
            frame_size: (0, 0),
            dirty: true,
        }
    }

    fn finish_rgba(&mut self, frame: Vec<u32>, fw: i32, fh: i32) {
        self.rgba.resize(frame.len() * 4, 255);
        for (i, &px) in frame.iter().enumerate() {
            let o = i * 4;
            self.rgba[o] = (px >> 16) as u8;
            self.rgba[o + 1] = (px >> 8) as u8;
            self.rgba[o + 2] = px as u8;
            self.rgba[o + 3] = 255;
        }
        self.frame = frame;
        self.frame_size = (fw, fh);
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum XOver {
    Nothing,
    X(u32),
    Root,
}

struct XSurface {
    fb: SurfaceBuf,
    focused: bool,
    ptr: (f64, f64),
    over: XOver,
    pressed: Option<XOver>,
    scroll: (f64, f64),
    cursor_css: String,
    key_top: u32,
}

impl XSurface {
    fn new(top: u32, w: f64, h: f64) -> Self {
        XSurface {
            fb: SurfaceBuf::new(w, h),
            focused: false,
            ptr: (0.0, 0.0),
            over: XOver::Nothing,
            pressed: None,
            scroll: (0.0, 0.0),
            cursor_css: "default".into(),
            key_top: top,
        }
    }
}

pub struct WebApp {
    srv: Server,
    kit: Kit,
    cell: CellSize,
    scale: i32,
    term: Option<WebTerm>,
    term_fb: SurfaceBuf,
    term_focused: bool,
    term_ptr: (f64, f64),
    term_pressed: bool,
    term_cursor_css: String,
    term_display: Option<u32>,
    x_surfaces: HashMap<u32, XSurface>,
    /// dialogs: (dialog window id, owning top-level window id)
    dialogs: Vec<(u32, u32)>,
    /// override-redirect overlays: (overlay window id, owning top-level window id)
    overlays: Vec<(u32, u32)>,
    focused_x: Option<u32>,
    last_x_surface: Option<u32>,
    mods: u8,
    host_label: String,
    connected: bool,
    session_ended: bool,
}

impl WebApp {
    pub fn new(logical_w: f64, logical_h: f64, scale: i32) -> WebApp {
        let scale = scale.clamp(1, 4);
        let logical_w = clamp_dim(logical_w, MIN_W).unwrap_or(800.0);
        let logical_h = clamp_dim(logical_h, MIN_H).unwrap_or(600.0);
        let screen = (logical_w.round() as i32, logical_h.round() as i32);
        let mm = (screen.0 * 254 / 960, screen.1 * 254 / 960);
        let mut srv = Server::new(scale, screen, mm);
        srv.screen_origin = Some((0.0, 0.0));
        let kit = Kit::new();
        let cell = CellSize::new(&kit, FONT_PT, scale);
        WebApp {
            srv,
            kit,
            cell,
            scale,
            term: None,
            term_fb: SurfaceBuf::new(logical_w, logical_h),
            term_focused: true,
            term_ptr: (0.0, 0.0),
            term_pressed: false,
            term_cursor_css: "default".into(),
            term_display: None,
            x_surfaces: HashMap::new(),
            dialogs: Vec::new(),
            overlays: Vec::new(),
            focused_x: None,
            last_x_surface: None,
            mods: 0,
            host_label: "device".into(),
            connected: false,
            session_ended: false,
        }
    }

    fn update_root_screen(&mut self) {
        let mut sw = self.term_fb.logical_w.round() as i32;
        let mut sh = self.term_fb.logical_h.round() as i32;
        for s in self.x_surfaces.values() {
            sw = sw.max(s.fb.logical_w.round() as i32);
            sh = sh.max(s.fb.logical_h.round() as i32);
        }
        self.srv.screen_w = sw;
        self.srv.screen_h = sh;
        self.srv.mm_w = sw * 254 / 960;
        self.srv.mm_h = sh * 254 / 960;
        if let Some(root) = self.srv.wins.get_mut(&ROOT) {
            root.w = sw;
            root.h = sh;
        }
    }

    fn term_grid(&self) -> (usize, usize) {
        let s = self.scale as f64;
        let tw = ((self.term_fb.logical_w - 2.0 * PAD) * s).max(1.0) as i32;
        let th = ((self.term_fb.logical_h - 2.0 * PAD) * s).max(1.0) as i32;
        ((tw / self.cell.w).max(2) as usize, (th / self.cell.h).max(1) as usize)
    }

    fn x_title(&self, top: u32) -> String {
        let t = self.srv.title(top);
        if t.is_empty() {
            "X11".into()
        } else {
            t
        }
    }

    fn open_terminal(&mut self) {
        if !self.connected || self.term.is_some() {
            return;
        }
        let (cols, rows) = self.term_grid();
        let mut term = WebTerm::new(cols, rows);
        term.set_title(self.host_label.clone());
        let title = term.title().to_string();
        self.term = Some(term);
        self.session_ended = false;
        self.term_fb.dirty = true;
        web_host::surface_title(TERM_SURFACE, &title);
        self.update_term_cursor();
        web_host::ws_send(&msg_u32_u16_u16(C_OPEN_TERM, TERM_ID, cols as u16, rows as u16));
    }

    pub fn mark_dirty(&mut self, sid: u32) {
        if sid == TERM_SURFACE {
            self.term_fb.dirty = true;
        } else if let Some(s) = self.x_surfaces.get_mut(&sid) {
            s.fb.dirty = true;
        }
    }

    pub fn resize_surface(&mut self, sid: u32, logical_w: f64, logical_h: f64) {
        let (Some(logical_w), Some(logical_h)) =
            (clamp_dim(logical_w, MIN_W), clamp_dim(logical_h, MIN_H))
        else {
            return;
        };
        if sid == TERM_SURFACE {
            if (logical_w - self.term_fb.logical_w).abs() < 0.5
                && (logical_h - self.term_fb.logical_h).abs() < 0.5
            {
                return;
            }
            self.term_fb.logical_w = logical_w;
            self.term_fb.logical_h = logical_h;
            self.update_root_screen();
            let (cols, rows) = self.term_grid();
            if let Some(term) = self.term.as_mut() {
                if term.cols() != cols || term.rows() != rows {
                    term.resize(cols, rows);
                    web_host::ws_send(&msg_u32_u16_u16(
                        C_TERM_RESIZE,
                        TERM_ID,
                        cols as u16,
                        rows as u16,
                    ));
                }
            }
            self.term_fb.dirty = true;
            return;
        }

        let changed = match self.x_surfaces.get_mut(&sid) {
            Some(s) => {
                if (logical_w - s.fb.logical_w).abs() < 0.5
                    && (logical_h - s.fb.logical_h).abs() < 0.5
                {
                    false
                } else {
                    s.fb.logical_w = logical_w;
                    s.fb.logical_h = logical_h;
                    s.fb.dirty = true;
                    true
                }
            }
            None => return,
        };
        if !changed {
            return;
        }
        self.update_root_screen();
        self.place_x(sid, true);
        let ds: Vec<u32> = self.dialogs.iter().filter(|d| d.1 == sid).map(|d| d.0).collect();
        for d in ds {
            self.place_dialog(d, sid);
        }
        self.sync();
    }

    pub fn close_surface(&mut self, sid: u32) {
        if sid == TERM_SURFACE {
            if self.term.take().is_some() {
                self.term_display = None;
                self.session_ended = true;
                self.term_fb.dirty = true;
                web_host::ws_send(&msg_u32(C_CLOSE_TERM, TERM_ID));
            }
            return;
        }
        if self.x_surfaces.contains_key(&sid) {
            self.srv.input_close(sid);
            self.sync();
        }
    }

    pub fn on_ws_closed(&mut self) {
        self.connected = false;
        self.term = None;
        self.term_display = None;
        self.term_pressed = false;
        self.term_fb.dirty = true;
        let cids: Vec<u32> = self.srv.conns.drain().map(|(_, cid)| cid).collect();
        for cid in cids {
            self.srv.close_client(cid);
        }
        let xs: Vec<u32> = self.x_surfaces.keys().copied().collect();
        self.x_surfaces.clear();
        self.dialogs.clear();
        self.overlays.clear();
        self.set_x_focus(None);
        self.last_x_surface = None;
        for sid in xs {
            web_host::surface_close(sid);
        }
    }

    pub fn on_ws_msg(&mut self, msg: &[u8]) {
        let Some(&tag) = msg.first() else { return };
        match tag {
            S_HELLO => {
                if msg.len() >= 17 {
                    let mut cookie = [0u8; 16];
                    cookie.copy_from_slice(&msg[1..17]);
                    self.srv.cookie = Some(cookie);
                    if msg.len() > 17 {
                        let label = String::from_utf8_lossy(&msg[17..]).trim().to_string();
                        if !label.is_empty() {
                            self.host_label = label;
                        }
                    }
                }
                self.connected = true;
                self.open_terminal();
                self.term_fb.dirty = true;
            }
            S_TERM_OPENED => {
                let (Some(term_id), Some(display)) = (read_u32(msg, 1), read_u32(msg, 5)) else {
                    return;
                };
                if term_id == TERM_ID {
                    self.term_display = Some(display);
                }
            }
            S_TERM_OUTPUT => {
                let Some(term_id) = read_u32(msg, 1) else { return };
                if term_id != TERM_ID {
                    return;
                }
                let data = &msg[5..];
                let Some(term) = self.term.as_mut() else { return };
                let old_title = term.title().to_string();
                term.feed(data);
                let bell = term.take_bell();
                let replies = term.take_replies();
                let new_title = term.title().to_string();
                for r in replies {
                    web_host::ws_send(&msg_u32_bytes(C_TERM_INPUT, TERM_ID, &r));
                }
                if bell {
                    web_host::bell();
                }
                if new_title != old_title {
                    web_host::surface_title(TERM_SURFACE, &new_title);
                }
                self.update_term_cursor();
                self.term_fb.dirty = true;
            }
            S_TERM_CLOSED => {
                let Some(term_id) = read_u32(msg, 1) else { return };
                if term_id == TERM_ID {
                    self.term = None;
                    self.term_display = None;
                    self.session_ended = true;
                    self.term_fb.dirty = true;
                    web_host::surface_close(TERM_SURFACE);
                }
            }
            S_X11_OPEN => {
                let (Some(conn_id), Some(display)) = (read_u32(msg, 1), read_u32(msg, 5)) else {
                    return;
                };
                if let Some(cid) = self.srv.free_client_id() {
                    self.srv.connect(cid, Box::new(WasmSink { conn_id }), display, true);
                    self.srv.conns.insert(conn_id as u64, cid);
                } else {
                    web_host::ws_send(&msg_u32(C_X11_CLOSE, conn_id));
                }
            }
            S_X11_DATA => {
                let Some(conn_id) = read_u32(msg, 1) else { return };
                let data = &msg[5..];
                if let Some(&cid) = self.srv.conns.get(&(conn_id as u64)) {
                    self.srv.data(cid, data);
                    self.sync();
                }
            }
            S_X11_CLOSE => {
                let Some(conn_id) = read_u32(msg, 1) else { return };
                if let Some(cid) = self.srv.conns.remove(&(conn_id as u64)) {
                    self.srv.close_client(cid);
                    self.sync();
                }
            }
            _ => {}
        }
    }

    // ---- X windows ----

    fn owner_of(&self, win: u32) -> Option<u32> {
        if self.x_surfaces.contains_key(&win) {
            return Some(win);
        }
        if let Some(&(_, owner)) = self.dialogs.iter().find(|d| d.0 == win) {
            return Some(owner);
        }
        if let Some(&(_, owner)) = self.overlays.iter().find(|o| o.0 == win) {
            return Some(owner);
        }
        let top = self.srv.toplevel_of(win);
        if self.x_surfaces.contains_key(&top) {
            return Some(top);
        }
        if let Some(&(_, owner)) = self.dialogs.iter().find(|d| d.0 == top) {
            return Some(owner);
        }
        self.overlays.iter().find(|o| o.0 == top).map(|&(_, owner)| owner)
    }

    fn set_x_focus(&mut self, next: Option<u32>) {
        if self.focused_x == next {
            return;
        }
        if let Some(old) = self.focused_x {
            self.srv.input_focus(old, false);
        }
        self.focused_x = next;
        if let Some(w) = next {
            self.srv.input_focus(w, true);
        }
    }

    fn place_x(&mut self, top: u32, fit: bool) {
        let Some(surf) = self.x_surfaces.get(&top) else { return };
        let (cw, ch) = (surf.fb.logical_w.round() as i32, surf.fb.logical_h.round() as i32);
        let Some(win) = self.srv.wins.get(&top) else { return };
        let (mut ww, mut wh) = (win.w + 2 * win.bw, win.h + 2 * win.bw);
        if fit {
            let bw = win.bw;
            let (fw, fh) = self.srv.size_hints(top).fit(cw - 2 * bw, ch - 2 * bw);
            self.srv.input_resize(top, fw, fh);
            ww = fw + 2 * bw;
            wh = fh + 2 * bw;
        }
        let x = ((cw - ww) / 2).max(0);
        let y = ((ch - wh) / 2).max(0);
        self.srv.input_move(top, x, y);
        if let Some(s) = self.x_surfaces.get_mut(&top) {
            s.fb.dirty = true;
        }
    }

    fn place_dialog(&mut self, d: u32, owner: u32) {
        let Some(surf) = self.x_surfaces.get(&owner) else { return };
        let (w, h) = (surf.fb.logical_w.round() as i32, surf.fb.logical_h.round() as i32);
        let Some(win) = self.srv.wins.get(&d) else { return };
        let (ww, wh) = (win.w + 2 * win.bw, win.h + 2 * win.bw);
        let inside = win.x >= 0 && win.y >= 0 && win.x + ww <= w && win.y + wh <= h;
        if self.srv.size_hints(d).placed && inside {
            return;
        }
        let x = ((w - ww) / 2).max(0);
        let y = ((h - wh) / 2).max(0);
        self.srv.input_move(d, x, y);
        if let Some(s) = self.x_surfaces.get_mut(&owner) {
            s.fb.dirty = true;
        }
    }

    fn overlay_owner(&self, top: u32) -> Option<u32> {
        // Prefer a surface belonging to the same X11 client first so tooltips
        // and popup menus never render inside a different application's tab.
        if let Some(client_id) = self.srv.wins.get(&top).map(|w| w.owner) {
            if let Some(last) = self.last_x_surface {
                if self.x_surfaces.contains_key(&last)
                    && self.srv.wins.get(&last).is_some_and(|w| w.owner == client_id)
                {
                    return Some(last);
                }
            }
            if let Some(&owner) = self
                .x_surfaces
                .keys()
                .find(|&&w| self.srv.wins.get(&w).is_some_and(|win| win.owner == client_id))
            {
                return Some(owner);
            }
        }
        if let Some(last) = self.last_x_surface {
            if self.x_surfaces.contains_key(&last) {
                return Some(last);
            }
        }
        if let Some(disp) = self.srv.display_of(top) {
            if let Some(&owner) = self
                .x_surfaces
                .keys()
                .find(|&&w| self.srv.display_of(w) == Some(disp))
            {
                return Some(owner);
            }
        }
        self.x_surfaces.keys().next().copied()
    }

    fn x_show(&mut self, top: u32) {
        let Some(w) = self.srv.wins.get(&top) else { return };
        if w.override_redirect {
            let Some(owner) = self.overlay_owner(top) else { return };
            if !self.overlays.iter().any(|o| o.0 == top) {
                self.overlays.push((top, owner));
            }
            let (sw, sh) = self
                .x_surfaces
                .get(&owner)
                .map(|s| (s.fb.logical_w as i32, s.fb.logical_h as i32))
                .unwrap_or((self.srv.screen_w, self.srv.screen_h));
            let (ow, oh) = (w.w + 2 * w.bw, w.h + 2 * w.bw);
            let nx = w.x.min(sw - ow).max(0);
            let ny = w.y.min(sh - oh).max(0);
            if (nx, ny) != (w.x, w.y) {
                self.srv.input_move(top, nx, ny);
            }
            if let Some(s) = self.x_surfaces.get_mut(&owner) {
                s.fb.dirty = true;
            }
            return;
        }
        if let Some(s) = self.x_surfaces.get_mut(&top) {
            s.fb.dirty = true;
            return;
        }
        if let Some(&(_, owner)) = self.dialogs.iter().find(|d| d.0 == top) {
            if let Some(s) = self.x_surfaces.get_mut(&owner) {
                s.fb.dirty = true;
            }
            return;
        }
        if let Some(parent) = self.srv.transient_for(top) {
            if let Some(owner) = self.owner_of(parent) {
                self.dialogs.push((top, owner));
                self.place_dialog(top, owner);
                let owner_focused = if let Some(s) = self.x_surfaces.get_mut(&owner) {
                    s.key_top = top;
                    s.fb.dirty = true;
                    s.focused
                } else {
                    false
                };
                self.srv.input_raise(top);
                if owner_focused {
                    self.set_x_focus(Some(top));
                }
                return;
            }
        }
        let surf = XSurface::new(top, self.term_fb.logical_w, self.term_fb.logical_h);
        self.x_surfaces.insert(top, surf);
        self.last_x_surface = Some(top);
        self.update_root_screen();
        self.place_x(top, true);
        self.srv.input_raise(top);
        let title = self.x_title(top);
        web_host::surface_open(top, &title);
    }

    fn x_gone(&mut self, top: u32) {
        let mut touched_owners: Vec<u32> = Vec::new();
        self.overlays.retain(|&(o, owner)| {
            if o == top {
                touched_owners.push(owner);
                false
            } else {
                true
            }
        });
        for owner in touched_owners {
            if let Some(s) = self.x_surfaces.get_mut(&owner) {
                if s.over == XOver::X(top) {
                    s.over = XOver::Nothing;
                }
                if s.pressed == Some(XOver::X(top)) {
                    s.pressed = None;
                }
                s.fb.dirty = true;
            }
        }

        if let Some(k) = self.dialogs.iter().position(|d| d.0 == top) {
            let (_, owner) = self.dialogs.remove(k);
            let next = self.dialogs.iter().rev().find(|d| d.1 == owner).map(|d| d.0).unwrap_or(owner);
            let mut refocus = false;
            if let Some(s) = self.x_surfaces.get_mut(&owner) {
                if s.key_top == top {
                    s.key_top = next;
                    refocus = s.focused;
                }
                if s.over == XOver::X(top) {
                    s.over = XOver::Nothing;
                }
                if s.pressed == Some(XOver::X(top)) {
                    s.pressed = None;
                }
                s.fb.dirty = true;
            }
            if self.focused_x == Some(top) {
                self.set_x_focus(if refocus { Some(next) } else { None });
            }
            return;
        }

        if self.x_surfaces.remove(&top).is_some() {
            let removed_dialogs: Vec<u32> =
                self.dialogs.iter().filter(|d| d.1 == top).map(|d| d.0).collect();
            self.dialogs.retain(|d| d.1 != top);
            self.overlays.retain(|o| o.1 != top);
            if self.focused_x == Some(top)
                || self.focused_x.is_some_and(|f| removed_dialogs.contains(&f))
            {
                self.set_x_focus(None);
            }
            if self.last_x_surface == Some(top) {
                self.last_x_surface = self.x_surfaces.keys().next().copied();
            }
            self.update_root_screen();
            web_host::surface_close(top);
        }
    }

    fn sync(&mut self) {
        for _ in 0..8 {
            let cmds: Vec<FeCmd> = std::mem::take(&mut self.srv.fe);
            if cmds.is_empty() {
                break;
            }
            for c in cmds {
                match c {
                    FeCmd::Show(id) => self.x_show(id),
                    FeCmd::Hide(id) | FeCmd::Destroy(id) => self.x_gone(id),
                    FeCmd::Configure(id) => {
                        if self.x_surfaces.contains_key(&id) {
                            self.place_x(id, false);
                        } else if let Some(&(_, owner)) = self.dialogs.iter().find(|d| d.0 == id) {
                            self.place_dialog(id, owner);
                        } else if let Some(owner) = self.owner_of(id) {
                            if let Some(s) = self.x_surfaces.get_mut(&owner) {
                                s.fb.dirty = true;
                            }
                        }
                    }
                    FeCmd::Title(id) => {
                        if let Some(owner) = self.owner_of(id) {
                            let title = self.x_title(owner);
                            web_host::surface_title(owner, &title);
                        }
                    }
                    FeCmd::Hints(id) => {
                        if self.x_surfaces.contains_key(&id) {
                            self.place_x(id, true);
                        }
                    }
                    FeCmd::Cursor(id) => {
                        if let Some(owner) = self.owner_of(id).or(self.last_x_surface) {
                            self.update_x_cursor(owner);
                        }
                    }
                    FeCmd::Raise(id) => {
                        if let Some(owner) = self.owner_of(id) {
                            if let Some(s) = self.x_surfaces.get_mut(&owner) {
                                s.fb.dirty = true;
                            }
                        }
                    }
                    FeCmd::Focus(id) => {
                        if self.x_surfaces.contains_key(&id) {
                            web_host::surface_focus(id);
                        } else if let Some(&(_, owner)) = self.dialogs.iter().find(|d| d.0 == id) {
                            let owner_focused = if let Some(s) = self.x_surfaces.get_mut(&owner) {
                                s.key_top = id;
                                s.focused
                            } else {
                                false
                            };
                            if owner_focused {
                                self.set_x_focus(Some(id));
                            }
                            web_host::surface_focus(owner);
                        }
                    }
                    FeCmd::Bell => web_host::bell(),
                    FeCmd::Clipboard(text) => web_host::set_clipboard(&text),
                }
            }
        }
        let dirty: Vec<u32> = self.srv.dirty.drain().collect();
        for d in dirty {
            if let Some(owner) = self.owner_of(d) {
                if let Some(s) = self.x_surfaces.get_mut(&owner) {
                    s.fb.dirty = true;
                }
            }
        }
        self.srv.flush();
    }

    // ---- cursors ----

    fn update_term_cursor(&mut self) {
        let css = match &self.term {
            Some(term) if !term.mouse_tracking() => "text",
            _ => "default",
        };
        if css != self.term_cursor_css {
            self.term_cursor_css = css.to_string();
            web_host::surface_cursor(TERM_SURFACE, css);
        }
    }

    fn update_x_cursor(&mut self, sid: u32) {
        let Some(over) = self.x_surfaces.get(&sid).map(|s| s.over) else { return };
        let css = match over {
            XOver::X(_) => {
                let shown_owner = self.owner_of(self.srv.input.cursor_shown.0);
                let cur = if shown_owner == Some(sid) {
                    self.srv.current_cursor()
                } else {
                    None
                };
                match cur.as_deref() {
                    Some(Cursor::Shape(g)) => ui::cursor_css(*g).to_string(),
                    Some(Cursor::Image { w, h, hx, hy, rgba, scale }) => {
                        let s = (*scale).max(1) as u32;
                        let (small, lw, lh, lhx, lhy) = ui::cursor_rgba(*w, *h, *hx, *hy, rgba, s);
                        let png = encode_rgba_png(lw as u32, lh as u32, &small);
                        format!(
                            "url(data:image/png;base64,{}) {} {}, auto",
                            base64_encode(&png),
                            lhx,
                            lhy
                        )
                    }
                    None => "default".to_string(),
                }
            }
            XOver::Root | XOver::Nothing => "default".to_string(),
        };
        if let Some(s) = self.x_surfaces.get_mut(&sid) {
            if css != s.cursor_css {
                s.cursor_css = css.clone();
                web_host::surface_cursor(sid, &css);
            }
        }
    }

    // ---- hit testing & input ----

    fn x_hit(&self, top: u32, x: f64, y: f64) -> bool {
        let Some(w) = self.srv.wins.get(&top) else { return false };
        if !self.srv.viewable(top) {
            return false;
        }
        let (x0, y0) = (w.x as f64, w.y as f64);
        let (ww, wh) = ((w.w + 2 * w.bw) as f64, (w.h + 2 * w.bw) as f64);
        x >= x0 && y >= y0 && x < x0 + ww && y < y0 + wh
    }

    fn hit_x(&self, sid: u32, x: f64, y: f64) -> XOver {
        if let Some(root) = self.srv.wins.get(&ROOT) {
            for &c in root.children.iter().rev() {
                if self.overlays.iter().any(|&(o, owner)| o == c && owner == sid)
                    && self.x_hit(c, x, y)
                {
                    return XOver::X(c);
                }
            }
        }
        for &(d, owner) in self.dialogs.iter().rev() {
            if owner == sid && self.x_hit(d, x, y) {
                return XOver::X(d);
            }
        }
        if self.x_hit(sid, x, y) {
            XOver::X(sid)
        } else {
            XOver::Root
        }
    }

    fn grab_for_surface(&self, sid: u32) -> Option<u32> {
        let g = self.srv.input.grab.as_ref()?;
        (self.owner_of(g.win) == Some(sid)).then(|| self.srv.toplevel_of(g.win))
    }

    fn active_x_top(&self, sid: u32) -> Option<u32> {
        let s = self.x_surfaces.get(&sid)?;
        self.grab_for_surface(sid)
            .or(match s.pressed {
                Some(XOver::X(w)) => Some(w),
                _ => None,
            })
            .or(match s.over {
                XOver::X(w) => Some(w),
                _ => None,
            })
    }

    fn term_cell(&self, x: f64, y: f64) -> (usize, usize) {
        let s = self.scale as f64;
        let col = (((x - PAD) * s) / self.cell.w as f64).floor().max(0.0) as usize;
        let row = (((y - PAD) * s) / self.cell.h as f64).floor().max(0.0) as usize;
        (col, row)
    }

    fn send_x_motion(&mut self, top: u32, x: f64, y: f64) {
        if let Some(w) = self.srv.wins.get(&top) {
            let (lx, ly) = (x - w.x as f64, y - w.y as f64);
            self.srv.input_motion(top, lx, ly);
        }
    }

    pub fn on_mouse_move(&mut self, sid: u32, x: f64, y: f64) {
        if sid == TERM_SURFACE {
            self.term_ptr = (x, y);
            let (col, row) = self.term_cell(x, y);
            if let Some(term) = self.term.as_mut() {
                if term.is_selecting() {
                    term.update_selection(col, row);
                    self.term_fb.dirty = true;
                } else if term.mouse_tracking() {
                    if let Some(b) = term.encode_mouse_move(col, row, self.mods) {
                        web_host::ws_send(&msg_u32_bytes(C_TERM_INPUT, TERM_ID, &b));
                    }
                }
            }
            self.update_term_cursor();
            return;
        }

        if !self.x_surfaces.contains_key(&sid) {
            return;
        }
        self.last_x_surface = Some(sid);
        let new_over = self.hit_x(sid, x, y);
        let (old_over, pressed) = {
            let s = self.x_surfaces.get_mut(&sid).unwrap();
            s.ptr = (x, y);
            let old = s.over;
            s.over = new_over;
            (old, s.pressed)
        };

        if self.grab_for_surface(sid).is_some() || matches!(pressed, Some(XOver::X(_))) {
            if let Some(top) = self.active_x_top(sid) {
                self.send_x_motion(top, x, y);
                self.sync();
            }
            self.update_x_cursor(sid);
            return;
        }

        if old_over != new_over {
            if let XOver::X(old_top) = old_over {
                self.srv.input_leave(old_top);
            }
            if let XOver::X(new_top) = new_over {
                self.send_x_motion(new_top, x, y);
            }
            self.sync();
        } else if let XOver::X(top) = new_over {
            self.send_x_motion(top, x, y);
            self.sync();
        }
        self.update_x_cursor(sid);
    }

    pub fn on_mouse_button(&mut self, sid: u32, btn: u8, pressed: bool, mods: u8) {
        self.mods = mods;
        self.srv.input_mods(mod_bits(mods));
        let xbtn = match btn {
            0 => 1u8,
            1 => 2,
            2 => 3,
            _ => return,
        };

        if sid == TERM_SURFACE {
            let (col, row) = self.term_cell(self.term_ptr.0, self.term_ptr.1);
            if pressed {
                self.term_pressed = true;
                if let Some(term) = self.term.as_mut() {
                    if term.mouse_tracking() && (mods & MOD_SHIFT) == 0 {
                        if let Some(b) = term.encode_mouse(btn, true, col, row, mods) {
                            web_host::ws_send(&msg_u32_bytes(C_TERM_INPUT, TERM_ID, &b));
                        }
                    } else if btn == 0 {
                        term.begin_selection(col, row);
                        self.term_fb.dirty = true;
                    }
                }
            } else {
                let was = std::mem::replace(&mut self.term_pressed, false);
                if let Some(term) = self.term.as_mut() {
                    if term.is_selecting() {
                        // Only the left button ends a drag-selection: releasing
                        // another button mid-drag leaves it going.
                        if btn == 0 {
                            term.end_selection();
                            if let Some(sel) = term.selected_text() {
                                web_host::set_clipboard(&sel);
                            }
                            self.term_fb.dirty = true;
                        } else {
                            self.term_pressed = true;
                        }
                    } else if was && term.mouse_tracking() && (mods & MOD_SHIFT) == 0 {
                        if let Some(b) = term.encode_mouse(btn, false, col, row, mods) {
                            web_host::ws_send(&msg_u32_bytes(C_TERM_INPUT, TERM_ID, &b));
                        }
                    }
                }
            }
            return;
        }

        let Some(ptr) = self.x_surfaces.get(&sid).map(|s| s.ptr) else { return };
        self.last_x_surface = Some(sid);
        if pressed {
            let over = self.hit_x(sid, ptr.0, ptr.1);
            if let Some(s) = self.x_surfaces.get_mut(&sid) {
                s.over = over;
            }
            if let Some(top) = self.grab_for_surface(sid) {
                self.send_x_motion(top, ptr.0, ptr.1);
                self.srv.input_button(top, xbtn, true);
                self.sync();
                return;
            }
            if let Some(s) = self.x_surfaces.get_mut(&sid) {
                s.pressed = Some(over);
            }
            if let XOver::X(top) = over {
                let is_overlay = self.overlays.iter().any(|o| o.0 == top);
                if !is_overlay {
                    let focused = if let Some(s) = self.x_surfaces.get_mut(&sid) {
                        s.key_top = top;
                        s.focused
                    } else {
                        false
                    };
                    self.srv.input_raise(top);
                    if focused {
                        self.set_x_focus(Some(top));
                    }
                }
                self.send_x_motion(top, ptr.0, ptr.1);
                self.srv.input_button(top, xbtn, true);
                self.sync();
            }
        } else {
            let was = self.x_surfaces.get_mut(&sid).and_then(|s| s.pressed.take());
            let target = self.grab_for_surface(sid).or(match was {
                Some(XOver::X(w)) => Some(w),
                _ => None,
            });
            if let Some(top) = target {
                self.send_x_motion(top, ptr.0, ptr.1);
                self.srv.input_button(top, xbtn, false);
                self.sync();
            }
        }
    }

    pub fn on_wheel(&mut self, sid: u32, dx: f64, dy: f64, mods: u8) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        let dx = dx.clamp(-MAX_WHEEL_DELTA, MAX_WHEEL_DELTA);
        let dy = dy.clamp(-MAX_WHEEL_DELTA, MAX_WHEEL_DELTA);
        self.mods = mods;
        self.srv.input_mods(mod_bits(mods));
        if sid == TERM_SURFACE {
            let lines = (dy / 20.0).round() as i32;
            let lines = if lines == 0 && dy != 0.0 { dy.signum() as i32 } else { lines };
            let (col, row) = self.term_cell(self.term_ptr.0, self.term_ptr.1);
            if let Some(term) = self.term.as_mut() {
                if term.mouse_tracking() {
                    let btn = if dy < 0.0 { 4 } else { 5 };
                    if let Some(b) = term.encode_mouse(btn, true, col, row, mods) {
                        web_host::ws_send(&msg_u32_bytes(C_TERM_INPUT, TERM_ID, &b));
                    }
                } else {
                    term.scroll_lines(-lines);
                    self.term_fb.dirty = true;
                }
            }
            return;
        }

        let Some(ptr) = self.x_surfaces.get(&sid).map(|s| s.ptr) else { return };
        if let XOver::X(top) = self.hit_x(sid, ptr.0, ptr.1) {
            self.send_x_motion(top, ptr.0, ptr.1);
            let (mut sx, mut sy) = self.x_surfaces.get(&sid).map(|s| s.scroll).unwrap_or((0.0, 0.0));
            sx += dx;
            sy += dy;
            while sy.abs() >= WHEEL_STEP {
                let b = if sy < 0.0 { 4 } else { 5 };
                sy -= sy.signum() * WHEEL_STEP;
                self.srv.input_button(top, b, true);
                self.srv.input_button(top, b, false);
            }
            while sx.abs() >= WHEEL_STEP {
                let b = if sx < 0.0 { 6 } else { 7 };
                sx -= sx.signum() * WHEEL_STEP;
                self.srv.input_button(top, b, true);
                self.srv.input_button(top, b, false);
            }
            if let Some(s) = self.x_surfaces.get_mut(&sid) {
                s.scroll = (sx, sy);
            }
            self.sync();
        }
    }

    pub fn on_key(&mut self, sid: u32, code: &str, key: &str, pressed: bool, repeat: bool, mods: u8) {
        self.mods = mods;
        self.srv.input_mods(mod_bits(mods));

        if sid == TERM_SURFACE {
            if pressed
                && ((mods & MOD_CTRL) != 0 && (mods & MOD_SHIFT) != 0 || (mods & MOD_META) != 0)
                && is_key(key, code, 'c')
            {
                if let Some(term) = self.term.as_ref() {
                    if let Some(sel) = term.selected_text() {
                        web_host::set_clipboard(&sel);
                    }
                }
                return;
            }
            if !pressed {
                return;
            }
            if (mods & MOD_META) != 0 {
                return;
            }
            if let Some(term) = self.term.as_mut() {
                if let Some(bytes) = term.encode_key(key, mods) {
                    term.reset_scroll();
                    term.clear_selection();
                    web_host::ws_send(&msg_u32_bytes(C_TERM_INPUT, TERM_ID, &bytes));
                    self.term_fb.dirty = true;
                }
            }
            return;
        }

        let Some(key_top) = self.x_surfaces.get(&sid).map(|s| s.key_top) else { return };
        self.last_x_surface = Some(sid);
        if self.focused_x != Some(key_top) {
            self.set_x_focus(Some(key_top));
        }
        let mapped = keymap::from_dom_code(code)
            .map(|kc| (kc, false))
            .or_else(|| keymap::from_dom_key(key));
        if let Some((kc, needs_shift)) = mapped {
            let synth_shift = needs_shift && (mods & MOD_SHIFT) == 0;
            if synth_shift {
                self.srv.input_mods(mod_bits(mods | MOD_SHIFT));
            }
            if pressed && repeat {
                self.srv.input_key_repeat(kc);
            } else {
                self.srv.input_key(kc, pressed);
            }
            if synth_shift {
                self.srv.input_mods(mod_bits(mods));
            }
            self.sync();
        }
    }

    /// Multi-click selection in the terminal (`mode`: 2 = word, 3 = line).
    /// Returns false when the click isn't a selection (another surface, or the
    /// terminal app tracks the mouse and Shift isn't held): the caller then
    /// sends it as an ordinary button press, so the app still sees every click.
    pub fn on_select_click(&mut self, sid: u32, mode: u8, mods: u8) -> bool {
        if sid != TERM_SURFACE {
            return false;
        }
        let (col, row) = self.term_cell(self.term_ptr.0, self.term_ptr.1);
        let Some(term) = self.term.as_mut() else { return false };
        if term.mouse_tracking() && (mods & MOD_SHIFT) == 0 {
            return false;
        }
        match mode {
            2 => term.select_word(col, row),
            3 => term.select_line(row),
            _ => return false,
        }
        self.term_pressed = false;
        if let Some(sel) = term.selected_text() {
            web_host::set_clipboard(&sel);
        }
        self.term_fb.dirty = true;
        true
    }

    /// Push the current terminal selection to the host clipboard, if any.
    pub fn copy_selection(&self, sid: u32) -> bool {
        if sid != TERM_SURFACE {
            return false;
        }
        if let Some(sel) = self.term.as_ref().and_then(|t| t.selected_text()) {
            web_host::set_clipboard(&sel);
            return true;
        }
        false
    }

    pub fn on_paste(&mut self, sid: u32, text: &str) {
        self.srv.os_clipboard(text.to_string());
        if sid == TERM_SURFACE {
            if let Some(term) = self.term.as_mut() {
                let bytes = term.paste_bytes(text);
                term.reset_scroll();
                term.clear_selection();
                web_host::ws_send(&msg_u32_bytes(C_TERM_INPUT, TERM_ID, &bytes));
                self.term_fb.dirty = true;
            }
        } else {
            self.sync();
        }
    }

    pub fn on_clipboard(&mut self, text: &str) {
        self.srv.os_clipboard(text.to_string());
        self.sync();
    }

    pub fn on_focus(&mut self, sid: u32, focused: bool) {
        if !focused {
            self.mods = 0;
            self.srv.input_mods(0);
        }
        if sid == TERM_SURFACE {
            self.term_focused = focused;
            if !focused {
                self.term_pressed = false;
                // The button-up may never come (Alt-Tab mid-drag): end the
                // drag here, or later motion would keep extending it.
                if let Some(term) = self.term.as_mut() {
                    if term.is_selecting() {
                        term.end_selection();
                    }
                }
            }
            if focused {
                self.set_x_focus(None);
                self.sync();
            }
            if let Some(term) = self.term.as_ref() {
                if let Some(b) = term.focus_bytes(focused) {
                    web_host::ws_send(&msg_u32_bytes(C_TERM_INPUT, TERM_ID, b));
                }
            }
            self.term_fb.dirty = true;
            return;
        }

        let key_top = match self.x_surfaces.get_mut(&sid) {
            Some(s) => {
                s.focused = focused;
                if !focused {
                    s.pressed = None;
                }
                s.fb.dirty = true;
                s.key_top
            }
            None => return,
        };
        if focused {
            self.last_x_surface = Some(sid);
            self.srv.input_raise(sid);
            let ds: Vec<u32> = self.dialogs.iter().filter(|d| d.1 == sid).map(|d| d.0).collect();
            for d in ds {
                self.srv.input_raise(d);
            }
            self.set_x_focus(Some(key_top));
        } else if self.focused_x == Some(key_top) {
            self.set_x_focus(None);
        }
        self.sync();
    }

    // ---- rendering ----

    fn draw_x(&self, cv: &mut Canvas, top: u32, frame: bool) {
        let Some(w) = self.srv.wins.get(&top) else { return };
        let s = self.srv.scale;
        let (x0, y0) = (w.x * s, w.y * s);
        let Some((pw, ph)) = self.srv.top_size(top) else { return };
        if frame {
            for k in 1..=(3 * s) {
                let a = 90 - k * 25 / s;
                let edge = [x0 - k, y0 - k, pw + 2 * k, ph + 2 * k];
                for yy in edge[1]..edge[1] + edge[3] {
                    for xx in [edge[0], edge[0] + edge[2] - 1] {
                        cv.blend(xx, yy, 0, a.max(0) as u32);
                    }
                }
                for xx in edge[0] + 1..edge[0] + edge[2] - 1 {
                    for yy in [edge[1], edge[1] + edge[3] - 1] {
                        cv.blend(xx, yy, 0, a.max(0) as u32);
                    }
                }
            }
        }
        let cw = cv.w;
        self.srv.compose_into(top, cv.d, cw, x0, y0, cv.clip);
    }

    /// Render surface `sid` if dirty; returns true when its RGBA buffer updated.
    pub fn render_surface(&mut self, sid: u32) -> bool {
        let s = self.scale;
        if sid == TERM_SURFACE {
            if !self.term_fb.dirty {
                return false;
            }
            self.term_fb.dirty = false;
            let (fw, fh) = (
                (self.term_fb.logical_w * s as f64).round() as i32,
                (self.term_fb.logical_h * s as f64).round() as i32,
            );
            let Some(pixels) = fw.checked_mul(fh).filter(|&p| p > 0) else {
                return false;
            };
            let mut frame = std::mem::take(&mut self.term_fb.frame);
            frame.resize(pixels as usize, 0);
            {
                let mut cv = Canvas::new(fw, fh, &mut frame);
                cv.fill(0, 0, fw, fh, TERM_BG);
                if let Some(term) = self.term.as_ref() {
                    let pad = (PAD * s as f64).round() as i32;
                    term.render(&self.kit, &mut cv, pad, pad, self.cell, self.term_focused);
                } else {
                    let msg = if self.session_ended {
                        "Shell exited"
                    } else if self.connected {
                        "Starting shell…"
                    } else {
                        "Connecting to device…"
                    };
                    let tw = self.kit.text_width(SANS, 14.0 * s as f32, msg);
                    let tx = ((fw as f32 - tw) / 2.0).max(16.0) as i32;
                    let ty = fh / 2;
                    cv.text(&self.kit, SANS, 14.0 * s as f32, tx, ty, msg, DIM_TEXT, fw - 32);
                }
            }
            self.term_fb.finish_rgba(frame, fw, fh);
            return true;
        }

        let (fw, fh, mut frame) = {
            let Some(surf) = self.x_surfaces.get_mut(&sid) else {
                return false;
            };
            if !surf.fb.dirty {
                return false;
            }
            surf.fb.dirty = false;
            let fw = (surf.fb.logical_w * s as f64).round() as i32;
            let fh = (surf.fb.logical_h * s as f64).round() as i32;
            (fw, fh, std::mem::take(&mut surf.fb.frame))
        };
        let Some(pixels) = fw.checked_mul(fh).filter(|&p| p > 0) else {
            return false;
        };
        frame.resize(pixels as usize, 0);
        {
            let mut cv = Canvas::new(fw, fh, &mut frame);
            let hole = self.srv.wins.get(&sid).and_then(|x| {
                let (pw, ph) = self.srv.top_size(sid)?;
                Some([x.x * s, x.y * s, x.x * s + pw, x.y * s + ph])
            });
            cv.fill_around([0, 0, fw, fh], hole, X_BG);
            self.draw_x(&mut cv, sid, false);
            for &(d, owner) in &self.dialogs {
                if owner == sid {
                    self.draw_x(&mut cv, d, true);
                }
            }
            if let Some(root) = self.srv.wins.get(&ROOT) {
                for &c in &root.children {
                    if self.overlays.iter().any(|&(o, owner)| o == c && owner == sid)
                        && self.srv.viewable(c)
                    {
                        self.draw_x(&mut cv, c, false);
                    }
                }
            }
        }
        if let Some(surf) = self.x_surfaces.get_mut(&sid) {
            surf.fb.finish_rgba(frame, fw, fh);
        }
        true
    }

    pub fn fb_ptr(&self, sid: u32) -> *const u8 {
        if sid == TERM_SURFACE {
            self.term_fb.rgba.as_ptr()
        } else {
            self.x_surfaces
                .get(&sid)
                .map_or(std::ptr::null(), |s| s.fb.rgba.as_ptr())
        }
    }

    pub fn fb_w(&self, sid: u32) -> u32 {
        if sid == TERM_SURFACE {
            self.term_fb.frame_size.0.max(0) as u32
        } else {
            self.x_surfaces
                .get(&sid)
                .map_or(0, |s| s.fb.frame_size.0.max(0) as u32)
        }
    }

    pub fn fb_h(&self, sid: u32) -> u32 {
        if sid == TERM_SURFACE {
            self.term_fb.frame_size.1.max(0) as u32
        } else {
            self.x_surfaces
                .get(&sid)
                .map_or(0, |s| s.fb.frame_size.1.max(0) as u32)
        }
    }
}

/// Minimal uncompressed RGBA PNG encoder (used for small custom X11 cursors).
fn encode_rgba_png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    fn crc32(b: &[u8]) -> u32 {
        let mut c = 0xffff_ffffu32;
        for &x in b {
            c ^= x as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { (c >> 1) ^ 0xedb8_8320 } else { c >> 1 };
            }
        }
        !c
    }
    fn chunk(out: &mut Vec<u8>, ty: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(ty);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }
    let mut raw = Vec::with_capacity((w * 4 + 1) as usize * h as usize);
    for y in 0..h as usize {
        raw.push(0);
        let row = y * (w as usize) * 4;
        raw.extend_from_slice(&rgba[row..row + (w as usize) * 4]);
    }
    let mut zlib = vec![0x78, 0x01];
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in &raw {
        a = (a + byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    let mut pos = 0;
    while pos < raw.len() {
        let n = (raw.len() - pos).min(65535);
        let last = pos + n == raw.len();
        zlib.push(if last { 1 } else { 0 });
        zlib.extend_from_slice(&(n as u16).to_le_bytes());
        zlib.extend_from_slice(&(!(n as u16)).to_le_bytes());
        zlib.extend_from_slice(&raw[pos..pos + n]);
        pos += n;
    }
    zlib.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut out = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &zlib);
    chunk(&mut out, b"IEND", &[]);
    out
}

fn base64_encode(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for c in input.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | (*c.get(2).unwrap_or(&0) as u32);
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(if c.len() > 1 { T[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if c.len() > 2 { T[(n & 63) as usize] as char } else { '=' });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn x11_setup(cookie: &[u8; 16]) -> Vec<u8> {
        let auth_name = b"MIT-MAGIC-COOKIE-1";
        let mut setup = Vec::new();
        setup.push(b'l');
        setup.push(0);
        setup.extend_from_slice(&11u16.to_le_bytes());
        setup.extend_from_slice(&0u16.to_le_bytes());
        setup.extend_from_slice(&(auth_name.len() as u16).to_le_bytes());
        setup.extend_from_slice(&(cookie.len() as u16).to_le_bytes());
        setup.extend_from_slice(&0u16.to_le_bytes());
        setup.extend_from_slice(auth_name);
        while setup.len() % 4 != 0 {
            setup.push(0);
        }
        setup.extend_from_slice(cookie);
        setup
    }

    #[test]
    fn x11_client_opens_independent_surface_and_renders_with_terminal() {
        let mut app = WebApp::new(800.0, 600.0, 1);
        let cookie = [0x42u8; 16];
        let mut hello = vec![S_HELLO];
        hello.extend_from_slice(&cookie);
        hello.extend_from_slice(b"testbox");
        app.on_ws_msg(&hello);
        assert!(app.term.is_some());

        app.on_ws_msg(&msg_u32_u32(S_TERM_OPENED, TERM_ID, 10));
        app.on_ws_msg(&msg_u32_u32(S_X11_OPEN, 7, 10));
        app.on_ws_msg(&msg_u32_bytes(S_X11_DATA, 7, &x11_setup(&cookie)));

        let wid: u32 = 1u32 << crate::proto::CLIENT_SHIFT | 1;
        let mut reqs = Vec::new();
        // CreateWindow + MapWindow
        reqs.extend_from_slice(&[1, 0]);
        reqs.extend_from_slice(&8u16.to_le_bytes());
        reqs.extend_from_slice(&wid.to_le_bytes());
        reqs.extend_from_slice(&ROOT.to_le_bytes());
        reqs.extend_from_slice(&0i16.to_le_bytes());
        reqs.extend_from_slice(&0i16.to_le_bytes());
        reqs.extend_from_slice(&200u16.to_le_bytes());
        reqs.extend_from_slice(&150u16.to_le_bytes());
        reqs.extend_from_slice(&0u16.to_le_bytes());
        reqs.extend_from_slice(&1u16.to_le_bytes());
        reqs.extend_from_slice(&0u32.to_le_bytes());
        reqs.extend_from_slice(&0u32.to_le_bytes());
        reqs.extend_from_slice(&[8, 0]);
        reqs.extend_from_slice(&2u16.to_le_bytes());
        reqs.extend_from_slice(&wid.to_le_bytes());
        app.on_ws_msg(&msg_u32_bytes(S_X11_DATA, 7, &reqs));

        assert!(app.x_surfaces.contains_key(&wid));

        // Terminal and X11 surface render independently at different viewport sizes.
        app.resize_surface(wid, 640.0, 480.0);
        assert!(app.render_surface(TERM_SURFACE));
        assert_eq!((app.fb_w(TERM_SURFACE), app.fb_h(TERM_SURFACE)), (800, 600));
        assert!(app.render_surface(wid));
        assert_eq!((app.fb_w(wid), app.fb_h(wid)), (640, 480));

        // Closing the X11 surface disconnects client without closing the terminal.
        app.close_surface(wid);
        app.on_ws_msg(&msg_u32(S_X11_CLOSE, 7));
        assert!(!app.x_surfaces.contains_key(&wid));
        assert!(app.term.is_some());
        assert_eq!(app.focused_x, None);
    }

    #[test]
    fn non_finite_inputs_and_ctrl_shift_c_are_handled_safely() {
        let mut app = WebApp::new(800.0, 600.0, 1);
        let mut hello = vec![S_HELLO];
        hello.extend_from_slice(&[0x11u8; 16]);
        hello.extend_from_slice(b"testbox");
        app.on_ws_msg(&hello);

        // Non-finite or huge dimensions must not panic or wrap.
        app.resize_surface(TERM_SURFACE, f64::INFINITY, f64::NAN);
        app.resize_surface(TERM_SURFACE, 1e9, 1e9);
        assert!(app.term_fb.logical_w <= MAX_DIM);
        assert!(app.term_fb.logical_h <= MAX_DIM);
        assert!(app.render_surface(TERM_SURFACE));

        // NaN / huge wheel deltas must not poison scroll or spin.
        app.on_wheel(TERM_SURFACE, f64::NAN, f64::INFINITY, 0);
        app.on_wheel(TERM_SURFACE, 0.0, 1e9, 0);

        // Ctrl+Shift+C without selection must not fall through to SIGINT.
        app.on_key(TERM_SURFACE, "KeyC", "C", true, false, MOD_CTRL | MOD_SHIFT);

        // Blur clears modifier state.
        app.mods = MOD_CTRL;
        app.on_focus(TERM_SURFACE, false);
        assert_eq!(app.mods, 0);

        // WS close tears down terminal and X11 state cleanly.
        app.on_ws_closed();
        assert!(app.term.is_none());
    }

    #[test]
    fn shift_drag_selects_with_mouse_tracking_and_mobile_keys_work() {
        let mut app = WebApp::new(360.0, 180.0, 2);
        let mut hello = vec![S_HELLO];
        hello.extend_from_slice(&[0x22u8; 16]);
        hello.extend_from_slice(b"phone");
        app.on_ws_msg(&hello);
        // Enable SGR mouse tracking and print text
        app.on_ws_msg(&msg_u32_bytes(S_TERM_OUTPUT, TERM_ID, b"\x1b[?1000;1006hhello world"));
        assert!(app.term.as_ref().unwrap().mouse_tracking());

        // Shift+Drag must select text even while mouse tracking is active,
        // and releasing Shift before mouse-up must still finish the selection.
        let cw = app.cell.w as f64 / app.scale as f64;
        let ch = app.cell.h as f64 / app.scale as f64;
        app.on_mouse_move(TERM_SURFACE, PAD + 0.5 * cw, PAD + 0.5 * ch);
        app.on_mouse_button(TERM_SURFACE, 0, true, MOD_SHIFT);
        app.on_mouse_move(TERM_SURFACE, PAD + 4.5 * cw, PAD + 0.5 * ch);
        app.on_mouse_button(TERM_SURFACE, 0, false, 0);
        assert_eq!(app.term.as_ref().unwrap().selected_text().as_deref(), Some("hello"));
        assert!(app.copy_selection(TERM_SURFACE));

        // Double-click word selection with Shift during mouse tracking
        app.on_mouse_move(TERM_SURFACE, PAD + 7.5 * cw, PAD + 0.5 * ch);
        assert!(app.on_select_click(TERM_SURFACE, 2, MOD_SHIFT));
        assert_eq!(app.term.as_ref().unwrap().selected_text().as_deref(), Some("world"));

        // Without Shift the app tracks the mouse: a double-click is not a
        // selection, so the caller must send it to the app as a press.
        assert!(!app.on_select_click(TERM_SURFACE, 2, 0));

        // Releasing another button mid-drag doesn't end the selection; the
        // left button's release still does.
        app.on_mouse_move(TERM_SURFACE, PAD + 0.5 * cw, PAD + 0.5 * ch);
        app.on_mouse_button(TERM_SURFACE, 0, true, MOD_SHIFT);
        app.on_mouse_move(TERM_SURFACE, PAD + 2.5 * cw, PAD + 0.5 * ch);
        app.on_mouse_button(TERM_SURFACE, 2, false, 0);
        assert!(app.term.as_ref().unwrap().is_selecting());
        app.on_mouse_button(TERM_SURFACE, 0, false, 0);
        assert!(!app.term.as_ref().unwrap().is_selecting());
        assert_eq!(app.term.as_ref().unwrap().selected_text().as_deref(), Some("hel"));

        // Losing focus mid-drag ends the drag: later motion doesn't extend it.
        app.on_mouse_move(TERM_SURFACE, PAD + 0.5 * cw, PAD + 0.5 * ch);
        app.on_mouse_button(TERM_SURFACE, 0, true, MOD_SHIFT);
        app.on_mouse_move(TERM_SURFACE, PAD + 1.5 * cw, PAD + 0.5 * ch);
        app.on_focus(TERM_SURFACE, false);
        assert!(!app.term.as_ref().unwrap().is_selecting());
        app.on_mouse_move(TERM_SURFACE, PAD + 6.5 * cw, PAD + 0.5 * ch);
        assert_eq!(app.term.as_ref().unwrap().selected_text().as_deref(), Some("he"));

        // The copy shortcut follows the layout's letter; the physical key
        // counts only when the layout doesn't type a Latin letter there.
        assert!(is_key("c", "KeyC", 'c'));
        assert!(is_key("C", "KeyI", 'c')); // Dvorak: C is on the I key
        assert!(!is_key("j", "KeyC", 'c')); // Dvorak: J is on the C key
        assert!(is_key("\u{441}", "KeyC", 'c')); // Russian: с

        // Mobile virtual keyboard fallback mapping (empty DOM code)
        assert_eq!(keymap::from_dom_key("a"), Some((38, false)));
        assert_eq!(keymap::from_dom_key("A"), Some((38, true)));
        assert_eq!(keymap::from_dom_key("!"), Some((10, true)));
        assert_eq!(keymap::from_dom_key("Enter"), Some((36, false)));
        assert_eq!(keymap::from_dom_key("Backspace"), Some((22, false)));
    }
}
