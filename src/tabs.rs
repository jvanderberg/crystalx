// SPDX-License-Identifier: MIT
//! The tabbed window: terminals and X programs side by side as tabs of one
//! window of the system.
//!
//! Each terminal tab has an X display of its own (DISPLAY=:N in its shell,
//! all served by the one server), so a program that connects, locally or
//! through `ssh` (which crystalX makes forward X by itself), is known to
//! come from that terminal, and its window opens as a new tab right after
//! it. An X program's main window fills its tab (centred, if it can't be
//! that size); its dialogs (WM_TRANSIENT_FOR) float over the tab, and its
//! menus (override-redirect windows) over everything. The root window is
//! crystalX's window: X coordinates are points from its top left.

use crate::auth::Session;
use crate::net::{self, Msg, Notify};
use crate::server::{FeCmd, Server};
use crate::term::{CellSize, TermEvent, TermTab, BG as TERM_BG};
use crate::ui::{self, Canvas, Kit, MONO, SANS, SANS_BOLD};
use crate::window::Cursor;
use crate::{handle, keymap, platform, start, Args};
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, OwnedDisplayHandle};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::window::{CursorIcon, CustomCursor, Window, WindowAttributes, WindowId};

/// The tab bar's height, the terminal's margin, the terminal's font: points.
const BAR: f64 = 36.0;
const PAD: f64 = 6.0;
const FONT_PT: f32 = 13.0;

const BAR_BG: u32 = 0x0f1115;
const TAB_BG: u32 = 0x1a1d23;
const TAB_HOVER: u32 = 0x252933;
const X_BG: u32 = 0x0d0f12;
const DIM_TEXT: u32 = 0x8f98a8;
const TEXT: u32 = 0xeef1f5;
/// a colour for each terminal and the X programs started from it
const GROUP: [u32; 6] = [0x61afef, 0x98c379, 0xe5c07b, 0xc678dd, 0x56b6c2, 0xe06c75];

enum Kind {
    Term(TermTab),
    X(u32),
}

struct Tab {
    id: u64,
    kind: Kind,
    /// the terminal tab it belongs with (its own id, for a terminal)
    group: u64,
    /// a terminal's display number
    display: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Over {
    Nothing,
    Bar,
    Term,
    /// an X top level (a tab's window, a dialog or a menu)
    X(u32),
    /// an X tab, around its window
    XRoot,
}

#[derive(Clone, Copy, PartialEq)]
enum BarHit {
    Nothing,
    Tab(usize),
    Close(usize),
    Plus,
}

struct App {
    args: Args,
    notify: Notify,
    stdin: Option<fn(Notify)>,
    session: Option<Session>,
    srv: Option<Server>,
    ctx: Option<softbuffer::Context<OwnedDisplayHandle>>,
    win: Option<Rc<Window>>,
    surf: Option<softbuffer::Surface<OwnedDisplayHandle, Rc<Window>>>,
    kit: Kit,
    cell: CellSize,
    tabs: Vec<Tab>,
    active: usize,
    next_id: u64,
    /// display numbers to terminal tabs, and those free to give out again
    displays: HashMap<u32, u64>,
    free_displays: Vec<u32>,
    next_display: u32,
    /// dialogs, to the tab they float over; menus and such, in no tab
    dialogs: Vec<(u32, u64)>,
    overlays: Vec<u32>,
    /// the X top level that has the keyboard in each X tab (it or a dialog)
    key_top: HashMap<u64, u32>,
    frame: Vec<u32>,
    frame_size: (i32, i32),
    focused: bool,
    mods: ModifiersState,
    ptr: (f64, f64),
    over: Over,
    pressed: Option<Over>,
    /// how many buttons are down: pressed holds until the last comes up
    down: u32,
    hover_bar: BarHit,
    scroll: (f64, f64),
    emulated: Option<u8>,
    clip: Option<arboard::Clipboard>,
    last_clip: Option<String>,
    next_poll: Instant,
    custom: HashMap<u32, CustomCursor>,
    icon: CursorIcon,
    last_present: Instant,
}

fn group_color(g: u64) -> u32 {
    GROUP[(g as usize).wrapping_sub(1) % GROUP.len()]
}

impl App {
    fn srv(&mut self) -> &mut Server {
        self.srv.as_mut().unwrap()
    }

    fn scale(&self) -> i32 {
        self.srv.as_ref().map_or(1, |s| s.scale)
    }

    /// The window's size in points.
    fn size(&self) -> (f64, f64) {
        match &self.win {
            Some(w) => {
                let l = w.inner_size().to_logical::<f64>(w.scale_factor());
                (l.width, l.height)
            }
            None => (800.0, 600.0),
        }
    }

    fn redraw(&self) {
        if let Some(w) = &self.win {
            w.request_redraw();
        }
    }

