// SPDX-License-Identifier: MIT
//! Core fonts. The server has no bitmap fonts: it offers the usual XLFD
//! names (misc-fixed, helvetica, times, courier, lucida, DejaVu ...) at any
//! of a range of sizes, all drawn from twelve embedded DejaVu faces (Sans,
//! Sans Mono and Serif; regular, bold, slanted, bold slanted). Metrics are
//! those of an X pixel; glyphs are rasterized at device resolution, so the
//! text of xterm or an Xaw program is as sharp as the display allows.

use crate::draw::DEFAULT_FONT;
use crate::proto::*;
use crate::raster::{Paint, Src};
use crate::server::{latin1, need, Server};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

pub const FACES: [&[u8]; 12] = [
    include_bytes!("../fonts/DejaVuSans.ttf"),
    include_bytes!("../fonts/DejaVuSans-Bold.ttf"),
    include_bytes!("../fonts/DejaVuSans-Oblique.ttf"),
    include_bytes!("../fonts/DejaVuSans-BoldOblique.ttf"),
    include_bytes!("../fonts/DejaVuSansMono.ttf"),
    include_bytes!("../fonts/DejaVuSansMono-Bold.ttf"),
    include_bytes!("../fonts/DejaVuSansMono-Oblique.ttf"),
    include_bytes!("../fonts/DejaVuSansMono-BoldOblique.ttf"),
    include_bytes!("../fonts/DejaVuSerif.ttf"),
    include_bytes!("../fonts/DejaVuSerif-Bold.ttf"),
    include_bytes!("../fonts/DejaVuSerif-Italic.ttf"),
    include_bytes!("../fonts/DejaVuSerif-BoldItalic.ttf"),
];

const SANS: u8 = 0;
const MONO: u8 = 4;
const SERIF: u8 = 8;

/// family: (foundry, family, faces, spacing, slant letter)
const FAMILIES: [(&str, &str, u8, char, char); 12] = [
    ("misc", "fixed", MONO, 'c', 'o'),
    ("adobe", "helvetica", SANS, 'p', 'o'),
    ("adobe", "times", SERIF, 'p', 'i'),
    ("adobe", "new century schoolbook", SERIF, 'p', 'i'),
    ("adobe", "courier", MONO, 'm', 'o'),
    ("b&h", "lucida", SANS, 'p', 'i'),
    ("b&h", "lucidabright", SERIF, 'p', 'i'),
    ("b&h", "lucidatypewriter", MONO, 'm', 'o'),
    ("bitstream", "charter", SERIF, 'p', 'i'),
    ("misc", "dejavu sans", SANS, 'p', 'o'),
    ("misc", "dejavu sans mono", MONO, 'm', 'o'),
    ("misc", "dejavu serif", SERIF, 'p', 'i'),
];

/// the classic aliases of misc-fixed: name, width, height, bold
const CELL_ALIASES: [(&str, i32, i32, bool); 20] = [
    ("5x7", 5, 7, false),
    ("5x8", 5, 8, false),
    ("6x9", 6, 9, false),
    ("6x10", 6, 10, false),
    ("6x12", 6, 12, false),
    ("6x13", 6, 13, false),
    ("6x13bold", 6, 13, true),
    ("7x13", 7, 13, false),
    ("7x13bold", 7, 13, true),
    ("7x14", 7, 14, false),
    ("7x14bold", 7, 14, true),
    ("8x13", 8, 13, false),
    ("8x13bold", 8, 13, true),
    ("8x16", 8, 16, false),
    ("9x15", 9, 15, false),
    ("9x15bold", 9, 15, true),
    ("9x18", 9, 18, false),
    ("9x18bold", 9, 18, true),
    ("10x20", 10, 20, false),
    ("12x24", 12, 24, false),
];

#[derive(Clone, Copy, Debug)]
pub struct Spec {
    pub face: u8,
    pub px: i32,
    pub spacing: char,
    pub cell_w: i32, // monospaced: every character this wide
    pub ascent: i32,
    pub descent: i32,
    pub em: f32, // the size the face is drawn at, in X pixels
    pub unicode: bool,
    pub symbol: bool, // Adobe's Symbol encoding (adobe-fontspecific)
}

