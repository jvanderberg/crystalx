// SPDX-License-Identifier: MIT
//! Drawing for crystalX's own window: a frame of 0x00RRGGBB pixels, filled
//! rectangles and anti-aliased text from the built-in DejaVu faces, and the
//! frame put on the screen. Shared by both front ends.

use crate::font::FACES;
use crate::raster::{aa_coverage, stroke, Pt};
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

    /// Draw a Unicode box-drawing character (`U+2500..=U+257F`) geometrically so
    /// lines span the full `w x h` cell without inter-row or inter-column gaps.
    /// Returns `false` if `ch` is outside `U+2500..=U+257F`.
    pub fn box_char(&mut self, ch: char, x: i32, y: i32, w: i32, h: i32, color: u32) -> bool {
        let cp = ch as u32;
        if !(0x2500..=0x257F).contains(&cp) {
            return false;
        }
        if w <= 0 || h <= 0 {
            return true;
        }
        let light = ((h + 7) / 16).clamp(1, (w / 3).max(1));
        let heavy = (light * 2).clamp(light, (w * 2 / 3).max(light));
        let b = BoxCtx { x, y, w, h, light, heavy, color };
        match BOX_GLYPHS[(cp - 0x2500) as usize] {
            BoxGlyph::Orth(u, r, d, l) => {
                if u == Arm::D || r == Arm::D || d == Arm::D || l == Arm::D {
                    b.double_axis(self, l, r, u, d, false);
                    b.double_axis(self, u, d, l, r, true);
                } else {
                    b.single_axis(self, l, r, u, d, false);
                    b.single_axis(self, u, d, l, r, true);
                }
            }
            BoxGlyph::Dash(vert, is_heavy, count) => {
                let thick = if is_heavy { heavy } else { light };
                b.dashes(self, vert, count as i32, thick);
            }
            BoxGlyph::Arc(hd, vd) => b.arc(self, hd as i32, vd as i32),
            BoxGlyph::Diag(ur_ll, ul_lr) => b.diag(self, ur_ll, ul_lr),
        }
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Arm {
    N,
    L,
    H,
    D,
}

#[derive(Clone, Copy)]
enum BoxGlyph {
    Orth(Arm, Arm, Arm, Arm),
    Dash(bool, bool, u8),
    Arc(i8, i8),
    Diag(bool, bool),
}

use Arm::{D, H, L, N};
use BoxGlyph::{Arc, Dash, Diag, Orth};

#[rustfmt::skip]
const BOX_GLYPHS: [BoxGlyph; 128] = [
    Orth(N, L, N, L),       // U+2500 ─
    Orth(N, H, N, H),       // U+2501 ━
    Orth(L, N, L, N),       // U+2502 │
    Orth(H, N, H, N),       // U+2503 ┃
    Dash(false, false, 3),  // U+2504 ┄
    Dash(false, true, 3),   // U+2505 ┅
    Dash(true, false, 3),   // U+2506 ┆
    Dash(true, true, 3),    // U+2507 ┇
    Dash(false, false, 4),  // U+2508 ┈
    Dash(false, true, 4),   // U+2509 ┉
    Dash(true, false, 4),   // U+250A ┊
    Dash(true, true, 4),    // U+250B ┋
    Orth(N, L, L, N),       // U+250C ┌
    Orth(N, H, L, N),       // U+250D ┍
    Orth(N, L, H, N),       // U+250E ┎
    Orth(N, H, H, N),       // U+250F ┏
    Orth(N, N, L, L),       // U+2510 ┐
    Orth(N, N, L, H),       // U+2511 ┑
    Orth(N, N, H, L),       // U+2512 ┒
    Orth(N, N, H, H),       // U+2513 ┓
    Orth(L, L, N, N),       // U+2514 └
    Orth(L, H, N, N),       // U+2515 ┕
    Orth(H, L, N, N),       // U+2516 ┖
    Orth(H, H, N, N),       // U+2517 ┗
    Orth(L, N, N, L),       // U+2518 ┘
    Orth(L, N, N, H),       // U+2519 ┙
    Orth(H, N, N, L),       // U+251A ┚
    Orth(H, N, N, H),       // U+251B ┛
    Orth(L, L, L, N),       // U+251C ├
    Orth(L, H, L, N),       // U+251D ┝
    Orth(H, L, L, N),       // U+251E ┞
    Orth(L, L, H, N),       // U+251F ┟
    Orth(H, L, H, N),       // U+2520 ┠
    Orth(H, H, L, N),       // U+2521 ┡
    Orth(L, H, H, N),       // U+2522 ┢
    Orth(H, H, H, N),       // U+2523 ┣
    Orth(L, N, L, L),       // U+2524 ┤
    Orth(L, N, L, H),       // U+2525 ┥
    Orth(H, N, L, L),       // U+2526 ┦
    Orth(L, N, H, L),       // U+2527 ┧
    Orth(H, N, H, L),       // U+2528 ┨
    Orth(H, N, L, H),       // U+2529 ┩
    Orth(L, N, H, H),       // U+252A ┪
    Orth(H, N, H, H),       // U+252B ┫
    Orth(N, L, L, L),       // U+252C ┬
    Orth(N, L, L, H),       // U+252D ┭
    Orth(N, H, L, L),       // U+252E ┮
    Orth(N, H, L, H),       // U+252F ┯
    Orth(N, L, H, L),       // U+2530 ┰
    Orth(N, L, H, H),       // U+2531 ┱
    Orth(N, H, H, L),       // U+2532 ┲
    Orth(N, H, H, H),       // U+2533 ┳
    Orth(L, L, N, L),       // U+2534 ┴
    Orth(L, L, N, H),       // U+2535 ┵
    Orth(L, H, N, L),       // U+2536 ┶
    Orth(L, H, N, H),       // U+2537 ┷
    Orth(H, L, N, L),       // U+2538 ┸
    Orth(H, L, N, H),       // U+2539 ┹
    Orth(H, H, N, L),       // U+253A ┺
    Orth(H, H, N, H),       // U+253B ┻
    Orth(L, L, L, L),       // U+253C ┼
    Orth(L, L, L, H),       // U+253D ┽
    Orth(L, H, L, L),       // U+253E ┾
    Orth(L, H, L, H),       // U+253F ┿
    Orth(H, L, L, L),       // U+2540 ╀
    Orth(L, L, H, L),       // U+2541 ╁
    Orth(H, L, H, L),       // U+2542 ╂
    Orth(H, L, L, H),       // U+2543 ╃
    Orth(H, H, L, L),       // U+2544 ╄
    Orth(L, L, H, H),       // U+2545 ╅
    Orth(L, H, H, L),       // U+2546 ╆
    Orth(H, H, L, H),       // U+2547 ╇
    Orth(L, H, H, H),       // U+2548 ╈
    Orth(H, L, H, H),       // U+2549 ╉
    Orth(H, H, H, L),       // U+254A ╊
    Orth(H, H, H, H),       // U+254B ╋
    Dash(false, false, 2),  // U+254C ╌
    Dash(false, true, 2),   // U+254D ╍
    Dash(true, false, 2),   // U+254E ╎
    Dash(true, true, 2),    // U+254F ╏
    Orth(N, D, N, D),       // U+2550 ═
    Orth(D, N, D, N),       // U+2551 ║
    Orth(N, D, L, N),       // U+2552 ╒
    Orth(N, L, D, N),       // U+2553 ╓
    Orth(N, D, D, N),       // U+2554 ╔
    Orth(N, N, L, D),       // U+2555 ╕
    Orth(N, N, D, L),       // U+2556 ╖
    Orth(N, N, D, D),       // U+2557 ╗
    Orth(L, D, N, N),       // U+2558 ╘
    Orth(D, L, N, N),       // U+2559 ╙
    Orth(D, D, N, N),       // U+255A ╚
    Orth(L, N, N, D),       // U+255B ╛
    Orth(D, N, N, L),       // U+255C ╜
    Orth(D, N, N, D),       // U+255D ╝
    Orth(L, D, L, N),       // U+255E ╞
    Orth(D, L, D, N),       // U+255F ╟
    Orth(D, D, D, N),       // U+2560 ╠
    Orth(L, N, L, D),       // U+2561 ╡
    Orth(D, N, D, L),       // U+2562 ╢
    Orth(D, N, D, D),       // U+2563 ╣
    Orth(N, D, L, D),       // U+2564 ╤
    Orth(N, L, D, L),       // U+2565 ╥
    Orth(N, D, D, D),       // U+2566 ╦
    Orth(L, D, N, D),       // U+2567 ╧
    Orth(D, L, N, L),       // U+2568 ╨
    Orth(D, D, N, D),       // U+2569 ╩
    Orth(L, D, L, D),       // U+256A ╪
    Orth(D, L, D, L),       // U+256B ╫
    Orth(D, D, D, D),       // U+256C ╬
    Arc(1, 1),              // U+256D ╭
    Arc(-1, 1),             // U+256E ╮
    Arc(-1, -1),            // U+256F ╯
    Arc(1, -1),             // U+2570 ╰
    Diag(true, false),      // U+2571 ╱
    Diag(false, true),      // U+2572 ╲
    Diag(true, true),       // U+2573 ╳
    Orth(N, N, N, L),       // U+2574 ╴
    Orth(L, N, N, N),       // U+2575 ╵
    Orth(N, L, N, N),       // U+2576 ╶
    Orth(N, N, L, N),       // U+2577 ╷
    Orth(N, N, N, H),       // U+2578 ╸
    Orth(H, N, N, N),       // U+2579 ╹
    Orth(N, H, N, N),       // U+257A ╺
    Orth(N, N, H, N),       // U+257B ╻
    Orth(N, H, N, L),       // U+257C ╼
    Orth(L, N, H, N),       // U+257D ╽
    Orth(N, L, N, H),       // U+257E ╾
    Orth(H, N, L, N),       // U+257F ╿
];

struct BoxCtx {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    light: i32,
    heavy: i32,
    color: u32,
}

fn double_pair(dim: i32, dt: i32) -> (i32, i32) {
    if dim <= dt * 2 {
        return (0, (dim - dt).max(0));
    }
    let max_gap = (dim - 2 * dt - 2).max(1);
    let mut gap = (dt * 2).min(max_gap).max(1);
    if (gap & 1) != (dim & 1) {
        if gap > dt + 1 {
            gap -= 1;
        } else if gap < max_gap {
            gap += 1;
        } else if gap > 1 {
            gap -= 1;
        }
    }
    let first = (dim - 2 * dt - gap).max(0) / 2;
    let second = (first + dt + gap).min(dim - dt);
    (first, second)
}

impl BoxCtx {
    fn fill_axis(&self, cv: &mut Canvas, swap: bool, a0: i32, b0: i32, da: i32, db: i32) {
        if swap {
            cv.fill(self.x + b0, self.y + a0, db, da, self.color);
        } else {
            cv.fill(self.x + a0, self.y + b0, da, db, self.color);
        }
    }

    fn single_axis(&self, cv: &mut Canvas, neg: Arm, pos: Arm, c_neg: Arm, c_pos: Arm, swap: bool) {
        let (len, clen) = if swap { (self.h, self.w) } else { (self.w, self.h) };
        let thick = |a: Arm| match a {
            N => 0,
            L | D => self.light,
            H => self.heavy,
        };
        let (nt, pt) = (thick(neg), thick(pos));
        if nt == 0 && pt == 0 {
            return;
        }
        let c_max = thick(c_neg).max(thick(c_pos));
        let b_neg = (clen - nt) / 2;
        let b_pos = (clen - pt) / 2;
        if c_max > 0 {
            if nt > 0 && pt > 0 && nt == pt {
                self.fill_axis(cv, swap, 0, b_neg, len, nt);
            } else {
                let j0 = (len - c_max) / 2;
                let j1 = j0 + c_max;
                if nt > 0 {
                    self.fill_axis(cv, swap, 0, b_neg, j1, nt);
                }
                if pt > 0 {
                    self.fill_axis(cv, swap, j0, b_pos, len - j0, pt);
                }
            }
        } else if nt > 0 && pt > 0 {
            if nt == pt {
                self.fill_axis(cv, swap, 0, b_neg, len, nt);
            } else {
                let mid = len / 2;
                self.fill_axis(cv, swap, 0, b_neg, mid, nt);
                self.fill_axis(cv, swap, mid, b_pos, len - mid, pt);
            }
        } else if nt > 0 {
            self.fill_axis(cv, swap, 0, b_neg, (len + 1) / 2, nt);
        } else {
            self.fill_axis(cv, swap, len / 2, b_pos, len - len / 2, pt);
        }
    }

    fn double_axis(&self, cv: &mut Canvas, neg: Arm, pos: Arm, c_neg: Arm, c_pos: Arm, swap: bool) {
        let dt = self.light;
        let (len, clen) = if swap { (self.h, self.w) } else { (self.w, self.h) };
        let (c0, c1) = double_pair(clen, dt);
        let (m0, m1) = double_pair(len, dt);
        let sc = (clen - dt) / 2;
        let sm = (len - dt) / 2;

        if neg == D && pos == D {
            for (c_pos_bar, cross_arm) in [(c0, c_neg), (c1, c_pos)] {
                if cross_arm != D {
                    self.fill_axis(cv, swap, 0, c_pos_bar, len, dt);
                } else {
                    self.fill_axis(cv, swap, 0, c_pos_bar, m0 + dt, dt);
                    self.fill_axis(cv, swap, m1, c_pos_bar, len - m1, dt);
                }
            }
        } else if neg == D {
            for (c_pos_bar, same_side, opp_side) in [(c0, c_neg, c_pos), (c1, c_pos, c_neg)] {
                let end = if same_side == D {
                    m0 + dt
                } else if opp_side == D {
                    m1 + dt
                } else {
                    sm + dt
                };
                self.fill_axis(cv, swap, 0, c_pos_bar, end, dt);
            }
        } else if pos == D {
            for (c_pos_bar, same_side, opp_side) in [(c0, c_neg, c_pos), (c1, c_pos, c_neg)] {
                let start = if same_side == D {
                    m1
                } else if opp_side == D {
                    m0
                } else {
                    sm
                };
                self.fill_axis(cv, swap, start, c_pos_bar, len - start, dt);
            }
        }

        if neg == L && pos == L {
            self.fill_axis(cv, swap, 0, sc, len, dt);
        } else if neg == L {
            let end = if c_neg == D && c_pos == D { m0 + dt } else { m1 + dt };
            self.fill_axis(cv, swap, 0, sc, end, dt);
        } else if pos == L {
            let start = if c_neg == D && c_pos == D { m1 } else { m0 };
            self.fill_axis(cv, swap, start, sc, len - start, dt);
        }
    }

    fn dashes(&self, cv: &mut Canvas, vert: bool, count: i32, thick: i32) {
        let (len, clen) = if vert { (self.h, self.w) } else { (self.w, self.h) };
        let b0 = (clen - thick) / 2;
        for i in 0..count {
            let s0 = i * len / count;
            let s1 = (i + 1) * len / count;
            let seg = s1 - s0;
            let gap = if seg <= 1 { 0 } else { (seg / 3).max(1) };
            let g0 = gap / 2;
            let g1 = gap - g0;
            let d0 = s0 + g0;
            let d1 = (s1 - g1).max(d0 + 1).min(s1);
            self.fill_axis(cv, vert, d0, b0, d1 - d0, thick);
        }
    }

    fn aa_cov(&self, cv: &mut Canvas, polys: &[Vec<Pt>]) {
        if let Some((bx, by, bw, bh, cov)) = aa_coverage(polys, self.w, self.h) {
            for yy in 0..bh {
                for xx in 0..bw {
                    let a = cov[(yy * bw + xx) as usize] as u32;
                    if a != 0 {
                        cv.blend(self.x + bx + xx, self.y + by + yy, self.color, a);
                    }
                }
            }
        }
    }

    fn arc(&self, cv: &mut Canvas, hd: i32, vd: i32) {
        let sx = (self.w - self.light) / 2;
        let sy = (self.h - self.light) / 2;
        let ht = self.light as f64 * 0.5;
        let xc = sx as f64 + ht;
        let yc = sy as f64 + ht;
        let r = (xc.min(self.w as f64 - xc) - 1.0)
            .min(yc - 1.0)
            .min(self.h as f64 - yc - 1.0)
            .max(0.0);
        let ro = r + ht;
        let ri = (r - ht).max(0.0);
        let ax = xc + hd as f64 * r;
        let ay = yc + vd as f64 * r;
        let ex = if hd > 0 { self.w as f64 } else { 0.0 };
        let ey = if vd > 0 { self.h as f64 } else { 0.0 };
        let n = ((ro * 1.5).ceil() as usize).clamp(8, 64);

        let mut poly = Vec::with_capacity(2 * n + 6);
        poly.push((xc - hd as f64 * ht, ey));
        for i in 0..=n {
            let t = std::f64::consts::FRAC_PI_2 * i as f64 / n as f64;
            poly.push((ax - hd as f64 * ro * t.cos(), ay - vd as f64 * ro * t.sin()));
        }
        poly.push((ex, yc - vd as f64 * ht));
        poly.push((ex, yc + vd as f64 * ht));
        for i in (0..=n).rev() {
            let t = std::f64::consts::FRAC_PI_2 * i as f64 / n as f64;
            poly.push((ax - hd as f64 * ri * t.cos(), ay - vd as f64 * ri * t.sin()));
        }
        poly.push((xc + hd as f64 * ht, ey));
        self.aa_cov(cv, &[poly]);
    }

    fn diag(&self, cv: &mut Canvas, ur_ll: bool, ul_lr: bool) {
        let mut polys = Vec::new();
        if ur_ll {
            polys.extend(stroke(&[(0.0, self.h as f64), (self.w as f64, 0.0)], false, self.light as f64, 3, 1));
        }
        if ul_lr {
            polys.extend(stroke(&[(0.0, 0.0), (self.w as f64, self.h as f64)], false, self.light as f64, 3, 1));
        }
        self.aa_cov(cv, &polys);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn box_char_covers_entire_block_only() {
        for cp in 0x2500u32..=0x257F {
            let ch = char::from_u32(cp).unwrap();
            let mut buf = vec![0x112233u32; 16 * 33];
            let mut cv = Canvas::new(16, 33, &mut buf);
            assert!(cv.box_char(ch, 0, 0, 16, 33, 0xffffff), "missing box char U+{cp:04X}");
            assert!(buf.iter().any(|&p| p != 0x112233), "U+{cp:04X} drew no pixels");
        }
        for ch in [' ', 'A', '\u{24FF}', '\u{2580}', '\u{2588}'] {
            let mut buf = vec![0x112233u32; 16 * 33];
            let mut cv = Canvas::new(16, 33, &mut buf);
            assert!(!cv.box_char(ch, 0, 0, 16, 33, 0xffffff));
            assert!(buf.iter().all(|&p| p == 0x112233));
        }
        // Tiny/degenerate cell sizes must never panic.
        for (w, h) in [(0, 0), (1, 1), (2, 2), (3, 4), (4, 6)] {
            let mut buf = vec![0u32; (w.max(1) * h.max(1)) as usize];
            let mut cv = Canvas::new(w.max(1), h.max(1), &mut buf);
            for cp in 0x2500u32..=0x257F {
                assert!(cv.box_char(char::from_u32(cp).unwrap(), 0, 0, w, h, 0xffffff));
            }
        }
    }

    #[test]
    fn box_char_edges_connect_across_scales() {
        let bg = 0x16181du32;
        let fg = 0xd8dde6u32;
        for (w, h) in [(8, 17), (16, 33), (23, 49), (31, 65)] {
            // Light box: ┌─┐ / │ │ / └─┘
            let mut buf = vec![bg; (w * 3 * h * 3) as usize];
            let mut cv = Canvas::new(w * 3, h * 3, &mut buf);
            let grid = [['┌', '─', '┐'], ['│', ' ', '│'], ['└', '─', '┘']];
            for (r, row) in grid.iter().enumerate() {
                for (c, &ch) in row.iter().enumerate() {
                    cv.box_char(ch, c as i32 * w, r as i32 * h, w, h, fg);
                }
            }
            // Find unbroken vertical line on left border (within cell col 0) spanning top bar to bottom bar
            let left_bar_xs: Vec<i32> = (0..w).filter(|&x| buf[(h * w * 3 + x) as usize] == fg).collect();
            assert!(!left_bar_xs.is_empty(), "no vertical bar pixels at {w}x{h}");
            let top_bar_ys: Vec<i32> = (0..h).filter(|&y| buf[(y * w * 3 + w + w / 2) as usize] == fg).collect();
            let bot_bar_ys: Vec<i32> = (2 * h..3 * h).filter(|&y| buf[(y * w * 3 + w + w / 2) as usize] == fg).collect();
            assert!(!top_bar_ys.is_empty() && !bot_bar_ys.is_empty());
            for &x in &left_bar_xs {
                for y in top_bar_ys[0]..=*bot_bar_ys.last().unwrap() {
                    assert_eq!(buf[(y * w * 3 + x) as usize], fg, "gap at ({x}, {y}) for {w}x{h}");
                }
            }
            // Unbroken horizontal line across top border from left_bar_xs[0] to right border
            let right_bar_xs: Vec<i32> = (2 * w..3 * w).filter(|&x| buf[(h * w * 3 + x) as usize] == fg).collect();
            assert!(!right_bar_xs.is_empty());
            for &y in &top_bar_ys {
                for x in left_bar_xs[0]..=*right_bar_xs.last().unwrap() {
                    assert_eq!(buf[(y * w * 3 + x) as usize], fg, "h-gap at ({x}, {y}) for {w}x{h}");
                }
            }

            // Rounded corners match ─ and │ seamlessly at cell boundaries
            let mut rbuf = vec![bg; (w * 3 * h * 2) as usize];
            let mut rcv = Canvas::new(w * 3, h * 2, &mut rbuf);
            rcv.box_char('╭', 0, 0, w, h, fg);
            rcv.box_char('─', w, 0, w, h, fg);
            rcv.box_char('╮', 2 * w, 0, w, h, fg);
            rcv.box_char('│', 0, h, w, h, fg);
            rcv.box_char('│', 2 * w, h, w, h, fg);
            for y in 0..h {
                assert_eq!(
                    rbuf[(y * w * 3 + (w - 1)) as usize],
                    rbuf[(y * w * 3 + w) as usize],
                    "╭/─ seam mismatch at y={y} for {w}x{h}"
                );
                assert_eq!(
                    rbuf[(y * w * 3 + (2 * w - 1)) as usize],
                    rbuf[(y * w * 3 + 2 * w) as usize],
                    "─/╮ seam mismatch at y={y} for {w}x{h}"
                );
            }
            for x in 0..w {
                assert_eq!(
                    rbuf[((h - 1) * w * 3 + x) as usize],
                    rbuf[(h * w * 3 + x) as usize],
                    "╭/│ seam mismatch at x={x} for {w}x{h}"
                );
                assert_eq!(
                    rbuf[((h - 1) * w * 3 + 2 * w + x) as usize],
                    rbuf[(h * w * 3 + 2 * w + x) as usize],
                    "╮/│ seam mismatch at x={x} for {w}x{h}"
                );
            }

            // Double box: ╔═╗ / ║ ║ / ╚═╝ has two distinct parallel unbroken lines
            let mut dbuf = vec![bg; (w * 3 * h * 3) as usize];
            let mut dcv = Canvas::new(w * 3, h * 3, &mut dbuf);
            let dgrid = [['╔', '═', '╗'], ['║', ' ', '║'], ['╚', '═', '╝']];
            for (r, row) in dgrid.iter().enumerate() {
                for (c, &ch) in row.iter().enumerate() {
                    dcv.box_char(ch, c as i32 * w, r as i32 * h, w, h, fg);
                }
            }
            let d_xs: Vec<i32> = (0..w).filter(|&x| dbuf[(h * w * 3 + x) as usize] == fg).collect();
            let d_gap_x = (d_xs[0]..*d_xs.last().unwrap()).any(|x| dbuf[(h * w * 3 + x) as usize] == bg);
            assert!(d_gap_x, "double vertical lacks inner gap at {w}x{h}");
            for &x in &d_xs {
                // Verify inner & outer vertical bars connect across row boundaries 0->1 and 1->2
                assert_eq!(dbuf[((h - 1) * w * 3 + x) as usize], fg);
                assert_eq!(dbuf[(h * w * 3 + x) as usize], fg);
                assert_eq!(dbuf[((2 * h - 1) * w * 3 + x) as usize], fg);
                assert_eq!(dbuf[(2 * h * w * 3 + x) as usize], fg);
            }

            // Mixed light/heavy and single/double junctions connect cleanly at cell edges
            let mut mbuf = vec![bg; (w * 3 * h * 3) as usize];
            let mut mcv = Canvas::new(w * 3, h * 3, &mut mbuf);
            let mgrid = [['┍', '━', '┑'], ['│', ' ', '│'], ['┕', '━', '┙']];
            for (r, row) in mgrid.iter().enumerate() {
                for (c, &ch) in row.iter().enumerate() {
                    mcv.box_char(ch, c as i32 * w, r as i32 * h, w, h, fg);
                }
            }
            for x in 0..w {
                assert_eq!(mbuf[((h - 1) * w * 3 + x) as usize], mbuf[(h * w * 3 + x) as usize]);
                assert_eq!(mbuf[((2 * h - 1) * w * 3 + x) as usize], mbuf[(2 * h * w * 3 + x) as usize]);
            }
            for y in 0..h {
                assert_eq!(mbuf[(y * w * 3 + (w - 1)) as usize], mbuf[(y * w * 3 + w) as usize]);
            }
        }
    }
}
