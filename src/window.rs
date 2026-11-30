// SPDX-License-Identifier: MIT
//! Windows: the tree, attributes, mapping and configuring, event delivery,
//! grabs and focus, the input the front end feeds in, cursors, and putting
//! a top-level window together for the screen.
//!
//! Each top-level window (a child of the root) is a window of the window
//! system, which is the window manager. Every window has its own buffer;
//! a top level is shown by laying its mapped children over it, so drawing
//! into a window never touches its children and nothing is ever lost to
//! being covered.

use crate::proto::*;
use crate::raster::{Pix, PixRef};
use crate::server::{need, FeCmd, Prop, Server};
use std::rc::Rc;

pub enum Bg {
    None,
    Pixel(u32),
    Pixmap(PixRef),
    ParentRelative,
}

pub struct Win {
    pub id: u32,
    pub parent: u32,
    pub children: Vec<u32>, // bottom to top
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub bw: i32,
    pub depth: u8,
    pub input_only: bool,
    pub pix: Option<PixRef>,
    pub bg: Bg,
    pub border: Bg,
    pub bit_gravity: u8,
    pub win_gravity: u8,
    pub override_redirect: bool,
    pub mapped: bool,
    pub sel: Vec<(u32, u32)>, // (client, event mask)
    pub button_grabs: Vec<ButtonGrab>,
    pub key_grabs: Vec<KeyGrab>,
    pub dnp: u32,
    pub props: Vec<Prop>,
    pub cursor: u32,
    pub colormap: u32,
    pub owner: u32,
    pub ever_mapped: bool,
}

impl Win {
    #[allow(clippy::too_many_arguments)]
    pub fn new(id: u32, parent: u32, owner: u32, x: i32, y: i32, w: i32, h: i32, bw: i32, scale: i32, input_only: bool) -> Win {
        Win {
            id,
            parent,
            children: Vec::new(),
            x,
            y,
            w,
            h,
            bw,
            depth: if input_only { 0 } else { crate::visual::get().depth },
            input_only,
            pix: if input_only || scale == 0 { None } else { Some(Pix::new_ref(w, h, crate::visual::get().depth, scale)) },
            bg: Bg::None,
            border: Bg::Pixel(0),
            bit_gravity: 0,
            win_gravity: 1,
            override_redirect: false,
            mapped: false,
            sel: Vec::new(),
            button_grabs: Vec::new(),
            key_grabs: Vec::new(),
            dnp: 0,
            props: Vec::new(),
            cursor: 0,
            colormap: COLORMAP,
            owner,
            ever_mapped: false,
        }
    }
    pub fn root(w: i32, h: i32) -> Win {
        let mut r = Win::new(ROOT, 0, 0, 0, 0, w, h, 0, 0, false);
        r.mapped = true;
        r.ever_mapped = true;
        r.bg = Bg::Pixel(0);
        r
    }
    pub fn all_masks(&self) -> u32 {
        self.sel.iter().fold(0, |a, s| a | s.1)
    }
    fn mask_of(&self, cid: u32) -> u32 {
        self.sel.iter().find(|s| s.0 == cid).map_or(0, |s| s.1)
    }
}

#[derive(Default, Clone, Copy, Debug)]
pub struct SizeHints {
    pub min: Option<(i32, i32)>,
    pub max: Option<(i32, i32)>,
    pub base: Option<(i32, i32)>,
    pub inc: Option<(i32, i32)>,
    pub placed: bool,
}

impl SizeHints {
    /// The largest size the hints allow within (w, h); at least the minimum.
    pub fn fit(&self, w: i32, h: i32) -> (i32, i32) {
        let (mut fw, mut fh) = (w, h);
        if let Some((mw, mh)) = self.max {
            fw = fw.min(mw);
            fh = fh.min(mh);
        }
        if let Some((iw, ih)) = self.inc {
            let (bw, bh) = self.base.or(self.min).unwrap_or((0, 0));
            if fw > bw {
                fw = bw + (fw - bw) / iw * iw;
            }
            if fh > bh {
                fh = bh + (fh - bh) / ih * ih;
            }
        }
        if let Some((mw, mh)) = self.min {
            fw = fw.max(mw);
            fh = fh.max(mh);
        }
        (fw.max(1), fh.max(1))
    }
}

pub enum Cursor {
    /// a glyph of the standard cursor font (cursorfont.h)
    Shape(u16),
    /// RGBA, w x h device pixels at scale `scale`, hot spot in device pixels
    Image { w: u32, h: u32, hx: u32, hy: u32, rgba: Vec<u8>, scale: i32 },
}

#[derive(Clone)]
pub struct Grab {
    pub client: u32,
    pub win: u32,
    pub owner_events: bool,
    pub mask: u32,
    pub cursor: u32,
    /// a press started it (by itself or through a GrabButton), so it ends
    /// when every button is up
    pub implicit: bool,
}

/// A GrabButton: the grab that pressing `button` with `mods` held over the
/// window starts. Toolkit menus rely on its owner_events: while the button
/// is down, the menu that the press popped up hears of the pointer.
#[derive(Clone)]
pub struct ButtonGrab {
    pub client: u32,
    pub button: u8, // 0: any
    pub mods: u16,  // ANY_MODIFIER: any
    /// combinations an UngrabButton took out of it, as (button, mods)
    pub except: Vec<(u8, u16)>,
    pub owner_events: bool,
    /// pointer mode synchronous: the grabber may AllowEvents(ReplayPointer)
    pub sync: bool,
    pub mask: u32,
    pub cursor: u32,
}

const ANY_MODIFIER: u16 = 0x8000;

/// Whether a (button or key, modifiers) pattern, 0 and ANY_MODIFIER being
/// any, takes in (detail, mods).
fn covers(pattern: (u8, u16), detail: u8, mods: u16) -> bool {
    (pattern.0 == 0 || pattern.0 == detail) && (pattern.1 == ANY_MODIFIER || pattern.1 == mods)
}

impl ButtonGrab {
    fn matches(&self, button: u8, mods: u16) -> bool {
        covers((self.button, self.mods), button, mods) && !self.except.iter().any(|&e| covers(e, button, mods))
    }
}

/// UngrabButton or UngrabKey of `pattern` from one of a client's grabs
/// (detail, mods, its exceptions): whether the grab is left at all. A grab
/// wider than what is let go keeps the rest, as Xorg does.
fn ungrab(grab: (u8, u16), except: &mut Vec<(u8, u16)>, pattern: (u8, u16)) -> bool {
    let overlaps = (grab.0 == 0 || pattern.0 == 0 || grab.0 == pattern.0) && (grab.1 == ANY_MODIFIER || pattern.1 == ANY_MODIFIER || grab.1 == pattern.1);
    if !overlaps {
        return true;
    }
    if covers(pattern, grab.0, grab.1) {
        return false;
    }
    except.push(pattern);
    true
}

/// Pointer input held back while a synchronous grab has the pointer frozen.
#[derive(Clone, Copy)]
pub enum Held {
    Motion(u32, f64, f64),
    Button(u32, u8, bool),
}

/// A GrabKey: the keyboard grab that pressing `key` with `mods` held, with
/// the focus in or under the window, starts. Programs grab their shortcuts
/// this way (Motif's menu accelerators, window managers' keys).
#[derive(Clone)]
pub struct KeyGrab {
    pub client: u32,
    pub key: u8,   // 0: any
    pub mods: u16, // ANY_MODIFIER: any
    /// combinations an UngrabKey took out of it, as (key, mods)
    pub except: Vec<(u8, u16)>,
    pub owner_events: bool,
    /// keyboard mode synchronous: the grabber may AllowEvents(ReplayKeyboard)
    pub sync: bool,
}

impl KeyGrab {
    fn matches(&self, key: u8, mods: u16) -> bool {
        covers((self.key, self.mods), key, mods) && !self.except.iter().any(|&e| covers(e, key, mods))
    }
}

/// A key held back while a synchronous grab has the keyboard frozen, with
/// the modifiers down then, and whether it was a held key's repeat.
pub struct HeldKey {
    key: u8,
    press: bool,
    mods: u16,
    repeat: bool,
}

pub struct Input {
    pub ptr: (f64, f64),
    pub ptr_top: u32,
    pub ptr_win: u32,
    pub buttons: u16,
    pub mods: u16,
    pub keys: [u8; 32],
    pub grab: Option<Grab>,
    pub kgrab: Option<(u32, u32, bool)>,
    /// the button whose press a synchronous GrabButton on this window took,
    /// for AllowEvents(ReplayPointer) to hand on
    pub replay: Option<(u8, u32)>,
    /// the pointer is frozen (by a synchronous GrabButton) until the
    /// grabber's AllowEvents: what came meanwhile
    pub frozen: Option<Vec<Held>>,
    /// the key whose release ends kgrab, when a GrabKey started it
    pub kgrab_key: u8,
    /// the key whose press a synchronous GrabKey on this window took, for
    /// AllowEvents(ReplayKeyboard) to hand on
    pub key_replay: Option<(u8, u32)>,
    /// the keyboard is frozen (by a synchronous GrabKey): what came meanwhile
    pub kfrozen: Option<Vec<HeldKey>>,
    pub focus: u32,
    pub revert: u8,
    pub key_top: u32,
    pub cursor_shown: (u32, u32),
    /// the release being sent is a held key's repeat
    pub repeating: bool,
}

impl Default for Input {
    fn default() -> Input {
        Input {
            ptr: (0.0, 0.0),
            ptr_top: 0,
            ptr_win: ROOT,
            buttons: 0,
            mods: 0,
            keys: [0; 32],
            grab: None,
            kgrab: None,
            replay: None,
            frozen: None,
            kgrab_key: 0,
            key_replay: None,
            kfrozen: None,
            focus: 1,
            revert: 1,
            key_top: 0,
            cursor_shown: (0, u32::MAX),
            repeating: false,
        }
    }
}

