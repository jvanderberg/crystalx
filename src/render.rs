// SPDX-License-Identifier: MIT
//! The RENDER extension (0.11) and HIDPI, this server's own.
//!
//! RENDER's shapes (triangles, trapezoids) come in 16.16 fixed point and
//! are rasterized at device resolution with exact-area anti-aliasing, so
//! they are as smooth as the display allows. Glyphs come as images from the
//! client, drawn at its idea of a pixel: upscaled, unless the client uses
//! HIDPI to say that a glyph set's images are at a finer scale.
//!
//! HIDPI requests: 0 QueryVersion -> major, minor (CARD16 at 8, 10) and
//! the server's scale (CARD32 at 12: device pixels per X pixel); 1
//! SetGlyphSetScale(glyphset, scale): that set's glyph images, origins and
//! advances are in 1/scale X pixels.

use crate::draw::GcClip;
use crate::proto::*;
use crate::raster::{aa_coverage, depth_mask, orient, Pix, PixRef, Pt};
use crate::server::{need, Server};
use crate::window::Cursor;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

pub enum PSrc {
    Draw { pix: PixRef, win: Option<u32> },
    Solid([f32; 4]),
    Linear { p1: Pt, p2: Pt, stops: Vec<(f64, [f32; 4])> },
    Radial { c1: Pt, r1: f64, c2: Pt, r2: f64, stops: Vec<(f64, [f32; 4])> },
}

pub struct Picture {
    pub src: PSrc,
    pub repeat: u8,
    pub clip: GcClip,
    pub cx: i32,
    pub cy: i32,
    pub transform: Option<[f64; 6]>,
}

pub struct Glyph {
    w: i32,
    h: i32,
    x: i32,
    y: i32,
    xo: i32,
    yo: i32,
    a: Vec<u8>,
}

pub struct GlyphSet {
    pub depth: u8,
    pub scale: i32,
    glyphs: HashMap<u32, Glyph>,
}

