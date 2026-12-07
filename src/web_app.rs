// SPDX-License-Identifier: MIT
//! The tabbed crystalX front end for WebAssembly: terminals and X11 windows
//! side by side in one `<canvas>`, speaking the binary WebSocket protocol
//! (`web_proto`) back to the device daemon (`crystalx --web`).

use crate::keymap;
use crate::proto::ROOT;
use crate::server::{ClientSink, FeCmd, Server};
use crate::ui::{self, Canvas, Kit, MONO, SANS, SANS_BOLD, WHEEL_STEP};
use crate::web_host;
use crate::web_proto::*;
use crate::web_term::{CellSize, WebTerm, BG as TERM_BG, MOD_ALT, MOD_CTRL, MOD_META, MOD_SHIFT};
use crate::window::Cursor;
use std::collections::HashMap;

const BAR: f64 = 36.0;
const PAD: f64 = 6.0;
const FONT_PT: f32 = 13.0;

const BAR_BG: u32 = 0x0f1115;
const TAB_BG: u32 = 0x1a1d23;
const TAB_HOVER: u32 = 0x252933;
const X_BG: u32 = 0x0d0f12;
const DIM_TEXT: u32 = 0x8f98a8;
const TEXT: u32 = 0xeef1f5;
const GROUP: [u32; 6] = [0x61afef, 0x98c379, 0xe5c07b, 0xc678dd, 0x56b6c2, 0xe06c75];