fn pixel_value(v: u32) -> u32 {
    v & crate::raster::depth_mask(crate::visual::get().depth)
}

impl Server {
    // ---- the tree ----

    pub fn toplevel_of(&self, mut win: u32) -> u32 {
        loop {
            let Some(w) = self.wins.get(&win) else { return 0 };
            if w.parent == ROOT || w.parent == 0 {
                return if w.parent == 0 { 0 } else { win };
            }
            win = w.parent;
        }
    }

    pub fn viewable(&self, mut win: u32) -> bool {
        loop {
            let Some(w) = self.wins.get(&win) else { return false };
            if !w.mapped {
                return false;
            }
            if w.parent == 0 {
                return true;
            }
            win = w.parent;
        }
    }

    pub fn is_inferior_or_self(&self, mut win: u32, anc: u32) -> bool {
        loop {
            if win == anc {
                return true;
            }
            match self.wins.get(&win) {
                Some(w) if w.parent != 0 => win = w.parent,
                _ => return false,
            }
        }
    }

    /// Where a window's inside starts, in root coordinates.
    pub fn root_origin(&self, win: u32) -> (i32, i32) {
        let Some(w) = self.wins.get(&win) else { return (0, 0) };
        if w.parent == 0 {
            return (0, 0);
        }
        if w.parent == ROOT {
            return (w.x, w.y);
        }
        let (px, py) = self.root_origin(w.parent);
        (px + w.x + w.bw, py + w.y + w.bw)
    }

    /// Something was drawn in win: its top level needs showing again.
    pub fn damage(&mut self, win: u32) {
        let top = self.toplevel_of(win);
        if top != 0 {
            self.dirty.insert(top);
        }
    }

    pub fn win_pix(&self, win: u32) -> Option<PixRef> {
        self.wins.get(&win)?.pix.clone()
    }

    // ---- events ----

    /// Send ev to every client that selected one of mask on win; whether any did.
    pub fn deliver(&mut self, win: u32, mask: u32, ev: &[u8; 32]) -> bool {
        let Some(w) = self.wins.get(&win) else { return false };
        let to: Vec<u32> = w.sel.iter().filter(|s| s.1 & mask != 0).map(|s| s.0).collect();
        for c in &to {
            self.send_event(*c, ev);
        }
        !to.is_empty()
    }

    /// A structure event, to the window (StructureNotify) and its parent
    /// (SubstructureNotify), with the "event" field at 4 set for each.
    fn structure_event(&mut self, win: u32, ev: [u8; 32]) {
        let mut e = ev;
        s32(&mut e, 4, win);
        self.deliver(win, STRUCTURE_NOTIFY_MASK, &e);
        if let Some(p) = self.wins.get(&win).map(|w| w.parent) {
            if p != 0 {
                s32(&mut e, 4, p);
                self.deliver(p, SUBSTRUCTURE_NOTIFY_MASK, &e);
            }
        }
    }

    fn expose(&mut self, win: u32) {
        let Some(w) = self.wins.get(&win) else { return };
        if w.input_only {
            return;
        }
        let mut e = event(EXPOSE);
        s32(&mut e, 4, win);
        s16(&mut e, 12, w.w as u16);
        s16(&mut e, 14, w.h as u16);
        self.deliver(win, EXPOSURE_MASK, &e);
    }

    fn configure_notify(&mut self, win: u32, synthetic: bool) {
        let Some(w) = self.wins.get(&win) else { return };
        let mut e = event(CONFIGURE_NOTIFY | if synthetic { 0x80 } else { 0 });
        s32(&mut e, 8, win);
        let above = self.wins.get(&w.parent).and_then(|p| {
            let i = p.children.iter().position(|c| *c == win)?;
            if i > 0 {
                Some(p.children[i - 1])
            } else {
                None
            }
        });
        s32(&mut e, 12, above.unwrap_or(0));
        s16(&mut e, 16, w.x as u16);
        s16(&mut e, 18, w.y as u16);
        s16(&mut e, 20, w.w as u16);
        s16(&mut e, 22, w.h as u16);
        s16(&mut e, 24, w.bw as u16);
        e[26] = w.override_redirect as u8;
        if synthetic {
            // only to the window itself, as a window manager would
            let mut e2 = e;
            s32(&mut e2, 4, win);
            self.deliver(win, STRUCTURE_NOTIFY_MASK, &e2);
        } else {
            self.structure_event(win, e);
        }
    }

    // ---- requests ----

    pub fn window_request(&mut self, cid: u32, rq: &[u8]) -> XRes {
        match rq[0] {
            1 => self.create_window(cid, rq),
            2 => {
                need(rq, 12)?;
                let win = g32(rq, 4);
                if !self.wins.contains_key(&win) {
                    return Err(err(BAD_WINDOW, win));
                }
                self.set_attrs(cid, win, g32(rq, 8), &rq[12..])
            }
            3 => self.get_window_attributes(cid, rq),
            4 => {
                need(rq, 8)?;
                let win = g32(rq, 4);
                if !self.wins.contains_key(&win) {
                    return Err(err(BAD_WINDOW, win));
                }
                if win != ROOT {
                    self.destroy_window(win);
                }
                Ok(())
            }
            5 => {
                need(rq, 8)?;
                let win = g32(rq, 4);
                let kids = self.wins.get(&win).ok_or(err(BAD_WINDOW, win))?.children.clone();
                for k in kids.into_iter().rev() {
                    if k != SERVER_WIN {
                        self.destroy_window(k);
                    }
                }
                Ok(())
            }
            6 => Ok(()), // ChangeSaveSet
            7 => self.reparent_window(rq),
            8 => {
                need(rq, 8)?;
                let win = g32(rq, 4);
                if !self.wins.contains_key(&win) {
                    return Err(err(BAD_WINDOW, win));
                }
                self.map_window(win);
                Ok(())
            }
            9 => {
                need(rq, 8)?;
                let win = g32(rq, 4);
                let kids = self.wins.get(&win).ok_or(err(BAD_WINDOW, win))?.children.clone();
                for k in kids {
                    self.map_window(k);
                }
                Ok(())
            }
            10 => {
                need(rq, 8)?;
                let win = g32(rq, 4);
                if !self.wins.contains_key(&win) {
                    return Err(err(BAD_WINDOW, win));
                }
                self.unmap_window(win);
                Ok(())
            }
            11 => {
                need(rq, 8)?;
                let win = g32(rq, 4);
                let kids = self.wins.get(&win).ok_or(err(BAD_WINDOW, win))?.children.clone();
                for k in kids.into_iter().rev() {
                    self.unmap_window(k);
                }
                Ok(())
            }
            12 => self.configure_window(rq),
            13 => {
                need(rq, 8)?;
                let win = g32(rq, 4);
                let w = self.wins.get_mut(&win).ok_or(err(BAD_WINDOW, win))?;
                if !w.children.is_empty() {
                    if rq[1] == 0 {
                        w.children.rotate_left(1); // RaiseLowest
                    } else {
                        w.children.rotate_right(1);
                    }
                }
                self.damage(win);
                Ok(())
            }
            14 => self.get_geometry(cid, rq),
            15 => {
                need(rq, 8)?;
                let win = g32(rq, 4);
                let w = self.wins.get(&win).ok_or(err(BAD_WINDOW, win))?;
                let mut r = vec![0u8; 32];
                s32(&mut r, 8, ROOT);
                s32(&mut r, 12, w.parent);
                let kids: Vec<u32> = w.children.iter().copied().filter(|c| *c != SERVER_WIN).collect();
                s16(&mut r, 16, kids.len() as u16);
                for c in kids {
                    p32(&mut r, c);
                }
                self.reply(cid, r);
                Ok(())
            }
            26 => self.grab_pointer(cid, rq),
            27 => {
                if self.input.grab.as_ref().is_some_and(|g| g.client == cid) {
                    self.input.grab = None;
                    self.update_cursor();
                    self.thaw();
                }
                Ok(())
            }
            28 => self.grab_button(cid, rq),
            29 => {
                need(rq, 12)?;
                let (button, win, mods) = (rq[1], g32(rq, 4), g16(rq, 8));
                let w = self.wins.get_mut(&win).ok_or(err(BAD_WINDOW, win))?;
                w.button_grabs.retain_mut(|g| g.client != cid || ungrab((g.button, g.mods), &mut g.except, (button, mods)));
                Ok(())
            }
            35 => {
                // each device's modes (Async, Sync, Replay; AsyncBoth,
                // SyncBoth) let it go; Sync freezes it again on the next
                // grabbed press only
                if self.input.grab.as_ref().is_some_and(|g| g.client == cid) {
                    match rq[1] {
                        2 => self.replay_pointer(),
                        0 | 1 | 6 | 7 => self.thaw(),
                        _ => {}
                    }
                }
                if self.input.kgrab.is_some_and(|k| k.0 == cid) {
                    match rq[1] {
                        5 => self.replay_keyboard(),
                        3 | 4 | 6 | 7 => self.thaw_keys(),
                        _ => {}
                    }
                }
                Ok(())
            }
            33 => self.grab_key(cid, rq),
            34 => {
                need(rq, 12)?;
                let (key, win, mods) = (rq[1], g32(rq, 4), g16(rq, 8));
                let w = self.wins.get_mut(&win).ok_or(err(BAD_WINDOW, win))?;
                w.key_grabs.retain_mut(|g| g.client != cid || ungrab((g.key, g.mods), &mut g.except, (key, mods)));
                Ok(())
            }
            30 => {
                need(rq, 16)?;
                if let Some(g) = self.input.grab.as_mut() {
                    if g.client == cid {
                        g.cursor = g32(rq, 4);
                        g.mask = g16(rq, 12) as u32;
                    }
                }
                self.update_cursor();
                Ok(())
            }
            31 => {
                need(rq, 16)?;
                let win = g32(rq, 4);
                if !self.wins.contains_key(&win) {
                    return Err(err(BAD_WINDOW, win));
                }
                let status = match self.input.kgrab {
                    Some((c, _, _)) if c != cid => 1,
                    _ => {
                        self.input.kgrab = Some((cid, win, rq[1] != 0));
                        self.input.kgrab_key = 0;
                        // with the keyboard asynchronous, a frozen one goes
                        if rq[13] == 1 {
                            self.thaw_keys();
                        }
                        0
                    }
                };
                let mut r = vec![0u8; 32];
                r[1] = status;
                self.reply(cid, r);
                Ok(())
            }
            32 => {
                if self.input.kgrab.is_some_and(|k| k.0 == cid) {
                    self.input.kgrab = None;
                    self.input.kgrab_key = 0;
                    self.thaw_keys();
                }
                Ok(())
            }
            38 => self.query_pointer(cid, rq),
            39 => {
                let mut r = vec![0u8; 32];
                s32(&mut r, 8, 0);
                self.reply(cid, r);
                Ok(())
            }
            40 => self.translate_coordinates(cid, rq),
            41 => Ok(()), // WarpPointer: not moving the user's pointer
            42 => {
                need(rq, 12)?;
                let f = g32(rq, 4);
                if f > 1 && !self.wins.contains_key(&f) {
                    return Err(err(BAD_WINDOW, f));
                }
                self.set_focus(f, rq[1]);
                Ok(())
            }
            43 => {
                let mut r = vec![0u8; 32];
                r[1] = self.input.revert;
                s32(&mut r, 8, self.input.focus);
                self.reply(cid, r);
                Ok(())
            }
            44 => {
                let mut r = vec![0u8; 8]; // the 32 bytes of keys go at 8
                r.extend_from_slice(&self.input.keys);
                self.reply(cid, r);
                Ok(())
            }
            93 => self.create_cursor(cid, rq),
            94 => self.create_glyph_cursor(cid, rq),
            95 => {
                need(rq, 8)?;
                self.cursors.remove(&g32(rq, 4));
                Ok(())
            }
            96 => Ok(()), // RecolorCursor
            97 => {
                need(rq, 12)?;
                let mut r = vec![0u8; 32];
                let (w, h) = (g16(rq, 8), g16(rq, 10));
                let (w, h) = if rq[1] == 0 { (w.min(64), h.min(64)) } else { (w, h) };
                s16(&mut r, 8, w);
                s16(&mut r, 10, h);
                self.reply(cid, r);
                Ok(())
            }
            _ => Err(err(BAD_REQUEST, 0)),
        }
    }

