// SPDX-License-Identifier: MIT
//! Drawing for crystalX's own window: a frame of 0x00RRGGBB pixels, filled
//! rectangles and anti-aliased text from the built-in DejaVu faces, and the
//! frame put on the screen. Shared by both front ends.

use crate::font::FACES;
#[cfg(not(target_arch = "wasm32"))]
use crate::raster::Pt;
use std::cell::RefCell;
use std::collections::HashMap;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use winit::keyboard::ModifiersState;
#[cfg(not(target_arch = "wasm32"))]
use winit::window::CursorIcon;

pub const SANS: usize = 0;
pub const SANS_BOLD: usize = 1;
pub const MONO: usize = 4;

/// Points of trackpad scrolling per X wheel click (buttons 4 to 7). macOS
/// counts 10 points as a line, and XQuartz sends a click a line.
pub const WHEEL_STEP: f64 = 10.0;

/// While drawing keeps coming in, a window is put on the screen this often:
/// the system's redraw waits until the app goes idle, which a busy client
/// can hold off.
pub const FRAME: std::time::Duration = std::time::Duration::from_millis(8);

pub struct Glyph {
    /// how far it moves the pen
    pub adv: f32,
    pub xmin: i32,
    pub ymin: i32,
    pub w: i32,
    pub h: i32,
    pub a: Vec<u8>,
}

/// The faces, and the glyphs drawn so far, by (face, size in device
/// pixels, character). The built-in faces come first, then fonts of the
/// system's for what DejaVu doesn't have (Japanese, Chinese and Korean,
/// among others): each read the first time a character needs it, and its
/// glyphs outlined one at a time as they are drawn.
pub struct Kit {
    faces: Vec<fontdue::Font>,
    #[cfg(not(target_arch = "wasm32"))]
    system: RefCell<Vec<SystemFont>>,
    /// the face for each character the built-in faces don't have
    #[cfg(not(target_arch = "wasm32"))]
    found: RefCell<HashMap<char, Option<usize>>>,
    cache: RefCell<HashMap<(usize, u32, char), Rc<Glyph>>>,
}

/// A font file of the system's, and which face in it (no data if
/// unreadable). It is mapped, not read: the pages the glyphs drawn come
/// from are all of it that is ever in memory.
#[cfg(not(target_arch = "wasm32"))]
struct SystemFont {
    file: (PathBuf, u32),
    data: Option<memmap2::Mmap>,
}

#[cfg(not(target_arch = "wasm32"))]
impl SystemFont {
    fn open(file: (PathBuf, u32)) -> SystemFont {
        let f = std::fs::File::open(&file.0);
        // SAFETY: a font of the system's, which nothing writes while it's
        // in use; a mapping that went away would only fault on a read
        let data = f.ok().and_then(|f| unsafe { memmap2::Mmap::map(&f) }.ok());
        SystemFont { file, data }
    }

    fn face(&self) -> Option<ttf_parser::Face<'_>> {
        ttf_parser::Face::parse(self.data.as_deref()?, self.file.1).ok()
    }

    fn glyph_of(face: &ttf_parser::Face, c: char) -> Option<ttf_parser::GlyphId> {
        face.glyph_index(c).filter(|g| g.0 != 0)
    }

    /// Whether it has c, drawn from an outline (not a bitmap, as colour
    /// emoji are).
    fn has(&self, c: char) -> bool {
        self.face().is_some_and(|f| (f.tables().glyf.is_some() || f.tables().cff.is_some()) && SystemFont::glyph_of(&f, c).is_some())
    }

    fn advance(&self, px: f32, c: char) -> f32 {
        let Some(face) = self.face() else { return 0.0 };
        let adv = SystemFont::glyph_of(&face, c).and_then(|id| face.glyph_hor_advance(id));
        adv.unwrap_or(0) as f32 * px / face.units_per_em() as f32
    }

    fn glyph(&self, px: f32, c: char) -> Glyph {
        let none = |adv| Glyph { adv, xmin: 0, ymin: 0, w: 0, h: 0, a: Vec::new() };
        let Some(face) = self.face() else { return none(0.0) };
        let Some(id) = SystemFont::glyph_of(&face, c) else { return none(0.0) };
        let adv = face.glyph_hor_advance(id).unwrap_or(0) as f32 * px / face.units_per_em() as f32;
        let mut o = Outline { s: px as f64 / face.units_per_em() as f64, polys: Vec::new(), cur: Vec::new() };
        face.outline_glyph(id, &mut o);
        o.end();
        // in pixels, y down from the baseline; moved to start at 0, 0 for
        // the rasterizer, which keeps to the positive quarter
        let pts = || o.polys.iter().flatten();
        let ox = pts().map(|p| p.0).fold(f64::MAX, f64::min).floor();
        let oy = pts().map(|p| p.1).fold(f64::MAX, f64::min).floor();
        let x1 = pts().map(|p| p.0).fold(f64::MIN, f64::max);
        let y1 = pts().map(|p| p.1).fold(f64::MIN, f64::max);
        if ox > x1 {
            return none(adv);
        }
        let polys: Vec<Vec<Pt>> = o.polys.iter().map(|p| p.iter().map(|&(x, y)| (x - ox, y - oy)).collect()).collect();
        let (cw, ch) = ((x1 - ox).ceil() as i32 + 1, (y1 - oy).ceil() as i32 + 1);
        match crate::raster::aa_coverage(&polys, cw, ch) {
            Some((bx, by, w, h, a)) => Glyph { adv, xmin: ox as i32 + bx, ymin: -(oy as i32 + by + h), w, h, a },
            None => none(adv),
        }
    }
}

