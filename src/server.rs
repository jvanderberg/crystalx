// SPDX-License-Identifier: MIT
//! The server's state, its clients, the set-up, request dispatch, atoms,
//! properties, selections and the requests too small for a module of their
//! own. Everything runs on one thread; the network threads hand it bytes.

use crate::draw::Gc;
use crate::font::{Catalog, Font};
use crate::proto::*;
use crate::raster::{Pix, PixRef};
use crate::render::{GlyphSet, Picture};
use crate::window::{Cursor, Input, Win};
use crate::xext::decompress;
use crate::xkb::{Bell, XkbClient};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

/// Transport sink for one X11 client connection.
pub trait ClientSink {
    fn send(&mut self, data: Vec<u8>) -> bool;
    fn shutdown(&mut self);
}

pub struct Client {
    pub id: u32,
    pub out: Vec<u8>,
    pub sink: Box<dyn ClientSink>,
    pub inbuf: Vec<u8>,
    pub seq: u16,
    pub setup: bool,
    pub bigreq: bool,
    /// it came over a network (TCP, or a browser's link to the machine it
    /// runs on), so COMPRESS-REQUESTS is worth its time
    pub remote: bool,
    /// the display number it connected to (each terminal tab has its own)
    pub display: u32,
    pub xkb: XkbClient,
}

#[derive(Clone)]
pub struct Prop {
    pub name: u32,
    pub ty: u32,
    pub format: u8,
    pub data: Vec<u8>,
}

#[derive(Clone, Copy)]
pub struct Sel {
    pub win: u32,
    pub client: u32,
    pub time: u32,
}

/// What the window system has to do, for the front end to carry out.
pub enum FeCmd {
    Show(u32),
    Hide(u32),
    Destroy(u32),
    Configure(u32),
    Title(u32),
    Hints(u32),
    Cursor(u32),
    Raise(u32),
    Focus(u32),
    Bell,
    Clipboard(String),
}

pub struct Server {
    pub scale: i32,
    pub screen_w: i32,
    pub screen_h: i32,
    pub mm_w: i32,
    pub mm_h: i32,
    #[cfg(not(target_arch = "wasm32"))]
    start: Instant,
    #[cfg(target_arch = "wasm32")]
    start_ms: f64,
    pub clients: HashMap<u32, Client>,
    /// connection serial numbers to client numbers
    pub conns: HashMap<u64, u32>,
    pub atoms: Vec<String>,
    pub atom_ids: HashMap<String, u32>,
    pub wins: HashMap<u32, Win>,
    pub pixmaps: HashMap<u32, PixRef>,
    pub gcs: HashMap<u32, Gc>,
    pub fonts: HashMap<u32, Rc<Font>>,
    pub cursors: HashMap<u32, Rc<Cursor>>,
    pub colormaps: HashSet<u32>,
    pub pictures: HashMap<u32, Picture>,
    pub glyphsets: HashMap<u32, Rc<RefCell<GlyphSet>>>,
    /// INDEXED-IMAGE's palettes: pixel values, by index
    pub palettes: HashMap<u32, Vec<u32>>,
    pub sels: HashMap<u32, Sel>,
    pub cat: Catalog,
    pub fe: Vec<FeCmd>,
    pub dirty: HashSet<u32>,
    pub input: Input,
    /// the window system's clipboard text, when it (not an X client) owns
    /// CLIPBOARD and PRIMARY
    pub os_clip: Option<String>,
    pub sync_primary: bool,
    pub dummy: PixRef,
    pub verbose: bool,
    pub trace: bool,
    /// the MIT-MAGIC-COOKIE-1 a client must give, if any
    pub cookie: Option<[u8; 16]>,
    /// where the root's (0, 0) is on the system's screen, in points, when
    /// the root isn't the screen (the tabbed window)
    pub screen_origin: Option<(f64, f64)>,
    major: u8,
    minor: u8,
}

pub fn need(rq: &[u8], n: usize) -> XRes {
    if rq.len() < n {
        Err(err(BAD_LENGTH, 0))
    } else {
        Ok(())
    }
}

/// The text of a request at offset o, n bytes (lossy Latin-1).
pub fn latin1(rq: &[u8], o: usize, n: usize) -> String {
    rq.get(o..o + n).unwrap_or(&[]).iter().map(|&c| c as char).collect()
}

impl Server {
    pub fn new(scale: i32, screen: (i32, i32), mm: (i32, i32)) -> Server {
        let mut s = Server {
            scale,
            screen_w: screen.0,
            screen_h: screen.1,
            mm_w: mm.0,
            mm_h: mm.1,
            #[cfg(not(target_arch = "wasm32"))]
            start: Instant::now(),
            #[cfg(target_arch = "wasm32")]
            start_ms: crate::web_host::now_ms(),
            clients: HashMap::new(),
            conns: HashMap::new(),
            atoms: Vec::new(),
            atom_ids: HashMap::new(),
            wins: HashMap::new(),
            pixmaps: HashMap::new(),
            gcs: HashMap::new(),
            fonts: HashMap::new(),
            cursors: HashMap::new(),
            colormaps: HashSet::new(),
            pictures: HashMap::new(),
            glyphsets: HashMap::new(),
            palettes: HashMap::new(),
            sels: HashMap::new(),
            cat: Catalog::new(),
            fe: Vec::new(),
            dirty: HashSet::new(),
            input: Input::default(),
            os_clip: None,
            sync_primary: true,
            dummy: Pix::new_ref(1, 1, crate::visual::get().depth, 1),
            verbose: false,
            trace: false,
            cookie: None,
            screen_origin: None,
            major: 0,
            minor: 0,
        };
        for a in PREDEFINED_ATOMS {
            s.intern(a, false);
        }
        s.colormaps.insert(COLORMAP);
        s.wins.insert(ROOT, Win::root(screen.0, screen.1));
        let mut sw = Win::new(SERVER_WIN, ROOT, 0, -1, -1, 1, 1, 0, 0, true);
        sw.owner = 0;
        s.wins.insert(SERVER_WIN, sw);
        s.wins.get_mut(&ROOT).unwrap().children.push(SERVER_WIN);
        s.open_default_font();
        s.xkb_init();
        s
    }