/// Adobe's Symbol encoding from 0x20, in Unicode (0: no character). Its
/// own private-use pieces are given their nearest standard characters.
const SYMBOL: [u16; 224] = [
    0x0020, 0x0021, 0x2200, 0x0023, 0x2203, 0x0025, 0x0026, 0x220B, 0x0028, 0x0029, 0x2217, 0x002B, 0x002C, 0x2212, 0x002E, 0x002F,
    0x0030, 0x0031, 0x0032, 0x0033, 0x0034, 0x0035, 0x0036, 0x0037, 0x0038, 0x0039, 0x003A, 0x003B, 0x003C, 0x003D, 0x003E, 0x003F,
    0x2245, 0x0391, 0x0392, 0x03A7, 0x0394, 0x0395, 0x03A6, 0x0393, 0x0397, 0x0399, 0x03D1, 0x039A, 0x039B, 0x039C, 0x039D, 0x039F,
    0x03A0, 0x0398, 0x03A1, 0x03A3, 0x03A4, 0x03A5, 0x03C2, 0x03A9, 0x039E, 0x03A8, 0x0396, 0x005B, 0x2234, 0x005D, 0x22A5, 0x005F,
    0x203E, 0x03B1, 0x03B2, 0x03C7, 0x03B4, 0x03B5, 0x03C6, 0x03B3, 0x03B7, 0x03B9, 0x03D5, 0x03BA, 0x03BB, 0x03BC, 0x03BD, 0x03BF,
    0x03C0, 0x03B8, 0x03C1, 0x03C3, 0x03C4, 0x03C5, 0x03D6, 0x03C9, 0x03BE, 0x03C8, 0x03B6, 0x007B, 0x007C, 0x007D, 0x223C, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0x20AC, 0x03D2, 0x2032, 0x2264, 0x2044, 0x221E, 0x0192, 0x2663, 0x2666, 0x2665, 0x2660, 0x2194, 0x2190, 0x2191, 0x2192, 0x2193,
    0x00B0, 0x00B1, 0x2033, 0x2265, 0x00D7, 0x221D, 0x2202, 0x2022, 0x00F7, 0x2260, 0x2261, 0x2248, 0x2026, 0x23D0, 0x23AF, 0x21B5,
    0x2135, 0x2111, 0x211C, 0x2118, 0x2297, 0x2295, 0x2205, 0x2229, 0x222A, 0x2283, 0x2287, 0x2284, 0x2282, 0x2286, 0x2208, 0x2209,
    0x2220, 0x2207, 0x00AE, 0x00A9, 0x2122, 0x220F, 0x221A, 0x22C5, 0x00AC, 0x2227, 0x2228, 0x21D4, 0x21D0, 0x21D1, 0x21D2, 0x21D3,
    0x25CA, 0x27E8, 0x00AE, 0x00A9, 0x2122, 0x2211, 0x239B, 0x239C, 0x239D, 0x23A1, 0x23A2, 0x23A3, 0x23A7, 0x23A8, 0x23A9, 0x23AA,
    0, 0x27E9, 0x222B, 0x2320, 0x23AE, 0x2321, 0x239E, 0x239F, 0x23A0, 0x23A4, 0x23A5, 0x23A6, 0x23AB, 0x23AC, 0x23AD, 0,
];

/// The character a font's code stands for.
fn char_of(s: &Spec, code: u32) -> Option<char> {
    if !s.symbol {
        return char::from_u32(code);
    }
    let u = *SYMBOL.get(code.checked_sub(0x20)? as usize)?;
    if u == 0 {
        None
    } else {
        char::from_u32(u as u32)
    }
}

#[derive(Clone, Copy, Default)]
pub struct CharInfo {
    pub lb: i16,
    pub rb: i16,
    pub w: i16,
    pub asc: i16,
    pub desc: i16,
}

pub struct Font {
    pub name: String,
    pub spec: Option<Spec>, // None: the cursor font
    metrics: RefCell<HashMap<u32, Option<CharInfo>>>,
}

impl Font {
    pub fn is_cursor(&self) -> bool {
        self.spec.is_none()
    }
}

struct Bitmap {
    xmin: i32,
    ymin: i32,
    w: i32,
    h: i32,
    a: Vec<u8>,
}