/// A glyph's outline as polygons, in pixels with y going down.
#[cfg(not(target_arch = "wasm32"))]
struct Outline {
    s: f64,
    polys: Vec<Vec<Pt>>,
    cur: Vec<Pt>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Outline {
    fn pt(&self, x: f32, y: f32) -> Pt {
        (x as f64 * self.s, -y as f64 * self.s)
    }

    fn end(&mut self) {
        let p = std::mem::take(&mut self.cur);
        if p.len() > 2 {
            self.polys.push(p);
        }
    }

    /// A curve from the last point through the controls to the last of
    /// them, in pieces that stray from it by at most a tenth of a pixel.
    fn curve(&mut self, ctl: &[Pt]) {
        let mut pts = vec![*self.cur.last().unwrap_or(&ctl[0])];
        pts.extend_from_slice(ctl);
        // a chord over 1/n of the curve strays by at most |B''| / 8n^2, and
        // |B''| is at most deg (deg - 1) times the largest second difference
        let dd = pts.windows(3).map(|w| (w[0].0 - 2.0 * w[1].0 + w[2].0).hypot(w[0].1 - 2.0 * w[1].1 + w[2].1)).fold(0.0, f64::max);
        let deg = ctl.len() as f64;
        let n = ((deg * (deg - 1.0) * dd / 8.0 / 0.1).sqrt().ceil() as usize).clamp(1, 64);
        for k in 1..=n {
            let t = k as f64 / n as f64;
            let mut q = pts.clone();
            while q.len() > 1 {
                q = q.windows(2).map(|w| (w[0].0 + (w[1].0 - w[0].0) * t, w[0].1 + (w[1].1 - w[0].1) * t)).collect();
            }
            self.cur.push(q[0]);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl ttf_parser::OutlineBuilder for Outline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.end();
        let p = self.pt(x, y);
        self.cur.push(p);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.pt(x, y);
        self.cur.push(p);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let ctl = [self.pt(x1, y1), self.pt(x, y)];
        self.curve(&ctl);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let ctl = [self.pt(x1, y1), self.pt(x2, y2), self.pt(x, y)];
        self.curve(&ctl);
    }
    fn close(&mut self) {
        self.end();
    }
}

impl Kit {
    pub fn new() -> Kit {
        let faces = FACES.iter().map(|b| fontdue::Font::from_bytes(*b, fontdue::FontSettings::default()).expect("embedded font")).collect();
        Kit {
            faces,
            #[cfg(not(target_arch = "wasm32"))]
            system: RefCell::new(Vec::new()),
            #[cfg(not(target_arch = "wasm32"))]
            found: RefCell::new(HashMap::new()),
            cache: RefCell::new(HashMap::new()),
        }
    }

    /// The face that has c: the one asked for, else another of the same
    /// style, else a font of the system's, else none.
    pub fn face_for(&self, face: usize, c: char) -> Option<usize> {
        let style = face % 4;
        [face, 4 + style, style, 8 + style, 4, 0].into_iter().find(|&f| self.faces[f].lookup_glyph_index(c) != 0).or_else(|| self.system_face(c))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn system_face(&self, c: char) -> Option<usize> {
        if let Some(&f) = self.found.borrow().get(&c) {
            return f;
        }
        let f = self.find_system_face(c).map(|i| self.faces.len() + i);
        self.found.borrow_mut().insert(c, f);
        f
    }

    #[cfg(target_arch = "wasm32")]
    fn system_face(&self, _c: char) -> Option<usize> {
        None
    }

    /// A system font already read that has c, else the first of those the
    /// system offers for it that does.
    #[cfg(not(target_arch = "wasm32"))]
    fn find_system_face(&self, c: char) -> Option<usize> {
        if let Some(i) = self.system.borrow().iter().position(|f| f.has(c)) {
            return Some(i);
        }
        for file in crate::platform::fonts_with(c) {
            if self.system.borrow().iter().any(|f| f.file == file) {
                continue;
            }
            let font = SystemFont::open(file);
            let has = font.has(c);
            let mut system = self.system.borrow_mut();
            system.push(font);
            if has {
                return Some(system.len() - 1);
            }
        }
        None
    }

    pub fn glyph(&self, face: usize, px: f32, c: char) -> Rc<Glyph> {
        let key = (face, px.to_bits(), c);
        if let Some(g) = self.cache.borrow().get(&key) {
            return g.clone();
        }
        let g = Rc::new(match self.faces.get(face) {
            Some(f) => {
                let (m, a) = f.rasterize(c, px);
                Glyph { adv: m.advance_width, xmin: m.xmin, ymin: m.ymin, w: m.width as i32, h: m.height as i32, a }
            }
            #[cfg(not(target_arch = "wasm32"))]
            None => self.system.borrow()[face - self.faces.len()].glyph(px, c),
            #[cfg(target_arch = "wasm32")]
            None => Glyph { adv: 0.0, xmin: 0, ymin: 0, w: 0, h: 0, a: Vec::new() },
        });
        self.cache.borrow_mut().insert(key, g.clone());
        g
    }

    /// How far c moves the pen (without drawing it).
    pub fn advance(&self, face: usize, px: f32, c: char) -> f32 {
        match self.face_for(face, c) {
            Some(f) => match self.faces.get(f) {
                Some(font) => font.metrics(c, px).advance_width,
                #[cfg(not(target_arch = "wasm32"))]
                None => self.system.borrow()[f - self.faces.len()].advance(px, c),
                #[cfg(target_arch = "wasm32")]
                None => 0.0,
            },
            None => 0.0,
        }
    }

    /// (ascent, descent) in pixels, descent positive.
    pub fn line(&self, face: usize, px: f32) -> (f32, f32) {
        let m = self.faces[face].horizontal_line_metrics(px).unwrap();
        (m.ascent, -m.descent)
    }

    pub fn text_width(&self, face: usize, px: f32, s: &str) -> f32 {
        s.chars().map(|c| self.advance(face, px, c)).sum()
    }
}

/// A frame being drawn: w x h device pixels.
pub struct Canvas<'a> {
    pub w: i32,
    pub d: &'a mut [u32],
    /// drawing is kept inside this: x0, y0, x1, y1
    pub clip: [i32; 4],
}

pub fn mix(bg: u32, fg: u32, a: u32) -> u32 {
    if a >= 255 {
        return fg;
    }
    let ch = |s: u32| {
        let (b, f) = (bg >> s & 255, fg >> s & 255);
        ((f * a + b * (255 - a) + 127) / 255) << s
    };
    ch(16) | ch(8) | ch(0)
}

impl<'a> Canvas<'a> {
    pub fn new(w: i32, h: i32, d: &'a mut [u32]) -> Canvas<'a> {
        Canvas { w, d, clip: [0, 0, w, h] }
    }

    pub fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, color: u32) {
        let (x0, y0) = (x.max(self.clip[0]), y.max(self.clip[1]));
        let (x1, y1) = ((x + w).min(self.clip[2]), (y + h).min(self.clip[3]));
        if x1 <= x0 {
            return;
        }
        for yy in y0..y1 {
            let row = (yy * self.w) as usize;
            self.d[row + x0 as usize..row + x1 as usize].fill(color);
        }
    }

    /// A rectangle with its top corners (or all four) rounded by r.
    pub fn round_rect(&mut self, x: i32, y: i32, w: i32, h: i32, r: i32, color: u32, bottom: bool) {
        for yy in 0..h {
            let dy = if yy < r {
                r - yy
            } else if bottom && yy >= h - r {
                yy - (h - r) + 1
            } else {
                0
            };
            if dy == 0 {
                self.fill(x, y + yy, w, 1, color);
                continue;
            }
            // the curve's inset on this row, and how much of its edge pixel
            let f = r as f32 - ((r * r) as f32 - (dy as f32 - 0.5).powi(2)).max(0.0).sqrt();
            let inset = f.floor() as i32;
            let a = (255.0 * (1.0 - (f - inset as f32))) as u32;
            self.fill(x + inset + 1, y + yy, w - 2 * inset - 2, 1, color);
            self.blend(x + inset, y + yy, color, a);
            self.blend(x + w - inset - 1, y + yy, color, a);
        }
    }

    /// Fill area (x0, y0, x1, y1) except the part hole covers.
    pub fn fill_around(&mut self, area: [i32; 4], hole: Option<[i32; 4]>, color: u32) {
        let [x0, y0, x1, y1] = area;
        let Some(h) = hole else {
            return self.fill(x0, y0, x1 - x0, y1 - y0, color);
        };
        let (hx0, hy0, hx1, hy1) = (h[0].clamp(x0, x1), h[1].clamp(y0, y1), h[2].clamp(x0, x1), h[3].clamp(y0, y1));
        if hx0 >= hx1 || hy0 >= hy1 {
            return self.fill(x0, y0, x1 - x0, y1 - y0, color);
        }
        self.fill(x0, y0, x1 - x0, hy0 - y0, color);
        self.fill(x0, hy1, x1 - x0, y1 - hy1, color);
        self.fill(x0, hy0, hx0 - x0, hy1 - hy0, color);
        self.fill(hx1, hy0, x1 - hx1, hy1 - hy0, color);
    }

    pub fn blend(&mut self, x: i32, y: i32, color: u32, a: u32) {
        if x < self.clip[0] || y < self.clip[1] || x >= self.clip[2] || y >= self.clip[3] || a == 0 {
            return;
        }
        let i = (y * self.w + x) as usize;
        self.d[i] = mix(self.d[i], color, a);
    }

    pub fn glyph(&mut self, g: &Glyph, x: i32, base: i32, color: u32) {
        let (gx, gy) = (x + g.xmin, base - g.ymin - g.h);
        for yy in 0..g.h {
            let y = gy + yy;
            if y < self.clip[1] || y >= self.clip[3] {
                continue;
            }
            for xx in 0..g.w {
                let a = g.a[(yy * g.w + xx) as usize] as u32;
                if a != 0 {
                    self.blend(gx + xx, y, color, a);
                }
            }
        }
    }

    /// Text from (x, base), at most max_w wide (an ellipsis if it is cut);
    /// returns where it ended.
    pub fn text(&mut self, kit: &Kit, face: usize, px: f32, x: i32, base: i32, s: &str, color: u32, max_w: i32) -> i32 {
        let full = kit.text_width(face, px, s);
        let mut chars: Vec<char> = s.chars().collect();
        if full > max_w as f32 {
            let ell = kit.advance(face, px, '…');
            let mut w = 0.0;
            let mut n = 0;
            for &c in &chars {
                let a = kit.advance(face, px, c);
                if w + a + ell > max_w as f32 {
                    break;
                }
                w += a;
                n += 1;
            }
            chars.truncate(n);
            chars.push('…');
        }
        let mut pen = x as f32;
        for c in chars {
            if let Some(f) = kit.face_for(face, c) {
                let g = kit.glyph(f, px, c);
                self.glyph(&g, pen.round() as i32, base, color);
                pen += g.adv;
            }
        }
        pen.round() as i32
    }
}

/// Put a frame drawn at the server's scale s into a window buffer of bw x
/// bh pixels at the window's scale factor sf: copied when they agree, else
/// sampled (averaging when it gets smaller).
pub fn blit(buf: &mut [u32], bw: usize, bh: usize, sf: f64, px: &[u32], cw: i32, ch: i32, s: f64) {
    let r = sf / s; // window pixels per device pixel
    if (r - 1.0).abs() < 0.01 {
        for y in 0..bh {
            let row = &mut buf[y * bw..(y + 1) * bw];
            if y < ch as usize {
                let n = bw.min(cw as usize);
                row[..n].copy_from_slice(&px[y * cw as usize..y * cw as usize + n]);
                row[n..].fill(0);
            } else {
                row.fill(0);
            }
        }
        return;
    }
    let k = (1.0 / r).round().max(1.0) as usize;
    for y in 0..bh {
        for x in 0..bw {
            let (sx, sy) = ((x as f64 / r) as usize, (y as f64 / r) as usize);
            let mut acc = [0u32; 3];
            let mut n = 0;
            for dy in 0..k {
                for dx in 0..k {
                    let (xx, yy) = (sx + dx, sy + dy);
                    if xx < cw as usize && yy < ch as usize {
                        let p = px[yy * cw as usize + xx];
                        acc[0] += p >> 16 & 255;
                        acc[1] += p >> 8 & 255;
                        acc[2] += p & 255;
                        n += 1;
                    }
                }
            }
            buf[y * bw + x] = if n == 0 { 0 } else { ((acc[0] / n) << 16) | ((acc[1] / n) << 8) | (acc[2] / n) };
        }
    }
}

/// The system's cursor nearest a cursor-font glyph.
#[cfg(not(target_arch = "wasm32"))]
pub fn cursor_icon(glyph: u16) -> CursorIcon {
    match glyph {
        30 | 34 | 38 | 90 | 130 => CursorIcon::Crosshair,
        52 => CursorIcon::Move,
        58 => CursorIcon::Grab,
        60 => CursorIcon::Pointer,
        92 => CursorIcon::Help,
        108 => CursorIcon::EwResize,
        116 => CursorIcon::NsResize,
        70 | 110 => CursorIcon::WResize,
        96 | 112 => CursorIcon::EResize,
        114 | 138 => CursorIcon::NResize,
        16 | 106 => CursorIcon::SResize,
        134 => CursorIcon::NwResize,
        136 => CursorIcon::NeResize,
        12 => CursorIcon::SwResize,
        14 => CursorIcon::SeResize,
        150 => CursorIcon::Wait,
        152 => CursorIcon::Text,
        88 => CursorIcon::NotAllowed,
        _ => CursorIcon::Default,
    }
}

/// The CSS cursor nearest a cursor-font glyph.
pub fn cursor_css(glyph: u16) -> &'static str {
    match glyph {
        30 | 34 | 38 | 90 | 130 => "crosshair",
        52 => "move",
        58 => "grab",
        60 => "pointer",
        92 => "help",
        108 => "ew-resize",
        116 => "ns-resize",
        70 | 110 => "w-resize",
        96 | 112 => "e-resize",
        114 | 138 => "n-resize",
        16 | 106 => "s-resize",
        134 => "nw-resize",
        136 => "ne-resize",
        12 => "sw-resize",
        14 => "se-resize",
        150 => "wait",
        152 => "text",
        88 => "not-allowed",
        _ => "default",
    }
}

/// X's modifier bits for the system's.
#[cfg(not(target_arch = "wasm32"))]
pub fn mod_bits(m: ModifiersState) -> u16 {
    (m.shift_key() as u16) | (m.control_key() as u16) << 2 | (m.alt_key() as u16) << 3 | (m.super_key() as u16) << 6
}

/// An X cursor image (at the server's scale) as the system wants it: in
/// points, one pixel each.
pub fn cursor_rgba(w: u32, h: u32, hx: u32, hy: u32, rgba: &[u8], s: u32) -> (Vec<u8>, u16, u16, u16, u16) {
    let (lw, lh) = ((w / s).max(1), (h / s).max(1));
    let mut small = Vec::with_capacity((lw * lh * 4) as usize);
    for y in 0..lh {
        for x in 0..lw {
            let i = (((y * s) * w + x * s) * 4) as usize;
            small.extend_from_slice(&rgba[i..i + 4]);
        }
    }
    (small, lw as u16, lh as u16, (hx / s).min(lw - 1) as u16, (hy / s).min(lh - 1) as u16)
}