    /// The lowest client number not in use (1 to 255: an id's top bits).
    pub fn free_client_id(&self) -> Option<u32> {
        (1..256).find(|c| !self.clients.contains_key(c))
    }

    pub fn time(&self) -> u32 {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.start.elapsed().as_millis() as u32
        }
        #[cfg(target_arch = "wasm32")]
        {
            (crate::web_host::now_ms() - self.start_ms) as u32
        }
    }

    // ---- clients ----

    pub fn connect(&mut self, cid: u32, sink: Box<dyn ClientSink>, display: u32, remote: bool) {
        self.clients.insert(
            cid,
            Client {
                id: cid,
                out: Vec::new(),
                sink,
                inbuf: Vec::new(),
                seq: 0,
                setup: false,
                bigreq: false,
                remote,
                display,
                xkb: XkbClient::default(),
            },
        );
    }

    /// The display a top level's client connected to.
    pub fn display_of(&self, top: u32) -> Option<u32> {
        let owner = self.wins.get(&top)?.owner;
        self.clients.get(&owner).map(|c| c.display)
    }

    fn refuse(&mut self, cid: u32, why: &[u8]) {
        let mut r = vec![0u8, why.len() as u8, 11, 0, 0, 0, 0, 0];
        s16(&mut r, 6, (pad4(why.len()) / 4) as u16);
        r.extend_from_slice(why);
        pad(&mut r);
        if let Some(c) = self.clients.get_mut(&cid) {
            c.out.extend_from_slice(&r);
        }
        self.close_client(cid);
    }

    /// Bytes from a client: handle every whole request in them.
    pub fn data(&mut self, cid: u32, bytes: &[u8]) {
        let Some(c) = self.clients.get_mut(&cid) else { return };
        c.inbuf.extend_from_slice(bytes);
        let mut buf = std::mem::take(&mut c.inbuf);
        let mut pos = 0;
        if !c.setup {
            match self.setup(cid, &buf) {
                Some(n) => pos = n,
                None => {
                    if let Some(c) = self.clients.get_mut(&cid) {
                        c.inbuf = buf;
                    }
                    return;
                }
            }
        }
        let Some(n) = self.requests(cid, &buf[pos..], false) else { return };
        pos += n;
        if let Some(c) = self.clients.get_mut(&cid) {
            buf.drain(..pos);
            c.inbuf = buf;
        }
    }

    /// Handle the whole requests at the start of b: the bytes they took, or
    /// None if the client is gone. inner: b is what a COMPRESS-REQUESTS
    /// request held, which has to be whole requests, none compressed again.
    fn requests(&mut self, cid: u32, b: &[u8], inner: bool) -> Option<usize> {
        let mut pos = 0;
        loop {
            let c = self.clients.get(&cid)?;
            let b = &b[pos..];
            if b.len() < 4 {
                break;
            }
            let mut len = g16(b, 2) as usize * 4;
            let mut hdr = 4;
            if len == 0 {
                if !c.bigreq {
                    // a zero length without BIG-REQUESTS: a broken client
                    self.close_client(cid);
                    return None;
                }
                if b.len() < 8 {
                    break;
                }
                len = g32(b, 4) as usize * 4;
                hdr = 8;
                if len < 8 || len > MAX_BIGREQ_WORDS as usize * 4 {
                    self.close_client(cid);
                    return None;
                }
            }
            if b.len() < len {
                break;
            }
            // the request with a 4-byte header, as the protocol lays them out
            let mut rq: Vec<u8> = Vec::with_capacity(len - hdr + 4);
            rq.extend_from_slice(&b[0..4]);
            rq.extend_from_slice(&b[hdr..len]);
            pos += len;
            if rq[0] == EXT_COMPRESS && rq[1] == 1 && c.remote {
                // Compressed: the requests in it, each with its own
                // sequence number; it has none itself. Anything wrong with
                // it leaves the stream unreadable, so the client goes.
                let inside = if inner { None } else { decompress(&rq) };
                let Some(inside) = inside else {
                    if self.verbose {
                        eprintln!("crystalx: client {cid}: a COMPRESS-REQUESTS request that doesn't decompress");
                    }
                    self.close_client(cid);
                    return None;
                };
                let used = self.requests(cid, &inside, true)?;
                if used != inside.len() {
                    if self.verbose {
                        eprintln!("crystalx: client {cid}: a COMPRESS-REQUESTS request ends in the middle of one");
                    }
                    self.close_client(cid);
                    return None;
                }
                continue;
            }
            let c = self.clients.get_mut(&cid).unwrap();
            c.seq = c.seq.wrapping_add(1);
            self.request(cid, &rq);
        }
        Some(pos)
    }

    /// The connection set-up: the bytes it took, or None if it isn't all
    /// here yet (or was refused).
    fn setup(&mut self, cid: u32, b: &[u8]) -> Option<usize> {
        if b.len() < 12 {
            return None;
        }
        let total = 12 + pad4(g16(b, 6) as usize) + pad4(g16(b, 8) as usize);
        if b[0] != b'l' {
            self.refuse(cid, b"crystalX serves little-endian clients only");
            return None;
        }
        if b.len() < total {
            return None;
        }
        if let Some(cookie) = self.cookie {
            let (nl, dl) = (g16(b, 6) as usize, g16(b, 8) as usize);
            let name = &b[12..12 + nl];
            let data = &b[12 + pad4(nl)..12 + pad4(nl) + dl];
            if name != b"MIT-MAGIC-COOKIE-1" || data != cookie {
                if self.verbose {
                    eprintln!("crystalx: client {cid} refused: no or wrong MIT-MAGIC-COOKIE-1");
                }
                self.refuse(cid, if nl == 0 { b"No protocol specified" } else { b"Invalid MIT-MAGIC-COOKIE-1 key" });
                return None;
            }
        }
        let r = self.setup_reply(cid);
        let c = self.clients.get_mut(&cid)?;
        c.setup = true;
        c.out.extend_from_slice(&r);
        Some(total)
    }

    fn setup_reply(&self, cid: u32) -> Vec<u8> {
        let vendor = b"crystalX";
        let mut v = Vec::new();
        p32(&mut v, 1); // release
        p32(&mut v, cid << CLIENT_SHIFT);
        p32(&mut v, ID_MASK);
        p32(&mut v, 0); // motion buffer
        p16(&mut v, vendor.len() as u16);
        p16(&mut v, MAX_REQ_WORDS as u16);
        p8(&mut v, 1); // screens
        // every depth RENDER requires (libXrender turns RENDER off if one
        // is missing), and the screen's; only the screen's has a visual, the
        // rest are for pixmaps. Depths 2 and 4 take 8 bits a pixel.
        let vis = crate::visual::get();
        let mut depths = vec![vis.depth];
        depths.extend([1u8, 4, 8, 15, 16, 24, 32].into_iter().filter(|&d| d != vis.depth));
        let bpp = |d: u8| match d {
            1 => 1,
            2..=8 => 8,
            9..=16 => 16,
            _ => 32,
        };
        let mut fdepths = depths.clone();
        fdepths.sort();
        let formats: Vec<(u8, u8)> = fdepths.iter().map(|&d| (d, bpp(d))).collect();
        p8(&mut v, formats.len() as u8);
        p8(&mut v, 0); // image byte order: LSBFirst
        p8(&mut v, 0); // bitmap bit order: LSBFirst
        p8(&mut v, 32);
        p8(&mut v, 32);
        p8(&mut v, 8); // min keycode
        p8(&mut v, 255);
        p32(&mut v, 0);
        v.extend_from_slice(vendor);
        pad(&mut v);
        for (d, bpp) in formats {
            p8(&mut v, d);
            p8(&mut v, bpp);
            p8(&mut v, 32);
            v.extend_from_slice(&[0; 5]);
        }
        // the screen
        p32(&mut v, ROOT);
        p32(&mut v, COLORMAP);
        p32(&mut v, vis.white());
        p32(&mut v, vis.black());
        p32(&mut v, self.wins[&ROOT].all_masks());
        p16(&mut v, self.screen_w as u16);
        p16(&mut v, self.screen_h as u16);
        p16(&mut v, self.mm_w as u16);
        p16(&mut v, self.mm_h as u16);
        p16(&mut v, 1);
        p16(&mut v, 1);
        p32(&mut v, VISUAL);
        p8(&mut v, 2); // backing stores: Always (every window is backed)
        p8(&mut v, 0);
        p8(&mut v, vis.depth);
        p8(&mut v, depths.len() as u8);
        for &d in &depths {
            let has = d == vis.depth;
            p8(&mut v, d);
            p8(&mut v, 0);
            p16(&mut v, has as u16);
            p32(&mut v, 0);
            if has {
                p32(&mut v, VISUAL);
                p8(&mut v, vis.class);
                p8(&mut v, 8); // bits per RGB value
                if vis.indexed() {
                    p16(&mut v, vis.palette.len() as u16);
                    v.extend_from_slice(&[0; 12]); // no masks
                } else {
                    p16(&mut v, 256);
                    p32(&mut v, 0xff0000);
                    p32(&mut v, 0xff00);
                    p32(&mut v, 0xff);
                }
                p32(&mut v, 0);
            }
        }
        let mut r = vec![1u8, 0];
        p16(&mut r, 11);
        p16(&mut r, 0);
        p16(&mut r, (v.len() / 4) as u16);
        r.extend_from_slice(&v);
        r
    }

    /// Send what is waiting for every client.
    pub fn flush(&mut self) {
        let mut dead = Vec::new();
        for c in self.clients.values_mut() {
            if !c.out.is_empty() {
                let out = std::mem::take(&mut c.out);
                if !c.sink.send(out) {
                    dead.push(c.id);
                }
            }
        }
        for d in dead {
            self.close_client(d);
        }
    }

    pub fn close_client(&mut self, cid: u32) {
        let Some(mut c) = self.clients.remove(&cid) else { return };
        self.conns.retain(|_, x| *x != cid);
        if !c.out.is_empty() {
            let _ = c.sink.send(c.out);
        }
        c.sink.shutdown();
        if self.verbose {
            eprintln!("crystalx: client {} gone", cid);
        }
        let mine = |id: &u32| *id >> CLIENT_SHIFT == cid;
        // its grabs first, so destroying its windows hands nothing back to it
        for w in self.wins.values_mut() {
            w.button_grabs.retain(|g| g.client != cid);
            w.key_grabs.retain(|g| g.client != cid);
        }
        if self.input.grab.as_ref().is_some_and(|g| g.client == cid) {
            self.input.grab = None;
        }
        if self.input.kgrab.is_some_and(|k| k.0 == cid) {
            self.input.kgrab = None;
            self.input.kgrab_key = 0;
        }
        // its top-level windows first: destroying them takes their children
        let mut tops: Vec<u32> = self.wins.keys().copied().filter(|id| mine(id)).collect();
        tops.sort();
        for w in tops {
            if self.wins.contains_key(&w) {
                self.destroy_window(w);
            }
        }
        for w in self.wins.values_mut() {
            w.sel.retain(|(c, _)| *c != cid);
        }
        self.pixmaps.retain(|id, _| !mine(id));
        self.gcs.retain(|id, _| !mine(id));
        self.fonts.retain(|id, _| !mine(id));
        self.cursors.retain(|id, _| !mine(id));
        self.colormaps.retain(|id| !mine(id));
        self.pictures.retain(|id, _| !mine(id));
        self.glyphsets.retain(|id, _| !mine(id));
        self.palettes.retain(|id, _| !mine(id));
        self.sels.retain(|_, s| s.client != cid);
        if self.input.frozen.is_some() && self.input.grab.is_none() {
            self.thaw();
        }
        if self.input.kfrozen.is_some() && self.input.kgrab.is_none() {
            self.thaw_keys();
        }
        self.repoint();
    }

    // ---- replies, events, errors ----

    pub fn reply(&mut self, cid: u32, mut r: Vec<u8>) {
        if r.len() < 32 {
            r.resize(32, 0);
        }
        pad(&mut r);
        let Some(c) = self.clients.get_mut(&cid) else { return };
        r[0] = 1;
        s16(&mut r, 2, c.seq);
        let n = ((r.len() - 32) / 4) as u32;
        s32(&mut r, 4, n);
        c.out.extend_from_slice(&r);
    }

    pub fn send_event(&mut self, cid: u32, ev: &[u8; 32]) {
        let Some(c) = self.clients.get_mut(&cid) else { return };
        if ev[0] == KEY_RELEASE && self.input.repeating && c.xkb.flags & crate::xkb::DETECTABLE_AUTO_REPEAT != 0 {
            return;
        }
        let mut e = *ev;
        if e[0] & 0x7f != 11 {
            s16(&mut e, 2, c.seq);
        }
        c.out.extend_from_slice(&e);
    }

    fn send_error(&mut self, cid: u32, e: XErr) {
        let Some(c) = self.clients.get_mut(&cid) else { return };
        let mut v = [0u8; 32];
        v[1] = e.code;
        s16(&mut v, 2, c.seq);
        s32(&mut v, 4, e.val);
        s16(&mut v, 8, self.minor as u16);
        v[10] = self.major;
        c.out.extend_from_slice(&v);
    }

    /// Check that id is a new one in client cid's range.
    pub fn new_id(&self, cid: u32, id: u32) -> XRes {
        if id >> CLIENT_SHIFT != cid || self.id_used(id) {
            Err(err(BAD_ID_CHOICE, id))
        } else {
            Ok(())
        }
    }

    fn id_used(&self, id: u32) -> bool {
        self.wins.contains_key(&id)
            || self.pixmaps.contains_key(&id)
            || self.gcs.contains_key(&id)
            || self.fonts.contains_key(&id)
            || self.cursors.contains_key(&id)
            || self.colormaps.contains(&id)
            || self.pictures.contains_key(&id)
            || self.glyphsets.contains_key(&id)
            || self.palettes.contains_key(&id)
    }

    // ---- dispatch ----

    fn request(&mut self, cid: u32, rq: &[u8]) {
        self.major = rq[0];
        self.minor = if rq[0] >= 128 { rq[1] } else { 0 };
        if self.trace {
            let n = rq.len().min(48);
            let hex: Vec<String> = rq[4..n].chunks(4).map(|c| c.iter().rev().map(|b| format!("{b:02x}")).collect()).collect();
            eprintln!("{cid} #{} {}.{} len {} {}", self.clients.get(&cid).map_or(0, |c| c.seq), rq[0], rq[1], rq.len(), hex.join(" "));
        }
        let r = match rq[0] {
            1..=15 | 26..=35 | 38..=44 | 93..=97 => self.window_request(cid, rq),
            16 => self.intern_atom(cid, rq),
            17 => self.get_atom_name(cid, rq),
            18 => self.change_property(cid, rq),
            19 => self.delete_property(cid, rq),
            20 => self.get_property(cid, rq),
            21 => self.list_properties(cid, rq),
            22 => self.set_selection_owner(cid, rq),
            23 => self.get_selection_owner(cid, rq),
            24 => self.convert_selection(cid, rq),
            25 => self.send_event_request(cid, rq),
            36 | 37 => Ok(()), // GrabServer: there is only ever one thread anyway
            45..=52 => self.font_request(cid, rq),
            53..=73 => self.draw_request(cid, rq),
            74..=77 => self.text_request(cid, rq),
            78..=92 => self.color_request(cid, rq),
            98 => self.query_extension(cid, rq),
            99 => self.list_extensions(cid),
            100..=126 => self.misc_request(cid, rq),
            127 => Ok(()),
            EXT_BIGREQ => {
                if let Some(c) = self.clients.get_mut(&cid) {
                    c.bigreq = true;
                }
                let mut r = vec![0u8; 32];
                s32(&mut r, 8, MAX_BIGREQ_WORDS);
                self.reply(cid, r);
                Ok(())
            }
            EXT_RENDER => self.render_request(cid, rq),
            EXT_HIDPI => self.hidpi_request(cid, rq),
            EXT_XKB => self.xkb_request(cid, rq),
            EXT_COMPRESS if self.clients.get(&cid).is_some_and(|c| c.remote) => self.compress_request(cid, rq),
            EXT_INDEXED => self.indexed_request(cid, rq),
            _ => Err(err(BAD_REQUEST, 0)),
        };
        if let Err(e) = r {
            if self.verbose {
                eprintln!("crystalx: client {} request {}.{}: error {} ({:#x})", cid, rq[0], rq[1], e.code, e.val);
            }
            self.send_error(cid, e);
        }
    }

    // ---- extensions ----

    fn query_extension(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 8)?;
        let name = latin1(rq, 8, g16(rq, 4) as usize);
        let remote = self.clients.get(&cid).is_some_and(|c| c.remote);
        let mut r = vec![0u8; 32];
        let (present, major, ev, er) = match name.as_str() {
            "BIG-REQUESTS" => (1, EXT_BIGREQ, 0, 0),
            "RENDER" => (1, EXT_RENDER, 0, RENDER_FIRST_ERROR),
            "HIDPI" => (1, EXT_HIDPI, 0, 0),
            "XKEYBOARD" => (1, EXT_XKB, XKB_FIRST_EVENT, XKB_FIRST_ERROR),
            // only where the bytes cross a network: on this machine,
            // compressing them would only cost time
            "COMPRESS-REQUESTS" if remote => (1, EXT_COMPRESS, 0, 0),
            "INDEXED-IMAGE" => (1, EXT_INDEXED, 0, INDEXED_FIRST_ERROR),
            _ => (0, 0, 0, 0),
        };
        r[8] = present;
        r[9] = major;
        r[10] = ev;
        r[11] = er;
        self.reply(cid, r);
        Ok(())
    }

    fn list_extensions(&mut self, cid: u32) -> XRes {
        let mut names = vec!["BIG-REQUESTS", "RENDER", "HIDPI", "XKEYBOARD", "INDEXED-IMAGE"];
        if self.clients.get(&cid).is_some_and(|c| c.remote) {
            names.push("COMPRESS-REQUESTS");
        }
        let mut r = vec![0u8; 32];
        r[1] = names.len() as u8;
        for n in names {
            p8(&mut r, n.len() as u8);
            r.extend_from_slice(n.as_bytes());
        }
        self.reply(cid, r);
        Ok(())
    }

    // ---- atoms ----

    pub fn intern(&mut self, name: &str, only_if_exists: bool) -> u32 {
        if let Some(&a) = self.atom_ids.get(name) {
            return a;
        }
        if only_if_exists {
            return 0;
        }
        self.atoms.push(name.to_string());
        let a = self.atoms.len() as u32;
        self.atom_ids.insert(name.to_string(), a);
        a
    }

    pub fn atom_name(&self, a: u32) -> Option<&str> {
        if a == 0 {
            None
        } else {
            self.atoms.get(a as usize - 1).map(|s| s.as_str())
        }
    }

    fn intern_atom(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 8)?;
        let n = g16(rq, 4) as usize;
        need(rq, 8 + n)?;
        let name = latin1(rq, 8, n);
        let a = self.intern(&name, rq[1] != 0);
        let mut r = vec![0u8; 32];
        s32(&mut r, 8, a);
        self.reply(cid, r);
        Ok(())
    }

    fn get_atom_name(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 8)?;
        let a = g32(rq, 4);
        let name = self.atom_name(a).ok_or(err(BAD_ATOM, a))?.to_string();
        let mut r = vec![0u8; 32];
        s16(&mut r, 8, name.len() as u16);
        r.extend(name.chars().map(|c| c as u32 as u8));
        self.reply(cid, r);
        Ok(())
    }

    // ---- properties ----

    pub fn prop(&self, win: u32, name: u32) -> Option<&Prop> {
        self.wins.get(&win)?.props.iter().find(|p| p.name == name)
    }

    /// Change a property (mode 0 replace, 1 prepend, 2 append) and say so.
    pub fn set_prop(&mut self, win: u32, name: u32, ty: u32, format: u8, mode: u8, data: &[u8]) -> XRes {
        let w = self.wins.get_mut(&win).ok_or(err(BAD_WINDOW, win))?;
        match w.props.iter_mut().find(|p| p.name == name) {
            Some(p) => {
                if mode != 0 && (p.ty != ty || p.format != format) {
                    return Err(err(BAD_MATCH, 0));
                }
                match mode {
                    1 => {
                        let mut d = data.to_vec();
                        d.extend_from_slice(&p.data);
                        p.data = d;
                    }
                    2 => p.data.extend_from_slice(data),
                    _ => {
                        p.ty = ty;
                        p.format = format;
                        p.data = data.to_vec();
                    }
                }
            }
            None => w.props.push(Prop { name, ty, format, data: data.to_vec() }),
        }
        self.prop_notify(win, name, 0);
        self.prop_changed(win, name);
        Ok(())
    }

    fn prop_notify(&mut self, win: u32, name: u32, state: u8) {
        let mut e = event(PROPERTY_NOTIFY);
        s32(&mut e, 4, win);
        s32(&mut e, 8, name);
        s32(&mut e, 12, self.time());
        e[16] = state;
        self.deliver(win, PROPERTY_CHANGE_MASK, &e);
    }

    /// A property the window system cares about changed on a top level.
    fn prop_changed(&mut self, win: u32, name: u32) {
        let Some(w) = self.wins.get(&win) else { return };
        if w.parent != ROOT || win == SERVER_WIN {
            return;
        }
        let net_name = self.atom_ids.get("_NET_WM_NAME").copied();
        if name == ATOM_WM_NAME || Some(name) == net_name {
            self.fe.push(FeCmd::Title(win));
        } else if name == ATOM_WM_NORMAL_HINTS {
            self.fe.push(FeCmd::Hints(win));
        }
    }

    /// The title a top level asks for: _NET_WM_NAME (UTF-8), else WM_NAME.
    pub fn title(&self, win: u32) -> String {
        if let Some(a) = self.atom_ids.get("_NET_WM_NAME") {
            if let Some(p) = self.prop(win, *a) {
                return String::from_utf8_lossy(&p.data).into_owned();
            }
        }
        match self.prop(win, ATOM_WM_NAME) {
            Some(p) if self.atom_name(p.ty) == Some("UTF8_STRING") => String::from_utf8_lossy(&p.data).into_owned(),
            Some(p) => p.data.iter().map(|&c| c as char).collect(),
            None => "X".into(),
        }
    }

    fn change_property(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 24)?;
        let (win, name, ty, format) = (g32(rq, 4), g32(rq, 8), g32(rq, 12), rq[16]);
        if !matches!(format, 8 | 16 | 32) {
            return Err(err(BAD_VALUE, format as u32));
        }
        let n = g32(rq, 20) as usize * (format as usize / 8);
        need(rq, 24 + n)?;
        if self.atom_name(name).is_none() {
            return Err(err(BAD_ATOM, name));
        }
        if self.atom_name(ty).is_none() {
            return Err(err(BAD_ATOM, ty));
        }
        let _ = cid;
        self.set_prop(win, name, ty, format, rq[1], &rq[24..24 + n])
    }

    fn delete_property(&mut self, _cid: u32, rq: &[u8]) -> XRes {
        need(rq, 12)?;
        let (win, name) = (g32(rq, 4), g32(rq, 8));
        let w = self.wins.get_mut(&win).ok_or(err(BAD_WINDOW, win))?;
        let before = w.props.len();
        w.props.retain(|p| p.name != name);
        if w.props.len() != before {
            self.prop_notify(win, name, 1);
        }
        Ok(())
    }

    fn get_property(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 24)?;
        let (win, name, ty, off, len) = (g32(rq, 4), g32(rq, 8), g32(rq, 12), g32(rq, 16), g32(rq, 20));
        let w = self.wins.get(&win).ok_or(err(BAD_WINDOW, win))?;
        let mut r = vec![0u8; 32];
        let Some(p) = w.props.iter().find(|p| p.name == name) else {
            self.reply(cid, r);
            return Ok(());
        };
        r[1] = p.format;
        s32(&mut r, 8, p.ty);
        if ty != 0 && ty != p.ty {
            s32(&mut r, 12, p.data.len() as u32);
            self.reply(cid, r);
            return Ok(());
        }
        let n = p.data.len();
        let i = off as usize * 4;
        if i > n {
            return Err(err(BAD_VALUE, off));
        }
        let l = (n - i).min(len as usize * 4);
        let after = n - (i + l);
        s32(&mut r, 12, after as u32);
        s32(&mut r, 16, (l / (p.format as usize / 8).max(1)) as u32);
        r.extend_from_slice(&p.data[i..i + l]);
        self.reply(cid, r);
        if rq[1] != 0 && after == 0 {
            self.wins.get_mut(&win).unwrap().props.retain(|p| p.name != name);
            self.prop_notify(win, name, 1);
        }
        Ok(())
    }

    fn list_properties(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 8)?;
        let win = g32(rq, 4);
        let w = self.wins.get(&win).ok_or(err(BAD_WINDOW, win))?;
        let mut r = vec![0u8; 32];
        s16(&mut r, 8, w.props.len() as u16);
        for p in &w.props {
            p32(&mut r, p.name);
        }
        self.reply(cid, r);
        Ok(())
    }

    // ---- selections ----

    fn set_selection_owner(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 16)?;
        let (win, sel, t) = (g32(rq, 4), g32(rq, 8), g32(rq, 12));
        if win != 0 && !self.wins.contains_key(&win) {
            return Err(err(BAD_WINDOW, win));
        }
        if self.atom_name(sel).is_none() {
            return Err(err(BAD_ATOM, sel));
        }
        let t = if t == 0 { self.time() } else { t };
        self.take_selection(sel, win, cid, t);
        // copy what an X client selects to the window system's clipboard
        let clipboard = self.intern("CLIPBOARD", false);
        if win != 0 && (sel == clipboard || (sel == ATOM_PRIMARY && self.sync_primary)) {
            let (utf8, prop) = (self.intern("UTF8_STRING", false), self.intern("_CRYSTALX_SEL", false));
            self.ask_owner(win, cid, SERVER_WIN, sel, utf8, prop, t);
        }
        Ok(())
    }

    /// Give selection sel to (win, cid), telling the last owner it lost it.
    pub fn take_selection(&mut self, sel: u32, win: u32, cid: u32, t: u32) {
        if let Some(old) = self.sels.get(&sel).copied() {
            if old.win != win && old.client != 0 {
                let mut e = event(SELECTION_CLEAR);
                s32(&mut e, 4, t);
                s32(&mut e, 8, old.win);
                s32(&mut e, 12, sel);
                self.send_event(old.client, &e);
            }
        }
        if win == 0 {
            self.sels.remove(&sel);
        } else {
            self.sels.insert(sel, Sel { win, client: cid, time: t });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn ask_owner(&mut self, owner: u32, owner_cid: u32, requestor: u32, sel: u32, target: u32, prop: u32, t: u32) {
        let mut e = event(SELECTION_REQUEST);
        s32(&mut e, 4, t);
        s32(&mut e, 8, owner);
        s32(&mut e, 12, requestor);
        s32(&mut e, 16, sel);
        s32(&mut e, 20, target);
        s32(&mut e, 24, prop);
        self.send_event(owner_cid, &e);
    }

    fn get_selection_owner(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 8)?;
        let sel = g32(rq, 4);
        if self.atom_name(sel).is_none() {
            return Err(err(BAD_ATOM, sel));
        }
        let mut r = vec![0u8; 32];
        s32(&mut r, 8, self.sels.get(&sel).map_or(0, |s| s.win));
        self.reply(cid, r);
        Ok(())
    }

    fn convert_selection(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 24)?;
        let (req, sel, target, prop, t) = (g32(rq, 4), g32(rq, 8), g32(rq, 12), g32(rq, 16), g32(rq, 20));
        let rcid = self.wins.get(&req).ok_or(err(BAD_WINDOW, req))?.owner;
        let _ = cid;
        match self.sels.get(&sel).copied() {
            Some(s) if s.client != 0 => self.ask_owner(s.win, s.client, req, sel, target, prop, t),
            Some(s) if s.win == SERVER_WIN => {
                let ok = self.answer_from_os(req, target, prop);
                self.notify_selection(rcid, req, sel, target, if ok { prop } else { 0 }, t);
            }
            _ => self.notify_selection(rcid, req, sel, target, 0, t),
        }
        Ok(())
    }

    fn notify_selection(&mut self, rcid: u32, req: u32, sel: u32, target: u32, prop: u32, t: u32) {
        let mut e = event(SELECTION_NOTIFY);
        s32(&mut e, 4, t);
        s32(&mut e, 8, req);
        s32(&mut e, 12, sel);
        s32(&mut e, 16, target);
        s32(&mut e, 20, prop);
        self.send_event(rcid, &e);
    }

    /// Answer a paste of the window system's clipboard ourselves.
    fn answer_from_os(&mut self, req: u32, target: u32, prop: u32) -> bool {
        let Some(text) = self.os_clip.clone() else { return false };
        let prop = if prop == 0 { target } else { prop };
        let utf8 = self.intern("UTF8_STRING", false);
        let targets = self.intern("TARGETS", false);
        let text_a = self.intern("TEXT", false);
        if target == targets {
            let mut d = Vec::new();
            for a in [targets, utf8, ATOM_STRING, text_a] {
                p32(&mut d, a);
            }
            self.set_prop(req, prop, ATOM_ATOM, 32, 0, &d).is_ok()
        } else if target == utf8 || target == text_a {
            self.set_prop(req, prop, utf8, 8, 0, text.as_bytes()).is_ok()
        } else if target == ATOM_STRING {
            let l: Vec<u8> = text.chars().map(|c| if (c as u32) < 256 { c as u32 as u8 } else { b'?' }).collect();
            self.set_prop(req, prop, ATOM_STRING, 8, 0, &l).is_ok()
        } else {
            false
        }
    }

    /// The window system's clipboard changed: own CLIPBOARD (and PRIMARY)
    /// with its text.
    pub fn os_clipboard(&mut self, text: String) {
        self.os_clip = Some(text);
        let t = self.time();
        let clipboard = self.intern("CLIPBOARD", false);
        self.take_selection(clipboard, SERVER_WIN, 0, t);
        if self.sync_primary {
            self.take_selection(ATOM_PRIMARY, SERVER_WIN, 0, t);
        }
    }

    fn send_event_request(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 44)?;
        let (propagate, dest, mask) = (rq[1] != 0, g32(rq, 4), g32(rq, 8));
        let mut e = [0u8; 32];
        e.copy_from_slice(&rq[12..44]);
        e[0] |= 0x80;
        let dest = match dest {
            0 => self.input.ptr_win,
            1 => self.focus_window(),
            d => d,
        };
        if dest == SERVER_WIN {
            if e[0] & 0x7f == SELECTION_NOTIFY {
                self.selection_for_os(cid, &e);
            }
            return Ok(());
        }
        let w = self.wins.get(&dest).ok_or(err(BAD_WINDOW, dest))?;
        if mask == 0 {
            let owner = w.owner;
            self.send_event(owner, &e);
        } else if propagate {
            let mut win = dest;
            loop {
                if self.deliver(win, mask, &e) {
                    break;
                }
                let Some(w) = self.wins.get(&win) else { break };
                if w.dnp & mask != 0 || w.parent == 0 {
                    break;
                }
                win = w.parent;
            }
        } else {
            self.deliver(dest, mask, &e);
        }
        Ok(())
    }

    /// An X client answered our request for its selection: put the text on
    /// the window system's clipboard.
    fn selection_for_os(&mut self, cid: u32, e: &[u8; 32]) {
        let (sel, target, prop) = (g32(e, 12), g32(e, 16), g32(e, 20));
        let utf8 = self.intern("UTF8_STRING", false);
        if prop == 0 {
            if target == utf8 {
                if let Some(s) = self.sels.get(&sel).copied() {
                    let p = self.intern("_CRYSTALX_SEL", false);
                    self.ask_owner(s.win, s.client, SERVER_WIN, sel, ATOM_STRING, p, s.time);
                }
            }
            return;
        }
        let _ = cid;
        let Some(p) = self.prop(SERVER_WIN, prop).cloned() else { return };
        self.wins.get_mut(&SERVER_WIN).unwrap().props.retain(|q| q.name != prop);
        let text = if p.ty == ATOM_STRING {
            p.data.iter().map(|&c| c as char).collect()
        } else {
            String::from_utf8_lossy(&p.data).into_owned()
        };
        self.os_clip = None;
        self.fe.push(FeCmd::Clipboard(text));
    }

    // ---- colours ----

    fn color_request(&mut self, cid: u32, rq: &[u8]) -> XRes {
        match rq[0] {
            78 => {
                need(rq, 16)?;
                let id = g32(rq, 4);
                self.new_id(cid, id)?;
                self.colormaps.insert(id);
                Ok(())
            }
            79 => {
                need(rq, 8)?;
                let id = g32(rq, 4);
                if id != COLORMAP {
                    self.colormaps.remove(&id);
                }
                Ok(())
            }
            80 => {
                need(rq, 12)?;
                self.colormaps.insert(g32(rq, 4));
                Ok(())
            }
            81 | 82 => Ok(()),
            83 => {
                let mut r = vec![0u8; 32];
                s16(&mut r, 8, 1);
                p32(&mut r, COLORMAP);
                self.reply(cid, r);
                Ok(())
            }
            84 => {
                need(rq, 16)?;
                let (rr, gg, bb) = (g16(rq, 8), g16(rq, 10), g16(rq, 12));
                let (px, shown) = color_cell((rr >> 8) as u8, (gg >> 8) as u8, (bb >> 8) as u8);
                let mut r = vec![0u8; 32];
                for (i, x) in shown.iter().enumerate() {
                    s16(&mut r, 8 + 2 * i, *x);
                }
                s32(&mut r, 16, px);
                self.reply(cid, r);
                Ok(())
            }
            85 | 92 => {
                need(rq, 12)?;
                let name = latin1(rq, 12, g16(rq, 8) as usize);
                let (r8, g8_, b8) = crate::colors::lookup(&name).ok_or(err(BAD_NAME, 0))?;
                let (px, shown) = color_cell(r8, g8_, b8);
                let exact = [r8 as u16 * 0x101, g8_ as u16 * 0x101, b8 as u16 * 0x101];
                let mut r = vec![0u8; 32];
                // AllocNamedColor: the pixel, then the exact and the shown
                // colour; LookupColor: the two colours
                let at = if rq[0] == 85 {
                    s32(&mut r, 8, px);
                    12
                } else {
                    8
                };
                for (i, x) in exact.iter().chain(shown.iter()).enumerate() {
                    s16(&mut r, at + 2 * i, *x);
                }
                self.reply(cid, r);
                Ok(())
            }
            86 | 87 => Err(err(BAD_ALLOC, 0)), // static visuals: no writable cells
            88 => Ok(()),
            89 | 90 => Err(err(BAD_ACCESS, 0)),
            91 => {
                need(rq, 8)?;
                let n = (rq.len() - 8) / 4;
                let mut r = vec![0u8; 32];
                s16(&mut r, 8, n as u16);
                for i in 0..n {
                    let px = crate::visual::get().rgb(g32(rq, 8 + 4 * i));
                    for sh in [16, 8, 0] {
                        p16(&mut r, ((px >> sh) & 255) as u16 * 0x101);
                    }
                    p16(&mut r, 0);
                }
                self.reply(cid, r);
                Ok(())
            }
            _ => Err(err(BAD_REQUEST, 0)),
        }
    }

    // ---- keyboard, pointer and the rest ----

    fn misc_request(&mut self, cid: u32, rq: &[u8]) -> XRes {
        match rq[0] {
            100 | 102 | 105 | 107 | 109 | 111 | 112 | 115 => Ok(()),
            101 => {
                need(rq, 8)?;
                let (first, count) = (rq[4] as u32, rq[5] as u32);
                let per = crate::keymap::SYMS_PER_CODE;
                let mut r = vec![0u8; 32];
                r[1] = per as u8;
                for kc in first..first + count {
                    for s in crate::keymap::keysyms(kc as u8) {
                        p32(&mut r, s);
                    }
                }
                self.reply(cid, r);
                Ok(())
            }
            103 => {
                let mut r = vec![0u8; 32];
                r[1] = 1; // global auto-repeat on
                s32(&mut r, 8, 0);
                r[12] = 50; // key click percent
                r[13] = 50; // bell percent
                s16(&mut r, 14, 400);
                s16(&mut r, 16, 100);
                r.extend_from_slice(&[0xff; 32]); // every key repeats
                self.reply(cid, r);
                Ok(())
            }
            104 => {
                self.fe.push(FeCmd::Bell);
                let b = Bell { class: 0, id: 0, percent: rq[1] as i8, pitch: 0, duration: 0, name: 0, window: 0, event_only: false };
                self.xkb_bell(b);
                Ok(())
            }
            106 => {
                let mut r = vec![0u8; 32];
                s16(&mut r, 8, 2);
                s16(&mut r, 10, 1);
                s16(&mut r, 12, 4);
                self.reply(cid, r);
                Ok(())
            }
            108 => {
                let r = vec![0u8; 32];
                self.reply(cid, r);
                Ok(())
            }
            110 => {
                let mut r = vec![0u8; 32];
                r[1] = 0; // access control disabled
                self.reply(cid, r);
                Ok(())
            }
            113 => {
                need(rq, 8)?;
                let id = g32(rq, 4);
                let victim = id >> CLIENT_SHIFT;
                if victim != 0 {
                    self.close_client(victim);
                }
                Ok(())
            }
            114 => {
                need(rq, 12)?;
                let (win, n, delta) = (g32(rq, 4), g16(rq, 8) as usize, gi16(rq, 10));
                need(rq, 12 + 4 * n)?;
                let names: Vec<u32> = (0..n).map(|i| g32(rq, 12 + 4 * i)).collect();
                let w = self.wins.get_mut(&win).ok_or(err(BAD_WINDOW, win))?;
                let vals: Option<Vec<Prop>> =
                    names.iter().map(|a| w.props.iter().find(|p| p.name == *a).cloned()).collect();
                let vals = vals.ok_or(err(BAD_MATCH, 0))?;
                if n > 0 {
                    for (i, a) in names.iter().enumerate() {
                        let src = &vals[((i as i32 - delta).rem_euclid(n as i32)) as usize];
                        let p = w.props.iter_mut().find(|p| p.name == *a).unwrap();
                        p.ty = src.ty;
                        p.format = src.format;
                        p.data = src.data.clone();
                    }
                    for a in names {
                        self.prop_notify(win, a, 0);
                    }
                }
                Ok(())
            }
            116 | 118 => {
                let r = vec![0u8; 32]; // Success
                self.reply(cid, r);
                Ok(())
            }
            117 => {
                let mut r = vec![0u8; 32];
                r[1] = 9;
                r.extend((1..=9).map(|b| b as u8));
                self.reply(cid, r);
                Ok(())
            }
            119 => {
                let mut r = vec![0u8; 32];
                r[1] = 2;
                r.extend_from_slice(&crate::keymap::modifier_map());
                self.reply(cid, r);
                Ok(())
            }
            _ => Err(err(BAD_REQUEST, 0)),
        }
    }
}

/// The pixel for a colour (8 bits a channel), and the colour it shows as
/// (16 bits a channel): the colour itself on TrueColor, the nearest
/// palette entry on a static visual.
fn color_cell(r: u8, g: u8, b: u8) -> (u32, [u16; 3]) {
    let vis = crate::visual::get();
    let px = vis.nearest(r, g, b);
    let c = vis.rgb(px);
    (px, [(c >> 16) as u16 * 0x101, (c >> 8 & 255) as u16 * 0x101, (c & 255) as u16 * 0x101])
}