pub struct Catalog {
    faces: Vec<fontdue::Font>,
    names: Vec<(String, Spec)>,
    glyphs: RefCell<HashMap<(u8, u32, u32), Rc<Bitmap>>>,
}

fn pt10(px: i32, res: i32) -> i32 {
    ((px * 72 * 10) as f32 / res as f32 / 10.0).round() as i32 * 10
}

impl Catalog {
    pub fn new() -> Catalog {
        let faces = FACES
            .iter()
            .map(|b| fontdue::Font::from_bytes(*b, fontdue::FontSettings::default()).expect("embedded font"))
            .collect();
        let mut c = Catalog { faces, names: Vec::new(), glyphs: RefCell::new(HashMap::new()) };
        c.build_names();
        c
    }

    fn mono_cell(&self, face: u8, w: i32, h: i32) -> (f32, i32, i32) {
        // the largest size whose advance and height fit the cell
        let f = &self.faces[face as usize];
        let adv = f.metrics('M', 100.0).advance_width / 100.0;
        let lm = f.horizontal_line_metrics(100.0).unwrap();
        let tall = (lm.ascent - lm.descent) / 100.0;
        let em = (h as f32 / tall).min(w as f32 / adv);
        let desc = h / 5;
        (em, h - desc, desc)
    }

    fn spec(&self, face: u8, px: i32, spacing: char, cell_w: i32, unicode: bool) -> Spec {
        if spacing == 'c' {
            let (em, ascent, descent) = self.mono_cell(face, cell_w, px);
            return Spec { face, px, spacing, cell_w, ascent, descent, em, unicode, symbol: false };
        }
        let f = &self.faces[face as usize];
        let lm = f.horizontal_line_metrics(px as f32).unwrap();
        let cell_w = if spacing == 'm' { f.metrics('M', px as f32).advance_width.round() as i32 } else { 0 };
        Spec {
            face,
            px,
            spacing,
            cell_w,
            ascent: lm.ascent.round() as i32,
            descent: (-lm.descent).round() as i32,
            em: px as f32,
            unicode,
            symbol: false,
        }
    }

    fn build_names(&mut self) {
        let mut sizes: Vec<i32> = (6..=40).collect();
        sizes.extend([48, 56, 64, 72]);
        let mut seen = HashSet::new();
        let mut names = Vec::new();
        let mut add = |n: String, s: Spec, names: &mut Vec<(String, Spec)>| {
            if seen.insert(n.clone()) {
                names.push((n, s));
            }
        };
        for enc in ["iso8859-1", "iso10646-1"] {
            let uni = enc != "iso8859-1";
            for &(foundry, family, base, spacing, slant) in FAMILIES.iter().skip(1) {
                for &px in &sizes {
                    for bold in [false, true] {
                        for sl in [false, true] {
                            let face = base + bold as u8 + 2 * sl as u8;
                            let spec = self.spec(face, px, spacing, 0, uni);
                            let avg = if spacing == 'm' { spec.cell_w * 10 } else { (px as f32 * 0.55).round() as i32 * 10 };
                            let wt = if bold { "bold" } else { "medium" };
                            let s = if sl { slant } else { 'r' };
                            for res in [75, 100] {
                                add(
                                    format!("-{foundry}-{family}-{wt}-{s}-normal--{px}-{}-{res}-{res}-{spacing}-{avg}-{enc}", pt10(px, res)),
                                    spec,
                                    &mut names,
                                );
                            }
                        }
                    }
                }
            }
            // misc-fixed: character cells, normal and semicondensed widths
            for &(name, w, h, _) in CELL_ALIASES.iter() {
                let sw = if name.starts_with("6x13") { "semicondensed" } else { "normal" };
                for bold in [false, true] {
                    let spec = self.spec(MONO + bold as u8, h, 'c', w, uni);
                    let wt = if bold { "bold" } else { "medium" };
                    add(format!("-misc-fixed-{wt}-r-{sw}--{h}-{}-75-75-c-{}-{enc}", pt10(h, 75), w * 10), spec, &mut names);
                }
            }
            for &px in &sizes {
                for (sw, k) in [("normal", 0.54), ("semicondensed", 0.46)] {
                    let w = ((px as f32 * k).round() as i32).max(3);
                    for bold in [false, true] {
                        let spec = self.spec(MONO + bold as u8, px, 'c', w, uni);
                        let wt = if bold { "bold" } else { "medium" };
                        add(format!("-misc-fixed-{wt}-r-{sw}--{px}-{}-75-75-c-{}-{enc}", pt10(px, 75), w * 10), spec, &mut names);
                    }
                }
            }
        }
        // Symbol: Greek and mathematics (xcalc's keys), from DejaVu Sans
        for &px in &sizes {
            let spec = Spec { symbol: true, ..self.spec(SANS, px, 'p', 0, false) };
            let avg = (px as f32 * 0.55).round() as i32 * 10;
            for res in [75, 100] {
                add(format!("-adobe-symbol-medium-r-normal--{px}-{}-{res}-{res}-p-{avg}-adobe-fontspecific", pt10(px, res)), spec, &mut names);
            }
        }
        self.names = names;
    }