    fn tab_index(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    fn tab_of_top(&self, top: u32) -> Option<usize> {
        self.tabs.iter().position(|t| matches!(t.kind, Kind::X(w) if w == top))
    }

    fn title_of(&self, t: &Tab) -> String {
        match &t.kind {
            Kind::Term(tt) => tt.title.clone(),
            Kind::X(w) => {
                let s = self.srv.as_ref().map(|s| s.title(*w)).unwrap_or_default();
                if s.is_empty() {
                    "X".into()
                } else {
                    s
                }
            }
        }
    }

    // ---- terminals ----

    fn term_grid(&self) -> (usize, usize) {
        let (w, h) = self.size();
        let s = self.scale() as f64;
        let cols = (((w - 2.0 * PAD) * s) / self.cell.w as f64).floor().max(2.0) as usize;
        let rows = (((h - BAR - 2.0 * PAD) * s) / self.cell.h as f64).floor().max(1.0) as usize;
        (cols, rows)
    }

    fn take_display(&mut self) -> Option<u32> {
        if !self.free_displays.is_empty() {
            self.free_displays.sort_unstable();
            return Some(self.free_displays.remove(0));
        }
        match net::listen_free(self.next_display, &self.notify) {
            Ok(n) => {
                self.next_display = n + 1;
                Some(n)
            }
            Err(e) => {
                eprintln!("crystalx: no display for the terminal: {e}");
                None
            }
        }
    }

    fn new_term(&mut self) {
        let Some(n) = self.take_display() else { return };
        let id = self.next_id;
        self.next_id += 1;
        let env = self.session.as_ref().map(|s| s.env(n)).unwrap_or_default();
        let (cols, rows) = self.term_grid();
        match TermTab::spawn(id, cols, rows, self.cell, env, self.notify.clone()) {
            Ok(t) => {
                self.displays.insert(n, id);
                self.tabs.push(Tab { id, kind: Kind::Term(t), group: id, display: Some(n) });
                if self.srv.as_ref().is_some_and(|s| s.verbose) {
                    eprintln!("crystalx: terminal {id} on display :{n}");
                }
                self.activate(self.tabs.len() - 1);
            }
            Err(e) => {
                eprintln!("crystalx: can't start a shell: {e}");
                self.free_displays.push(n);
            }
        }
    }

    fn term(&mut self, i: usize) -> Option<&mut TermTab> {
        match self.tabs.get_mut(i).map(|t| &mut t.kind) {
            Some(Kind::Term(t)) => Some(t),
            _ => None,
        }
    }

    fn term_event(&mut self, el: &ActiveEventLoop, id: u64, ev: TermEvent) {
        let Some(i) = self.tab_index(id) else { return };
        let cell = self.cell;
        match ev {
            TermEvent::Wakeup => {
                if i == self.active {
                    self.redraw();
                }
            }
            TermEvent::Title(s) => {
                if let Some(t) = self.term(i) {
                    t.title = s;
                }
                self.redraw();
                self.set_title();
            }
            TermEvent::ResetTitle => {
                let shell = std::env::var("SHELL").unwrap_or_else(|_| "shell".into());
                if let Some(t) = self.term(i) {
                    t.title = shell.rsplit('/').next().unwrap_or("shell").to_string();
                }
                self.redraw();
                self.set_title();
            }
            TermEvent::Bell => platform::beep(),
            TermEvent::PtyWrite(s) => {
                if let Some(t) = self.term(i) {
                    t.write(s.into_bytes());
                }
            }
            TermEvent::ClipboardStore(_, s) => {
                if let Some(cb) = self.clip.as_mut() {
                    let _ = cb.set_text(s);
                }
            }
            TermEvent::ClipboardLoad(_, f) => {
                let text = self.clip.as_mut().and_then(|c| c.get_text().ok()).unwrap_or_default();
                if let Some(t) = self.term(i) {
                    t.write(f(&text).into_bytes());
                }
            }
            TermEvent::ColorRequest(n, f) => {
                if let Some(t) = self.term(i) {
                    let c = t.color(n);
                    t.write(f(c).into_bytes());
                }
            }
            TermEvent::TextAreaSizeRequest(f) => {
                if let Some(t) = self.term(i) {
                    let ws = t.window_size(cell);
                    t.write(f(ws).into_bytes());
                }
            }
            TermEvent::Exit | TermEvent::ChildExit(_) => self.remove_tab(el, i),
            _ => {}
        }
    }

    // ---- X windows ----

    /// Size (if fit) and centre an X tab's window in the tab.
    fn place_x(&mut self, top: u32, fit: bool) {
        let (w, h) = self.size();
        let (cw, ch) = (w.round() as i32, (h - BAR).round() as i32);
        let srv = self.srv.as_mut().unwrap();
        let Some(win) = srv.wins.get(&top) else { return };
        let (mut ww, mut wh) = (win.w + 2 * win.bw, win.h + 2 * win.bw);
        if fit {
            let bw = win.bw;
            let (fw, fh) = srv.size_hints(top).fit(cw - 2 * bw, ch - 2 * bw);
            srv.input_resize(top, fw, fh);
            ww = fw + 2 * bw;
            wh = fh + 2 * bw;
        }
        let x = ((cw - ww) / 2).max(0);
        let y = BAR as i32 + ((ch - wh) / 2).max(0);
        srv.input_move(top, x, y);
    }

    /// Where a dialog goes: where the program put it, if that is in the
    /// tab; else the middle of the tab.
    fn place_dialog(&mut self, d: u32) {
        let (w, h) = self.size();
        let srv = self.srv.as_mut().unwrap();
        let Some(win) = srv.wins.get(&d) else { return };
        let (ww, wh) = (win.w + 2 * win.bw, win.h + 2 * win.bw);
        let inside = win.x >= 0 && win.y >= BAR as i32 && win.x + ww <= w as i32 && win.y + wh <= h as i32;
        if srv.size_hints(d).placed && inside {
            return;
        }
        let x = ((w as i32 - ww) / 2).max(0);
        let y = BAR as i32 + ((h as i32 - BAR as i32 - wh) / 2).max(0);
        srv.input_move(d, x, y);
    }

    fn x_show(&mut self, top: u32) {
        let srv = self.srv.as_ref().unwrap();
        let Some(w) = srv.wins.get(&top) else { return };
        if srv.verbose {
            eprintln!("crystalx: show {top:#x} override {} transient {:?} display {:?}", w.override_redirect, srv.transient_for(top), srv.display_of(top));
        }
        if w.override_redirect {
            if !self.overlays.contains(&top) {
                self.overlays.push(top);
            }
            // the program thinks the screen is the whole monitor: keep a
            // menu that would run off crystalX's window inside it
            let (ww, wh) = self.size();
            let (ow, oh) = (w.w + 2 * w.bw, w.h + 2 * w.bw);
            let nx = w.x.min(ww as i32 - ow).max(0);
            let ny = w.y.min(wh as i32 - oh).max(0);
            if (nx, ny) != (w.x, w.y) {
                self.srv().input_move(top, nx, ny);
            }
            self.redraw();
            return;
        }
        if self.tab_of_top(top).is_some() || self.dialogs.iter().any(|d| d.0 == top) {
            self.redraw();
            return;
        }
        // a dialog of a window in a tab
        if let Some(parent) = srv.transient_for(top) {
            let tab = self.tab_of_top(parent).or_else(|| self.dialogs.iter().find(|d| d.0 == parent).and_then(|d| self.tab_index(d.1)));
            if let Some(i) = tab {
                let id = self.tabs[i].id;
                self.dialogs.push((top, id));
                self.place_dialog(top);
                self.key_top.insert(id, top);
                if i == self.active {
                    self.srv().input_raise(top);
                    if self.focused {
                        self.srv().input_focus(top, true);
                    }
                }
                self.redraw();
                return;
            }
        }
        // a new tab, after the terminal it came from and that terminal's
        // other X tabs
        let group = srv.display_of(top).and_then(|d| self.displays.get(&d).copied());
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

    fn x_gone(&mut self, el: &ActiveEventLoop, top: u32) {
        if self.srv.as_ref().is_some_and(|s| s.verbose) {
            eprintln!("crystalx: gone {top:#x}");
        }
        self.overlays.retain(|&o| o != top);
        if let Some(k) = self.dialogs.iter().position(|d| d.0 == top) {
            let (_, tab) = self.dialogs.remove(k);
            if self.key_top.get(&tab) == Some(&top) {
                // the keyboard back to the dialog under it, or the window
                let next = self.dialogs.iter().rev().find(|d| d.1 == tab).map(|d| d.0);
                let back = next.or_else(|| self.tab_index(tab).and_then(|i| match self.tabs[i].kind {
                    Kind::X(w) => Some(w),
                    _ => None,
                }));
                if let Some(b) = back {
                    self.key_top.insert(tab, b);
                    if self.focused && self.tab_index(tab) == Some(self.active) {
                        self.srv().input_focus(b, true);
                    }
                }
            }
        }
        if let Some(i) = self.tab_of_top(top) {
            self.remove_tab(el, i);
        }
        if self.over == Over::X(top) {
            self.over = Over::Nothing;
        }
        self.redraw();
    }

    // ---- tabs ----

    fn active_key_top(&self) -> Option<u32> {
        let t = self.tabs.get(self.active)?;
        match t.kind {
            Kind::X(w) => Some(*self.key_top.get(&t.id).unwrap_or(&w)),
            Kind::Term(_) => None,
        }
    }

    fn activate(&mut self, i: usize) {
        if i >= self.tabs.len() {
            return;
        }
        let old = self.active_key_top();
        if let Some(Tab { kind: Kind::Term(t), .. }) = self.tabs.get(self.active) {
            if self.active != i {
                t.focus(false);
            }
        }
        self.active = i;
        let new = self.active_key_top();
        if old != new {
            if let Some(o) = old {
                self.srv().input_focus(o, false);
            }
        }
        match &self.tabs[i].kind {
            Kind::Term(t) => t.focus(self.focused),
            Kind::X(w) => {
                let (w, id) = (*w, self.tabs[i].id);
                self.srv().input_raise(w);
                let ds: Vec<u32> = self.dialogs.iter().filter(|d| d.1 == id).map(|d| d.0).collect();
                for d in ds {
                    self.srv().input_raise(d);
                }
                if self.focused {
                    if let Some(k) = new {
                        self.srv().input_focus(k, true);
                    }
                }
            }
        }
        self.set_title();
        self.redraw();
    }

    fn set_title(&self) {
        if let (Some(w), Some(t)) = (&self.win, self.tabs.get(self.active)) {
            w.set_title(&format!("{} — crystalX", self.title_of(t)));
        }
    }

    /// Close a tab: a terminal's shell is hung up; an X program is asked to
    /// close its window (its tab goes when the window does).
    fn close_tab(&mut self, el: &ActiveEventLoop, i: usize) {
        match self.tabs.get(i).map(|t| &t.kind) {
            Some(Kind::Term(_)) => self.remove_tab(el, i),
            Some(Kind::X(w)) => {
                let w = *w;
                self.srv().input_close(w);
            }
            None => {}
        }
    }

    fn remove_tab(&mut self, el: &ActiveEventLoop, i: usize) {
        let t = self.tabs.remove(i);
        if let Some(n) = t.display {
            self.displays.remove(&n);
            self.free_displays.push(n);
        }
        self.key_top.remove(&t.id);
        self.dialogs.retain(|d| d.1 != t.id);
        drop(t);
        if self.tabs.is_empty() {
            el.exit();
            return;
        }
        // the tab to the left of a closed active tab (an X program's
        // terminal, often), else the same one as before
        let a = if self.active >= i { self.active.saturating_sub(1) } else { self.active };
        let a = a.min(self.tabs.len() - 1);
        self.active = usize::MAX; // nothing to take the keyboard from
        self.activate(a);
    }

    fn relayout(&mut self) {
        let (cols, rows) = self.term_grid();
        let cell = self.cell;
        let mut xs = Vec::new();
        for t in &mut self.tabs {
            match &mut t.kind {
                Kind::Term(tt) => tt.resize(cols, rows, cell),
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
        self.redraw();
    }

    // ---- the server's requests ----

    fn sync(&mut self, el: &ActiveEventLoop) {
        if self.srv.is_none() {
            return;
        }
        for _ in 0..8 {
            let cmds: Vec<FeCmd> = std::mem::take(&mut self.srv().fe);
            if cmds.is_empty() {
                break;
            }
            for c in cmds {
                match c {
                    FeCmd::Show(id) => self.x_show(id),
                    FeCmd::Hide(id) | FeCmd::Destroy(id) => self.x_gone(el, id),
                    FeCmd::Configure(id) => {
                        if self.tab_of_top(id).is_some() {
                            self.place_x(id, false);
                        }
                        self.redraw();
                    }
                    FeCmd::Title(_) => {
                        self.set_title();
                        self.redraw();
                    }
                    FeCmd::Hints(id) => {
                        if self.tab_of_top(id).is_some() {
                            self.place_x(id, true);
                        }
                    }
                    FeCmd::Cursor(_) => self.update_icon(el),
                    FeCmd::Raise(_) => self.redraw(),
                    FeCmd::Focus(id) => {
                        if let Some(i) = self.tab_of_top(id) {
                            if i != self.active {
                                self.activate(i);
                            }
                        } else if let Some(&(d, tab)) = self.dialogs.iter().find(|d| d.0 == id) {
                            self.key_top.insert(tab, d);
                            if self.focused && self.tab_index(tab) == Some(self.active) {
                                self.srv().input_focus(d, true);
                            }
                        }
                    }
                    FeCmd::Bell => platform::beep(),
                    FeCmd::Clipboard(text) => {
                        if let Some(cb) = self.clip.as_mut() {
                            let _ = cb.set_text(text.clone());
                        }
                        self.last_clip = Some(text);
                    }
                }
            }
        }
        let dirty: Vec<u32> = self.srv().dirty.drain().collect();
        if dirty.iter().any(|&d| self.shown(d)) {
            if self.last_present.elapsed() >= ui::FRAME {
                self.present();
            } else {
                self.redraw();
            }
        }
        self.srv().flush();
    }

    /// Whether an X top level is on the screen now.
    fn shown(&self, top: u32) -> bool {
        if self.overlays.contains(&top) {
            return true;
        }
        let Some(t) = self.tabs.get(self.active) else { return false };
        matches!(t.kind, Kind::X(w) if w == top) || self.dialogs.iter().any(|d| d.0 == top && d.1 == t.id)
    }

    // ---- drawing ----

    /// Each tab's left edge and width in the bar, and the + button's left
    /// edge: points.
    fn tab_slots(&self) -> (Vec<(f64, f64)>, f64) {
        let (w, _) = self.size();
        let n = self.tabs.len().max(1) as f64;
        let tw = ((w - 8.0 - 40.0) / n).clamp(60.0, 240.0);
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

    fn draw_bar(&self, cv: &mut Canvas) {
        let s = self.scale();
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
                    Kind::Term(_) => TERM_BG,
                    Kind::X(_) => X_BG,
                }
            } else if hovered {
                TAB_HOVER
            } else {
                TAB_BG
            };
            let (x, y, w, h) = (p(sx), p(6.0), p(sw - 4.0), p(BAR) - p(6.0));
            cv.round_rect(x, y, w, h, p(7.0), bg, false);
            // the group's colour: a terminal with X tabs, and those tabs
            if t.group != 0 && (matches!(t.kind, Kind::X(_)) || has_kids(t.group)) {
                cv.fill(x + p(8.0), y, w - p(16.0), p(2.0), group_color(t.group));
            }
            let old = cv.clip;
            cv.clip = [x, y, x + w, y + h];
            let base = y + p(18.5);
            let ic = if t.group != 0 { group_color(t.group) } else { DIM_TEXT };
            let tx = match t.kind {
                Kind::Term(_) => {
                    cv.text(&self.kit, MONO + 1, 11.0 * s as f32, x + p(10.0), base, ">_", ic, p(30.0));
                    x + p(32.0)
                }
                Kind::X(_) => {
                    // a little window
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

    /// An X top level, as it is now, where it is.
    fn draw_x(&self, cv: &mut Canvas, top: u32, frame: bool) {
        let srv = self.srv.as_ref().unwrap();
        let Some(w) = srv.wins.get(&top) else { return };
        let s = srv.scale;
        let (x0, y0) = (w.x * s, w.y * s);
        let Some((pw, ph)) = srv.top_size(top) else { return };
        if frame {
            // a dialog: a thin edge and a shadow, so it stands off the window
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
        srv.compose_into(top, cv.d, cw, x0, y0, cv.clip);
    }

    /// The whole window into self.frame, at the server's scale.
    fn draw(&mut self) {
        let (w, h) = self.size();
        let s = self.scale();
        let (fw, fh) = ((w * s as f64).round() as i32, (h * s as f64).round() as i32);
        let mut frame = std::mem::take(&mut self.frame);
        frame.resize((fw * fh).max(1) as usize, 0);
        {
            let mut cv = Canvas::new(fw, fh, &mut frame);
            self.draw_bar(&mut cv);
            let top = (BAR * s as f64).round() as i32;
            cv.clip = [0, top, fw, fh];
            match self.tabs.get(self.active).map(|t| (&t.kind, t.id)) {
                Some((Kind::Term(t), _)) => {
                    cv.fill(0, top, fw, fh - top, TERM_BG);
                    let pad = (PAD * s as f64).round() as i32;
                    t.render(&self.kit, &mut cv, pad, top + pad, self.cell, self.focused);
                }
                Some((Kind::X(w), id)) => {
                    // the background only around the window, which covers the rest
                    let hole = self.srv.as_ref().and_then(|srv| {
                        let x = srv.wins.get(w)?;
                        let (pw, ph) = srv.top_size(*w)?;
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
                None => cv.fill(0, top, fw, fh - top, TERM_BG),
            }
            // menus and the like over everything, in the server's stacking order
            cv.clip = [0, 0, fw, fh];
            if let Some(srv) = &self.srv {
                for &c in &srv.wins[&crate::proto::ROOT].children {
                    if self.overlays.contains(&c) && srv.viewable(c) {
                        self.draw_x(&mut cv, c, false);
                    }
                }
            }
        }
        self.frame = frame;
        self.frame_size = (fw, fh);
    }

    fn present(&mut self) {
        self.last_present = Instant::now();
        self.draw();
        let (Some(win), Some(surf)) = (&self.win, self.surf.as_mut()) else { return };
        let size = win.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else { return };
        if surf.resize(w, h).is_err() {
            return;
        }
        let Ok(mut buf) = surf.buffer_mut() else { return };
        let s = self.srv.as_ref().map_or(1, |s| s.scale) as f64;
        let (fw, fh) = self.frame_size;
        ui::blit(&mut buf, size.width as usize, size.height as usize, win.scale_factor(), &self.frame, fw, fh, s);
        let _ = buf.present();
    }

    // ---- the pointer ----

    fn inside(&self, top: u32, x: f64, y: f64) -> bool {
        let Some(w) = self.srv.as_ref().and_then(|s| s.wins.get(&top)) else { return false };
        let (ww, wh) = ((w.w + 2 * w.bw) as f64, (w.h + 2 * w.bw) as f64);
        w.mapped && x >= w.x as f64 && y >= w.y as f64 && x < w.x as f64 + ww && y < w.y as f64 + wh
    }

    fn hit(&self, x: f64, y: f64) -> Over {
        if let Some(srv) = &self.srv {
            for &c in srv.wins[&crate::proto::ROOT].children.iter().rev() {
                if self.overlays.contains(&c) && self.inside(c, x, y) {
                    return Over::X(c);
                }
            }
        }
        if y < BAR {
            return Over::Bar;
        }
        match self.tabs.get(self.active).map(|t| (&t.kind, t.id)) {
            Some((Kind::Term(_), _)) => Over::Term,
            Some((Kind::X(w), id)) => {
                for &(d, tab) in self.dialogs.iter().rev() {
                    if tab == id && self.inside(d, x, y) {
                        return Over::X(d);
                    }
                }
                if self.inside(*w, x, y) {
                    Over::X(*w)
                } else {
                    Over::XRoot
                }
            }
            None => Over::Nothing,
        }
    }

    /// The terminal cell under (x, y), and whether it is the right half.
    fn cell_at(&self, x: f64, y: f64) -> (usize, usize, bool) {
        let s = self.scale() as f64;
        let cx = ((x - PAD) * s / self.cell.w as f64).max(0.0);
        let cy = ((y - BAR - PAD) * s / self.cell.h as f64).max(0.0);
        (cx as usize, cy as usize, cx.fract() >= 0.5)
    }

    fn x_grabbed(&self) -> bool {
        self.srv.as_ref().is_some_and(|s| s.input.grab.is_some() || s.input.buttons != 0)
    }

    fn pointer_moved(&mut self, el: &ActiveEventLoop, x: f64, y: f64) {
        self.ptr = (x, y);
        let target = match self.pressed {
            // the X window really under the pointer: the server's grab
            // decides who hears of it (a menu popped up by the press does,
            // from the same program)
            // (off X windows, the one pressed in, as before)
            Some(p @ (Over::X(_) | Over::XRoot)) => match self.hit(x, y) {
                Over::X(c) => Over::X(c),
                _ => p,
            },
            Some(p) => p,
            None => self.hit(x, y),
        };
        let mut over = target;
        // while an X program holds the pointer, it gets it everywhere
        if self.x_grabbed() && !matches!(over, Over::X(_)) && self.pressed.is_none_or(|p| !matches!(p, Over::Term | Over::Bar)) {
            over = Over::XRoot;
        }
        if over != self.over {
            if let Over::X(old) = self.over {
                if !matches!(over, Over::X(_)) {
                    self.srv().input_leave(old);
                }
            }
            self.over = over;
            self.update_icon(el);
        }
        let hb = if over == Over::Bar { self.bar_hit(x, y) } else { BarHit::Nothing };
        if hb != self.hover_bar {
            self.hover_bar = hb;
            self.redraw();
        }
        match over {
            Over::X(t) => {
                let (wx, wy) = self.srv.as_ref().and_then(|s| s.wins.get(&t)).map_or((0, 0), |w| (w.x, w.y));
                self.srv().input.ptr = (x, y);
                self.srv().input_motion(t, x - wx as f64, y - wy as f64);
            }
            Over::XRoot => {
                self.srv().input.ptr = (x, y);
                self.srv().input_motion(0, 0.0, 0.0);
            }
            Over::Term => {
                let (c, r, half) = self.cell_at(x, y);
                let mods = self.mods;
                if let Some(Tab { kind: Kind::Term(t), .. }) = self.tabs.get_mut(self.active) {
                    t.motion(c, r, half, mods);
                    if self.pressed.is_some() {
                        self.redraw();
                    }
                }
            }
            _ => {}
        }
    }

    fn update_icon(&mut self, el: &ActiveEventLoop) {
        let icon = match self.over {
            Over::Term => Some(CursorIcon::Text),
            Over::X(_) | Over::XRoot => None,
            _ => Some(CursorIcon::Default),
        };
        let Some(win) = self.win.clone() else { return };
        if let Some(i) = icon {
            win.set_cursor(i);
            self.icon = i;
            return;
        }
        let srv = self.srv.as_ref().unwrap();
        let cid = srv.input.cursor_shown.1;
        match srv.current_cursor().as_deref() {
            None => win.set_cursor(CursorIcon::Default),
            Some(Cursor::Shape(g)) => win.set_cursor(ui::cursor_icon(*g)),
            Some(Cursor::Image { w, h, hx, hy, rgba, scale }) => {
                if let std::collections::hash_map::Entry::Vacant(e) = self.custom.entry(cid) {
                    let (px, lw, lh, chx, chy) = ui::cursor_rgba(*w, *h, *hx, *hy, rgba, *scale as u32);
                    if let Ok(src) = CustomCursor::from_rgba(px, lw, lh, chx, chy) {
                        e.insert(el.create_custom_cursor(src));
                    }
                }
                match self.custom.get(&cid) {
                    Some(c) => win.set_cursor(c.clone()),
                    None => win.set_cursor(CursorIcon::Default),
                }
            }
        }
    }

    fn button(&mut self, el: &ActiveEventLoop, button: MouseButton, press: bool) {
        let mut b = match button {
            MouseButton::Left => 1,
            MouseButton::Middle => 2,
            MouseButton::Right => 3,
            MouseButton::Back => 8,
            MouseButton::Forward => 9,
            MouseButton::Other(n) => (n.min(200) + 10) as u8,
        };
        if b == 1 && self.args.emulate_middle {
            if press && self.mods.alt_key() {
                self.emulated = Some(2);
            }
            if let Some(e) = self.emulated {
                b = e;
                if !press {
                    self.emulated = None;
                }
            }
        }
        let (x, y) = self.ptr;
        // a press with another button down goes where that one did
        let target = self.pressed.unwrap_or(self.over);
        if press {
            self.down += 1;
            self.pressed = Some(target);
        } else {
            self.down = self.down.saturating_sub(1);
            if self.down == 0 {
                self.pressed = None;
            }
        }
        match target {
            Over::X(t) => {
                let is_menu = self.overlays.contains(&t);
                if press && !is_menu && self.srv.as_ref().is_some_and(|s| s.input.key_top != t) {
                    if let Some(tab) = self.tabs.get(self.active).map(|t| t.id) {
                        self.key_top.insert(tab, t);
                    }
                    self.srv().input_focus(t, true);
                }
                self.srv().input_button(t, b, press);
            }
            Over::XRoot => self.srv().input_button(0, b, press),
            Over::Term => {
                let (c, r, half) = self.cell_at(x, y);
                let mods = self.mods;
                let paste = if b == 2 && press { self.clip.as_mut().and_then(|c| c.get_text().ok()) } else { None };
                if let Some(Tab { kind: Kind::Term(t), .. }) = self.tabs.get_mut(self.active) {
                    t.button(b, press, c, r, half, mods);
                    if let Some(p) = paste {
                        t.send_text(&p, true);
                    }
                }
                self.redraw();
            }
            Over::Bar if press && b == 1 => match self.bar_hit(x, y) {
                BarHit::Tab(i) => self.activate(i),
                BarHit::Close(i) => self.close_tab(el, i),
                BarHit::Plus => self.new_term(),
                BarHit::Nothing => {}
            },
            _ => {}
        }
        if !press {
            // where the pointer is now decides what it is over
            self.pointer_moved(el, x, y);
        }
    }

    fn wheel(&mut self, dx: f64, dy: f64) {
        self.scroll.0 += dx;
        self.scroll.1 += dy;
        match self.over {
            Over::X(t) => {
                let mut clicks = Vec::new();
                while self.scroll.1.abs() >= ui::WHEEL_STEP {
                    clicks.push(if self.scroll.1 > 0.0 { 4 } else { 5 });
                    self.scroll.1 -= ui::WHEEL_STEP * self.scroll.1.signum();
                }
                while self.scroll.0.abs() >= ui::WHEEL_STEP {
                    clicks.push(if self.scroll.0 > 0.0 { 6 } else { 7 });
                    self.scroll.0 -= ui::WHEEL_STEP * self.scroll.0.signum();
                }
                for c in clicks {
                    self.srv().input_button(t, c, true);
                    self.srv().input_button(t, c, false);
                }
            }
            Over::Term => {
                let line = self.cell.h as f64 / self.scale() as f64;
                let n = (self.scroll.1 / line).trunc();
                self.scroll.1 -= n * line;
                self.scroll.0 = 0.0;
                let (c, r, _) = self.cell_at(self.ptr.0, self.ptr.1);
                let mods = self.mods;
                if let Some(Tab { kind: Kind::Term(t), .. }) = self.tabs.get_mut(self.active) {
                    t.wheel(n as i32, c, r, mods);
                }
                self.redraw();
            }
            _ => self.scroll = (0.0, 0.0),
        }
    }

    // ---- the keyboard ----

    /// crystalX's own keys: Cmd on macOS, Ctrl-Shift elsewhere.
    fn shortcut(&mut self, el: &ActiveEventLoop, code: KeyCode) -> bool {
        let m = self.mods;
        let ours = if cfg!(target_os = "macos") { m.super_key() } else { m.control_key() && m.shift_key() };
        if m.control_key() && code == KeyCode::Tab {
            let n = self.tabs.len();
            let i = if m.shift_key() { (self.active + n - 1) % n } else { (self.active + 1) % n };
            self.activate(i);
            return true;
        }
        if !ours {
            return false;
        }
        match code {
            KeyCode::KeyT => self.new_term(),
            KeyCode::KeyW => self.close_tab(el, self.active),
            KeyCode::KeyQ if cfg!(target_os = "macos") => el.exit(),
            KeyCode::BracketRight if m.shift_key() => {
                let n = self.tabs.len();
                self.activate((self.active + 1) % n);
            }
            KeyCode::BracketLeft if m.shift_key() => {
                let n = self.tabs.len();
                self.activate((self.active + n - 1) % n);
            }
            KeyCode::KeyC => {
                if let Some(Tab { kind: Kind::Term(t), .. }) = self.tabs.get(self.active) {
                    if let Some(s) = t.copy() {
                        if let Some(cb) = self.clip.as_mut() {
                            let _ = cb.set_text(s);
                        }
                    }
                }
            }
            KeyCode::KeyV => {
                let text = self.clip.as_mut().and_then(|c| c.get_text().ok());
                if let (Some(text), Some(Tab { kind: Kind::Term(t), .. })) = (text, self.tabs.get(self.active)) {
                    t.send_text(&text, true);
                }
            }
            KeyCode::Digit1
            | KeyCode::Digit2
            | KeyCode::Digit3
            | KeyCode::Digit4
            | KeyCode::Digit5
            | KeyCode::Digit6
            | KeyCode::Digit7
            | KeyCode::Digit8 => {
                let n = code as usize - KeyCode::Digit1 as usize;
                self.activate(n.min(self.tabs.len() - 1));
            }
            KeyCode::Digit9 => self.activate(self.tabs.len() - 1),
            _ => return cfg!(target_os = "macos"), // Cmd-anything else: not for programs
        }
        true
    }

    fn key(&mut self, el: &ActiveEventLoop, ev: KeyEvent) {
        let PhysicalKey::Code(code) = ev.physical_key else { return };
        let press = ev.state == ElementState::Pressed;
        if press && self.shortcut(el, code) {
            return;
        }
        let mods = self.mods;
        match self.tabs.get(self.active).map(|t| &t.kind) {
            Some(Kind::Term(t)) => {
                if press && t.key(&ev, mods, true) {
                    self.redraw();
                }
            }
            Some(Kind::X(_)) => {
                if let Some(kc) = keymap::from_winit(code) {
                    if ev.repeat && press {
                        self.srv().input_key_repeat(kc);
                    } else {
                        self.srv().input_key(kc, press);
                    }
                }
            }
            None => {}
        }
    }

    // ---- the control language (stdin), for tests ----

    fn command(&mut self, el: &ActiveEventLoop, line: &str) -> Option<bool> {
        let (cmd, rest) = line.split_once(' ').unwrap_or((line, ""));
        match cmd {
            "snap" => {
                self.draw();
                let (w, h) = self.frame_size;
                match std::fs::write(rest.trim(), crate::png::encode(w as u32, h as u32, &self.frame)) {
                    Ok(()) => println!("{}", rest.trim()),
                    Err(e) => eprintln!("crystalx: {}: {e}", rest.trim()),
                }
            }
            "tabs" => {
                if let Some(srv) = &self.srv {
                    println!("focused {} key_top {:#x} focus {:#x} dialogs {:x?} overlays {:x?}", self.focused, srv.input.key_top, srv.focus_window(), self.dialogs, self.overlays);
                }
                for (i, t) in self.tabs.iter().enumerate() {
                    let kind = match &t.kind {
                        Kind::Term(_) => format!("term :{}", t.display.unwrap_or(0)),
                        Kind::X(w) => format!("x {w:#x}"),
                    };
                    println!("{}{} {} group {} {:?}", if i == self.active { '*' } else { ' ' }, i, kind, t.group, self.title_of(t));
                }
            }
            "tab" => {
                if let Ok(i) = rest.trim().parse::<usize>() {
                    self.activate(i);
                }
            }
            "newtab" => self.new_term(),
            "focused" => self.window_focus(rest.trim() != "0"),
            "close" => self.close_tab(el, self.active),
            "send" => {
                let s = rest.replace("\\n", "\n").replace("\\r", "\r").replace("\\e", "\x1b").replace("\\t", "\t");
                if let Some(Tab { kind: Kind::Term(t), .. }) = self.tabs.get(self.active) {
                    t.send_text(&s, false);
                }
            }
            "resize" => {
                let v: Vec<f64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
                if let (Some(w), [a, b]) = (&self.win, v.as_slice()) {
                    let _ = w.request_inner_size(LogicalSize::new(*a, *b));
                }
            }
            "point" => {
                let v: Vec<f64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
                if let [a, b] = v.as_slice() {
                    self.pointer_moved(el, *a, *b);
                }
            }
            "press" | "release" => {
                let b = match rest.trim() {
                    "2" => MouseButton::Middle,
                    "3" => MouseButton::Right,
                    _ => MouseButton::Left,
                };
                self.button(el, b, cmd == "press");
            }
            _ => return None,
        }
        Some(true)
    }

    fn window_focus(&mut self, f: bool) {
        self.focused = f;
        if let Some(k) = self.active_key_top() {
            self.srv().input_focus(k, f);
        }
        if let Some(Tab { kind: Kind::Term(t), .. }) = self.tabs.get(self.active) {
            t.focus(f);
        }
        self.redraw();
    }

    fn poll_clipboard(&mut self) {
        let Some(cb) = self.clip.as_mut() else { return };
        if let Ok(t) = cb.get_text() {
            if self.last_clip.as_deref() != Some(t.as_str()) {
                self.last_clip = Some(t.clone());
                self.srv().os_clipboard(t);
            }
        }
    }

    fn screen_origin(&mut self) {
        let Some(w) = self.win.clone() else { return };
        if let Ok(p) = w.inner_position() {
            let l = p.to_logical::<f64>(w.scale_factor());
            self.srv().screen_origin = Some((l.x, l.y));
        }
    }
}

impl ApplicationHandler<Msg> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.srv.is_some() {
            return;
        }
        let ctx = match softbuffer::Context::new(el.owned_display_handle()) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("crystalx: no framebuffer: {e}");
                el.exit();
                return;
            }
        };
        let primary = el.primary_monitor();
        let mons: Vec<_> = el.available_monitors().chain(primary.clone()).collect();
        let maxs = mons.iter().map(|m| m.scale_factor()).fold(1.0, f64::max);
        let scale = self.args.scale.unwrap_or(maxs.ceil() as i32).clamp(1, 4);
        let screen = primary
            .or_else(|| mons.first().cloned())
            .map(|m| {
                let l = m.size().to_logical::<f64>(m.scale_factor());
                (l.width as i32, l.height as i32)
            })
            .unwrap_or((1920, 1080));
        let main_display = self.args.display_set || self.args.tcp.is_some();
        let mut srv = start(&self.args, scale, screen, self.notify.clone(), main_display);
        self.session = match Session::new() {
            Ok(s) => Some(s),
            Err(e) => {
                eprintln!("crystalx: can't make the session's files: {e}");
                None
            }
        };
        srv.cookie = self.session.as_ref().map(|s| s.cookie);
        self.srv = Some(srv);
        self.next_display = if main_display { self.args.display + 1 } else { self.args.display };
        self.cell = CellSize::new(&self.kit, FONT_PT, scale);
        let s = scale as f64;
        let (w, h) = (100.0 * self.cell.w as f64 / s + 2.0 * PAD, BAR + 30.0 * self.cell.h as f64 / s + 2.0 * PAD);
        let a = WindowAttributes::default().with_title("crystalX").with_inner_size(LogicalSize::new(w.round(), h.round()));
        let win = match el.create_window(a) {
            Ok(w) => Rc::new(w),
            Err(e) => {
                eprintln!("crystalx: can't open a window: {e}");
                el.exit();
                return;
            }
        };
        crate::platform::srgb_window(&win);
        self.surf = softbuffer::Surface::new(&ctx, win.clone()).ok();
        self.ctx = Some(ctx);
        self.win = Some(win);
        self.screen_origin();
        self.clip = arboard::Clipboard::new().ok();
        self.poll_clipboard();
        self.new_term();
        if let Some(f) = self.stdin.take() {
            f(self.notify.clone());
        }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, msg: Msg) {
        match msg {
            Msg::Term(id, ev) => self.term_event(el, id, ev),
            Msg::Cmd(line) => {
                if self.command(el, &line).is_none() {
                    let notify = self.notify.clone();
                    if let Some(s) = self.srv.as_mut() {
                        if !handle(s, Msg::Cmd(line), &notify) {
                            el.exit();
                        }
                    }
                }
            }
            m => {
                let notify = self.notify.clone();
                if let Some(s) = self.srv.as_mut() {
                    if !handle(s, m, &notify) {
                        el.exit();
                    }
                }
            }
        }
        self.sync(el);
    }

    fn new_events(&mut self, _el: &ActiveEventLoop, cause: StartCause) {
        if matches!(cause, StartCause::ResumeTimeReached { .. }) && self.srv.is_some() {
            self.poll_clipboard();
            self.next_poll = Instant::now() + Duration::from_millis(500);
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        self.sync(el);
        if Instant::now() >= self.next_poll {
            self.next_poll = Instant::now() + Duration::from_millis(500);
        }
        el.set_control_flow(ControlFlow::WaitUntil(self.next_poll));
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _wid: WindowId, ev: WindowEvent) {
        if self.srv.is_none() {
            return;
        }
        match ev {
            WindowEvent::RedrawRequested => self.present(),
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(_) => self.relayout(),
            WindowEvent::Moved(_) => self.screen_origin(),
            WindowEvent::ScaleFactorChanged { .. } => self.redraw(),
            WindowEvent::Focused(f) => self.window_focus(f),
            WindowEvent::CursorMoved { position, .. } => {
                let sf = self.win.as_ref().map_or(1.0, |w| w.scale_factor());
                let l = position.to_logical::<f64>(sf);
                self.pointer_moved(el, l.x, l.y);
            }
            WindowEvent::CursorLeft { .. } => {
                if let Over::X(t) = self.over {
                    if self.pressed.is_none() {
                        self.srv().input_leave(t);
                    }
                }
                if self.pressed.is_none() {
                    self.over = Over::Nothing;
                }
                if self.hover_bar != BarHit::Nothing {
                    self.hover_bar = BarHit::Nothing;
                    self.redraw();
                }
            }
            WindowEvent::ModifiersChanged(m) => {
                self.mods = m.state();
                let b = ui::mod_bits(self.mods);
                self.srv().input_mods(b);
            }
            WindowEvent::MouseInput { state, button, .. } => self.button(el, button, state == ElementState::Pressed),
            WindowEvent::MouseWheel { delta, .. } => {
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => {
                        // a line: one click over an X window, about a row over a terminal
                        let l = if matches!(self.over, Over::X(_)) { ui::WHEEL_STEP } else { 15.0 };
                        (x as f64 * l, y as f64 * l)
                    }
                    MouseScrollDelta::PixelDelta(p) => {
                        let sf = self.win.as_ref().map_or(1.0, |w| w.scale_factor());
                        let l = p.to_logical::<f64>(sf);
                        (l.x, l.y)
                    }
                };
                self.wheel(dx, dy);
            }
            WindowEvent::KeyboardInput { event, .. } => self.key(el, event),
            _ => {}
        }
        self.sync(el);
    }

    fn exiting(&mut self, _el: &ActiveEventLoop) {
        self.tabs.clear();
        for &n in self.displays.keys() {
            net::unlisten(n);
        }
        for &n in &self.free_displays {
            net::unlisten(n);
        }
    }
}

pub fn run(args: Args, stdin: fn(Notify)) {
    crate::gui::wayland_only();
    let el = match EventLoop::<Msg>::with_user_event().build() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("crystalx: no window system ({e}); try --headless");
            std::process::exit(1);
        }
    };
    let proxy = Mutex::new(el.create_proxy());
    let notify: Notify = Arc::new(move |m| {
        let _ = proxy.lock().unwrap().send_event(m);
    });
    let kit = Kit::new();
    let mut app = App {
        args,
        notify,
        stdin: Some(stdin),
        session: None,
        srv: None,
        ctx: None,
        win: None,
        surf: None,
        cell: CellSize::new(&kit, FONT_PT, 1),
        kit,
        tabs: Vec::new(),
        active: 0,
        next_id: 1,
        displays: HashMap::new(),
        free_displays: Vec::new(),
        next_display: 1,
        dialogs: Vec::new(),
        overlays: Vec::new(),
        key_top: HashMap::new(),
        frame: Vec::new(),
        frame_size: (0, 0),
        focused: true,
        mods: ModifiersState::empty(),
        ptr: (0.0, 0.0),
        over: Over::Nothing,
        pressed: None,
        down: 0,
        hover_bar: BarHit::Nothing,
        scroll: (0.0, 0.0),
        emulated: None,
        clip: None,
        last_clip: None,
        next_poll: Instant::now() + Duration::from_millis(500),
        custom: HashMap::new(),
        icon: CursorIcon::Default,
        last_present: Instant::now(),
    };
    if let Err(e) = el.run_app(&mut app) {
        eprintln!("crystalx: {e}");
    }
    // the session's files go with it
    drop(app);
}
