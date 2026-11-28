// SPDX-License-Identifier: MIT
//! Drawing for crystalX's own window: a frame of 0x00RRGGBB pixels, filled
//! rectangles and anti-aliased text from the built-in DejaVu faces, and the
//! frame put on the screen. Shared by both front ends.

use crate::font::FACES;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use winit::keyboard::ModifiersState;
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
    pub xmin: i32,
    pub ymin: i32,
    pub w: i32,
    pub h: i32,
    pub a: Vec<u8>,
}

/// The faces, and the glyphs drawn so far, by (face, size in device
/// pixels, character).
pub struct Kit {
    pub faces: Vec<fontdue::Font>,
    cache: RefCell<HashMap<(usize, u32, char), Rc<Glyph>>>,
}

impl Kit {
    pub fn new() -> Kit {
        let faces = FACES.iter().map(|b| fontdue::Font::from_bytes(*b, fontdue::FontSettings::default()).expect("embedded font")).collect();
        Kit { faces, cache: RefCell::new(HashMap::new()) }
    }

    /// The face that has c: the one asked for, else another of the same
    /// style, else none.
    pub fn face_for(&self, face: usize, c: char) -> Option<usize> {
        let style = face % 4;
        [face, 4 + style, style, 8 + style, 4, 0].into_iter().find(|&f| self.faces[f].lookup_glyph_index(c) != 0)
    }

    pub fn glyph(&self, face: usize, px: f32, c: char) -> Rc<Glyph> {
        let key = (face, px.to_bits(), c);
        if let Some(g) = self.cache.borrow().get(&key) {
            return g.clone();
        }
        let (m, a) = self.faces[face].rasterize(c, px);
        let g = Rc::new(Glyph { xmin: m.xmin, ymin: m.ymin, w: m.width as i32, h: m.height as i32, a });
        self.cache.borrow_mut().insert(key, g.clone());
        g
    }

    pub fn advance(&self, face: usize, px: f32, c: char) -> f32 {
        match self.face_for(face, c) {
            Some(f) => self.faces[f].metrics(c, px).advance_width,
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
        for yy in y0..y1 {
            let row = (yy * self.w) as usize;
            self.d[row + x0 as usize..row + x1.max(x0) as usize].fill(color);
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
                pen += kit.faces[f].metrics(c, px).advance_width;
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

/// X's modifier bits for the system's.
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