    fn alias(&self, name: &str) -> Option<String> {
        let n = name.to_ascii_lowercase();
        if n == "fixed" {
            return Some("-misc-fixed-medium-r-semicondensed--13-120-75-75-c-60-iso8859-1".into());
        }
        if n == "variable" {
            return Some("-adobe-helvetica-bold-r-normal--12-120-75-75-p-70-iso8859-1".into());
        }
        let &(an, w, h, bold) = CELL_ALIASES.iter().find(|a| a.0 == n)?;
        let sw = if an.starts_with("6x13") { "semicondensed" } else { "normal" };
        let wt = if bold { "bold" } else { "medium" };
        Some(format!("-misc-fixed-{wt}-r-{sw}--{h}-{}-75-75-c-{}-iso8859-1", pt10(h, 75), w * 10))
    }

    /// Names matching an XLFD pattern (* and ?, any case), at most max.
    pub fn list(&self, pattern: &str, max: usize) -> Vec<String> {
        let p = pattern.to_ascii_lowercase();
        let mut out = Vec::new();
        for a in ["fixed", "variable", "cursor", "nil2"].iter().chain(CELL_ALIASES.iter().map(|a| &a.0)) {
            if out.len() < max && glob(p.as_bytes(), a.as_bytes()) {
                out.push(a.to_string());
            }
        }
        for (n, _) in &self.names {
            if out.len() >= max {
                break;
            }
            if glob(p.as_bytes(), n.as_bytes()) {
                out.push(n.clone());
            }
        }
        out
    }

    pub fn open(&self, name: &str) -> Option<Font> {
        let lower = name.to_ascii_lowercase();
        if lower == "cursor" {
            return Some(Font { name: "cursor".into(), spec: None, metrics: RefCell::new(HashMap::new()) });
        }
        if lower == "nil2" {
            // xterm's blank pointer: a font of tiny empty cells
            let spec = Spec { face: MONO, px: 2, spacing: 'c', cell_w: 1, ascent: 2, descent: 0, em: 0.5, unicode: false, symbol: false };
            return Some(Font { name: "-misc-nil-medium-r-normal--2-20-75-75-c-10-misc-fontspecific".into(), spec: Some(spec), metrics: RefCell::new(HashMap::new()) });
        }
        let target = self.alias(&lower).unwrap_or(lower);
        let (n, s) = self.names.iter().find(|(n, _)| glob(target.as_bytes(), n.as_bytes()))?;
        Some(Font { name: n.clone(), spec: Some(*s), metrics: RefCell::new(HashMap::new()) })
    }

    /// The face that has character c, starting with the font's own.
    fn face_for(&self, face: u8, c: char) -> Option<u8> {
        let style = face % 4;
        let order = [face, MONO + style, SANS + style, SERIF + style, MONO, SANS];
        order.into_iter().find(|&f| self.faces[f as usize].lookup_glyph_index(c) != 0)
    }

    pub fn info(&self, f: &Font, code: u32) -> Option<CharInfo> {
        let s = f.spec?;
        if let Some(v) = f.metrics.borrow().get(&code) {
            return *v;
        }
        let c = char_of(&s, code)?;
        let v = if !s.unicode && code > 255 {
            None
        } else if s.spacing != 'p' {
            Some(CharInfo { lb: 0, rb: s.cell_w as i16, w: s.cell_w as i16, asc: s.ascent as i16, desc: s.descent as i16 })
        } else {
            self.face_for(s.face, c).map(|face| {
                let m = self.faces[face as usize].metrics(c, s.em);
                CharInfo {
                    lb: m.xmin as i16,
                    rb: (m.xmin + m.width as i32) as i16,
                    w: m.advance_width.round() as i16,
                    asc: (m.ymin + m.height as i32) as i16,
                    desc: (-m.ymin) as i16,
                }
            })
        };
        f.metrics.borrow_mut().insert(code, v);
        v
    }