    fn create_window(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 32)?;
        let (wid, parent) = (g32(rq, 4), g32(rq, 8));
        let (x, y, w, h, bw) = (gi16(rq, 12), gi16(rq, 14), g16(rq, 16) as i32, g16(rq, 18) as i32, g16(rq, 20) as i32);
        let class = g16(rq, 22);
        self.new_id(cid, wid)?;
        let p = self.wins.get(&parent).ok_or(err(BAD_WINDOW, parent))?;
        if w == 0 || h == 0 {
            return Err(err(BAD_VALUE, 0));
        }
        let input_only = class == 2 || (class == 0 && p.input_only);
        let depth = rq[1];
        if !input_only && depth != 0 && depth != crate::visual::get().depth {
            return Err(err(BAD_MATCH, 0));
        }
        if input_only && bw != 0 {
            return Err(err(BAD_MATCH, 0));
        }
        let mut win = Win::new(wid, parent, cid, x, y, w, h, bw, self.scale, input_only);
        win.cursor = 0;
        self.wins.insert(wid, win);
        self.wins.get_mut(&parent).unwrap().children.push(wid);
        if let Err(e) = self.set_attrs(cid, wid, g32(rq, 28), &rq[32..]) {
            self.wins.remove(&wid);
            self.wins.get_mut(&parent).unwrap().children.retain(|c| *c != wid);
            return Err(e);
        }
        // a new window shows its background (black where it has none)
        self.paint_bg(wid, 0, 0, w, h);
        let mut e = event(CREATE_NOTIFY);
        s32(&mut e, 4, parent);
        s32(&mut e, 8, wid);
        s16(&mut e, 12, x as u16);
        s16(&mut e, 14, y as u16);
        s16(&mut e, 16, w as u16);
        s16(&mut e, 18, h as u16);
        s16(&mut e, 20, bw as u16);
        e[22] = self.wins[&wid].override_redirect as u8;
        self.deliver(parent, SUBSTRUCTURE_NOTIFY_MASK, &e);
        Ok(())
    }

    fn set_attrs(&mut self, cid: u32, win: u32, mask: u32, vals: &[u8]) -> XRes {
        let mut i = 0;
        let mut next = || {
            let v = g32(vals, i * 4);
            i += 1;
            v
        };
        let mut cursor_changed = false;
        for bit in 0..15 {
            if mask & (1 << bit) == 0 {
                continue;
            }
            let v = next();
            match bit {
                0 => {
                    let bg = match v {
                        0 => Bg::None,
                        1 => Bg::ParentRelative,
                        id => Bg::Pixmap(self.pixmaps.get(&id).ok_or(err(BAD_PIXMAP, id))?.clone()),
                    };
                    self.wins.get_mut(&win).unwrap().bg = bg;
                }
                1 => self.wins.get_mut(&win).unwrap().bg = Bg::Pixel(pixel_value(v)),
                2 => {
                    if v != 0 {
                        let p = self.pixmaps.get(&v).ok_or(err(BAD_PIXMAP, v))?.clone();
                        self.wins.get_mut(&win).unwrap().border = Bg::Pixmap(p);
                    }
                }
                3 => self.wins.get_mut(&win).unwrap().border = Bg::Pixel(pixel_value(v)),
                4 => self.wins.get_mut(&win).unwrap().bit_gravity = v as u8,
                5 => self.wins.get_mut(&win).unwrap().win_gravity = v as u8,
                9 => self.wins.get_mut(&win).unwrap().override_redirect = v & 1 != 0,
                11 => {
                    let exclusive = BUTTON_PRESS_MASK | SUBSTRUCTURE_REDIRECT_MASK | (1 << 18);
                    let w = self.wins.get_mut(&win).unwrap();
                    if v & exclusive != 0 && w.sel.iter().any(|s| s.0 != cid && s.1 & v & exclusive != 0) {
                        return Err(err(BAD_ACCESS, 0));
                    }
                    w.sel.retain(|s| s.0 != cid);
                    if v != 0 {
                        w.sel.push((cid, v));
                    }
                }
                12 => self.wins.get_mut(&win).unwrap().dnp = v,
                13 => self.wins.get_mut(&win).unwrap().colormap = v,
                14 => {
                    if v != 0 && !self.cursors.contains_key(&v) {
                        return Err(err(BAD_CURSOR, v));
                    }
                    self.wins.get_mut(&win).unwrap().cursor = v;
                    cursor_changed = true;
                }
                _ => {} // backing store, save under: every window is backed
            }
        }
        if cursor_changed {
            self.update_cursor();
        }
        Ok(())
    }

    fn get_window_attributes(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 8)?;
        let win = g32(rq, 4);
        let w = self.wins.get(&win).ok_or(err(BAD_WINDOW, win))?;
        let mut r = vec![0u8; 44];
        r[1] = 2; // backing store Always
        s32(&mut r, 8, if w.input_only { 0 } else { VISUAL });
        s16(&mut r, 12, if w.input_only { 2 } else { 1 });
        r[14] = w.bit_gravity;
        r[15] = w.win_gravity;
        s32(&mut r, 16, !0);
        r[25] = 1; // map installed
        r[26] = if !w.mapped {
            0
        } else if self.viewable(win) {
            2
        } else {
            1
        };
        r[27] = w.override_redirect as u8;
        s32(&mut r, 28, w.colormap);
        s32(&mut r, 32, w.all_masks());
        s32(&mut r, 36, w.mask_of(cid));
        s16(&mut r, 40, w.dnp as u16);
        self.reply(cid, r);
        Ok(())
    }

    fn get_geometry(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 8)?;
        let d = g32(rq, 4);
        let mut r = vec![0u8; 32];
        s32(&mut r, 8, ROOT);
        if let Some(w) = self.wins.get(&d) {
            r[1] = w.depth;
            s16(&mut r, 12, w.x as u16);
            s16(&mut r, 14, w.y as u16);
            s16(&mut r, 16, w.w as u16);
            s16(&mut r, 18, w.h as u16);
            s16(&mut r, 20, w.bw as u16);
        } else if let Some(p) = self.pixmaps.get(&d) {
            let p = p.borrow();
            r[1] = p.depth;
            s16(&mut r, 16, p.w as u16);
            s16(&mut r, 18, p.h as u16);
        } else {
            return Err(err(BAD_DRAWABLE, d));
        }
        self.reply(cid, r);
        Ok(())
    }

    /// Fill part of a window (window coordinates) with its background.
    pub fn paint_bg(&mut self, win: u32, x: i32, y: i32, w: i32, h: i32) {
        if w <= 0 || h <= 0 {
            return;
        }
        let Some(wn) = self.wins.get(&win) else { return };
        let Some(pix) = wn.pix.clone() else { return };
        // ParentRelative: the first ancestor's background that isn't
        let (mut bgwin, mut ox, mut oy) = (win, 0, 0);
        loop {
            let b = &self.wins[&bgwin];
            if !matches!(b.bg, Bg::ParentRelative) || b.parent == 0 {
                break;
            }
            ox += b.x + b.bw;
            oy += b.y + b.bw;
            bgwin = b.parent;
        }
        let s = self.scale;
        let mut p = pix.borrow_mut();
        match &self.wins[&bgwin].bg {
            Bg::Pixel(v) => p.fill_rect_raw(x * s, y * s, (x + w) * s, (y + h) * s, *v),
            Bg::Pixmap(t) => {
                let t = t.borrow();
                for dy in (y * s).max(0)..((y + h) * s).min(p.ph) {
                    for dx in (x * s).max(0)..((x + w) * s).min(p.pw) {
                        let tx = (dx + ox * s).rem_euclid(t.pw);
                        let ty = (dy + oy * s).rem_euclid(t.ph);
                        let i = (dy * p.pw + dx) as usize;
                        p.d[i] = pixel_value(t.d[(ty * t.pw + tx) as usize]);
                    }
                }
            }
            _ => {
                if !self.wins[&win].ever_mapped {
                    p.fill_rect_raw(x * s, y * s, (x + w) * s, (y + h) * s, 0);
                }
            }
        }
        drop(p);
        self.damage(win);
    }

    pub fn map_window(&mut self, win: u32) {
        let Some(w) = self.wins.get_mut(&win) else { return };
        if w.mapped || win == ROOT {
            return;
        }
        w.mapped = true;
        w.ever_mapped = true;
        let (parent, ovr) = (w.parent, w.override_redirect);
        let mut e = event(MAP_NOTIFY);
        s32(&mut e, 8, win);
        e[12] = ovr as u8;
        self.structure_event(win, e);
        if parent == ROOT {
            self.fe.push(FeCmd::Show(win));
            self.configure_notify(win, true);
        }
        if self.viewable(win) {
            self.became_viewable(win);
            self.damage(parent);
            self.damage(win);
            self.repoint();
        }
    }

    fn became_viewable(&mut self, win: u32) {
        let mut v = event(VISIBILITY_NOTIFY);
        s32(&mut v, 4, win);
        self.deliver(win, VISIBILITY_CHANGE_MASK, &v);
        self.expose(win);
        let kids = self.wins[&win].children.clone();
        for k in kids {
            if self.wins.get(&k).is_some_and(|w| w.mapped) {
                self.became_viewable(k);
            }
        }
    }

    pub fn unmap_window(&mut self, win: u32) {
        let Some(w) = self.wins.get_mut(&win) else { return };
        if !w.mapped || win == ROOT {
            return;
        }
        w.mapped = false;
        let parent = w.parent;
        let mut e = event(UNMAP_NOTIFY);
        s32(&mut e, 8, win);
        self.structure_event(win, e);
        if parent == ROOT {
            self.fe.push(FeCmd::Hide(win));
        }
        self.damage(parent);
        self.lost_window(win);
    }

    /// win (and what's inside) can't be seen any more: let go of grabs and focus there.
    fn lost_window(&mut self, win: u32) {
        if let Some(g) = &self.input.grab {
            if !self.viewable(g.win) || self.is_inferior_or_self(g.win, win) {
                self.input.grab = None;
            }
        }
        if let Some((_, w, _)) = self.input.kgrab {
            if !self.viewable(w) {
                self.input.kgrab = None;
                self.input.kgrab_key = 0;
            }
        }
        let f = self.input.focus;
        if f > 1 && (!self.wins.contains_key(&f) || !self.viewable(f)) {
            // revert-to: None, PointerRoot or Parent
            self.input.focus = match self.input.revert {
                0 => 0,
                1 => 1,
                _ => {
                    let mut p = self.wins.get(&f).map_or(ROOT, |w| w.parent);
                    while p != ROOT && !self.viewable(p) {
                        p = self.wins.get(&p).map_or(ROOT, |w| w.parent);
                    }
                    p
                }
            };
        }
        self.repoint();
        // what a frozen grab held back, now the pointer's window is known
        if self.input.grab.is_none() && self.input.frozen.is_some() {
            self.thaw();
        }
        if self.input.kgrab.is_none() && self.input.kfrozen.is_some() {
            self.thaw_keys();
        }
    }

    pub fn destroy_window(&mut self, win: u32) {
        if win == ROOT || win == SERVER_WIN {
            return;
        }
        let Some(w) = self.wins.get(&win) else { return };
        let kids = w.children.clone();
        for k in kids.into_iter().rev() {
            self.destroy_window(k);
        }
        self.unmap_window(win);
        let mut e = event(DESTROY_NOTIFY);
        s32(&mut e, 8, win);
        self.structure_event(win, e);
        let parent = self.wins[&win].parent;
        if parent == ROOT {
            self.fe.push(FeCmd::Destroy(win));
        }
        if let Some(p) = self.wins.get_mut(&parent) {
            p.children.retain(|c| *c != win);
        }
        self.wins.remove(&win);
        self.sels.retain(|_, s| s.win != win);
        self.dirty.remove(&win);
        self.lost_window(win);
    }

    fn reparent_window(&mut self, rq: &[u8]) -> XRes {
        need(rq, 16)?;
        let (win, parent, x, y) = (g32(rq, 4), g32(rq, 8), gi16(rq, 12), gi16(rq, 14));
        if !self.wins.contains_key(&win) || win == ROOT {
            return Err(err(BAD_WINDOW, win));
        }
        if !self.wins.contains_key(&parent) {
            return Err(err(BAD_WINDOW, parent));
        }
        if self.is_inferior_or_self(parent, win) {
            return Err(err(BAD_MATCH, 0));
        }
        let was = self.wins[&win].mapped;
        self.unmap_window(win);
        let old = self.wins[&win].parent;
        if old == ROOT {
            self.fe.push(FeCmd::Destroy(win));
        }
        self.wins.get_mut(&old).unwrap().children.retain(|c| *c != win);
        self.wins.get_mut(&parent).unwrap().children.push(win);
        let w = self.wins.get_mut(&win).unwrap();
        w.parent = parent;
        w.x = x;
        w.y = y;
        let ovr = w.override_redirect;
        let mut e = event(REPARENT_NOTIFY);
        s32(&mut e, 8, win);
        s32(&mut e, 12, parent);
        s16(&mut e, 16, x as u16);
        s16(&mut e, 18, y as u16);
        e[20] = ovr as u8;
        let mut e1 = e;
        s32(&mut e1, 4, win);
        self.deliver(win, STRUCTURE_NOTIFY_MASK, &e1);
        for p in [old, parent] {
            let mut e2 = e;
            s32(&mut e2, 4, p);
            self.deliver(p, SUBSTRUCTURE_NOTIFY_MASK, &e2);
        }
        self.damage(old);
        if was {
            self.map_window(win);
        }
        Ok(())
    }

    fn configure_window(&mut self, rq: &[u8]) -> XRes {
        need(rq, 12)?;
        let (win, mask) = (g32(rq, 4), g16(rq, 8));
        let w = self.wins.get(&win).ok_or(err(BAD_WINDOW, win))?;
        if win == ROOT {
            return Ok(());
        }
        let (mut x, mut y, mut wd, mut ht, mut bw) = (w.x, w.y, w.w, w.h, w.bw);
        let mut stack = None;
        let mut i = 12;
        for bit in 0..7 {
            if mask & (1 << bit) == 0 {
                continue;
            }
            let v = g32(rq, i);
            i += 4;
            match bit {
                0 => x = v as i16 as i32,
                1 => y = v as i16 as i32,
                2 => wd = (v as u16 as i32).max(1),
                3 => ht = (v as u16 as i32).max(1),
                4 => bw = v as u16 as i32,
                6 => stack = Some(v),
                _ => {}
            }
        }
        let parent = w.parent;
        let resized = wd != w.w || ht != w.h;
        let moved = x != w.x || y != w.y || bw != w.bw;
        if let Some(mode) = stack {
            let p = self.wins.get_mut(&parent).unwrap();
            p.children.retain(|c| *c != win);
            match mode {
                1 => p.children.insert(0, win),
                _ => p.children.push(win),
            }
            if parent == ROOT && mode == 0 {
                self.fe.push(FeCmd::Raise(win));
            }
        }
        let w = self.wins.get_mut(&win).unwrap();
        w.x = x;
        w.y = y;
        w.bw = bw;
        if resized {
            self.resize_window(win, wd, ht);
        }
        if parent == ROOT && (resized || moved) {
            self.fe.push(FeCmd::Configure(win));
        }
        if resized || moved || stack.is_some() {
            self.configure_notify(win, false);
            self.damage(parent);
            self.damage(win);
        }
        if resized {
            self.expose_tree(win);
        }
        self.repoint();
        Ok(())
    }

    /// A window's new size. Its bit gravity says what becomes of what it
    /// showed: Forget (the default) clears it all to the background (black
    /// when there is none); the
    /// others keep it at that corner, edge or the middle, and the new parts
    /// get the background.
    fn resize_window(&mut self, win: u32, w: i32, h: i32) {
        let Some(wn) = self.wins.get_mut(&win) else { return };
        let (ow, oh, g) = (wn.w, wn.h, wn.bit_gravity);
        wn.w = w;
        wn.h = h;
        let (dw, dh) = (w - ow, h - oh);
        let dx = match g {
            2 | 5 | 8 => dw / 2,
            3 | 6 | 9 => dw,
            _ => 0,
        };
        let dy = match g {
            4..=6 => dh / 2,
            7..=9 => dh,
            _ => 0,
        };
        if let Some(p) = &wn.pix {
            let mut p = p.borrow_mut();
            p.resize_at(w, h, 0, dx, dy);
            // Forget drops the contents even with no background (None),
            // which paint_bg leaves alone: with no screen beneath to show,
            // what was drawn at the old size would stay (xeyes' first eyes)
            if g == 0 {
                p.d.fill(0);
            }
        }
        if g == 0 {
            self.paint_bg(win, 0, 0, w, h);
            return;
        }
        // around what was kept
        let (kx0, ky0, kx1, ky1) = (dx.max(0), dy.max(0), (dx + ow).min(w), (dy + oh).min(h));
        if kx1 <= kx0 || ky1 <= ky0 {
            self.paint_bg(win, 0, 0, w, h);
            return;
        }
        self.paint_bg(win, 0, 0, w, ky0);
        self.paint_bg(win, 0, ky1, w, h - ky1);
        self.paint_bg(win, 0, ky0, kx0, ky1 - ky0);
        self.paint_bg(win, kx1, ky0, w - kx1, ky1 - ky0);
    }

    fn expose_tree(&mut self, win: u32) {
        if !self.viewable(win) {
            return;
        }
        self.expose(win);
    }

    fn query_pointer(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 8)?;
        let win = g32(rq, 4);
        if !self.wins.contains_key(&win) {
            return Err(err(BAD_WINDOW, win));
        }
        self.refresh_global_pointer();
        let (rx, ry) = (self.input.ptr.0.floor() as i32, self.input.ptr.1.floor() as i32);
        let (ox, oy) = self.root_origin(win);
        let mut r = vec![0u8; 32];
        r[1] = 1;
        s32(&mut r, 8, ROOT);
        s32(&mut r, 12, self.child_toward(win, self.input.ptr_win));
        s16(&mut r, 16, rx as u16);
        s16(&mut r, 18, ry as u16);
        s16(&mut r, 20, (rx - ox) as u16);
        s16(&mut r, 22, (ry - oy) as u16);
        s16(&mut r, 24, self.input.mods | self.input.buttons);
        self.reply(cid, r);
        Ok(())
    }

    /// The pointer outside our windows: ask the window system where it is.
    pub fn refresh_global_pointer(&mut self) {
        if let Some((x, y)) = crate::platform::global_pointer() {
            let (ox, oy) = self.screen_origin.unwrap_or((0.0, 0.0));
            self.input.ptr = (x - ox, y - oy);
        }
    }

    /// The child of anc on the way down to win, or 0.
    fn child_toward(&self, anc: u32, mut win: u32) -> u32 {
        loop {
            let Some(w) = self.wins.get(&win) else { return 0 };
            if w.parent == anc {
                return win;
            }
            if w.parent == 0 {
                return 0;
            }
            win = w.parent;
        }
    }

    fn translate_coordinates(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 16)?;
        let (src, dst, x, y) = (g32(rq, 4), g32(rq, 8), gi16(rq, 12), gi16(rq, 14));
        if !self.wins.contains_key(&src) {
            return Err(err(BAD_WINDOW, src));
        }
        if !self.wins.contains_key(&dst) {
            return Err(err(BAD_WINDOW, dst));
        }
        let (sx, sy) = self.root_origin(src);
        let (dx, dy) = self.root_origin(dst);
        let (tx, ty) = (x + sx - dx, y + sy - dy);
        let mut child = 0;
        for &c in self.wins[&dst].children.iter().rev() {
            let w = &self.wins[&c];
            if w.mapped && tx >= w.x && ty >= w.y && tx < w.x + w.w + 2 * w.bw && ty < w.y + w.h + 2 * w.bw {
                child = c;
                break;
            }
        }
        let mut r = vec![0u8; 32];
        r[1] = 1;
        s32(&mut r, 8, child);
        s16(&mut r, 12, tx as u16);
        s16(&mut r, 14, ty as u16);
        self.reply(cid, r);
        Ok(())
    }

    fn grab_pointer(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 24)?;
        let (win, mask, cursor) = (g32(rq, 4), g16(rq, 8) as u32, g32(rq, 16));
        if !self.wins.contains_key(&win) {
            return Err(err(BAD_WINDOW, win));
        }
        let status = if self.input.grab.as_ref().is_some_and(|g| g.client != cid) {
            1 // AlreadyGrabbed
        } else if !self.viewable(win) {
            3 // NotViewable
        } else {
            self.input.grab = Some(Grab { client: cid, win, owner_events: rq[1] != 0, mask, cursor, implicit: false });
            self.update_cursor();
            // a grab with the pointer asynchronous lets a frozen one go
            if rq[10] == 1 {
                self.thaw();
            }
            0
        };
        let mut r = vec![0u8; 32];
        r[1] = status;
        self.reply(cid, r);
        Ok(())
    }

    fn grab_button(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 24)?;
        let (win, mask, cursor) = (g32(rq, 4), g16(rq, 8) as u32, g32(rq, 16));
        let (button, mods) = (rq[20], g16(rq, 22));
        if cursor != 0 && !self.cursors.contains_key(&cursor) {
            return Err(err(BAD_CURSOR, cursor));
        }
        if mods != ANY_MODIFIER && mods & !0xff != 0 {
            return Err(err(BAD_VALUE, mods as u32));
        }
        let w = self.wins.get_mut(&win).ok_or(err(BAD_WINDOW, win))?;
        // another client's grab of a combination this one includes (and
        // hasn't let go of)
        let overlaps = |g: &ButtonGrab| {
            (g.button == 0 || button == 0 || g.button == button)
                && (g.mods == ANY_MODIFIER || mods == ANY_MODIFIER || g.mods == mods)
                && !g.except.iter().any(|&e| covers(e, button, mods))
        };
        if w.button_grabs.iter().any(|g| g.client != cid && overlaps(g)) {
            return Err(err(BAD_ACCESS, win));
        }
        // the newest first, as Xorg keeps them
        w.button_grabs.retain(|g| !(g.client == cid && g.button == button && g.mods == mods));
        let sync = rq[10] == 0;
        w.button_grabs.insert(0, ButtonGrab { client: cid, button, mods, except: Vec::new(), owner_events: rq[1] != 0, sync, mask, cursor });
        Ok(())
    }

    fn grab_key(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 16)?;
        let (win, mods, key) = (g32(rq, 4), g16(rq, 8), rq[10]);
        if key != 0 && key < 8 {
            return Err(err(BAD_VALUE, key as u32));
        }
        if mods != ANY_MODIFIER && mods & !0xff != 0 {
            return Err(err(BAD_VALUE, mods as u32));
        }
        let w = self.wins.get_mut(&win).ok_or(err(BAD_WINDOW, win))?;
        let overlaps = |g: &KeyGrab| {
            (g.key == 0 || key == 0 || g.key == key)
                && (g.mods == ANY_MODIFIER || mods == ANY_MODIFIER || g.mods == mods)
                && !g.except.iter().any(|&e| covers(e, key, mods))
        };
        if w.key_grabs.iter().any(|g| g.client != cid && overlaps(g)) {
            return Err(err(BAD_ACCESS, win));
        }
        // the newest first, as Xorg keeps them
        w.key_grabs.retain(|g| !(g.client == cid && g.key == key && g.mods == mods));
        let sync = rq[12] == 0;
        w.key_grabs.insert(0, KeyGrab { client: cid, key, mods, except: Vec::new(), owner_events: rq[1] != 0, sync });
        Ok(())
    }

    /// The GrabKey a press of key starts: the one on the window nearest the
    /// root, from there to the focus window (and on to the window under the
    /// pointer, if that is inside the focus), below `under` if given:
    /// (client, window, owner events), and whether its keyboard mode is
    /// synchronous.
    fn passive_key_grab(&self, key: u8, under: Option<u32>) -> Option<((u32, u32, bool), bool)> {
        let f = self.focus_window();
        if f == 0 {
            return None;
        }
        let mods = self.input.mods & 0xff;
        let end = if self.is_inferior_or_self(self.input.ptr_win, f) { self.input.ptr_win } else { f };
        let mut path = self.ancestors(end);
        path.reverse();
        if let Some(i) = under.and_then(|u| path.iter().position(|&w| w == u)) {
            path.drain(..=i);
        }
        path.into_iter().find_map(|w| {
            let g = self.wins[&w].key_grabs.iter().find(|g| g.matches(key, mods))?;
            Some(((g.client, w, g.owner_events), g.sync))
        })
    }

    /// AllowEvents(ReplayKeyboard): the press a synchronous GrabKey took
    /// goes on as if that grab (and any above it) weren't there; then what
    /// was held back.
    fn replay_keyboard(&mut self) {
        let Some((key, win)) = self.input.key_replay.take() else { return self.thaw_keys() };
        if !self.input.kgrab.is_some_and(|k| k.1 == win) {
            return self.thaw_keys();
        }
        self.input.kgrab = None;
        self.input.kgrab_key = 0;
        // (the replayed press may freeze the keyboard again, for another grab)
        let held = self.input.kfrozen.take();
        self.key_event(key, true, Some(win));
        self.release_held_keys(held);
        self.flush();
    }

    /// Let the keyboard go, and handle what was held back (until a grab
    /// freezes it again), each with the modifiers it came with.
    pub fn thaw_keys(&mut self) {
        self.input.key_replay = None;
        let held = self.input.kfrozen.take();
        self.release_held_keys(held);
    }

    fn release_held_keys(&mut self, held: Option<Vec<HeldKey>>) {
        let (mods, repeating) = (self.input.mods, self.input.repeating);
        for k in held.unwrap_or_default() {
            self.input.mods = k.mods;
            self.input.repeating = k.repeat;
            self.input_key(k.key, k.press);
        }
        (self.input.mods, self.input.repeating) = (mods, repeating);
    }

    /// The GrabButton a press of button starts: the one on the window
    /// nearest the root, from there to the window under the pointer
    /// (below `under`, if given), and whether its pointer mode is
    /// synchronous.
    fn passive_grab(&self, button: u8, under: Option<u32>) -> Option<(Grab, bool)> {
        let mods = self.input.mods & 0xff;
        let mut path = self.ancestors(self.input.ptr_win);
        path.reverse();
        if let Some(i) = under.and_then(|u| path.iter().position(|&w| w == u)) {
            path.drain(..=i);
        }
        path.into_iter().find_map(|w| {
            let g = self.wins[&w].button_grabs.iter().find(|g| g.matches(button, mods))?;
            Some((Grab { client: g.client, win: w, owner_events: g.owner_events, mask: g.mask, cursor: g.cursor, implicit: true }, g.sync))
        })
    }

    /// A press: to the grab it starts (a GrabButton's, below `under` if
    /// given, else the implicit one), and to whoever that says.
    fn press(&mut self, button: u8, state: u16, under: Option<u32>) {
        self.input.replay = None;
        if self.input.grab.is_none() {
            if let Some((g, sync)) = self.passive_grab(button, under) {
                if sync {
                    self.input.replay = Some((button, g.win));
                    self.input.frozen = Some(Vec::new());
                }
                self.input.grab = Some(g);
                self.update_cursor();
            }
        }
        let delivered = self.pointer_event(BUTTON_PRESS, button, BUTTON_PRESS_MASK, state);
        if self.input.grab.is_none() {
            if let Some((w, c)) = delivered {
                let m = self.wins.get(&w).map_or(0, |x| x.mask_of(c));
                self.input.grab = Some(Grab {
                    client: c,
                    win: w,
                    owner_events: m & OWNER_GRAB_BUTTON_MASK != 0,
                    mask: m,
                    cursor: 0,
                    implicit: true,
                });
            }
        }
    }

    /// AllowEvents(ReplayPointer): the press a synchronous GrabButton took
    /// goes on as if that grab (and any above it) weren't there; then
    /// what was held back.
    fn replay_pointer(&mut self) {
        let Some((button, win)) = self.input.replay.take() else { return self.thaw() };
        if !self.input.grab.as_ref().is_some_and(|g| g.win == win) {
            return self.thaw();
        }
        self.input.grab = None;
        let bit = if (1..=5).contains(&button) { 0x80u16 << button } else { 0 };
        let state = self.input.mods | (self.input.buttons & !bit);
        let held = std::mem::take(&mut self.input.frozen);
        self.press(button, state, Some(win));
        self.update_cursor();
        self.release_held(held);
        self.flush();
    }

    /// Let the pointer go, and handle what was held back (until a grab
    /// freezes it again).
    pub fn thaw(&mut self) {
        self.input.replay = None;
        let held = self.input.frozen.take();
        self.release_held(held);
    }

    fn release_held(&mut self, held: Option<Vec<Held>>) {
        for h in held.unwrap_or_default() {
            match h {
                Held::Motion(top, x, y) => self.input_motion(top, x, y),
                Held::Button(top, b, press) => self.input_button(top, b, press),
            }
        }
    }

    // ---- focus ----

    /// Where keys go: the focus a client set, if it is in the top level the
    /// window system has focused; else that top level.
    pub fn focus_window(&self) -> u32 {
        let kt = self.input.key_top;
        let f = self.input.focus;
        if f > 1 && self.wins.contains_key(&f) && (kt == 0 || self.toplevel_of(f) == kt || f == ROOT) {
            return f;
        }
        if kt != 0 {
            kt
        } else if f == 0 {
            0
        } else {
            ROOT
        }
    }

    fn focus_event(&mut self, code: u8, win: u32, detail: u8) {
        if win <= 1 || !self.wins.contains_key(&win) {
            return;
        }
        let mut e = event(code);
        e[1] = detail;
        s32(&mut e, 4, win);
        self.deliver(win, FOCUS_CHANGE_MASK, &e);
    }

    fn set_focus(&mut self, f: u32, revert: u8) {
        let old = self.focus_window();
        self.input.focus = f;
        self.input.revert = revert;
        let new = self.focus_window();
        if old != new {
            self.focus_event(FOCUS_OUT, old, 3);
            self.focus_event(FOCUS_IN, new, 3);
        }
        if f > 1 {
            let top = self.toplevel_of(f);
            if top != 0 && top != self.input.key_top {
                self.fe.push(FeCmd::Focus(top));
            }
        }
    }

    // ---- input from the window system ----

    pub fn input_focus(&mut self, top: u32, focused: bool) {
        let old = self.focus_window();
        if focused {
            self.input.key_top = top;
        } else if self.input.key_top == top {
            self.input.key_top = 0;
            // keys still down won't come up here: forget them, and a grab
            // one of them started
            self.input.keys = [0; 32];
            if self.input.kgrab_key != 0 {
                self.input.kgrab = None;
                self.input.kgrab_key = 0;
                self.thaw_keys();
            }
        }
        let new = self.focus_window();
        if old != new {
            self.focus_event(FOCUS_OUT, old, 3);
            if old != self.toplevel_of(old) {
                self.focus_event(FOCUS_OUT, self.toplevel_of(old), 4);
            }
            if new != self.toplevel_of(new) {
                self.focus_event(FOCUS_IN, self.toplevel_of(new), 4);
            }
            self.focus_event(FOCUS_IN, new, 3);
        }
        if focused {
            self.take_focus_message(top);
        }
        self.flush();
    }

    fn wm_protocols_has(&mut self, top: u32, proto: &str) -> Option<(u32, u32)> {
        let wp = *self.atom_ids.get("WM_PROTOCOLS")?;
        let a = *self.atom_ids.get(proto)?;
        let p = self.prop(top, wp)?;
        let has = p.data.chunks(4).any(|c| c.len() == 4 && g32(c, 0) == a);
        if has {
            Some((wp, a))
        } else {
            None
        }
    }

    fn client_message(&mut self, top: u32, ty: u32, a: u32) {
        let mut e = event(CLIENT_MESSAGE);
        e[1] = 32;
        s32(&mut e, 4, top);
        s32(&mut e, 8, ty);
        s32(&mut e, 12, a);
        s32(&mut e, 16, self.time());
        let owner = self.wins[&top].owner;
        self.send_event(owner, &e);
    }

    fn take_focus_message(&mut self, top: u32) {
        if let Some((wp, a)) = self.wm_protocols_has(top, "WM_TAKE_FOCUS") {
            self.client_message(top, wp, a);
        }
    }

    /// The close button.
    pub fn input_close(&mut self, top: u32) {
        if !self.wins.contains_key(&top) {
            return;
        }
        if let Some((wp, a)) = self.wm_protocols_has(top, "WM_DELETE_WINDOW") {
            self.client_message(top, wp, a);
        } else {
            let owner = self.wins[&top].owner;
            self.close_client(owner);
        }
        self.flush();
    }

    pub fn input_resize(&mut self, top: u32, w: i32, h: i32) {
        let Some(wn) = self.wins.get(&top) else { return };
        if wn.w == w && wn.h == h {
            return;
        }
        self.resize_window(top, w.max(1), h.max(1));
        self.configure_notify(top, false);
        self.expose(top);
        self.damage(top);
        self.flush();
    }

    pub fn input_move(&mut self, top: u32, x: i32, y: i32) {
        let Some(w) = self.wins.get_mut(&top) else { return };
        if w.x == x && w.y == y {
            return;
        }
        w.x = x;
        w.y = y;
        self.configure_notify(top, true);
        self.flush();
    }

    /// Put a top level above the others (a tab brought to the front).
    pub fn input_raise(&mut self, top: u32) {
        let Some(root) = self.wins.get_mut(&ROOT) else { return };
        if root.children.last() == Some(&top) || !root.children.contains(&top) {
            return;
        }
        root.children.retain(|&c| c != top);
        root.children.push(top);
        self.repoint();
        self.flush();
    }

    /// The window a top level is a dialog of (WM_TRANSIENT_FOR).
    pub fn transient_for(&self, top: u32) -> Option<u32> {
        let p = self.prop(top, ATOM_WM_TRANSIENT_FOR)?;
        let w = g32(&p.data, 0);
        if w != 0 && w != ROOT && self.wins.contains_key(&w) {
            Some(self.toplevel_of(w))
        } else {
            None
        }
    }

    /// WM_NORMAL_HINTS: (min, max, base, increment) sizes, each if given,
    /// and whether the program chose its own position.
    pub fn size_hints(&self, top: u32) -> SizeHints {
        let mut h = SizeHints::default();
        let Some(p) = self.prop(top, ATOM_WM_NORMAL_HINTS) else { return h };
        let v: Vec<i32> = (0..18).map(|i| g32(&p.data, i * 4) as i32).collect();
        let flags = v[0];
        h.placed = flags & 5 != 0; // USPosition | PPosition
        if flags & 16 != 0 {
            h.min = Some((v[5].max(1), v[6].max(1)));
        }
        if flags & 32 != 0 && v[7] > 0 && v[8] > 0 {
            h.max = Some((v[7], v[8]));
        }
        if flags & 64 != 0 && v[9] > 1 && v[10] > 1 {
            h.inc = Some((v[9], v[10]));
        }
        if flags & 256 != 0 {
            h.base = Some((v[15].max(0), v[16].max(0)));
        }
        h
    }

    pub fn input_mods(&mut self, mods: u16) {
        let old = self.input.mods;
        self.input.mods = mods;
        if old != mods {
            self.xkb_mods_changed(old);
        }
    }

    /// The deepest window at (x, y) inside win.
    fn window_at(&self, win: u32, x: i32, y: i32) -> u32 {
        let w = &self.wins[&win];
        for &c in w.children.iter().rev() {
            let k = &self.wins[&c];
            if k.mapped && x >= k.x && y >= k.y && x < k.x + k.w + 2 * k.bw && y < k.y + k.h + 2 * k.bw {
                return self.window_at(c, x - k.x - k.bw, y - k.y - k.bw);
            }
        }
        win
    }

    /// The pointer moved over top (or left every window, top 0).
    pub fn input_motion(&mut self, top: u32, x: f64, y: f64) {
        if let Some(q) = self.input.frozen.as_mut() {
            q.push(Held::Motion(top, x, y));
            return;
        }
        if top != 0 {
            if let Some(w) = self.wins.get(&top) {
                self.input.ptr = (w.x as f64 + x, w.y as f64 + y);
            }
        }
        self.input.ptr_top = top;
        self.repoint();
        let mut mask = POINTER_MOTION_MASK;
        if self.input.buttons != 0 {
            mask |= BUTTON_MOTION_MASK | ((self.input.buttons as u32 >> 8) & 0x1f) << 8;
        }
        self.pointer_event(MOTION_NOTIFY, 0, mask, self.input.mods | self.input.buttons);
        self.flush();
    }

    pub fn input_leave(&mut self, top: u32) {
        if self.input.ptr_top == top && self.input.buttons == 0 {
            self.input.ptr_top = 0;
            self.repoint();
            self.flush();
        }
    }

    pub fn input_button(&mut self, top: u32, button: u8, press: bool) {
        if let Some(q) = self.input.frozen.as_mut() {
            q.push(Held::Button(top, button, press));
            return;
        }
        if top != 0 && self.input.ptr_top != top && self.input.buttons == 0 {
            self.input.ptr_top = top;
            self.repoint();
        }
        let bit = if (1..=5).contains(&button) { 0x80u16 << button } else { 0 };
        let state = self.input.mods | self.input.buttons;
        if press {
            self.press(button, state, None);
            self.input.buttons |= bit;
        } else {
            self.pointer_event(BUTTON_RELEASE, button, BUTTON_RELEASE_MASK, state);
            self.input.buttons &= !bit;
            if self.input.buttons == 0 && self.input.grab.as_ref().is_some_and(|g| g.implicit) {
                self.input.grab = None;
                self.repoint();
            }
        }
        self.flush();
    }

    /// A held key repeating: a release, then a press (the release isn't
    /// sent to clients that asked XKB for detectable auto-repeat).
    pub fn input_key_repeat(&mut self, keycode: u8) {
        self.input.repeating = true;
        self.input_key(keycode, false);
        self.input.repeating = false;
        self.input_key(keycode, true);
    }

    pub fn input_key(&mut self, keycode: u8, press: bool) {
        if let Some(q) = self.input.kfrozen.as_mut() {
            q.push(HeldKey { key: keycode, press, mods: self.input.mods, repeat: self.input.repeating });
            return;
        }
        let (byte, bit) = (keycode as usize / 8, 1u8 << (keycode % 8));
        if press {
            self.input.keys[byte] |= bit;
        } else {
            self.input.keys[byte] &= !bit;
        }
        self.key_event(keycode, press, None);
    }

    /// A key going down or up: to the grab it starts (a GrabKey's, below
    /// `under` if given), or the one there is, or the focus.
    fn key_event(&mut self, keycode: u8, press: bool, under: Option<u32>) {
        let state = self.input.mods | self.input.buttons;
        let code = if press { KEY_PRESS } else { KEY_RELEASE };
        let mask = if press { KEY_PRESS_MASK } else { KEY_RELEASE_MASK };
        if press && self.input.kgrab.is_none() {
            if let Some((g, sync)) = self.passive_key_grab(keycode, under) {
                self.input.kgrab = Some(g);
                self.input.kgrab_key = keycode;
                if sync {
                    self.input.key_replay = Some((keycode, g.1));
                    self.input.kfrozen = Some(Vec::new());
                }
            }
        }
        if let Some((c, w, owner)) = self.input.kgrab {
            if !(owner && self.propagate(self.input.ptr_win, mask, Some(c), 0, code, keycode, state).is_some()) {
                let ev = self.input_event(code, keycode, w, 0, state);
                self.send_event(c, &ev);
            }
            if !press && self.input.kgrab_key == keycode {
                self.input.kgrab = None;
                self.input.kgrab_key = 0;
            }
            self.flush();
            return;
        }
        let f = self.focus_window();
        if f == 0 {
            return;
        }
        let src = if self.is_inferior_or_self(self.input.ptr_win, f) { self.input.ptr_win } else { f };
        let stop = if f == ROOT { 0 } else { self.wins.get(&f).map_or(0, |w| w.parent) };
        self.propagate(src, mask, None, stop, code, keycode, state);
        self.flush();
    }

    /// Work out which window the pointer is in, and send crossing events and
    /// a new cursor if that changed.
    pub fn repoint(&mut self) {
        // while a button is down, a menu (an override-redirect top level)
        // under the pointer has it, though the pointer hasn't moved since
        // it popped up
        if self.input.buttons != 0 {
            let (px, py) = self.input.ptr;
            let menu = self.wins[&ROOT].children.iter().rev().copied().find(|t| {
                let w = &self.wins[t];
                let (x0, y0) = (w.x as f64, w.y as f64);
                w.mapped && w.override_redirect && px >= x0 && py >= y0 && px < x0 + (w.w + 2 * w.bw) as f64 && py < y0 + (w.h + 2 * w.bw) as f64
            });
            if let Some(m) = menu {
                self.input.ptr_top = m;
            }
        }
        let new = if self.input.ptr_top != 0 && self.viewable(self.input.ptr_top) {
            let t = &self.wins[&self.input.ptr_top];
            let (x, y) = (self.input.ptr.0 - t.x as f64, self.input.ptr.1 - t.y as f64);
            self.window_at(self.input.ptr_top, x.floor() as i32, y.floor() as i32)
        } else {
            ROOT
        };
        let old = self.input.ptr_win;
        if new != old {
            self.input.ptr_win = new;
            self.crossing(old, new);
        }
        self.update_cursor();
    }

    fn ancestors(&self, mut w: u32) -> Vec<u32> {
        let mut v = Vec::new();
        while let Some(x) = self.wins.get(&w) {
            v.push(w);
            if x.parent == 0 {
                break;
            }
            w = x.parent;
        }
        v
    }

    /// Leave and Enter events from window a to window b.
    fn crossing(&mut self, a: u32, b: u32) {
        let aa = self.ancestors(a); // a, ..., root
        let ba = self.ancestors(b);
        let common = *aa.iter().find(|w| ba.contains(w)).unwrap_or(&ROOT);
        const ANCESTOR: u8 = 0;
        const VIRTUAL: u8 = 1;
        const INFERIOR: u8 = 2;
        const NONLINEAR: u8 = 3;
        const NONLINEAR_VIRTUAL: u8 = 4;
        let state = self.input.mods | self.input.buttons;
        if common == a {
            // into an inferior: a sees Inferior, those between Virtual, b Ancestor
            self.cross_event(LEAVE_NOTIFY, a, INFERIOR, b, state);
            let between: Vec<u32> = ba.iter().copied().take_while(|w| *w != a).skip(1).collect();
            for w in between.into_iter().rev() {
                self.cross_event(ENTER_NOTIFY, w, VIRTUAL, b, state);
            }
            self.cross_event(ENTER_NOTIFY, b, ANCESTOR, b, state);
        } else if common == b {
            self.cross_event(LEAVE_NOTIFY, a, ANCESTOR, a, state);
            let between: Vec<u32> = aa.iter().copied().take_while(|w| *w != b).skip(1).collect();
            for w in between {
                self.cross_event(LEAVE_NOTIFY, w, VIRTUAL, a, state);
            }
            self.cross_event(ENTER_NOTIFY, b, INFERIOR, a, state);
        } else {
            self.cross_event(LEAVE_NOTIFY, a, NONLINEAR, a, state);
            let up: Vec<u32> = aa.iter().copied().take_while(|w| *w != common).skip(1).collect();
            for w in up {
                self.cross_event(LEAVE_NOTIFY, w, NONLINEAR_VIRTUAL, a, state);
            }
            let down: Vec<u32> = ba.iter().copied().take_while(|w| *w != common).skip(1).collect();
            for w in down.into_iter().rev() {
                self.cross_event(ENTER_NOTIFY, w, NONLINEAR_VIRTUAL, b, state);
            }
            self.cross_event(ENTER_NOTIFY, b, NONLINEAR, b, state);
        }
    }

    fn cross_event(&mut self, code: u8, win: u32, detail: u8, toward: u32, state: u16) {
        let mask = if code == ENTER_NOTIFY { ENTER_WINDOW_MASK } else { LEAVE_WINDOW_MASK };
        if !self.wins.get(&win).is_some_and(|w| w.all_masks() & mask != 0) {
            return;
        }
        let child = if toward != win && self.is_inferior_or_self(toward, win) { self.child_toward(win, toward) } else { 0 };
        let mut e = self.input_event(code, detail, win, child, state);
        let focus = self.focus_window();
        e[30] = 0; // mode Normal
        e[31] = 0x02 | if self.is_inferior_or_self(focus, win) && focus != 0 { 1 } else { 0 };
        if let Some(g) = &self.input.grab {
            // during a grab, crossing events go only to the grabbing client
            let c = g.client;
            if self.wins[&win].mask_of(c) & mask != 0 {
                self.send_event(c, &e);
            }
            return;
        }
        self.deliver(win, mask, &e);
    }

    /// A key, button, motion or crossing event for window win.
    fn input_event(&self, code: u8, detail: u8, win: u32, child: u32, state: u16) -> [u8; 32] {
        let (rx, ry) = (self.input.ptr.0.floor() as i32, self.input.ptr.1.floor() as i32);
        let (ox, oy) = self.root_origin(win);
        let mut e = event(code);
        e[1] = detail;
        s32(&mut e, 4, self.time());
        s32(&mut e, 8, ROOT);
        s32(&mut e, 12, win);
        s32(&mut e, 16, child);
        s16(&mut e, 20, rx as u16);
        s16(&mut e, 22, ry as u16);
        s16(&mut e, 24, (rx - ox) as u16);
        s16(&mut e, 26, (ry - oy) as u16);
        s16(&mut e, 28, state);
        e[30] = 1;
        e
    }

    /// Deliver an input event from src upward to the first window where
    /// someone selected it (only client `only`, if given), not past `stop`.
    /// Returns the window and the first client it went to.
    #[allow(clippy::too_many_arguments)]
    fn propagate(&mut self, src: u32, mask: u32, only: Option<u32>, stop: u32, code: u8, detail: u8, state: u16) -> Option<(u32, u32)> {
        let mut w = src;
        let mut child = 0;
        loop {
            let win = self.wins.get(&w)?;
            let to: Vec<u32> = win
                .sel
                .iter()
                .filter(|s| s.1 & mask != 0 && only.is_none_or(|o| o == s.0))
                .map(|s| s.0)
                .collect();
            if !to.is_empty() {
                let e = self.input_event(code, detail, w, child, state);
                for c in &to {
                    self.send_event(*c, &e);
                }
                return Some((w, to[0]));
            }
            if win.dnp & mask != 0 || win.parent == 0 || win.parent == stop {
                return None;
            }
            child = w;
            w = win.parent;
        }
    }

    fn pointer_event(&mut self, code: u8, detail: u8, mask: u32, state: u16) -> Option<(u32, u32)> {
        let src = self.input.ptr_win;
        if let Some(g) = self.input.grab.clone() {
            if g.owner_events {
                if let Some(d) = self.propagate(src, mask, Some(g.client), 0, code, detail, state) {
                    return Some(d);
                }
            }
            if g.mask & mask != 0 {
                let child = self.child_toward(g.win, src);
                let e = self.input_event(code, detail, g.win, child, state);
                self.send_event(g.client, &e);
                return Some((g.win, g.client));
            }
            return None;
        }
        self.propagate(src, mask, None, 0, code, detail, state)
    }

    // ---- cursors ----

    fn create_cursor(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 32)?;
        let (id, src, mask) = (g32(rq, 4), g32(rq, 8), g32(rq, 12));
        self.new_id(cid, id)?;
        let sp = self.pixmaps.get(&src).ok_or(err(BAD_PIXMAP, src))?.clone();
        let mp = if mask != 0 { Some(self.pixmaps.get(&mask).ok_or(err(BAD_PIXMAP, mask))?.clone()) } else { None };
        let fore = [g16(rq, 16), g16(rq, 18), g16(rq, 20)].map(|v| (v >> 8) as u8);
        let back = [g16(rq, 22), g16(rq, 24), g16(rq, 26)].map(|v| (v >> 8) as u8);
        let s = self.scale;
        let (hx, hy) = (g16(rq, 28) as u32 * s as u32, g16(rq, 30) as u32 * s as u32);
        let sp = sp.borrow();
        let (w, h) = (sp.pw as u32, sp.ph as u32);
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                let on = sp.at(x, y) & 1 != 0;
                let vis = mp.as_ref().is_none_or(|m| m.borrow().at(x, y) & 1 != 0);
                let c = if on { fore } else { back };
                rgba.extend_from_slice(&[c[0], c[1], c[2], if vis { 255 } else { 0 }]);
            }
        }
        self.cursors.insert(id, Rc::new(Cursor::Image { w, h, hx, hy, rgba, scale: s }));
        Ok(())
    }

    fn create_glyph_cursor(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 32)?;
        let (id, font) = (g32(rq, 4), g32(rq, 8));
        self.new_id(cid, id)?;
        let f = self.fonts.get(&font).ok_or(err(BAD_FONT, font))?;
        let glyph = if f.is_cursor() { g16(rq, 16) } else { 68 };
        self.cursors.insert(id, Rc::new(Cursor::Shape(glyph)));
        Ok(())
    }

    /// The cursor for where the pointer is now, sent to the window system
    /// if it changed.
    pub fn update_cursor(&mut self) {
        let top = self.input.ptr_top;
        if top == 0 {
            return;
        }
        let mut c = self.input.grab.as_ref().map_or(0, |g| g.cursor);
        if c == 0 {
            let mut w = if self.input.grab.is_some() { self.input.grab.as_ref().unwrap().win } else { self.input.ptr_win };
            while let Some(win) = self.wins.get(&w) {
                if win.cursor != 0 {
                    c = win.cursor;
                    break;
                }
                if win.parent == 0 {
                    break;
                }
                w = win.parent;
            }
        }
        if self.input.cursor_shown != (top, c) {
            self.input.cursor_shown = (top, c);
            self.fe.push(FeCmd::Cursor(top));
        }
    }

    pub fn current_cursor(&self) -> Option<Rc<Cursor>> {
        self.cursors.get(&self.input.cursor_shown.1).cloned()
    }

    // ---- showing a top level ----

    /// The top level with its children laid over it, at device resolution.
    pub fn compose(&self, top: u32) -> Option<(i32, i32, Vec<u32>)> {
        let (pw, ph) = self.top_size(top)?;
        let mut out = vec![0; (pw * ph) as usize];
        self.compose_into(top, &mut out, pw, 0, 0, [0, 0, pw, ph]);
        Some((pw, ph, out))
    }

    /// A top level's size in device pixels.
    pub fn top_size(&self, top: u32) -> Option<(i32, i32)> {
        let p = self.wins.get(&top)?.pix.as_ref()?.borrow();
        Some((p.pw, p.ph))
    }

    /// Lay the top level and its children into out (ow pixels a row) with
    /// its top left at (ox, oy), inside clip (x0, y0, x1, y1 of out).
    pub fn compose_into(&self, top: u32, out: &mut [u32], ow: i32, ox: i32, oy: i32, clip: [i32; 4]) {
        let Some(w) = self.wins.get(&top) else { return };
        let Some(pix) = w.pix.as_ref() else { return };
        let p = pix.borrow();
        let c = isect([ox, oy, ox + p.pw, oy + p.ph], clip);
        if c[0] >= c[2] || c[1] >= c[3] {
            return;
        }
        let n = (c[2] - c[0]) as usize;
        for y in c[1]..c[3] {
            let s = ((y - oy) * p.pw + (c[0] - ox)) as usize;
            let d = (y * ow + c[0]) as usize;
            out[d..d + n].copy_from_slice(&p.d[s..s + n]);
        }
        drop(p);
        self.compose_children(top, out, ow, 0, ox, oy, c);
        // what the screen shows: palette entries become their colours
        let vis = crate::visual::get();
        if vis.indexed() {
            for y in c[1]..c[3] {
                let d = (y * ow + c[0]) as usize;
                for v in &mut out[d..d + n] {
                    *v = vis.rgb(*v);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn compose_children(&self, win: u32, out: &mut [u32], ow: i32, _oh: i32, ox: i32, oy: i32, clip: [i32; 4]) {
        let s = self.scale;
        for &c in &self.wins[&win].children {
            let k = &self.wins[&c];
            if !k.mapped || k.input_only || k.pix.is_none() {
                continue;
            }
            let (bx, by) = (ox + k.x * s, oy + k.y * s);
            let bw = k.bw * s;
            let outer = [bx, by, bx + k.w * s + 2 * bw, by + k.h * s + 2 * bw];
            let oc = isect(outer, clip);
            if oc[0] >= oc[2] || oc[1] >= oc[3] {
                continue;
            }
            let inner = [bx + bw, by + bw, bx + bw + k.w * s, by + bw + k.h * s];
            if bw > 0 {
                let bp = match &k.border {
                    Bg::Pixel(v) => Some(*v),
                    _ => None,
                };
                let bt = match &k.border {
                    Bg::Pixmap(p) => Some(p.borrow()),
                    _ => None,
                };
                for y in oc[1]..oc[3] {
                    for x in oc[0]..oc[2] {
                        if x >= inner[0] && x < inner[2] && y >= inner[1] && y < inner[3] {
                            continue;
                        }
                        let v = match (&bp, &bt) {
                            (Some(v), _) => *v,
                            (_, Some(t)) => t.d[((y - inner[1]).rem_euclid(t.ph) * t.pw + (x - inner[0]).rem_euclid(t.pw)) as usize],
                            _ => 0,
                        };
                        out[(y * ow + x) as usize] = pixel_value(v);
                    }
                }
            }
            let ic = isect(inner, clip);
            if ic[0] < ic[2] && ic[1] < ic[3] {
                let p = k.pix.as_ref().unwrap().borrow();
                for y in ic[1]..ic[3] {
                    let sy = y - inner[1];
                    if sy >= p.ph {
                        break;
                    }
                    let x0 = ic[0];
                    let x1 = ic[2].min(inner[0] + p.pw);
                    if x1 <= x0 {
                        continue;
                    }
                    let srow = (sy * p.pw + (x0 - inner[0])) as usize;
                    let drow = (y * ow + x0) as usize;
                    out[drow..drow + (x1 - x0) as usize].copy_from_slice(&p.d[srow..srow + (x1 - x0) as usize]);
                }
                drop(p);
                self.compose_children(c, out, ow, _oh, inner[0], inner[1], ic);
            }
        }
    }
}

fn isect(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
    [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]
}