fn group_color(g: u64) -> u32 {
    GROUP[(g.wrapping_sub(1) as usize) % GROUP.len()]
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

#[allow(clippy::large_enum_variant)]
enum Kind {
    Term { term_id: u32, term: WebTerm },
    X(u32),
}

struct Tab {
    id: u64,
    kind: Kind,
    group: u64,
    display: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Over {
    Nothing,
    Bar,
    Term,
    X(u32),
    XRoot,
}

#[derive(Clone, Copy, PartialEq)]
enum BarHit {
    Nothing,
    Tab(usize),
    Close(usize),
    Plus,
}

pub struct WebApp {
    srv: Server,
    kit: Kit,
    cell: CellSize,
    logical_w: f64,
    logical_h: f64,
    scale: i32,
    tabs: Vec<Tab>,
    active: usize,
    next_id: u64,
    next_term_id: u32,
    /// display number -> tab id
    displays: HashMap<u32, u64>,
    /// dialogs (window id, owning tab id)
    dialogs: Vec<(u32, u64)>,
    overlays: Vec<u32>,
    key_top: HashMap<u64, u32>,
    frame: Vec<u32>,
    rgba: Vec<u8>,
    frame_size: (i32, i32),
    dirty: bool,
    focused: bool,
    mods: u8,
    ptr: (f64, f64),
    over: Over,
    pressed: Option<Over>,
    hover_bar: BarHit,
    scroll: (f64, f64),
    cursor_css: String,
    host_label: String,
    connected: bool,
}

impl WebApp {
    pub fn new(logical_w: f64, logical_h: f64, scale: i32) -> WebApp {
        let scale = scale.clamp(1, 4);
        let logical_w = logical_w.max(320.0);
        let logical_h = logical_h.max(200.0);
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
            logical_w,
            logical_h,
            scale,
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            next_term_id: 1,
            displays: HashMap::new(),
            dialogs: Vec::new(),
            overlays: Vec::new(),
            key_top: HashMap::new(),
            frame: Vec::new(),
            rgba: Vec::new(),
            frame_size: (0, 0),
            dirty: true,
            focused: true,
            mods: 0,
            ptr: (0.0, 0.0),
            over: Over::Nothing,
            pressed: None,
            hover_bar: BarHit::Nothing,
            scroll: (0.0, 0.0),
            cursor_css: "default".into(),
            host_label: "device".into(),
            connected: false,
        }
    }

    pub fn resize(&mut self, logical_w: f64, logical_h: f64, _scale: i32) {
        let logical_w = logical_w.max(320.0);
        let logical_h = logical_h.max(200.0);
        if (logical_w - self.logical_w).abs() < 0.5 && (logical_h - self.logical_h).abs() < 0.5 {
            return;
        }
        self.logical_w = logical_w;
        self.logical_h = logical_h;
        let sw = logical_w.round() as i32;
        let sh = logical_h.round() as i32;
        self.srv.screen_w = sw;
        self.srv.screen_h = sh;
        self.srv.mm_w = sw * 254 / 960;
        self.srv.mm_h = sh * 254 / 960;
        if let Some(root) = self.srv.wins.get_mut(&ROOT) {
            root.w = sw;
            root.h = sh;
        }
        self.relayout();
    }

    fn term_grid(&self) -> (usize, usize) {
        let s = self.scale as f64;
        let tw = ((self.logical_w - 2.0 * PAD) * s).max(1.0) as i32;
        let th = ((self.logical_h - BAR - 2.0 * PAD) * s).max(1.0) as i32;
        ((tw / self.cell.w).max(2) as usize, (th / self.cell.h).max(1) as usize)
    }

    fn tab_index(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    fn tab_of_top(&self, top: u32) -> Option<usize> {
        self.tabs.iter().position(|t| matches!(t.kind, Kind::X(w) if w == top))
    }

    fn tab_of_term(&self, term_id: u32) -> Option<usize> {
        self.tabs.iter().position(|t| matches!(t.kind, Kind::Term { term_id: tid, .. } if tid == term_id))
    }

    fn title_of(&self, t: &Tab) -> String {
        match &t.kind {
            Kind::Term { term, .. } => term.title().to_string(),
            Kind::X(w) => {
                let t = self.srv.title(*w);
                if t.is_empty() { "X11".into() } else { t }
            }
        }
    }

    pub fn open_terminal(&mut self) {
        if !self.connected {
            return;
        }
        let (cols, rows) = self.term_grid();
        let term_id = self.next_term_id;
        self.next_term_id += 1;
        let mut term = WebTerm::new(cols, rows);
        term.set_title(self.host_label.clone());
        let id = self.next_id;
        self.next_id += 1;
        self.tabs.push(Tab {
            id,
            kind: Kind::Term { term_id, term },
            group: id,
            display: None,
        });
        let idx = self.tabs.len() - 1;
        self.activate(idx);
        web_host::ws_send(&msg_u32_u16_u16(C_OPEN_TERM, term_id, cols as u16, rows as u16));
        self.dirty = true;
    }

    pub fn on_ws_closed(&mut self) {
        self.connected = false;
        self.dirty = true;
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
                if self.tabs.is_empty() {
                    self.open_terminal();
                }
                self.dirty = true;
            }
            S_TERM_OPENED => {
                let (Some(term_id), Some(display)) = (read_u32(msg, 1), read_u32(msg, 5)) else { return };
                if let Some(i) = self.tab_of_term(term_id) {
                    let tab_id = self.tabs[i].id;
                    self.tabs[i].display = Some(display);
                    self.displays.insert(display, tab_id);
                }
            }
            S_TERM_OUTPUT => {
                let Some(term_id) = read_u32(msg, 1) else { return };
                let data = &msg[5..];
                if let Some(i) = self.tab_of_term(term_id) {
                    let mut bell = false;
                    let mut replies = Vec::new();
                    let old_title = self.title_of(&self.tabs[i]);
                    if let Kind::Term { term, .. } = &mut self.tabs[i].kind {
                        term.feed(data);
                        bell = term.take_bell();
                        replies = term.take_replies();
                    }
                    for r in replies {
                        web_host::ws_send(&msg_u32_bytes(C_TERM_INPUT, term_id, &r));
                    }
                    if bell {
                        web_host::bell();
                    }
                    if self.title_of(&self.tabs[i]) != old_title {
                        self.set_title();
                        self.dirty = true;
                    }
                    if i == self.active {
                        self.dirty = true;
                    }
                }
            }
            S_TERM_CLOSED => {
                let Some(term_id) = read_u32(msg, 1) else { return };
                if let Some(i) = self.tab_of_term(term_id) {
                    self.remove_tab(i, false);
                }
            }
            S_X11_OPEN => {
                let (Some(conn_id), Some(display)) = (read_u32(msg, 1), read_u32(msg, 5)) else { return };
                if let Some(cid) = self.srv.free_client_id() {
                    // X clients reach the browser over the network, through the
                    // machine that serves the page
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

    fn place_x(&mut self, top: u32, fit: bool) {
        let (cw, ch) = (self.logical_w.round() as i32, (self.logical_h - BAR).round() as i32);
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
        let y = BAR as i32 + ((ch - wh) / 2).max(0);
        self.srv.input_move(top, x, y);
    }

    fn place_dialog(&mut self, d: u32) {
        let (w, h) = (self.logical_w as i32, self.logical_h as i32);
        let Some(win) = self.srv.wins.get(&d) else { return };
        let (ww, wh) = (win.w + 2 * win.bw, win.h + 2 * win.bw);
        let inside = win.x >= 0 && win.y >= BAR as i32 && win.x + ww <= w && win.y + wh <= h;
        if self.srv.size_hints(d).placed && inside {
            return;
        }
        let x = ((w - ww) / 2).max(0);
        let y = BAR as i32 + ((h - BAR as i32 - wh) / 2).max(0);
        self.srv.input_move(d, x, y);
    }

    fn x_show(&mut self, top: u32) {
        let Some(w) = self.srv.wins.get(&top) else { return };
        if w.override_redirect {
            if !self.overlays.contains(&top) {
                self.overlays.push(top);
            }
            let (ow, oh) = (w.w + 2 * w.bw, w.h + 2 * w.bw);
            let nx = w.x.min(self.logical_w as i32 - ow).max(0);
            let ny = w.y.min(self.logical_h as i32 - oh).max(0);
            if (nx, ny) != (w.x, w.y) {
                self.srv.input_move(top, nx, ny);
            }
            self.dirty = true;
            return;
        }
        if self.tab_of_top(top).is_some() || self.dialogs.iter().any(|d| d.0 == top) {
            self.dirty = true;
            return;
        }
        if let Some(parent) = self.srv.transient_for(top) {
            let tab = self
                .tab_of_top(parent)
                .or_else(|| self.dialogs.iter().find(|d| d.0 == parent).and_then(|d| self.tab_index(d.1)));
            if let Some(i) = tab {
                let id = self.tabs[i].id;
                self.dialogs.push((top, id));
                self.place_dialog(top);
                self.key_top.insert(id, top);
                if i == self.active {
                    self.srv.input_raise(top);
                    if self.focused {
                        self.srv.input_focus(top, true);
                    }
                }
                self.dirty = true;
                return;
            }
        }
        let group = self.srv.display_of(top).and_then(|d| self.displays.get(&d).copied());
        let pos = match group.and_then(|g| self.tabs.iter().rposition(|t| t.group == g)) {
            Some(p) => p + 1,
            None => self.tabs.len(),
        };
        let id = self.next_id;
        self.next_id += 1;
        self.tabs.insert(pos, Tab { id, kind: Kind::X(top), group: group.unwrap_or(0), display: None });
        if pos <= self.active && self.active < self.tabs.len() - 1 {
            self.active += 1;
        }
        self.place_x(top, true);
        self.activate(pos);
    }

    fn x_gone(&mut self, top: u32) {
        self.overlays.retain(|&o| o != top);
        if let Some(k) = self.dialogs.iter().position(|d| d.0 == top) {
            let (_, tab) = self.dialogs.remove(k);
            if self.key_top.get(&tab) == Some(&top) {
                let next = self.dialogs.iter().rev().find(|d| d.1 == tab).map(|d| d.0);
                let back = next.or_else(|| {
                    self.tab_index(tab).and_then(|i| match self.tabs[i].kind {
                        Kind::X(w) => Some(w),
                        _ => None,
                    })
                });
                if let Some(b) = back {
                    self.key_top.insert(tab, b);
                    if self.focused && self.tab_index(tab) == Some(self.active) {
                        self.srv.input_focus(b, true);
                    }
                }
            }
        }
        if let Some(i) = self.tab_of_top(top) {
            self.remove_tab(i, false);
        }
        if self.over == Over::X(top) {
            self.over = Over::Nothing;
        }
        self.dirty = true;
    }

    fn active_key_top(&self) -> Option<u32> {
        let t = self.tabs.get(self.active)?;
        match t.kind {
            Kind::X(w) => Some(*self.key_top.get(&t.id).unwrap_or(&w)),
            Kind::Term { .. } => None,
        }
    }

    fn activate(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        let old = self.active_key_top();
        if self.active != i {
            if let Some(Tab { kind: Kind::Term { term_id, term }, .. }) = self.tabs.get(self.active) {
                if let Some(b) = term.focus_bytes(false) {
                    web_host::ws_send(&msg_u32_bytes(C_TERM_INPUT, *term_id, b));
                }
            }
        }
        self.active = i;
        let new = self.active_key_top();
        if old != new {
            if let Some(o) = old {
                self.srv.input_focus(o, false);
            }
        }
        match &self.tabs[i].kind {
            Kind::Term { term_id, term } => {
                if let Some(b) = term.focus_bytes(self.focused) {
                    web_host::ws_send(&msg_u32_bytes(C_TERM_INPUT, *term_id, b));
                }
            }
            Kind::X(w) => {
                let (w, id) = (*w, self.tabs[i].id);
                self.srv.input_raise(w);
                let ds: Vec<u32> = self.dialogs.iter().filter(|d| d.1 == id).map(|d| d.0).collect();
                for d in ds {
                    self.srv.input_raise(d);
                }
                if self.focused {
                    if let Some(k) = new {
                        self.srv.input_focus(k, true);
                    }
                }
            }
        }
        self.set_title();
        self.update_cursor();
        self.dirty = true;
    }

    fn set_title(&self) {
        if let Some(t) = self.tabs.get(self.active) {
            web_host::set_title(&format!("{} — crystalX", self.title_of(t)));
        } else {
            web_host::set_title("crystalX");
        }
    }

    pub fn close_tab(&mut self, i: usize) {
        match self.tabs.get(i).map(|t| &t.kind) {
            Some(Kind::Term { .. }) => self.remove_tab(i, true),
            Some(Kind::X(w)) => {
                let w = *w;
                self.srv.input_close(w);
                self.sync();
            }
            None => {}
        }
    }

    fn remove_tab(&mut self, i: usize, notify_device: bool) {
        if i >= self.tabs.len() {
            return;
        }
        let t = self.tabs.remove(i);
        if let Some(n) = t.display {
            self.displays.remove(&n);
        }
        if notify_device {
            if let Kind::Term { term_id, .. } = t.kind {
                web_host::ws_send(&msg_u32(C_CLOSE_TERM, term_id));
            }
        }
        self.key_top.remove(&t.id);
        self.dialogs.retain(|d| d.1 != t.id);
        if self.tabs.is_empty() {
            self.active = 0;
            self.set_title();
            self.dirty = true;
            return;
        }
        let a = if self.active >= i { self.active.saturating_sub(1) } else { self.active };
        let a = a.min(self.tabs.len() - 1);
        self.active = usize::MAX;
        self.activate(a);
    }

    fn relayout(&mut self) {
        let (cols, rows) = self.term_grid();
        let mut xs = Vec::new();
        for t in &mut self.tabs {
            match &mut t.kind {
                Kind::Term { term_id, term } => {
                    if term.cols() != cols || term.rows() != rows {
                        term.resize(cols, rows);
                        web_host::ws_send(&msg_u32_u16_u16(C_TERM_RESIZE, *term_id, cols as u16, rows as u16));
                    }
                }
                Kind::X(w) => xs.push(*w),
            }
        }
        for w in xs {
            self.place_x(w, true);
        }
        let ds: Vec<u32> = self.dialogs.iter().map(|d| d.0).collect();
        for d in ds {
            self.place_dialog(d);
        }
        self.sync();
        self.dirty = true;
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
                        if self.tab_of_top(id).is_some() {
                            self.place_x(id, false);
                        }
                        self.dirty = true;
                    }
                    FeCmd::Title(_) => {
                        self.set_title();
                        self.dirty = true;
                    }
                    FeCmd::Hints(id) => {
                        if self.tab_of_top(id).is_some() {
                            self.place_x(id, true);
                        }
                    }
                    FeCmd::Cursor(_) => self.update_cursor(),
                    FeCmd::Raise(_) => self.dirty = true,
                    FeCmd::Focus(id) => {
                        if let Some(i) = self.tab_of_top(id) {
                            if i != self.active {
                                self.activate(i);
                            }
                        } else if let Some(&(d, tab)) = self.dialogs.iter().find(|d| d.0 == id) {
                            self.key_top.insert(tab, d);
                            if self.focused && self.tab_index(tab) == Some(self.active) {
                                self.srv.input_focus(d, true);
                            }
                        }
                    }
                    FeCmd::Bell => web_host::bell(),
                    FeCmd::Clipboard(text) => web_host::set_clipboard(&text),
                }
            }
        }
        let dirty: Vec<u32> = self.srv.dirty.drain().collect();
        if dirty.iter().any(|&d| self.shown(d)) {
            self.dirty = true;
        }
        self.srv.flush();
    }

    fn shown(&self, top: u32) -> bool {
        if self.overlays.contains(&top) {
            return true;
        }
        let Some(t) = self.tabs.get(self.active) else { return false };
        matches!(t.kind, Kind::X(w) if w == top) || self.dialogs.iter().any(|d| d.0 == top && d.1 == t.id)
    }

    // ---- cursors ----

    fn update_cursor(&mut self) {
        let css = match self.over {
            Over::Bar => match self.hover_bar {
                BarHit::Tab(_) | BarHit::Close(_) | BarHit::Plus => "pointer".to_string(),
                BarHit::Nothing => "default".to_string(),
            },
            Over::Term => {
                let tracking = self.tabs.get(self.active).is_some_and(|t| matches!(&t.kind, Kind::Term { term, .. } if term.mouse_tracking()));
                if tracking { "default".to_string() } else { "text".to_string() }
            }
            Over::X(_) => match self.srv.current_cursor().as_deref() {
                Some(Cursor::Shape(g)) => ui::cursor_css(*g).to_string(),
                Some(Cursor::Image { w, h, hx, hy, rgba, scale }) => {
                    let s = (*scale).max(1) as u32;
                    let (small, lw, lh, lhx, lhy) = ui::cursor_rgba(*w, *h, *hx, *hy, rgba, s);
                    let png = encode_rgba_png(lw as u32, lh as u32, &small);
                    format!("url(data:image/png;base64,{}) {} {}, auto", base64_encode(&png), lhx, lhy)
                }
                None => "default".to_string(),
            },
            Over::XRoot | Over::Nothing => "default".to_string(),
        };
        if css != self.cursor_css {
            self.cursor_css = css.clone();
            web_host::set_cursor(&css);
        }
    }

    // ---- hit testing & input ----

    fn tab_slots(&self) -> (Vec<(f64, f64)>, f64) {
        let n = self.tabs.len().max(1) as f64;
        let tw = ((self.logical_w - 8.0 - 40.0) / n).clamp(60.0, 240.0);
        let slots: Vec<(f64, f64)> = (0..self.tabs.len()).map(|i| (8.0 + i as f64 * tw, tw)).collect();
        (slots, 8.0 + self.tabs.len() as f64 * tw + 4.0)
    }

    fn bar_hit(&self, x: f64, y: f64) -> BarHit {
        if y >= BAR {
            return BarHit::Nothing;
        }
        let (slots, plus) = self.tab_slots();
        for (i, (sx, sw)) in slots.iter().enumerate() {
            if x >= *sx && x < sx + sw - 4.0 {
                let close_x = sx + sw - 4.0 - 24.0;
                return if x >= close_x && y >= 8.0 { BarHit::Close(i) } else { BarHit::Tab(i) };
            }
        }
        if x >= plus && x < plus + 30.0 {
            return BarHit::Plus;
        }
        BarHit::Nothing
    }

    fn x_hit(&self, top: u32, x: f64, y: f64) -> bool {
        let Some(w) = self.srv.wins.get(&top) else { return false };
        if !self.srv.viewable(top) {
            return false;
        }
        let (x0, y0) = (w.x as f64, w.y as f64);
        let (ww, wh) = ((w.w + 2 * w.bw) as f64, (w.h + 2 * w.bw) as f64);
        x >= x0 && y >= y0 && x < x0 + ww && y < y0 + wh
    }

    fn hit(&self, x: f64, y: f64) -> Over {
        // Overlays (menus) in reverse stacking order
        if let Some(root) = self.srv.wins.get(&ROOT) {
            for &c in root.children.iter().rev() {
                if self.overlays.contains(&c) && self.x_hit(c, x, y) {
                    return Over::X(c);
                }
            }
        }
        if y < BAR {
            return Over::Bar;
        }
        let Some(t) = self.tabs.get(self.active) else { return Over::Nothing };
        match t.kind {
            Kind::Term { .. } => Over::Term,
            Kind::X(w) => {
                for &(d, tid) in self.dialogs.iter().rev() {
                    if tid == t.id && self.x_hit(d, x, y) {
                        return Over::X(d);
                    }
                }
                if self.x_hit(w, x, y) {
                    Over::X(w)
                } else {
                    Over::XRoot
                }
            }
        }
    }

    fn active_x_top(&self) -> Option<u32> {
        self.srv
            .input
            .grab
            .as_ref()
            .map(|g| self.srv.toplevel_of(g.win))
            .or(match self.pressed {
                Some(Over::X(w)) => Some(w),
                _ => None,
            })
            .or(match self.over {
                Over::X(w) => Some(w),
                _ => None,
            })
    }

    fn term_cell(&self, x: f64, y: f64) -> (usize, usize) {
        let s = self.scale as f64;
        let col = (((x - PAD) * s) / self.cell.w as f64).floor().max(0.0) as usize;
        let row = (((y - BAR - PAD) * s) / self.cell.h as f64).floor().max(0.0) as usize;
        (col, row)
    }

    fn send_x_motion(&mut self, top: u32, x: f64, y: f64) {
        if let Some(w) = self.srv.wins.get(&top) {
            let (lx, ly) = (x - w.x as f64, y - w.y as f64);
            self.srv.input_motion(top, lx, ly);
        }
    }

    pub fn on_mouse_move(&mut self, x: f64, y: f64) {
        self.ptr = (x, y);
        let new_over = self.hit(x, y);
        let old_over = self.over;
        self.over = new_over;

        if new_over == Over::Bar {
            let hb = self.bar_hit(x, y);
            if hb != self.hover_bar {
                self.hover_bar = hb;
                self.dirty = true;
            }
        } else if self.hover_bar != BarHit::Nothing {
            self.hover_bar = BarHit::Nothing;
            self.dirty = true;
        }

        if self.srv.input.grab.is_some() || matches!(self.pressed, Some(Over::X(_))) {
            if let Some(top) = self.active_x_top() {
                self.send_x_motion(top, x, y);
                self.sync();
            }
            self.update_cursor();
            return;
        }

        if old_over != new_over {
            if let Over::X(old_top) = old_over {
                self.srv.input_leave(old_top);
            }
            if let Over::X(new_top) = new_over {
                self.send_x_motion(new_top, x, y);
            }
            self.sync();
        } else if let Over::X(top) = new_over {
            self.send_x_motion(top, x, y);
            self.sync();
        }

        if matches!(self.pressed, Some(Over::Term)) || new_over == Over::Term {
            let (col, row) = self.term_cell(x, y);
            if let Some(Tab { kind: Kind::Term { term_id, term }, .. }) = self.tabs.get_mut(self.active) {
                if term.mouse_tracking() {
                    if let Some(b) = term.encode_mouse_move(col, row, self.mods) {
                        web_host::ws_send(&msg_u32_bytes(C_TERM_INPUT, *term_id, &b));
                    }
                } else if matches!(self.pressed, Some(Over::Term)) {
                    term.update_selection(col, row);
                    self.dirty = true;
                }
            }
        }

        self.update_cursor();
    }

    pub fn on_mouse_button(&mut self, btn: u8, pressed: bool, mods: u8) {
        self.mods = mods;
        self.srv.input_mods(mod_bits(mods));
        let xbtn = match btn {
            0 => 1u8,
            1 => 2,
            2 => 3,
            _ => return,
        };
        if pressed {
            let over = self.hit(self.ptr.0, self.ptr.1);
            self.over = over;
            if self.srv.input.grab.is_some() {
                if let Some(top) = self.active_x_top() {
                    self.send_x_motion(top, self.ptr.0, self.ptr.1);
                    self.srv.input_button(top, xbtn, true);
                    self.sync();
                }
                return;
            }
            self.pressed = Some(over);
            match over {
                Over::Bar => {
                    if btn == 0 {
                        match self.bar_hit(self.ptr.0, self.ptr.1) {
                            BarHit::Tab(i) => self.activate(i),
                            BarHit::Close(i) => self.close_tab(i),
                            BarHit::Plus => self.open_terminal(),
                            BarHit::Nothing => {}
                        }
                    } else if btn == 1 {
                        if let BarHit::Tab(i) = self.bar_hit(self.ptr.0, self.ptr.1) {
                            self.close_tab(i);
                        }
                    }
                }
                Over::Term => {
                    let (col, row) = self.term_cell(self.ptr.0, self.ptr.1);
                    if let Some(Tab { kind: Kind::Term { term_id, term }, .. }) = self.tabs.get_mut(self.active) {
                        if term.mouse_tracking() && (mods & MOD_SHIFT) == 0 {
                            if let Some(b) = term.encode_mouse(btn, true, col, row, mods) {
                                web_host::ws_send(&msg_u32_bytes(C_TERM_INPUT, *term_id, &b));
                            }
                        } else if btn == 0 {
                            term.begin_selection(col, row);
                            self.dirty = true;
                        }
                    }
                }
                Over::X(top) => {
                    if let Some(t) = self.tabs.get(self.active) {
                        if !self.overlays.contains(&top) {
                            self.key_top.insert(t.id, top);
                            self.srv.input_raise(top);
                            if self.focused {
                                self.srv.input_focus(top, true);
                            }
                        }
                    }
                    self.send_x_motion(top, self.ptr.0, self.ptr.1);
                    self.srv.input_button(top, xbtn, true);
                    self.sync();
                }
                Over::XRoot | Over::Nothing => {}
            }
        } else {
            let was = self.pressed.take();
            if self.srv.input.grab.is_some() || matches!(was, Some(Over::X(_))) {
                if let Some(top) = self.active_x_top() {
                    self.srv.input_button(top, xbtn, false);
                    self.sync();
                }
                return;
            }
            if matches!(was, Some(Over::Term)) {
                let (col, row) = self.term_cell(self.ptr.0, self.ptr.1);
                if let Some(Tab { kind: Kind::Term { term_id, term }, .. }) = self.tabs.get_mut(self.active) {
                    if term.mouse_tracking() && (mods & MOD_SHIFT) == 0 {
                        if let Some(b) = term.encode_mouse(btn, false, col, row, mods) {
                            web_host::ws_send(&msg_u32_bytes(C_TERM_INPUT, *term_id, &b));
                        }
                    } else if btn == 0 {
                        term.end_selection();
                        if let Some(sel) = term.selected_text() {
                            web_host::set_clipboard(&sel);
                        }
                        self.dirty = true;
                    }
                }
            }
        }
    }

    pub fn on_wheel(&mut self, dx: f64, dy: f64, mods: u8) {
        self.mods = mods;
        self.srv.input_mods(mod_bits(mods));
        let over = self.hit(self.ptr.0, self.ptr.1);
        match over {
            Over::X(top) => {
                self.scroll.0 += dx;
                self.scroll.1 += dy;
                while self.scroll.1.abs() >= WHEEL_STEP {
                    let b = if self.scroll.1 < 0.0 { 4 } else { 5 };
                    self.scroll.1 -= self.scroll.1.signum() * WHEEL_STEP;
                    self.srv.input_button(top, b, true);
                    self.srv.input_button(top, b, false);
                }
                while self.scroll.0.abs() >= WHEEL_STEP {
                    let b = if self.scroll.0 < 0.0 { 6 } else { 7 };
                    self.scroll.0 -= self.scroll.0.signum() * WHEEL_STEP;
                    self.srv.input_button(top, b, true);
                    self.srv.input_button(top, b, false);
                }
                self.sync();
            }
            Over::Term => {
                let lines = (dy / 20.0).round() as i32;
                let lines = if lines == 0 && dy != 0.0 { dy.signum() as i32 } else { lines };
                let (col, row) = self.term_cell(self.ptr.0, self.ptr.1);
                if let Some(Tab { kind: Kind::Term { term_id, term }, .. }) = self.tabs.get_mut(self.active) {
                    if term.mouse_tracking() {
                        let btn = if dy < 0.0 { 4 } else { 5 };
                        if let Some(b) = term.encode_mouse(btn, true, col, row, mods) {
                            web_host::ws_send(&msg_u32_bytes(C_TERM_INPUT, *term_id, &b));
                        }
                    } else {
                        // Browser dy > 0 scrolls down (toward bottom), dy < 0 scrolls up (into scrollback)
                        term.scroll_lines(-lines);
                        self.dirty = true;
                    }
                }
            }
            _ => {}
        }
    }

    pub fn on_key(&mut self, code: &str, key: &str, pressed: bool, repeat: bool, mods: u8) {
        self.mods = mods;
        self.srv.input_mods(mod_bits(mods));
        if pressed && (mods & MOD_CTRL) != 0 && (mods & MOD_SHIFT) != 0 && key.eq_ignore_ascii_case("c") {
            if let Some(Tab { kind: Kind::Term { term, .. }, .. }) = self.tabs.get(self.active) {
                if let Some(sel) = term.selected_text() {
                    web_host::set_clipboard(&sel);
                    return;
                }
            }
        }
        if pressed && (mods & MOD_META) != 0 && key.eq_ignore_ascii_case("c") {
            if let Some(Tab { kind: Kind::Term { term, .. }, .. }) = self.tabs.get(self.active) {
                if let Some(sel) = term.selected_text() {
                    web_host::set_clipboard(&sel);
                    return;
                }
            }
        }

        if self.active_key_top().is_some() {
            if let Some(kc) = keymap::from_dom_code(code) {
                if pressed && repeat {
                    self.srv.input_key_repeat(kc);
                } else {
                    self.srv.input_key(kc, pressed);
                }
                self.sync();
            }
            return;
        }

        if !pressed {
            return;
        }
        if let Some(Tab { kind: Kind::Term { term_id, term }, .. }) = self.tabs.get_mut(self.active) {
            if (mods & MOD_META) != 0 {
                return;
            }
            if let Some(bytes) = term.encode_key(key, mods) {
                term.reset_scroll();
                term.clear_selection();
                web_host::ws_send(&msg_u32_bytes(C_TERM_INPUT, *term_id, &bytes));
                self.dirty = true;
            }
        }
    }

    pub fn on_paste(&mut self, text: &str) {
        self.srv.os_clipboard(text.to_string());
        if let Some(Tab { kind: Kind::Term { term_id, term }, .. }) = self.tabs.get_mut(self.active) {
            let bytes = term.paste_bytes(text);
            term.reset_scroll();
            term.clear_selection();
            web_host::ws_send(&msg_u32_bytes(C_TERM_INPUT, *term_id, &bytes));
            self.dirty = true;
        } else {
            self.sync();
        }
    }

    pub fn on_clipboard(&mut self, text: &str) {
        self.srv.os_clipboard(text.to_string());
        self.sync();
    }

    pub fn on_focus(&mut self, focused: bool) {
        self.focused = focused;
        if let Some(top) = self.active_key_top() {
            self.srv.input_focus(top, focused);
            self.sync();
        } else if let Some(Tab { kind: Kind::Term { term_id, term }, .. }) = self.tabs.get(self.active) {
            if let Some(b) = term.focus_bytes(focused) {
                web_host::ws_send(&msg_u32_bytes(C_TERM_INPUT, *term_id, b));
            }
        }
        self.dirty = true;
    }

    // ---- rendering ----

    fn draw_bar(&self, cv: &mut Canvas) {
        let s = self.scale;
        let sf = s as f64;
        let p = |v: f64| (v * sf).round() as i32;
        cv.fill(0, 0, cv.w, p(BAR), BAR_BG);
        let (slots, plus) = self.tab_slots();
        let has_kids = |g: u64| self.tabs.iter().any(|t| t.group == g && matches!(t.kind, Kind::X(_)));
        for (i, (t, (sx, sw))) in self.tabs.iter().zip(slots).enumerate() {
            let active = i == self.active;
            let hovered = matches!(self.hover_bar, BarHit::Tab(j) | BarHit::Close(j) if j == i);
            let bg = if active {
                match t.kind {
                    Kind::Term { .. } => TERM_BG,
                    Kind::X(_) => X_BG,
                }
            } else if hovered {
                TAB_HOVER
            } else {
                TAB_BG
            };
            let (x, y, w, h) = (p(sx), p(6.0), p(sw - 4.0), p(BAR) - p(6.0));
            cv.round_rect(x, y, w, h, p(7.0), bg, false);
            if t.group != 0 && (matches!(t.kind, Kind::X(_)) || has_kids(t.group)) {
                cv.fill(x + p(8.0), y, w - p(16.0), p(2.0), group_color(t.group));
            }
            let old = cv.clip;
            cv.clip = [x, y, x + w, y + h];
            let base = y + p(18.5);
            let ic = if t.group != 0 { group_color(t.group) } else { DIM_TEXT };
            let tx = match t.kind {
                Kind::Term { .. } => {
                    cv.text(&self.kit, MONO + 1, 11.0 * s as f32, x + p(10.0), base, ">_", ic, p(30.0));
                    x + p(32.0)
                }
                Kind::X(_) => {
                    let (ix, iy, iw, ih) = (x + p(10.0), y + p(9.5), p(15.0), p(12.0));
                    cv.fill(ix, iy, iw, ih, ic);
                    cv.fill(ix + p(1.5), iy + p(3.5), iw - p(3.0), ih - p(5.0), bg);
                    x + p(32.0)
                }
            };
            let title = self.title_of(t);
            let max = x + w - tx - p(26.0);
            let face = if active { SANS_BOLD } else { SANS };
            cv.text(&self.kit, face, 12.5 * s as f32, tx, base, &title, if active { TEXT } else { DIM_TEXT }, max);
            if active || hovered {
                let cx = x + w - p(24.0);
                if self.hover_bar == BarHit::Close(i) {
                    cv.round_rect(cx, y + p(6.0), p(18.0), p(18.0), p(5.0), TAB_HOVER, true);
                }
                cv.text(&self.kit, SANS, 15.0 * s as f32, cx + p(4.0), y + p(20.5), "×", DIM_TEXT, p(18.0));
            }
            cv.clip = old;
        }
        let px = p(plus);
        if self.hover_bar == BarHit::Plus {
            cv.round_rect(px, p(9.0), p(26.0), p(24.0), p(6.0), TAB_HOVER, true);
        }
        cv.text(&self.kit, SANS, 20.0 * s as f32, px + p(6.5), p(28.0), "+", DIM_TEXT, p(26.0));
    }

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

    /// Render the frame if dirty; returns true when RGBA buffer was updated.
    pub fn render(&mut self) -> bool {
        if !self.dirty {
            return false;
        }
        self.dirty = false;
        let s = self.scale;
        let (fw, fh) = ((self.logical_w * s as f64).round() as i32, (self.logical_h * s as f64).round() as i32);
        let mut frame = std::mem::take(&mut self.frame);
        frame.resize((fw * fh).max(1) as usize, 0);
        {
            let mut cv = Canvas::new(fw, fh, &mut frame);
            self.draw_bar(&mut cv);
            let top = (BAR * s as f64).round() as i32;
            cv.clip = [0, top, fw, fh];
            match self.tabs.get(self.active).map(|t| (&t.kind, t.id)) {
                Some((Kind::Term { term, .. }, _)) => {
                    cv.fill(0, top, fw, fh - top, TERM_BG);
                    let pad = (PAD * s as f64).round() as i32;
                    term.render(&self.kit, &mut cv, pad, top + pad, self.cell, self.focused);
                }
                Some((Kind::X(w), id)) => {
                    let hole = self.srv.wins.get(w).and_then(|x| {
                        let (pw, ph) = self.srv.top_size(*w)?;
                        Some([x.x * s, x.y * s, x.x * s + pw, x.y * s + ph])
                    });
                    cv.fill_around([0, top, fw, fh], hole, X_BG);
                    self.draw_x(&mut cv, *w, false);
                    for &(d, tab) in &self.dialogs {
                        if tab == id {
                            self.draw_x(&mut cv, d, true);
                        }
                    }
                }
                None => {
                    cv.fill(0, top, fw, fh - top, TERM_BG);
                    let msg = if self.connected {
                        "Click + to open a terminal tab"
                    } else {
                        "Connecting to device…"
                    };
                    let tw = self.kit.text_width(SANS, 14.0 * s as f32, msg);
                    let tx = ((fw as f32 - tw) / 2.0).max(16.0) as i32;
                    let ty = top + (fh - top) / 2;
                    cv.text(&self.kit, SANS, 14.0 * s as f32, tx, ty, msg, DIM_TEXT, fw - 32);
                }
            }
            cv.clip = [0, 0, fw, fh];
            if let Some(root) = self.srv.wins.get(&ROOT) {
                for &c in &root.children {
                    if self.overlays.contains(&c) && self.srv.viewable(c) {
                        self.draw_x(&mut cv, c, false);
                    }
                }
            }
        }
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
        true
    }

    pub fn fb_ptr(&self) -> *const u8 {
        self.rgba.as_ptr()
    }

    pub fn fb_w(&self) -> u32 {
        self.frame_size.0.max(0) as u32
    }

    pub fn fb_h(&self) -> u32 {
        self.frame_size.1.max(0) as u32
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

    #[test]
    fn x11_client_opens_tab_beside_terminal_and_renders() {
        let mut app = WebApp::new(800.0, 600.0, 1);
        let cookie = [0x42u8; 16];
        let mut hello = vec![S_HELLO];
        hello.extend_from_slice(&cookie);
        hello.extend_from_slice(b"testbox");
        app.on_ws_msg(&hello);
        assert_eq!(app.tabs.len(), 1);

        // Device assigns display :10 to term 1
        app.on_ws_msg(&msg_u32_u32(S_TERM_OPENED, 1, 10));
        // Device notifies an X11 client connected on display :10
        app.on_ws_msg(&msg_u32_u32(S_X11_OPEN, 7, 10));

        // Build X11 setup handshake with MIT-MAGIC-COOKIE-1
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
        setup.extend_from_slice(&cookie);
        app.on_ws_msg(&msg_u32_bytes(S_X11_DATA, 7, &setup));

        // CreateWindow (opcode 1, len 8 words) + MapWindow (opcode 8, len 2 words)
        let wid: u32 = 1u32 << crate::proto::CLIENT_SHIFT | 1;
        let mut reqs = Vec::new();
        // CreateWindow: depth=0, len=8, wid, parent=ROOT, x=0, y=0, w=200, h=150, bw=0, class=1(InputOutput), visual=0, value_mask=0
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
        // MapWindow: opcode 8, pad, len=2, wid
        reqs.extend_from_slice(&[8, 0]);
        reqs.extend_from_slice(&2u16.to_le_bytes());
        reqs.extend_from_slice(&wid.to_le_bytes());
        app.on_ws_msg(&msg_u32_bytes(S_X11_DATA, 7, &reqs));

        // X11 window should have opened as tab 1 (grouped with terminal tab 0) and become active
        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.active, 1);
        assert_eq!(app.tabs[1].group, app.tabs[0].group);
        assert!(matches!(app.tabs[1].kind, Kind::X(w) if w == wid));
        assert!(app.render());
        assert_eq!((app.fb_w(), app.fb_h()), (800, 600));
    }
}