    fn glyph(&self, face: u8, em: f32, c: char) -> Rc<Bitmap> {
        let key = (face, em.to_bits(), c as u32);
        if let Some(g) = self.glyphs.borrow().get(&key) {
            return g.clone();
        }
        let (m, a) = self.faces[face as usize].rasterize(c, em);
        let g = Rc::new(Bitmap { xmin: m.xmin, ymin: m.ymin, w: m.width as i32, h: m.height as i32, a });
        self.glyphs.borrow_mut().insert(key, g.clone());
        g
    }

    /// Lay out code points from pen (x, y) in X pixels; returns the device
    /// coverage box and its coverage, and the pen's end.
    fn coverage(&self, f: &Font, s: i32, x: i32, y: i32, text: &[u32]) -> (Option<(i32, i32, i32, i32, Vec<u8>)>, i32) {
        let Some(sp) = f.spec else { return (None, x) };
        let mut pen = x;
        let mut pieces = Vec::new();
        for &code in text {
            let Some(ci) = self.info(f, code) else { continue };
            if let Some(c) = char_of(&sp, code) {
                if let Some(face) = self.face_for(sp.face, c) {
                    let em = sp.em * s as f32;
                    let g = self.glyph(face, em, c);
                    // a monospaced glyph sits in the middle of its cell
                    let off = if sp.spacing == 'p' {
                        0.0
                    } else {
                        let adv = self.faces[face as usize].metrics(c, em).advance_width;
                        ((sp.cell_w * s) as f32 - adv) / 2.0
                    };
                    let gx = pen * s + off.round() as i32 + g.xmin;
                    let gy = y * s - (g.ymin + g.h);
                    let cell = if sp.spacing == 'c' {
                        Some([pen * s, (y - sp.ascent) * s, (pen + sp.cell_w) * s, (y + sp.descent) * s])
                    } else {
                        None
                    };
                    pieces.push((gx, gy, g, cell));
                }
            }
            pen += ci.w as i32;
        }
        if pieces.is_empty() {
            return (None, pen);
        }
        let x0 = pieces.iter().map(|p| p.0).min().unwrap();
        let y0 = pieces.iter().map(|p| p.1).min().unwrap();
        let x1 = pieces.iter().map(|p| p.0 + p.2.w).max().unwrap();
        let y1 = pieces.iter().map(|p| p.1 + p.2.h).max().unwrap();
        let (bw, bh) = (x1 - x0, y1 - y0);
        if bw <= 0 || bh <= 0 {
            return (None, pen);
        }
        let mut cov = vec![0u8; (bw * bh) as usize];
        for (gx, gy, g, cell) in pieces {
            for r in 0..g.h {
                for c in 0..g.w {
                    let (dx, dy) = (gx + c, gy + r);
                    if let Some(cl) = cell {
                        if dx < cl[0] || dx >= cl[2] || dy < cl[1] || dy >= cl[3] {
                            continue;
                        }
                    }
                    let v = g.a[(r * g.w + c) as usize];
                    let o = ((dy - y0) * bw + (dx - x0)) as usize;
                    cov[o] = cov[o].max(v);
                }
            }
        }
        (Some((x0, y0, bw, bh, cov)), pen)
    }

    fn width(&self, f: &Font, text: &[u32]) -> i32 {
        text.iter().filter_map(|&c| self.info(f, c)).map(|i| i.w as i32).sum()
    }
}