enum Mask<'a> {
    None,
    Cov { bx: i32, by: i32, bw: i32, bh: i32, c: &'a [u8] },
    Pict { p: &'a Picture, dx: f64, dy: f64 },
}

fn color16(rq: &[u8], o: usize) -> [f32; 4] {
    [0, 2, 4, 6].map(|k| g16(rq, o + k) as f32 / 65535.0)
}

fn fixed(rq: &[u8], o: usize) -> f64 {
    gi32(rq, o) as f64 / 65536.0
}

/// A pixel of a drawable as premultiplied RGBA.
fn unpack(v: u32, depth: u8) -> [f32; 4] {
    let vis = crate::visual::get();
    let v = if vis.paletted(depth) { vis.rgb(v) } else { v };
    let c = |sh: u32| ((v >> sh) & 255) as f32 / 255.0;
    if vis.paletted(depth) {
        return [c(16), c(8), c(0), 1.0];
    }
    match depth {
        32 => [c(16), c(8), c(0), c(24)],
        24 => [c(16), c(8), c(0), 1.0],
        8 => [0.0, 0.0, 0.0, (v & 255) as f32 / 255.0],
        _ => [0.0, 0.0, 0.0, (v & 1) as f32],
    }
}

fn pack(c: [f32; 4], depth: u8) -> u32 {
    let b = |x: f32| (x.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let vis = crate::visual::get();
    if vis.paletted(depth) {
        return vis.nearest(b(c[0]) as u8, b(c[1]) as u8, b(c[2]) as u8);
    }
    match depth {
        32 => b(c[3]) << 24 | b(c[0]) << 16 | b(c[1]) << 8 | b(c[2]),
        24 => b(c[0]) << 16 | b(c[1]) << 8 | b(c[2]),
        8 => b(c[3]),
        _ => (c[3] >= 0.5) as u32,
    }
}

fn wrap(v: i32, n: i32, repeat: u8) -> Option<i32> {
    if v >= 0 && v < n {
        return Some(v);
    }
    match repeat {
        1 => Some(v.rem_euclid(n)),
        2 => Some(v.clamp(0, n - 1)),
        3 => {
            let m = v.rem_euclid(2 * n);
            Some(if m < n { m } else { 2 * n - 1 - m })
        }
        _ => None,
    }
}

fn ramp(stops: &[(f64, [f32; 4])], t: f64, repeat: u8) -> [f32; 4] {
    let t = match repeat {
        1 => t.rem_euclid(1.0),
        2 => t.clamp(0.0, 1.0),
        3 => {
            let m = t.rem_euclid(2.0);
            if m > 1.0 {
                2.0 - m
            } else {
                m
            }
        }
        _ => {
            if !(0.0..=1.0).contains(&t) {
                return [0.0; 4];
            }
            t
        }
    };
    let Some(first) = stops.first() else { return [0.0; 4] };
    let mut c = first.1;
    if t > first.0 {
        c = stops.last().unwrap().1;
        for w in stops.windows(2) {
            if t >= w[0].0 && t <= w[1].0 {
                let k = if w[1].0 > w[0].0 { ((t - w[0].0) / (w[1].0 - w[0].0)) as f32 } else { 0.0 };
                c = [0, 1, 2, 3].map(|i| w[0].1[i] + (w[1].1[i] - w[0].1[i]) * k);
                break;
            }
        }
    }
    // stops are straight colour; the compositor wants premultiplied
    [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]]
}

impl Picture {
    /// The colour at device pixel (x, y) of whatever this picture is drawn
    /// onto, its origin moved by (dx, dy) X pixels.
    fn fetch(&self, x: i32, y: i32, s: i32, dx: f64, dy: f64, pix: Option<&Pix>) -> [f32; 4] {
        match &self.src {
            PSrc::Solid(c) => *c,
            PSrc::Draw { .. } => {
                let p = pix.unwrap();
                let (mut sx, mut sy) = (x + (dx * s as f64).round() as i32, y + (dy * s as f64).round() as i32);
                if let Some(t) = &self.transform {
                    let (lx, ly) = ((sx as f64 + 0.5) / s as f64, (sy as f64 + 0.5) / s as f64);
                    let (tx, ty) = (t[0] * lx + t[1] * ly + t[2], t[3] * lx + t[4] * ly + t[5]);
                    sx = (tx * s as f64).floor() as i32;
                    sy = (ty * s as f64).floor() as i32;
                }
                match (wrap(sx, p.pw, self.repeat), wrap(sy, p.ph, self.repeat)) {
                    (Some(a), Some(b)) => unpack(p.d[(b * p.pw + a) as usize], p.depth),
                    _ => [0.0; 4],
                }
            }
            PSrc::Linear { p1, p2, stops } => {
                let (lx, ly) = ((x as f64 + 0.5) / s as f64 + dx, (y as f64 + 0.5) / s as f64 + dy);
                let (vx, vy) = (p2.0 - p1.0, p2.1 - p1.1);
                let l2 = vx * vx + vy * vy;
                let t = if l2 > 0.0 { ((lx - p1.0) * vx + (ly - p1.1) * vy) / l2 } else { 0.0 };
                ramp(stops, t, self.repeat)
            }
            PSrc::Radial { c1, r1, c2, r2, stops } => {
                let (px, py) = ((x as f64 + 0.5) / s as f64 + dx, (y as f64 + 0.5) / s as f64 + dy);
                // the largest t with |p - c(t)| = r(t), c and r linear in t
                let (cdx, cdy, dr) = (c2.0 - c1.0, c2.1 - c1.1, r2 - r1);
                let (pdx, pdy) = (px - c1.0, py - c1.1);
                let a = cdx * cdx + cdy * cdy - dr * dr;
                let b = pdx * cdx + pdy * cdy + r1 * dr;
                let c = pdx * pdx + pdy * pdy - r1 * r1;
                let t = if a.abs() < 1e-9 {
                    if b.abs() < 1e-12 {
                        0.0
                    } else {
                        c / (2.0 * b)
                    }
                } else {
                    let disc = b * b - a * c;
                    if disc < 0.0 {
                        return [0.0; 4];
                    }
                    let t1 = (b + disc.sqrt()) / a;
                    let t2 = (b - disc.sqrt()) / a;
                    if r1 + dr * t1 >= 0.0 {
                        t1.max(if r1 + dr * t2 >= 0.0 { t2 } else { t1 })
                    } else {
                        t2
                    }
                };
                ramp(stops, t, self.repeat)
            }
        }
    }
}

/// Porter-Duff factors (for the source, for the destination).
fn factors(op: u8, sa: f32, da: f32) -> (f32, f32) {
    match op {
        0 => (0.0, 0.0),
        1 => (1.0, 0.0),
        2 => (0.0, 1.0),
        3 => (1.0, 1.0 - sa),
        4 => (1.0 - da, 1.0),
        5 => (da, 0.0),
        6 => (0.0, sa),
        7 => (1.0 - da, 0.0),
        8 => (0.0, 1.0 - sa),
        9 => (da, 1.0 - sa),
        10 => (1.0 - da, sa),
        11 => (1.0 - da, 1.0 - sa),
        12 => (1.0, 1.0),
        13 => (if sa > 0.0 { ((1.0 - da) / sa).min(1.0) } else { 1.0 }, 1.0),
        _ => (1.0, 1.0 - sa),
    }
}

impl Server {
    fn picture(&self, id: u32) -> Result<&Picture, XErr> {
        self.pictures.get(&id).ok_or(err(RENDER_FIRST_ERROR + 1, id))
    }

    fn format_depth(f: u32) -> Option<u8> {
        match f {
            PF_A1 => Some(1),
            PF_A8 => Some(8),
            PF_RGB24 => Some(24),
            PF_ARGB32 => Some(32),
            PF_INDEXED if crate::visual::get().indexed() => Some(crate::visual::get().depth),
            _ => None,
        }
    }

    fn set_pict_attrs(&mut self, pid: u32, mask: u32, vals: &[u8]) -> XRes {
        let mut i = 0;
        for bit in 0..13 {
            if mask & (1 << bit) == 0 {
                continue;
            }
            let v = g32(vals, i * 4);
            i += 1;
            let clip = if bit == 6 && v != 0 {
                Some(GcClip::Mask(self.pixmaps.get(&v).ok_or(err(BAD_PIXMAP, v))?.clone()))
            } else {
                None
            };
            let p = self.pictures.get_mut(&pid).unwrap();
            match bit {
                0 => p.repeat = v as u8,
                4 => p.cx = v as i16 as i32,
                5 => p.cy = v as i16 as i32,
                6 => p.clip = clip.unwrap_or(GcClip::None),
                _ => {}
            }
        }
        Ok(())
    }

    /// Composite onto picture dst over device rectangle r: src (its origin
    /// moved by sdx, sdy X pixels) through mask, by op.
    fn composite(&mut self, op: u8, src: u32, mask: Mask, dst: u32, r: [i32; 4], sdx: f64, sdy: f64) -> XRes {
        let s = self.scale;
        let dp = self.picture(dst)?;
        let PSrc::Draw { pix: dpix, win } = &dp.src else { return Err(err(BAD_MATCH, dst)) };
        let (dpix, win) = (dpix.clone(), *win);
        // the destination's clip, in device pixels
        let (crects, cmask) = match &dp.clip {
            GcClip::None => (None, None),
            GcClip::Rects(rs) => (
                Some(rs.iter().map(|q| [(dp.cx + q[0]) * s, (dp.cy + q[1]) * s, (dp.cx + q[0] + q[2]) * s, (dp.cy + q[1] + q[3]) * s]).collect::<Vec<_>>()),
                None,
            ),
            GcClip::Mask(m) => (None, Some((m.clone(), dp.cx * s, dp.cy * s))),
        };
        let sp = self.picture(src)?;
        let spix = match &sp.src {
            PSrc::Draw { pix, .. } => {
                if Rc::ptr_eq(pix, &dpix) {
                    Some(Rc::new(RefCell::new(pix.borrow().clone())))
                } else {
                    Some(pix.clone())
                }
            }
            _ => None,
        };
        let sref = spix.as_ref().map(|p| p.borrow());
        let (mpix, mpict) = match &mask {
            Mask::Pict { p, .. } => match &p.src {
                PSrc::Draw { pix, .. } => (Some(if Rc::ptr_eq(pix, &dpix) { Rc::new(RefCell::new(pix.borrow().clone())) } else { pix.clone() }), true),
                _ => (None, true),
            },
            _ => (None, false),
        };
        let _ = mpict;
        let mref = mpix.as_ref().map(|p| p.borrow());
        let cmref = cmask.as_ref().map(|(m, x, y)| (m.borrow(), *x, *y));
        let mut d = dpix.borrow_mut();
        let depth = d.depth;
        let (x0, y0) = (r[0].max(0), r[1].max(0));
        let (x1, y1) = (r[2].min(d.pw), r[3].min(d.ph));
        let solid = match &sp.src {
            PSrc::Solid(c) => Some(*c),
            _ => None,
        };
        let dm = depth_mask(depth);
        let paletted = crate::visual::get().paletted(depth);
        for y in y0..y1 {
            for x in x0..x1 {
                if let Some(rs) = &crects {
                    if !rs.iter().any(|q| x >= q[0] && x < q[2] && y >= q[1] && y < q[3]) {
                        continue;
                    }
                }
                if let Some((m, ox, oy)) = &cmref {
                    if m.at(x - ox, y - oy) & 1 == 0 {
                        continue;
                    }
                }
                let m = match &mask {
                    Mask::None => 1.0,
                    Mask::Cov { bx, by, bw, bh, c } => {
                        if x < *bx || y < *by || x >= bx + bw || y >= by + bh {
                            0.0
                        } else {
                            c[((y - by) * bw + (x - bx)) as usize] as f32 / 255.0
                        }
                    }
                    Mask::Pict { p, dx, dy } => p.fetch(x, y, s, *dx, *dy, mref.as_deref())[3],
                };
                if m == 0.0 && op == 3 {
                    continue;
                }
                let sc = solid.unwrap_or_else(|| sp.fetch(x, y, s, sdx, sdy, sref.as_deref()));
                let sc = if paletted {
                    // no blending on a palette: a pixel is covered (by an
                    // opaque source) or it isn't
                    let a = sc[3] * m;
                    if a < 0.5 {
                        if op == 3 {
                            continue;
                        }
                        [0.0; 4]
                    } else {
                        [sc[0] / sc[3], sc[1] / sc[3], sc[2] / sc[3], 1.0]
                    }
                } else {
                    [sc[0] * m, sc[1] * m, sc[2] * m, sc[3] * m]
                };
                let i = (y * d.pw + x) as usize;
                let dc = unpack(d.d[i], depth);
                let (fa, fb) = factors(op, sc[3], dc[3]);
                let out = [0, 1, 2, 3].map(|k| (sc[k] * fa + dc[k] * fb).min(1.0));
                d.d[i] = pack(out, depth) & dm;
            }
        }
        drop(d);
        if let Some(w) = win {
            self.damage(w);
        }
        Ok(())
    }

    /// Rasterize polygons (X pixels) and composite them: as one shape (a
    /// mask format given: overlaps don't add up) or one by one.
    fn composite_shapes(&mut self, op: u8, src: u32, dst: u32, union: bool, polys: Vec<Vec<Pt>>, sdx: f64, sdy: f64) -> XRes {
        let s = self.scale as f64;
        let (pw, ph) = match &self.picture(dst)?.src {
            PSrc::Draw { pix, .. } => {
                let p = pix.borrow();
                (p.pw, p.ph)
            }
            _ => return Err(err(BAD_MATCH, dst)),
        };
        let dev: Vec<Vec<Pt>> = polys.into_iter().map(|p| orient(p.into_iter().map(|(x, y)| (x * s, y * s)).collect())).collect();
        let groups: Vec<Vec<Vec<Pt>>> = if union { vec![dev] } else { dev.into_iter().map(|p| vec![p]).collect() };
        for g in groups {
            if let Some((bx, by, bw, bh, c)) = aa_coverage(&g, pw, ph) {
                self.composite(op, src, Mask::Cov { bx, by, bw, bh, c: &c }, dst, [bx, by, bx + bw, by + bh], sdx, sdy)?;
            }
        }
        Ok(())
    }

    pub fn render_request(&mut self, cid: u32, rq: &[u8]) -> XRes {
        let s = self.scale;
        match rq[1] {
            0 => {
                let mut r = vec![0u8; 32];
                s32(&mut r, 8, 0);
                s32(&mut r, 12, 11);
                self.reply(cid, r);
                Ok(())
            }
            1 => {
                let vis = crate::visual::get();
                let mut r = vec![0u8; 32];
                // (id, Direct or Indexed, depth, channel shifts and masks)
                let mut formats: Vec<(u32, u8, u8, [u16; 8])> = vec![
                    (PF_A1, 1, 1, [0, 0, 0, 0, 0, 0, 0, 1]),
                    (PF_A8, 1, 8, [0, 0, 0, 0, 0, 0, 0, 0xff]),
                    (PF_RGB24, 1, 24, [16, 0xff, 8, 0xff, 0, 0xff, 0, 0]),
                    (PF_ARGB32, 1, 32, [16, 0xff, 8, 0xff, 0, 0xff, 24, 0xff]),
                ];
                if vis.indexed() {
                    formats.push((PF_INDEXED, 0, vis.depth, [0; 8]));
                }
                let screen_fmt = if vis.indexed() { PF_INDEXED } else { PF_RGB24 };
                let mut depths = vec![vis.depth];
                depths.extend([1u8, 8, 24, 32].into_iter().filter(|&d| d != vis.depth));
                s32(&mut r, 8, formats.len() as u32);
                s32(&mut r, 12, 1);
                s32(&mut r, 16, depths.len() as u32);
                s32(&mut r, 20, 1);
                s32(&mut r, 24, 1);
                for (id, ty, depth, m) in formats {
                    p32(&mut r, id);
                    p8(&mut r, ty);
                    p8(&mut r, depth);
                    p16(&mut r, 0);
                    for v in m {
                        p16(&mut r, v);
                    }
                    p32(&mut r, if ty == 0 { COLORMAP } else { 0 });
                }
                // the screen: its depths and the visual's format
                p32(&mut r, depths.len() as u32);
                p32(&mut r, screen_fmt);
                for d in depths {
                    let has = d == vis.depth;
                    p8(&mut r, d);
                    p8(&mut r, 0);
                    p16(&mut r, has as u16);
                    p32(&mut r, 0);
                    if has {
                        p32(&mut r, VISUAL);
                        p32(&mut r, screen_fmt);
                    }
                }
                p32(&mut r, 0); // subpixel order unknown
                self.reply(cid, r);
                Ok(())
            }
            2 => {
                // QueryPictIndexValues: the palette
                need(rq, 8)?;
                let vis = crate::visual::get();
                if g32(rq, 4) != PF_INDEXED || !vis.indexed() {
                    return Err(err(BAD_MATCH, 0));
                }
                let mut r = vec![0u8; 32];
                s32(&mut r, 8, vis.palette.len() as u32);
                for (i, &c) in vis.palette.iter().enumerate() {
                    p32(&mut r, i as u32);
                    for sh in [16, 8, 0] {
                        p16(&mut r, ((c >> sh) & 255) as u16 * 0x101);
                    }
                    p16(&mut r, 0xffff);
                }
                self.reply(cid, r);
                Ok(())
            }
            4 => {
                need(rq, 20)?;
                let (pid, d, fmt) = (g32(rq, 4), g32(rq, 8), g32(rq, 12));
                self.new_id(cid, pid)?;
                let (pix, win) = self.drawable(d)?;
                let fd = Self::format_depth(fmt).ok_or(err(RENDER_FIRST_ERROR, fmt))?;
                if fd != pix.borrow().depth && !Rc::ptr_eq(&pix, &self.dummy) {
                    return Err(err(BAD_MATCH, 0));
                }
                self.pictures.insert(
                    pid,
                    Picture { src: PSrc::Draw { pix, win }, repeat: 0, clip: GcClip::None, cx: 0, cy: 0, transform: None },
                );
                self.set_pict_attrs(pid, g32(rq, 16), &rq[20..])
            }
            5 => {
                need(rq, 12)?;
                let pid = g32(rq, 4);
                self.picture(pid)?;
                self.set_pict_attrs(pid, g32(rq, 8), &rq[12..])
            }
            6 => {
                need(rq, 12)?;
                let pid = g32(rq, 4);
                let p = self.pictures.get_mut(&pid).ok_or(err(RENDER_FIRST_ERROR + 1, pid))?;
                p.cx = gi16(rq, 8);
                p.cy = gi16(rq, 10);
                let n = (rq.len() - 12) / 8;
                p.clip = GcClip::Rects(
                    (0..n)
                        .map(|i| {
                            let o = 12 + 8 * i;
                            [gi16(rq, o), gi16(rq, o + 2), g16(rq, o + 4) as i32, g16(rq, o + 6) as i32]
                        })
                        .collect(),
                );
                Ok(())
            }
            7 => {
                need(rq, 8)?;
                let pid = g32(rq, 4);
                self.pictures.remove(&pid).ok_or(err(RENDER_FIRST_ERROR + 1, pid))?;
                Ok(())
            }
            8 => {
                need(rq, 36)?;
                let (op, src, mask, dst) = (rq[4], g32(rq, 8), g32(rq, 12), g32(rq, 16));
                let (sx, sy, mx, my, dx, dy) = (gi16(rq, 20), gi16(rq, 22), gi16(rq, 24), gi16(rq, 26), gi16(rq, 28), gi16(rq, 30));
                let (w, h) = (g16(rq, 32) as i32, g16(rq, 34) as i32);
                let rect = [dx * s, dy * s, (dx + w) * s, (dy + h) * s];
                if mask == 0 {
                    self.composite(op, src, Mask::None, dst, rect, (sx - dx) as f64, (sy - dy) as f64)
                } else {
                    let mp = self.pictures.remove(&mask).ok_or(err(RENDER_FIRST_ERROR + 1, mask))?;
                    let r = self.composite(op, src, Mask::Pict { p: &mp, dx: (mx - dx) as f64, dy: (my - dy) as f64 }, dst, rect, (sx - dx) as f64, (sy - dy) as f64);
                    self.pictures.insert(mask, mp);
                    r
                }
            }
            10..=13 => {
                need(rq, 24)?;
                let (op, src, dst, mf) = (rq[4], g32(rq, 8), g32(rq, 12), g32(rq, 16));
                let (sx, sy) = (gi16(rq, 20) as f64, gi16(rq, 22) as f64);
                let body = &rq[24..];
                let pt = |o: usize| (fixed(body, o), fixed(body, o + 4));
                let mut polys: Vec<Vec<Pt>> = Vec::new();
                match rq[1] {
                    10 => {
                        for i in 0..body.len() / 40 {
                            let o = 40 * i;
                            let (top, bot) = (fixed(body, o), fixed(body, o + 4));
                            let (l1, l2, r1, r2) = (pt(o + 8), pt(o + 16), pt(o + 24), pt(o + 32));
                            let at = |a: Pt, b: Pt, y: f64| if b.1 == a.1 { a.0 } else { a.0 + (y - a.1) * (b.0 - a.0) / (b.1 - a.1) };
                            if bot > top {
                                polys.push(vec![(at(l1, l2, top), top), (at(r1, r2, top), top), (at(r1, r2, bot), bot), (at(l1, l2, bot), bot)]);
                            }
                        }
                    }
                    11 => {
                        for i in 0..body.len() / 24 {
                            polys.push(vec![pt(24 * i), pt(24 * i + 8), pt(24 * i + 16)]);
                        }
                    }
                    _ => {
                        let pts: Vec<Pt> = (0..body.len() / 8).map(|i| pt(8 * i)).collect();
                        for i in 2..pts.len() {
                            polys.push(if rq[1] == 12 { vec![pts[i - 2], pts[i - 1], pts[i]] } else { vec![pts[0], pts[i - 1], pts[i]] });
                        }
                    }
                }
                let first = polys.first().and_then(|p| p.first()).copied().unwrap_or((0.0, 0.0));
                let (sdx, sdy) = ((sx - first.0.floor()), (sy - first.1.floor()));
                self.composite_shapes(op, src, dst, mf != 0, polys, sdx, sdy)
            }
            17 => {
                need(rq, 12)?;
                let (gs, fmt) = (g32(rq, 4), g32(rq, 8));
                self.new_id(cid, gs)?;
                let depth = Self::format_depth(fmt).ok_or(err(RENDER_FIRST_ERROR, fmt))?;
                self.glyphsets.insert(gs, Rc::new(RefCell::new(GlyphSet { depth, scale: 1, glyphs: HashMap::new() })));
                Ok(())
            }
            18 => {
                need(rq, 12)?;
                let (gs, old) = (g32(rq, 4), g32(rq, 8));
                self.new_id(cid, gs)?;
                let g = self.glyphsets.get(&old).ok_or(err(RENDER_FIRST_ERROR + 3, old))?.clone();
                self.glyphsets.insert(gs, g);
                Ok(())
            }
            19 => {
                need(rq, 8)?;
                let gs = g32(rq, 4);
                self.glyphsets.remove(&gs).ok_or(err(RENDER_FIRST_ERROR + 3, gs))?;
                Ok(())
            }
            20 => self.add_glyphs(rq),
            22 => {
                need(rq, 8)?;
                let gs = g32(rq, 4);
                let set = self.glyphsets.get(&gs).ok_or(err(RENDER_FIRST_ERROR + 3, gs))?.clone();
                let mut set = set.borrow_mut();
                for i in 0..(rq.len() - 8) / 4 {
                    set.glyphs.remove(&g32(rq, 8 + 4 * i));
                }
                Ok(())
            }
            23..=25 => self.composite_glyphs(rq),
            26 => {
                need(rq, 20)?;
                let (op, dst) = (rq[4], g32(rq, 8));
                let c = color16(rq, 12);
                let tmp = 0xfffffff0u32;
                self.pictures.insert(tmp, Picture { src: PSrc::Solid(c), repeat: 1, clip: GcClip::None, cx: 0, cy: 0, transform: None });
                let mut res = Ok(());
                for i in 0..(rq.len() - 20) / 8 {
                    let o = 20 + 8 * i;
                    let (x, y, w, h) = (gi16(rq, o), gi16(rq, o + 2), g16(rq, o + 4) as i32, g16(rq, o + 6) as i32);
                    res = self.composite(op, tmp, Mask::None, dst, [x * s, y * s, (x + w) * s, (y + h) * s], 0.0, 0.0);
                    if res.is_err() {
                        break;
                    }
                }
                self.pictures.remove(&tmp);
                res
            }
            27 => {
                need(rq, 16)?;
                let (cur, src) = (g32(rq, 4), g32(rq, 8));
                self.new_id(cid, cur)?;
                let p = self.picture(src)?;
                let PSrc::Draw { pix, .. } = &p.src else { return Err(err(BAD_MATCH, src)) };
                let p = pix.borrow();
                let mut rgba = Vec::with_capacity((p.pw * p.ph * 4) as usize);
                for &v in &p.d {
                    let c = unpack(v, p.depth);
                    let a = c[3];
                    let un = |x: f32| if a > 0.0 { (x / a * 255.0 + 0.5).min(255.0) as u8 } else { 0 };
                    rgba.extend_from_slice(&[un(c[0]), un(c[1]), un(c[2]), (a * 255.0 + 0.5) as u8]);
                }
                let c = Cursor::Image {
                    w: p.pw as u32,
                    h: p.ph as u32,
                    hx: g16(rq, 12) as u32 * s as u32,
                    hy: g16(rq, 14) as u32 * s as u32,
                    rgba,
                    scale: s,
                };
                drop(p);
                self.cursors.insert(cur, Rc::new(c));
                Ok(())
            }
            28 => {
                need(rq, 44)?;
                let pid = g32(rq, 4);
                let m: Vec<f64> = (0..9).map(|i| fixed(rq, 8 + 4 * i)).collect();
                let p = self.pictures.get_mut(&pid).ok_or(err(RENDER_FIRST_ERROR + 1, pid))?;
                let ident = m == [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
                p.transform = if ident { None } else { Some([m[0], m[1], m[2], m[3], m[4], m[5]]) };
                Ok(())
            }
            29 => {
                let filters = ["nearest", "bilinear", "fast", "good", "best", "convolution"];
                let aliases: [u16; 6] = [0xffff, 0xffff, 0, 1, 1, 0xffff];
                let mut r = vec![0u8; 32];
                s32(&mut r, 8, aliases.len() as u32);
                s32(&mut r, 12, filters.len() as u32);
                for a in aliases {
                    p16(&mut r, a);
                }
                pad(&mut r);
                for f in filters {
                    p8(&mut r, f.len() as u8);
                    r.extend_from_slice(f.as_bytes());
                }
                self.reply(cid, r);
                Ok(())
            }
            30 => Ok(()), // SetPictureFilter: nearest it is
            31 => {
                need(rq, 16)?;
                let (cur, first) = (g32(rq, 4), g32(rq, 8));
                self.new_id(cid, cur)?;
                let c = self.cursors.get(&first).ok_or(err(BAD_CURSOR, first))?.clone();
                self.cursors.insert(cur, c);
                Ok(())
            }
            32 => {
                need(rq, 12)?;
                let (dst, xo, yo) = (g32(rq, 4), gi16(rq, 8) as f64, gi16(rq, 10) as f64);
                let body = &rq[12..];
                let mut polys = Vec::new();
                for i in 0..body.len() / 24 {
                    let o = 24 * i;
                    let (tl, tr, ty) = (fixed(body, o) + xo, fixed(body, o + 4) + xo, fixed(body, o + 8) + yo);
                    let (bl, br, by) = (fixed(body, o + 12) + xo, fixed(body, o + 16) + xo, fixed(body, o + 20) + yo);
                    polys.push(vec![(tl, ty), (tr, ty), (br, by), (bl, by)]);
                }
                let tmp = 0xfffffff1u32;
                self.pictures.insert(tmp, Picture { src: PSrc::Solid([1.0; 4]), repeat: 1, clip: GcClip::None, cx: 0, cy: 0, transform: None });
                let r = self.composite_shapes(12, tmp, dst, false, polys, 0.0, 0.0);
                self.pictures.remove(&tmp);
                r
            }
            33 => {
                need(rq, 16)?;
                let pid = g32(rq, 4);
                self.new_id(cid, pid)?;
                self.pictures.insert(pid, Picture { src: PSrc::Solid(color16(rq, 8)), repeat: 1, clip: GcClip::None, cx: 0, cy: 0, transform: None });
                Ok(())
            }
            34..=36 => {
                let pid = g32(rq, 4);
                self.new_id(cid, pid)?;
                let (head, nat) = match rq[1] {
                    34 => (8 + 16, 24),
                    35 => (8 + 24, 32),
                    _ => (8 + 12, 20),
                };
                need(rq, head + 4)?;
                let n = g32(rq, nat) as usize;
                need(rq, head + 4 + n * 12)?;
                let stops: Vec<(f64, [f32; 4])> = (0..n)
                    .map(|i| (fixed(rq, head + 4 + 4 * i), color16(rq, head + 4 + 4 * n + 8 * i)))
                    .collect();
                let p = |o: usize| (fixed(rq, o), fixed(rq, o + 4));
                let src = match rq[1] {
                    34 => PSrc::Linear { p1: p(8), p2: p(16), stops },
                    35 => PSrc::Radial { c1: p(8), c2: p(16), r1: fixed(rq, 24), r2: fixed(rq, 28), stops },
                    // conical: not drawn as such; its first colour
                    _ => PSrc::Solid(stops.first().map(|s| s.1).map(|c| [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]]).unwrap_or([0.0; 4])),
                };
                self.pictures.insert(pid, Picture { src, repeat: 0, clip: GcClip::None, cx: 0, cy: 0, transform: None });
                Ok(())
            }
            _ => Err(err(BAD_REQUEST, 0)),
        }
    }

    fn add_glyphs(&mut self, rq: &[u8]) -> XRes {
        need(rq, 12)?;
        let (gs, n) = (g32(rq, 4), g32(rq, 8) as usize);
        need(rq, 12 + n * 16)?;
        let set = self.glyphsets.get(&gs).ok_or(err(RENDER_FIRST_ERROR + 3, gs))?.clone();
        let mut set = set.borrow_mut();
        let mut data = 12 + n * 16;
        for i in 0..n {
            let id = g32(rq, 12 + 4 * i);
            let o = 12 + 4 * n + 12 * i;
            let (w, h) = (g16(rq, o) as i32, g16(rq, o + 2) as i32);
            let (x, y, xo, yo) = (gi16(rq, o + 4), gi16(rq, o + 6), gi16(rq, o + 8), gi16(rq, o + 10));
            let stride = match set.depth {
                1 => pad4(((w + 7) / 8) as usize),
                8 => pad4(w as usize),
                _ => w as usize * 4,
            };
            need(rq, data + stride * h as usize)?;
            let mut a = vec![0u8; (w * h) as usize];
            for yy in 0..h as usize {
                let row = &rq[data + yy * stride..];
                for xx in 0..w as usize {
                    a[yy * w as usize + xx] = match set.depth {
                        1 => (row[xx / 8] >> (xx % 8) & 1) * 255,
                        8 => row[xx],
                        _ => row[xx * 4 + 3],
                    };
                }
            }
            data += stride * h as usize;
            set.glyphs.insert(id, Glyph { w, h, x, y, xo, yo, a });
        }
        Ok(())
    }

    fn composite_glyphs(&mut self, rq: &[u8]) -> XRes {
        need(rq, 28)?;
        let (op, src, dst, mut gs) = (rq[4], g32(rq, 8), g32(rq, 12), g32(rq, 20));
        let (sx, sy) = (gi16(rq, 24) as f64, gi16(rq, 26) as f64);
        let size = match rq[1] {
            23 => 1,
            24 => 2,
            _ => 4,
        };
        let s = self.scale;
        let mut set = self.glyphsets.get(&gs).ok_or(err(RENDER_FIRST_ERROR + 3, gs))?.clone();
        // glyph images at their places, in device pixels
        let mut placed: Vec<(Rc<RefCell<GlyphSet>>, u32, i32, i32, f64)> = Vec::new();
        let (mut px, mut py) = (0.0f64, 0.0f64);
        let mut first: Option<(f64, f64)> = None;
        let mut pos = 28;
        while pos + 8 <= rq.len() {
            let len = rq[pos] as usize;
            let (dx, dy) = (gi16(rq, pos + 4) as f64, gi16(rq, pos + 6) as f64);
            pos += 8;
            if len == 255 {
                gs = g32(rq, pos);
                set = self.glyphsets.get(&gs).ok_or(err(RENDER_FIRST_ERROR + 3, gs))?.clone();
                pos += 4;
                continue;
            }
            px += dx;
            py += dy;
            if first.is_none() {
                first = Some((px, py));
            }
            let set_b = set.borrow();
            let g = set_b.scale.max(1) as f64;
            for k in 0..len {
                let o = pos + k * size;
                let id = match size {
                    1 => g8(rq, o) as u32,
                    2 => g16(rq, o) as u32,
                    _ => g32(rq, o),
                };
                if let Some(gl) = set_b.glyphs.get(&id) {
                    let k = s as f64 / g; // device pixels per glyph pixel
                    let gx = ((px - gl.x as f64 / g) * s as f64).round() as i32;
                    let gy = ((py - gl.y as f64 / g) * s as f64).round() as i32;
                    placed.push((set.clone(), id, gx, gy, k));
                    px += gl.xo as f64 / g;
                    py += gl.yo as f64 / g;
                }
            }
            pos += pad4(len * size);
        }
        if placed.is_empty() {
            return Ok(());
        }
        // one coverage for all of them
        let ext = |p: &(Rc<RefCell<GlyphSet>>, u32, i32, i32, f64)| {
            let b = p.0.borrow();
            let gl = &b.glyphs[&p.1];
            (p.2, p.3, p.2 + (gl.w as f64 * p.4).ceil() as i32, p.3 + (gl.h as f64 * p.4).ceil() as i32)
        };
        let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
        for p in &placed {
            let e = ext(p);
            x0 = x0.min(e.0);
            y0 = y0.min(e.1);
            x1 = x1.max(e.2);
            y1 = y1.max(e.3);
        }
        let (bw, bh) = (x1 - x0, y1 - y0);
        if bw <= 0 || bh <= 0 || (bw as i64 * bh as i64) > 64 << 20 {
            return Ok(());
        }
        let mut cov = vec![0u8; (bw * bh) as usize];
        for (set, id, gx, gy, k) in &placed {
            let b = set.borrow();
            let gl = &b.glyphs[id];
            let (dw, dh) = ((gl.w as f64 * k).ceil() as i32, (gl.h as f64 * k).ceil() as i32);
            for yy in 0..dh {
                for xx in 0..dw {
                    let v = if *k == 1.0 {
                        gl.a[(yy * gl.w + xx) as usize]
                    } else {
                        sample(gl, (xx as f64 + 0.5) / k - 0.5, (yy as f64 + 0.5) / k - 0.5)
                    };
                    if v == 0 {
                        continue;
                    }
                    let o = ((gy + yy - y0) * bw + (gx + xx - x0)) as usize;
                    cov[o] = cov[o].saturating_add(v);
                }
            }
        }
        let f = first.unwrap_or((0.0, 0.0));
        self.composite(op, src, Mask::Cov { bx: x0, by: y0, bw, bh, c: &cov }, dst, [x0, y0, x1, y1], sx - f.0, sy - f.1)
    }

    pub fn hidpi_request(&mut self, cid: u32, rq: &[u8]) -> XRes {
        match rq[1] {
            0 => {
                let mut r = vec![0u8; 32];
                s16(&mut r, 8, 1);
                s16(&mut r, 10, 0);
                s32(&mut r, 12, self.scale as u32);
                self.reply(cid, r);
                Ok(())
            }
            1 => {
                need(rq, 12)?;
                let (gs, sc) = (g32(rq, 4), g32(rq, 8));
                if sc == 0 || sc > 8 {
                    return Err(err(BAD_VALUE, sc));
                }
                let set = self.glyphsets.get(&gs).ok_or(err(RENDER_FIRST_ERROR + 3, gs))?;
                set.borrow_mut().scale = sc as i32;
                Ok(())
            }
            _ => Err(err(BAD_REQUEST, 0)),
        }
    }
}

/// A glyph's coverage at (x, y) of its own pixels, bilinear.
fn sample(g: &Glyph, x: f64, y: f64) -> u8 {
    let (x0, y0) = (x.floor() as i32, y.floor() as i32);
    let (fx, fy) = (x - x0 as f64, y - y0 as f64);
    let at = |xx: i32, yy: i32| {
        if xx < 0 || yy < 0 || xx >= g.w || yy >= g.h {
            0.0
        } else {
            g.a[(yy * g.w + xx) as usize] as f64
        }
    };
    let v = at(x0, y0) * (1.0 - fx) * (1.0 - fy)
        + at(x0 + 1, y0) * fx * (1.0 - fy)
        + at(x0, y0 + 1) * (1.0 - fx) * fy
        + at(x0 + 1, y0 + 1) * fx * fy;
    (v + 0.5).min(255.0) as u8
}