/// XLFD wildcard matching: * any run, ? one character.
fn glob(p: &[u8], s: &[u8]) -> bool {
    let (mut pi, mut si) = (0, 0);
    let (mut star, mut mark) = (usize::MAX, 0);
    while si < s.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = pi;
            mark = si;
            pi += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

fn put_ci(r: &mut Vec<u8>, c: &CharInfo) {
    for v in [c.lb, c.rb, c.w, c.asc, c.desc] {
        p16(r, v as u16);
    }
    p16(r, 0);
}

impl Server {
    pub fn open_default_font(&mut self) {
        let f = self.cat.open("fixed").expect("fixed");
        self.fonts.insert(DEFAULT_FONT, Rc::new(f));
    }

    fn font_of(&self, id: u32) -> Result<Rc<Font>, XErr> {
        if let Some(f) = self.fonts.get(&id) {
            return Ok(f.clone());
        }
        // a GC can stand for its font
        if let Some(gc) = self.gcs.get(&id) {
            if let Some(f) = self.fonts.get(&gc.font) {
                return Ok(f.clone());
            }
        }
        Err(err(BAD_FONT, id))
    }

    /// The fixed part of QueryFont and ListFontsWithInfo replies (from byte
    /// 8), and the per-character table if there is one.
    fn font_info(&mut self, f: &Font) -> (Vec<u8>, Vec<CharInfo>, u32) {
        let font_atom = self.intern("FONT", false);
        let name_atom = self.intern(&f.name.to_ascii_uppercase(), false);
        let mut r = Vec::new();
        let Some(sp) = f.spec else {
            // the cursor font: glyphs 0..153, 16 x 16
            let ci = CharInfo { lb: 0, rb: 16, w: 16, asc: 16, desc: 0 };
            put_ci(&mut r, &ci);
            p32(&mut r, 0);
            put_ci(&mut r, &ci);
            p32(&mut r, 0);
            p16(&mut r, 0);
            p16(&mut r, 153);
            p16(&mut r, 0);
            p16(&mut r, 1); // one property: FONT
            r.extend_from_slice(&[0, 0, 0, 1]);
            p16(&mut r, 16);
            p16(&mut r, 0);
            return (r, Vec::new(), 0);
        };
        let (b1max, table): (u8, Vec<CharInfo>) = if sp.spacing != 'p' {
            (if sp.unicode { 255 } else { 0 }, Vec::new())
        } else {
            let b1 = if sp.unicode { 0x25u8 } else { 0 };
            let mut t = Vec::new();
            for hi in 0..=b1 as u32 {
                for lo in 0..256u32 {
                    let code = hi << 8 | lo;
                    t.push(if !sp.unicode && code < 32 { CharInfo::default() } else { self.cat.info(f, code).unwrap_or_default() });
                }
            }
            (b1, t)
        };
        let (mut mn, mut mx) = if table.is_empty() {
            let c = self.cat.info(f, 'M' as u32).unwrap_or_default();
            (c, c)
        } else {
            (
                CharInfo { lb: i16::MAX, rb: i16::MAX, w: i16::MAX, asc: i16::MAX, desc: i16::MAX },
                CharInfo { lb: i16::MIN, rb: i16::MIN, w: i16::MIN, asc: i16::MIN, desc: i16::MIN },
            )
        };
        for c in table.iter().filter(|c| c.w != 0 || c.rb != c.lb) {
            mn = CharInfo { lb: mn.lb.min(c.lb), rb: mn.rb.min(c.rb), w: mn.w.min(c.w), asc: mn.asc.min(c.asc), desc: mn.desc.min(c.desc) };
            mx = CharInfo { lb: mx.lb.max(c.lb), rb: mx.rb.max(c.rb), w: mx.w.max(c.w), asc: mx.asc.max(c.asc), desc: mx.desc.max(c.desc) };
        }
        if mn.w == i16::MAX {
            mn = CharInfo::default();
            mx = CharInfo::default();
        }
        put_ci(&mut r, &mn);
        p32(&mut r, 0);
        put_ci(&mut r, &mx);
        p32(&mut r, 0);
        let (minc, maxc) = (0u16, 255u16);
        p16(&mut r, minc);
        p16(&mut r, maxc);
        p16(&mut r, 32); // default char: space
        p16(&mut r, 1); // one property: FONT
        p8(&mut r, 0); // left to right
        p8(&mut r, 0);
        p8(&mut r, b1max);
        p8(&mut r, 0);
        p16(&mut r, sp.ascent as u16);
        p16(&mut r, sp.descent as u16);
        let n = table.len() as u32;
        let _ = (font_atom, name_atom);
        (r, table, n)
    }

    pub fn font_request(&mut self, cid: u32, rq: &[u8]) -> XRes {
        match rq[0] {
            45 => {
                need(rq, 12)?;
                let (fid, n) = (g32(rq, 4), g16(rq, 8) as usize);
                need(rq, 12 + n)?;
                self.new_id(cid, fid)?;
                let name = latin1(rq, 12, n);
                let Some(f) = self.cat.open(&name) else {
                    if self.verbose {
                        eprintln!("crystalx: no font {:?}", name);
                    }
                    return Err(err(BAD_NAME, 0));
                };
                if self.verbose {
                    eprintln!("crystalx: font {:?} -> {}", name, f.name);
                }
                self.fonts.insert(fid, Rc::new(f));
                Ok(())
            }
            46 => {
                need(rq, 8)?;
                let f = g32(rq, 4);
                self.fonts.remove(&f).ok_or(err(BAD_FONT, f))?;
                Ok(())
            }
            47 => {
                need(rq, 8)?;
                let f = self.font_of(g32(rq, 4))?;
                let (info, table, n) = self.font_info(&f);
                let font_atom = self.intern("FONT", false);
                let name_atom = self.intern(&f.name.to_ascii_uppercase(), false);
                let mut r = vec![0u8; 8];
                r.extend_from_slice(&info);
                p32(&mut r, n);
                p32(&mut r, font_atom);
                p32(&mut r, name_atom);
                for c in &table {
                    put_ci(&mut r, c);
                }
                self.reply(cid, r);
                Ok(())
            }
            48 => {
                need(rq, 8)?;
                let f = self.font_of(g32(rq, 4))?;
                let mut n = (rq.len() - 8) / 2;
                if rq[1] != 0 && n > 0 {
                    n -= 1;
                }
                let text: Vec<u32> = (0..n).map(|i| (rq[8 + 2 * i] as u32) << 8 | rq[9 + 2 * i] as u32).collect();
                let (asc, desc) = f.spec.map_or((16, 0), |s| (s.ascent, s.descent));
                let (mut oa, mut od, mut w, mut l, mut rr) = (0i32, 0i32, 0i32, 0i32, 0i32);
                for (i, &c) in text.iter().enumerate() {
                    let ci = self.cat.info(&f, c).unwrap_or_default();
                    if i == 0 {
                        l = ci.lb as i32;
                    }
                    oa = oa.max(ci.asc as i32);
                    od = od.max(ci.desc as i32);
                    rr = rr.max(w + ci.rb as i32);
                    w += ci.w as i32;
                }
                let mut r = vec![0u8; 32];
                s16(&mut r, 8, asc as u16);
                s16(&mut r, 10, desc as u16);
                s16(&mut r, 12, oa as u16);
                s16(&mut r, 14, od as u16);
                s32(&mut r, 16, w as u32);
                s32(&mut r, 20, l as u32);
                s32(&mut r, 24, rr as u32);
                self.reply(cid, r);
                Ok(())
            }
            49 => {
                need(rq, 8)?;
                let (max, n) = (g16(rq, 4) as usize, g16(rq, 6) as usize);
                let names = self.cat.list(&latin1(rq, 8, n), max);
                if self.verbose {
                    eprintln!("crystalx: list fonts {:?}: {} ({:?})", latin1(rq, 8, n), names.len(), names.first());
                }
                let mut r = vec![0u8; 32];
                s16(&mut r, 8, names.len() as u16);
                for nm in &names {
                    p8(&mut r, nm.len() as u8);
                    r.extend_from_slice(nm.as_bytes());
                }
                self.reply(cid, r);
                Ok(())
            }
            50 => {
                need(rq, 8)?;
                let (max, n) = (g16(rq, 4) as usize, g16(rq, 6) as usize);
                let names = self.cat.list(&latin1(rq, 8, n), max);
                let left = names.len();
                for (i, nm) in names.iter().enumerate() {
                    let Some(f) = self.cat.open(nm) else { continue };
                    let (info, _, _) = self.font_info(&f);
                    let font_atom = self.intern("FONT", false);
                    let name_atom = self.intern(&f.name.to_ascii_uppercase(), false);
                    let mut r = vec![0u8; 8];
                    r[1] = nm.len() as u8;
                    r.extend_from_slice(&info);
                    p32(&mut r, (left - i - 1) as u32); // replies still to come
                    p32(&mut r, font_atom);
                    p32(&mut r, name_atom);
                    r.extend_from_slice(nm.as_bytes());
                    self.reply(cid, r);
                }
                let r = vec![0u8; 60]; // the last: an empty name
                self.reply(cid, r);
                Ok(())
            }
            51 => Ok(()),
            52 => {
                let r = vec![0u8; 32];
                self.reply(cid, r);
                Ok(())
            }
            _ => Err(err(BAD_REQUEST, 0)),
        }
    }

    pub fn text_request(&mut self, _cid: u32, rq: &[u8]) -> XRes {
        need(rq, 16)?;
        let (d, gcid, x, y) = (g32(rq, 4), g32(rq, 8), gi16(rq, 12), gi16(rq, 14));
        let (pix, win) = self.drawable(d)?;
        let mut gc = self.gcs.get(&gcid).cloned().ok_or(err(BAD_GC, gcid))?;
        let wide = rq[0] == 75 || rq[0] == 77;
        let s = self.scale;
        if rq[0] >= 76 {
            // ImageText: the background box, then the text, both plain copies
            let n = rq[1] as usize;
            let text: Vec<u32> = if wide {
                (0..n).map(|i| (g8(rq, 16 + 2 * i) as u32) << 8 | g8(rq, 17 + 2 * i) as u32).collect()
            } else {
                (0..n).map(|i| g8(rq, 16 + i) as u32).collect()
            };
            let f = self.font_of(gc.font)?;
            let sp = f.spec.ok_or(err(BAD_MATCH, 0))?;
            let w = self.cat.width(&f, &text);
            let mut bgp = Paint { func: 3, pm: gc.pm, src: Src::Solid(gc.bg), clip: self.clip_of(&gc) };
            bgp.untangle(&pix);
            let spans: Vec<(i32, i32, i32)> =
                ((y - sp.ascent) * s..(y + sp.descent) * s).map(|r| (r, x * s, (x + w) * s)).collect();
            bgp.spans(&mut pix.borrow_mut(), &spans);
            let fgp = Paint { func: 3, pm: gc.pm, src: Src::Solid(gc.fg), clip: self.clip_of(&gc) };
            self.draw_text(&pix, &f, fgp, x, y, &text);
            if let Some(w) = win {
                self.damage(w);
            }
            return Ok(());
        }
        // PolyText: items of (length, delta, characters), or a font change
        let mut pos = 16;
        let mut pen = x;
        let size = if wide { 2 } else { 1 };
        while pos + 1 < rq.len() {
            let len = rq[pos] as usize;
            if len == 255 {
                if pos + 5 > rq.len() {
                    break;
                }
                let fid = u32::from_be_bytes([rq[pos + 1], rq[pos + 2], rq[pos + 3], rq[pos + 4]]);
                if !self.fonts.contains_key(&fid) {
                    return Err(err(BAD_FONT, fid));
                }
                gc.font = fid;
                self.gcs.get_mut(&gcid).unwrap().font = fid;
                pos += 5;
                continue;
            }
            let delta = rq[pos + 1] as i8 as i32;
            pos += 2;
            if pos + len * size > rq.len() {
                break;
            }
            let text: Vec<u32> = (0..len)
                .map(|i| if wide { (rq[pos + 2 * i] as u32) << 8 | rq[pos + 2 * i + 1] as u32 } else { rq[pos + i] as u32 })
                .collect();
            pos += len * size;
            pen += delta;
            let f = self.font_of(gc.font)?;
            let paint = self.paint_of(&gc);
            pen = self.draw_text(&pix, &f, paint, pen, y, &text);
        }
        if let Some(w) = win {
            self.damage(w);
        }
        Ok(())
    }

    /// Draw text in font f with paint; returns the pen's end.
    pub fn draw_text(&mut self, pix: &crate::raster::PixRef, f: &Font, mut paint: Paint, x: i32, y: i32, text: &[u32]) -> i32 {
        let (cov, end) = self.cat.coverage(f, self.scale, x, y, text);
        if let Some((bx, by, bw, bh, c)) = cov {
            paint.untangle(pix);
            paint.coverage(&mut pix.borrow_mut(), bx, by, bw, bh, &c);
        }
        end
    }
}
