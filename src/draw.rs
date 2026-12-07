// SPDX-License-Identifier: MIT
//! Graphics contexts, pixmaps and the core drawing requests. Coordinates
//! come in X pixels and go out at device resolution; the shapes are drawn
//! at that resolution, not scaled up afterwards, which is what makes lines,
//! arcs and fills sharp on a high-density display.

use crate::proto::*;
use crate::raster::*;
use crate::server::{need, Server};
use std::rc::Rc;

pub const DEFAULT_FONT: u32 = 0x104;

#[derive(Clone)]
pub enum GcClip {
    None,
    Mask(PixRef),
    Rects(Vec<[i32; 4]>), // x, y, w, h in X pixels, from the clip origin
}

#[derive(Clone)]
pub struct Gc {
    pub func: u8,
    pub pm: u32,
    pub fg: u32,
    pub bg: u32,
    pub lw: i32,
    pub ls: u8,
    pub cap: u8,
    pub join: u8,
    pub fill: u8,
    pub rule: u8,
    pub tile: Option<PixRef>,
    pub stip: Option<PixRef>,
    pub tsx: i32,
    pub tsy: i32,
    pub font: u32,
    pub subw: u8,
    pub gexp: bool,
    pub cx: i32,
    pub cy: i32,
    pub clip: GcClip,
    pub dash_off: i32,
    pub dashes: Vec<u8>,
    pub arc_mode: u8,
    pub depth: u8,
}

impl Gc {
    pub fn new(depth: u8) -> Gc {
        Gc {
            func: 3,
            pm: !0,
            fg: 0,
            bg: 1,
            lw: 0,
            ls: 0,
            cap: 1,
            join: 0,
            fill: 0,
            rule: 0,
            tile: None,
            stip: None,
            tsx: 0,
            tsy: 0,
            font: DEFAULT_FONT,
            subw: 0,
            gexp: true,
            cx: 0,
            cy: 0,
            clip: GcClip::None,
            dash_off: 0,
            dashes: vec![4, 4],
            arc_mode: 1,
            depth,
        }
    }
}

type P = (f64, f64);

/// w x h X pixels, row by row, to go at (x, y).
pub struct XImage {
    pub px: Vec<u32>,
    pub w: i32,
    pub h: i32,
    pub x: i32,
    pub y: i32,
}

impl Server {
    fn set_gc_values(&mut self, gc: &mut Gc, mask: u32, vals: &[u8]) -> XRes {
        let mut i = 0;
        for bit in 0..23 {
            if mask & (1 << bit) == 0 {
                continue;
            }
            let v = g32(vals, i * 4);
            i += 1;
            match bit {
                0 => gc.func = (v & 15) as u8,
                1 => gc.pm = v,
                2 => gc.fg = v,
                3 => gc.bg = v,
                4 => gc.lw = v as u16 as i32,
                5 => gc.ls = v as u8,
                6 => gc.cap = v as u8,
                7 => gc.join = v as u8,
                8 => gc.fill = v as u8,
                9 => gc.rule = v as u8,
                10 => gc.tile = Some(self.pixmaps.get(&v).ok_or(err(BAD_PIXMAP, v))?.clone()),
                11 => gc.stip = Some(self.pixmaps.get(&v).ok_or(err(BAD_PIXMAP, v))?.clone()),
                12 => gc.tsx = v as i16 as i32,
                13 => gc.tsy = v as i16 as i32,
                14 => {
                    if !self.fonts.contains_key(&v) {
                        return Err(err(BAD_FONT, v));
                    }
                    gc.font = v
                }
                15 => gc.subw = v as u8,
                16 => gc.gexp = v & 1 != 0,
                17 => gc.cx = v as i16 as i32,
                18 => gc.cy = v as i16 as i32,
                19 => {
                    gc.clip = if v == 0 {
                        GcClip::None
                    } else {
                        GcClip::Mask(self.pixmaps.get(&v).ok_or(err(BAD_PIXMAP, v))?.clone())
                    }
                }
                20 => gc.dash_off = v as u16 as i32,
                21 => {
                    if v & 255 == 0 {
                        return Err(err(BAD_VALUE, v));
                    }
                    gc.dashes = vec![v as u8]
                }
                22 => gc.arc_mode = v as u8,
                _ => {}
            }
        }
        Ok(())
    }

    /// The pixels of a drawable, and the window it is, if it is one.
    pub fn drawable(&self, id: u32) -> Result<(PixRef, Option<u32>), XErr> {
        if let Some(w) = self.wins.get(&id) {
            if w.input_only {
                return Err(err(BAD_MATCH, id));
            }
            return Ok((w.pix.clone().unwrap_or_else(|| self.dummy.clone()), Some(id)));
        }
        if let Some(p) = self.pixmaps.get(&id) {
            return Ok((p.clone(), None));
        }
        Err(err(BAD_DRAWABLE, id))
    }

    pub fn gc(&self, id: u32) -> Result<Gc, XErr> {
        self.gcs.get(&id).cloned().ok_or(err(BAD_GC, id))
    }

    /// How a GC paints: its fill as the source, its clip at device resolution.
    pub fn paint_of(&self, gc: &Gc) -> Paint {
        let s = self.scale;
        let src = match gc.fill {
            1 => match &gc.tile {
                Some(t) => Src::Tile { p: t.clone(), ox: gc.tsx * s, oy: gc.tsy * s },
                None => Src::Solid(gc.fg),
            },
            2 | 3 => match &gc.stip {
                Some(t) => Src::Stip {
                    p: t.clone(),
                    ox: gc.tsx * s,
                    oy: gc.tsy * s,
                    fg: gc.fg,
                    bg: if gc.fill == 3 { Some(gc.bg) } else { None },
                    plane: 1,
                },
                None => Src::Solid(gc.fg),
            },
            _ => Src::Solid(gc.fg),
        };
        Paint { func: gc.func, pm: gc.pm, src, clip: self.clip_of(gc) }
    }

    pub fn clip_of(&self, gc: &Gc) -> Clip {
        let s = self.scale;
        match &gc.clip {
            GcClip::None => Clip::default(),
            GcClip::Mask(m) => Clip { rects: None, mask: Some((m.clone(), gc.cx * s, gc.cy * s)) },
            GcClip::Rects(rs) => Clip {
                rects: Some(
                    rs.iter()
                        .map(|r| [(gc.cx + r[0]) * s, (gc.cy + r[1]) * s, (gc.cx + r[0] + r[2]) * s, (gc.cy + r[1] + r[3]) * s])
                        .collect(),
                ),
                mask: None,
            },
        }
    }

    /// Paint spans onto drawable d through paint, and note the damage.
    pub fn paint_spans(&mut self, pix: &PixRef, win: Option<u32>, mut paint: Paint, spans: &[(i32, i32, i32)]) {
        if spans.is_empty() {
            return;
        }
        paint.untangle(pix);
        paint.spans(&mut pix.borrow_mut(), spans);
        if let Some(w) = win {
            self.damage(w);
        }
    }

    pub fn draw_request(&mut self, cid: u32, rq: &[u8]) -> XRes {
        let s = self.scale;
        match rq[0] {
            53 => {
                need(rq, 16)?;
                let (depth, pid, d, w, h) = (rq[1], g32(rq, 4), g32(rq, 8), g16(rq, 12) as i32, g16(rq, 14) as i32);
                self.new_id(cid, pid)?;
                self.drawable(d).or_else(|e| if self.wins.contains_key(&d) { Ok((self.dummy.clone(), None)) } else { Err(e) })?;
                if w == 0 || h == 0 {
                    return Err(err(BAD_VALUE, 0));
                }
                if !matches!(depth, 1 | 4 | 8 | 15 | 16 | 24 | 32) && depth != crate::visual::get().depth {
                    return Err(err(BAD_VALUE, depth as u32));
                }
                self.pixmaps.insert(pid, Pix::new_ref(w, h, depth, s));
                Ok(())
            }
            54 => {
                need(rq, 8)?;
                let p = g32(rq, 4);
                self.pixmaps.remove(&p).ok_or(err(BAD_PIXMAP, p))?;
                Ok(())
            }
            55 => {
                need(rq, 16)?;
                let (id, d) = (g32(rq, 4), g32(rq, 8));
                self.new_id(cid, id)?;
                let (pix, _) = self.drawable(d).or_else(|_| {
                    if self.wins.contains_key(&d) {
                        Ok((self.dummy.clone(), None))
                    } else {
                        Err(err(BAD_DRAWABLE, d))
                    }
                })?;
                let depth = pix.borrow().depth;
                let mut gc = Gc::new(depth);
                self.set_gc_values(&mut gc, g32(rq, 12), &rq[16..])?;
                self.gcs.insert(id, gc);
                Ok(())
            }
            56 => {
                need(rq, 12)?;
                let id = g32(rq, 4);
                let mut gc = self.gc(id)?;
                self.set_gc_values(&mut gc, g32(rq, 8), &rq[12..])?;
                self.gcs.insert(id, gc);
                Ok(())
            }
            57 => {
                need(rq, 16)?;
                let (src, dst, mask) = (self.gc(g32(rq, 4))?, g32(rq, 8), g32(rq, 12));
                let mut d = self.gc(dst)?;
                let b = |bit: u32| mask & (1 << bit) != 0;
                if b(0) { d.func = src.func }
                if b(1) { d.pm = src.pm }
                if b(2) { d.fg = src.fg }
                if b(3) { d.bg = src.bg }
                if b(4) { d.lw = src.lw }
                if b(5) { d.ls = src.ls }
                if b(6) { d.cap = src.cap }
                if b(7) { d.join = src.join }
                if b(8) { d.fill = src.fill }
                if b(9) { d.rule = src.rule }
                if b(10) { d.tile = src.tile.clone() }
                if b(11) { d.stip = src.stip.clone() }
                if b(12) { d.tsx = src.tsx }
                if b(13) { d.tsy = src.tsy }
                if b(14) { d.font = src.font }
                if b(15) { d.subw = src.subw }
                if b(16) { d.gexp = src.gexp }
                if b(17) { d.cx = src.cx }
                if b(18) { d.cy = src.cy }
                if b(19) { d.clip = src.clip.clone() }
                if b(20) { d.dash_off = src.dash_off }
                if b(21) { d.dashes = src.dashes.clone() }
                if b(22) { d.arc_mode = src.arc_mode }
                self.gcs.insert(dst, d);
                Ok(())
            }
            58 => {
                need(rq, 12)?;
                let (id, off, n) = (g32(rq, 4), g16(rq, 8), g16(rq, 10) as usize);
                need(rq, 12 + n)?;
                let gc = self.gcs.get_mut(&id).ok_or(err(BAD_GC, id))?;
                if n == 0 || rq[12..12 + n].contains(&0) {
                    return Err(err(BAD_VALUE, 0));
                }
                gc.dash_off = off as i32;
                gc.dashes = rq[12..12 + n].to_vec();
                Ok(())
            }
            59 => {
                need(rq, 12)?;
                let id = g32(rq, 4);
                let gc = self.gcs.get_mut(&id).ok_or(err(BAD_GC, id))?;
                gc.cx = gi16(rq, 8);
                gc.cy = gi16(rq, 10);
                let n = (rq.len() - 12) / 8;
                gc.clip = GcClip::Rects(
                    (0..n)
                        .map(|i| {
                            let o = 12 + 8 * i;
                            [gi16(rq, o), gi16(rq, o + 2), g16(rq, o + 4) as i32, g16(rq, o + 6) as i32]
                        })
                        .collect(),
                );
                Ok(())
            }
            60 => {
                need(rq, 8)?;
                let id = g32(rq, 4);
                self.gcs.remove(&id).ok_or(err(BAD_GC, id))?;
                Ok(())
            }
            61 => self.clear_area(rq),
            62 => self.copy_area(cid, rq, false),
            63 => self.copy_area(cid, rq, true),
            64..=71 => self.shape_request(rq),
            72 => self.put_image(rq),
            73 => self.get_image(cid, rq),
            _ => Err(err(BAD_REQUEST, 0)),
        }
    }

    fn clear_area(&mut self, rq: &[u8]) -> XRes {
        need(rq, 16)?;
        let win = g32(rq, 4);
        let w = self.wins.get(&win).ok_or(err(BAD_WINDOW, win))?;
        if w.input_only {
            return Err(err(BAD_MATCH, win));
        }
        let (x, y) = (gi16(rq, 8), gi16(rq, 10));
        let mut cw = g16(rq, 12) as i32;
        let mut ch = g16(rq, 14) as i32;
        if cw == 0 {
            cw = (w.w - x).max(0);
        }
        if ch == 0 {
            ch = (w.h - y).max(0);
        }
        self.paint_bg(win, x, y, cw, ch);
        if rq[1] != 0 {
            let mut e = event(EXPOSE);
            s32(&mut e, 4, win);
            s16(&mut e, 8, x as u16);
            s16(&mut e, 10, y as u16);
            s16(&mut e, 12, cw as u16);
            s16(&mut e, 14, ch as u16);
            self.deliver(win, EXPOSURE_MASK, &e);
        }
        Ok(())
    }

    fn copy_area(&mut self, cid: u32, rq: &[u8], plane: bool) -> XRes {
        need(rq, if plane { 32 } else { 28 })?;
        let (src, dst, gcid) = (g32(rq, 4), g32(rq, 8), g32(rq, 12));
        let (sx, sy, dx, dy) = (gi16(rq, 16), gi16(rq, 18), gi16(rq, 20), gi16(rq, 22));
        let (w, h) = (g16(rq, 24) as i32, g16(rq, 26) as i32);
        let (sp, _) = self.drawable(src)?;
        let (dp, dwin) = self.drawable(dst)?;
        let gc = self.gc(gcid)?;
        let bitplane = if plane { g32(rq, 28) } else { 0 };
        if plane && (bitplane == 0 || bitplane & (bitplane - 1) != 0) {
            return Err(err(BAD_VALUE, bitplane));
        }
        if !plane && sp.borrow().depth != dp.borrow().depth && !Rc::ptr_eq(&sp, &self.dummy) {
            return Err(err(BAD_MATCH, 0));
        }
        let s = self.scale;
        // the part of the source that exists
        let (spw, sph) = {
            let p = sp.borrow();
            (p.pw, p.ph)
        };
        let (x0, y0) = ((sx * s).max(0), (sy * s).max(0));
        let (x1, y1) = (((sx + w) * s).min(spw), ((sy + h) * s).min(sph));
        let dummy = Rc::ptr_eq(&sp, &self.dummy) || Rc::ptr_eq(&dp, &self.dummy);
        let plain = !plane && !dummy && gc.func == 3 && matches!(gc.clip, GcClip::None) && {
            let dm = depth_mask(dp.borrow().depth);
            gc.pm & dm == dm
        };
        if plain && x0 < x1 && y0 < y1 {
            // a plain copy (what scrolling and double buffering are): row by
            // row, with no snapshot of the source
            copy_rows(&sp, &dp, [x0, y0, x1, y1], (dx * s - sx * s, dy * s - sy * s));
            if let Some(win) = dwin {
                self.damage(win);
            }
        } else if x0 < x1 && y0 < y1 {
            let (ox, oy) = (dx * s - sx * s, dy * s - sy * s);
            let mut paint = self.paint_of(&gc);
            paint.src = if plane {
                Src::Stip { p: sp.clone(), ox, oy, fg: gc.fg, bg: Some(gc.bg), plane: bitplane }
            } else {
                // a snapshot of the source rectangle: source and destination may overlap
                let p = sp.borrow();
                let (iw, ih) = (x1 - x0, y1 - y0);
                let mut d = Vec::with_capacity((iw * ih) as usize);
                for y in y0..y1 {
                    let r = (y * p.pw) as usize;
                    d.extend_from_slice(&p.d[r + x0 as usize..r + x1 as usize]);
                }
                Src::Img { d: Rc::new(d), w: iw, h: ih, x0: x0 + ox, y0: y0 + oy }
            };
            let spans: Vec<(i32, i32, i32)> = (y0 + oy..y1 + oy).map(|y| (y, x0 + ox, x1 + ox)).collect();
            self.paint_spans(&dp, dwin, paint, &spans);
        }
        if gc.gexp {
            // every drawable is fully backed: nothing to expose
            let mut e = event(NO_EXPOSE);
            s32(&mut e, 4, dst);
            s16(&mut e, 8, 0);
            e[10] = rq[0];
            self.send_event(cid, &e);
        }
        Ok(())
    }

    fn shape_request(&mut self, rq: &[u8]) -> XRes {
        need(rq, 12)?;
        let (d, gcid) = (g32(rq, 4), g32(rq, 8));
        let (pix, win) = self.drawable(d)?;
        let gc = self.gc(gcid)?;
        let s = self.scale as f64;
        let (pw, ph) = {
            let p = pix.borrow();
            (p.pw, p.ph)
        };
        let body = &rq[12..];
        let shorts = |o: usize| gi16(body, o) as f64;
        let mut spans: Vec<(i32, i32, i32)> = Vec::new();
        match rq[0] {
            64 => {
                // PolyPoint
                let rel = rq[1] == 1;
                let (mut lx, mut ly) = (0.0, 0.0);
                for i in 0..body.len() / 4 {
                    let (mut x, mut y) = (shorts(4 * i), shorts(4 * i + 2));
                    if rel && i > 0 {
                        x += lx;
                        y += ly;
                    }
                    lx = x;
                    ly = y;
                    let (px, py) = ((x * s) as i32, (y * s) as i32);
                    for r in py..py + s as i32 {
                        spans.push((r, px, px + s as i32));
                    }
                }
            }
            65 => {
                // PolyLine
                let rel = rq[1] == 1;
                let mut pts = Vec::new();
                for i in 0..body.len() / 4 {
                    let (mut x, mut y) = (shorts(4 * i), shorts(4 * i + 2));
                    if rel && i > 0 {
                        let l: P = *pts.last().unwrap();
                        x += l.0;
                        y += l.1;
                    }
                    pts.push((x, y));
                }
                let closed = pts.len() > 2 && pts[0] == *pts.last().unwrap();
                return self.stroke_paths(&pix, win, &gc, vec![(pts, closed)]);
            }
            66 => {
                // PolySegment
                let paths = (0..body.len() / 8)
                    .map(|i| (vec![(shorts(8 * i), shorts(8 * i + 2)), (shorts(8 * i + 4), shorts(8 * i + 6))], false))
                    .collect();
                return self.stroke_paths(&pix, win, &gc, paths);
            }
            67 => {
                // PolyRectangle
                let paths = (0..body.len() / 8)
                    .map(|i| {
                        let (x, y, w, h) = (shorts(8 * i), shorts(8 * i + 2), g16(body, 8 * i + 4) as f64, g16(body, 8 * i + 6) as f64);
                        (vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h)], true)
                    })
                    .collect();
                return self.stroke_paths(&pix, win, &gc, paths);
            }
            68 => {
                // PolyArc: the line runs through pixel centers
                let mut paths = Vec::new();
                for i in 0..body.len() / 12 {
                    let o = 12 * i;
                    let (x, y, w, h) = (shorts(o), shorts(o + 2), g16(body, o + 4) as f64, g16(body, o + 6) as f64);
                    let (a1, a2) = (gi16(body, o + 8), gi16(body, o + 10));
                    let pts = arc_points((x + w / 2.0) * s, (y + h / 2.0) * s, w / 2.0 * s, h / 2.0 * s, a1, a2);
                    // back to X pixels (stroke_paths scales); offset by half a pixel there
                    let pts: Vec<P> = pts.into_iter().map(|(px, py)| (px / s, py / s)).collect();
                    paths.push((pts, a2.abs() >= 360 * 64));
                }
                return self.stroke_paths(&pix, win, &gc, paths);
            }
            69 => {
                // FillPoly
                let rel = g8(body, 1) == 1;
                let mut pts: Vec<P> = Vec::new();
                for i in 0..(body.len() - 4) / 4 {
                    let (mut x, mut y) = (shorts(4 + 4 * i), shorts(6 + 4 * i));
                    if rel && i > 0 {
                        let l = *pts.last().unwrap();
                        x += l.0 / s;
                        y += l.1 / s;
                    }
                    pts.push((x * s, y * s));
                }
                spans = poly_spans(&[pts], gc.rule == 0, pw, ph);
            }
            70 => {
                // PolyFillRectangle
                let si = s as i32;
                for i in 0..body.len() / 8 {
                    let (x, y, w, h) = (gi16(body, 8 * i), gi16(body, 8 * i + 2), g16(body, 8 * i + 4) as i32, g16(body, 8 * i + 6) as i32);
                    let (ya, yb) = ((y * si).max(0), ((y + h) * si).min(ph));
                    let (xa, xb) = ((x * si).max(0), ((x + w) * si).min(pw));
                    if xa < xb {
                        for r in ya..yb {
                            spans.push((r, xa, xb));
                        }
                    }
                }
            }
            71 => {
                // PolyFillArc
                let mut polys = Vec::new();
                for i in 0..body.len() / 12 {
                    let o = 12 * i;
                    let (x, y, w, h) = (shorts(o), shorts(o + 2), g16(body, o + 4) as f64, g16(body, o + 6) as f64);
                    let (a1, a2) = (gi16(body, o + 8), gi16(body, o + 10));
                    let (cx, cy) = ((x + w / 2.0) * s, (y + h / 2.0) * s);
                    let mut pts = arc_points(cx, cy, w / 2.0 * s, h / 2.0 * s, a1, a2);
                    if a2.abs() < 360 * 64 && gc.arc_mode == 1 {
                        pts.push((cx, cy));
                    }
                    polys.push(orient(pts));
                }
                spans = poly_spans(&polys, false, pw, ph);
            }
            _ => {}
        }
        let paint = self.paint_of(&gc);
        self.paint_spans(&pix, win, paint, &spans);
        Ok(())
    }

    /// Lines through paths of points (X pixels), in the GC's width, style,
    /// caps and joins; each pixel is painted once.
    fn stroke_paths(&mut self, pix: &PixRef, win: Option<u32>, gc: &Gc, paths: Vec<(Vec<P>, bool)>) -> XRes {
        let s = self.scale as f64;
        let (pw, ph) = {
            let p = pix.borrow();
            (p.pw, p.ph)
        };
        let width = if gc.lw == 0 { s } else { gc.lw as f64 * s };
        // thin lines include their last point; wide ones end as the cap says
        let cap = if gc.lw <= 1 && gc.cap != 0 { 3 } else { gc.cap };
        let mut on = Vec::new();
        let mut off = Vec::new();
        for (pts, closed) in paths {
            let dev: Vec<P> = pts.iter().map(|&(x, y)| ((x + 0.5) * s, (y + 0.5) * s)).collect();
            if gc.ls == 0 {
                on.extend(stroke(&dev, closed, width, cap, gc.join));
            } else {
                let mut d = dev.clone();
                if closed && !d.is_empty() {
                    d.push(d[0]);
                }
                let dash: Vec<f64> = gc.dashes.iter().map(|&x| x as f64 * s).collect();
                for (k, piece) in dash_pieces(&d, &dash, gc.dash_off as f64 * s).into_iter().enumerate() {
                    let target = if k % 2 == 0 { &mut on } else { &mut off };
                    target.extend(stroke(&piece, false, width, if gc.cap == 0 { 1 } else { gc.cap }, gc.join));
                }
            }
        }
        let paint = self.paint_of(gc);
        let spans = poly_spans(&on, false, pw, ph);
        self.paint_spans(pix, win, paint, &spans);
        if gc.ls == 2 && !off.is_empty() {
            // DoubleDash: the gaps in the background colour
            let mut p2 = self.paint_of(gc);
            p2.src = Src::Solid(gc.bg);
            let spans = poly_spans(&off, false, pw, ph);
            self.paint_spans(pix, win, p2, &spans);
        }
        Ok(())
    }

    fn put_image(&mut self, rq: &[u8]) -> XRes {
        need(rq, 24)?;
        let (format, d, gcid) = (rq[1], g32(rq, 4), g32(rq, 8));
        let (w, h, dx, dy, lpad, depth) = (g16(rq, 12) as i32, g16(rq, 14) as i32, gi16(rq, 16), gi16(rq, 18), rq[20] as i32, rq[21]);
        let (pix, win) = self.drawable(d)?;
        let gc = self.gc(gcid)?;
        let ddepth = pix.borrow().depth;
        if w == 0 || h == 0 {
            return Ok(());
        }
        let data = &rq[24..];
        // every format has at least a bit a pixel: check that before
        // making room for the image, which a bad width and height could
        // make huge
        if w as usize * h as usize > data.len() * 8 {
            return Err(err(BAD_LENGTH, 0));
        }
        // the image in X pixels
        let mut img = vec![0u32; w as usize * h as usize];
        let bit_rows = |pad: i32| pad4(((w + pad + 7) / 8) as usize);
        match (format, depth) {
            (0, 1) | (1, 1) | (2, 1) => {
                if format != 0 && ddepth != 1 {
                    return Err(err(BAD_MATCH, 0));
                }
                let stride = bit_rows(lpad);
                need(data, stride * h as usize)?;
                for y in 0..h {
                    for x in 0..w {
                        let b = (x + lpad) as usize;
                        let bit = data[y as usize * stride + b / 8] >> (b % 8) & 1;
                        img[(y * w + x) as usize] = if format == 0 {
                            if bit != 0 { gc.fg } else { gc.bg }
                        } else {
                            bit as u32
                        };
                    }
                }
            }
            (2, 2) | (2, 4) | (2, 8) | (2, 15) | (2, 16) => {
                if ddepth != depth {
                    return Err(err(BAD_MATCH, 0));
                }
                // 8 bits a pixel for depths 2, 4 and 8, 16 for 15 and 16
                let bytes = if depth > 8 { 2 } else { 1 };
                let stride = pad4(w as usize * bytes);
                need(data, stride * h as usize)?;
                let m = depth_mask(depth);
                for y in 0..h as usize {
                    for x in 0..w as usize {
                        let o = y * stride + x * bytes;
                        let v = if bytes == 2 { g16(data, o) as u32 } else { data[o] as u32 };
                        img[y * w as usize + x] = v & m;
                    }
                }
            }
            (2, 24) | (2, 32) => {
                if ddepth != depth {
                    return Err(err(BAD_MATCH, 0));
                }
                need(data, (w * h * 4) as usize)?;
                for (i, px) in img.iter_mut().enumerate() {
                    *px = g32(data, i * 4);
                }
            }
            _ => return Err(err(BAD_MATCH, 0)),
        }
        self.draw_pixels(&pix, win, &gc, XImage { px: img, w, h, x: dx, y: dy });
        Ok(())
    }

    /// Draw X pixels on a drawable through gc, as PutImage does
    /// (INDEXED-IMAGE's PutImage too).
    pub fn draw_pixels(&mut self, pix: &PixRef, win: Option<u32>, gc: &Gc, image: XImage) {
        let XImage { px: img, w, h, x: dx, y: dy } = image;
        // up to device resolution, each X pixel a square
        let s = self.scale;
        let (iw, ih) = (w * s, h * s);
        let mut big = vec![0u32; (iw * ih) as usize];
        for y in 0..ih {
            let src = &img[((y / s) * w) as usize..((y / s + 1) * w) as usize];
            let row = &mut big[(y * iw) as usize..((y + 1) * iw) as usize];
            for x in 0..iw {
                row[x as usize] = src[(x / s) as usize];
            }
        }
        let mut paint = self.paint_of(gc);
        paint.src = Src::Img { d: Rc::new(big), w: iw, h: ih, x0: dx * s, y0: dy * s };
        let (pw, ph) = {
            let p = pix.borrow();
            (p.pw, p.ph)
        };
        let x0 = (dx * s).max(0);
        let x1 = ((dx + w) * s).min(pw);
        let spans: Vec<(i32, i32, i32)> = if x0 < x1 {
            ((dy * s).max(0)..((dy + h) * s).min(ph)).map(|y| (y, x0, x1)).collect()
        } else {
            Vec::new()
        };
        self.paint_spans(pix, win, paint, &spans);
    }

    fn get_image(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 20)?;
        let (format, d) = (rq[1], g32(rq, 4));
        let (x, y, w, h, pm) = (gi16(rq, 8), gi16(rq, 10), g16(rq, 12) as i32, g16(rq, 14) as i32, g32(rq, 16));
        let (pix, win) = self.drawable(d)?;
        let p = pix.borrow();
        if x < 0 || y < 0 || x + w > p.w || y + h > p.h {
            return Err(err(BAD_MATCH, 0));
        }
        let s = self.scale;
        // the middle of each X pixel's square
        let at = |px: i32, py: i32| p.at(px * s + s / 2, py * s + s / 2) & pm;
        let mut r = vec![0u8; 32];
        r[1] = p.depth;
        s32(&mut r, 8, if win.is_some() { VISUAL } else { 0 });
        match (format, p.depth) {
            (2, 24) | (2, 32) => {
                for yy in y..y + h {
                    for xx in x..x + w {
                        p32(&mut r, at(xx, yy));
                    }
                }
            }
            (2, 2) | (2, 4) | (2, 8) => {
                for yy in y..y + h {
                    for xx in x..x + w {
                        p8(&mut r, at(xx, yy) as u8);
                    }
                    pad(&mut r);
                }
            }
            (2, 15) | (2, 16) => {
                for yy in y..y + h {
                    for xx in x..x + w {
                        p16(&mut r, at(xx, yy) as u16);
                    }
                    pad(&mut r);
                }
            }
            (_, 1) => {
                let stride = pad4(((w + 7) / 8) as usize);
                for yy in y..y + h {
                    let mut row = vec![0u8; stride];
                    for xx in 0..w {
                        if at(x + xx, yy) & 1 != 0 {
                            row[xx as usize / 8] |= 1 << (xx % 8);
                        }
                    }
                    r.extend_from_slice(&row);
                }
            }
            _ => return Err(err(BAD_MATCH, 0)),
        }
        drop(p);
        self.reply(cid, r);
        Ok(())
    }
}

/// Copy the device pixels r (x0, y0, x1, y1) of src to dst, moved by
/// (ox, oy), clipped to dst; src and dst may be the same buffer.
fn copy_rows(src: &PixRef, dst: &PixRef, r: [i32; 4], (ox, oy): (i32, i32)) {
    let [x0, y0, x1, y1] = r;
    let same = Rc::ptr_eq(src, dst);
    let (dpw, dph) = {
        let d = dst.borrow();
        (d.pw, d.ph)
    };
    // clip to the destination, in source coordinates
    let (x0, x1) = (x0.max(-ox), x1.min(dpw - ox));
    let (y0, y1) = (y0.max(-oy), y1.min(dph - oy));
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let n = (x1 - x0) as usize;
    if same {
        let mut p = dst.borrow_mut();
        let pw = p.pw;
        let mut row = |y: i32| {
            let s = (y * pw + x0) as usize;
            let d = ((y + oy) * pw + x0 + ox) as usize;
            p.d.copy_within(s..s + n, d);
        };
        // moving down, the rows below are written first, before they are read
        if oy > 0 {
            (y0..y1).rev().for_each(&mut row);
        } else {
            (y0..y1).for_each(&mut row);
        }
    } else {
        let s = src.borrow();
        let mut d = dst.borrow_mut();
        let (spw, dpw) = (s.pw, d.pw);
        for y in y0..y1 {
            let a = (y * spw + x0) as usize;
            let b = ((y + oy) * dpw + x0 + ox) as usize;
            d.d[b..b + n].copy_from_slice(&s.d[a..a + n]);
        }
    }
}

/// Split a path into dashes: lengths from `dash` (on, off, on, ...),
/// starting `offset` into the pattern. Returns the pieces in order, the
/// even ones on, the odd ones off.
fn dash_pieces(pts: &[P], dash: &[f64], offset: f64) -> Vec<Vec<P>> {
    let total: f64 = dash.iter().sum();
    if total <= 0.0 || pts.len() < 2 {
        return vec![pts.to_vec()];
    }
    let mut out: Vec<Vec<P>> = Vec::new();
    // where in the pattern we start
    let mut k = 0;
    let mut left = dash[0];
    let mut o = offset % total;
    while o > 0.0 {
        if o >= left {
            o -= left;
            k = (k + 1) % dash.len();
            left = dash[k];
        } else {
            left -= o;
            o = 0.0;
        }
    }
    let mut cur = vec![pts[0]];
    // keep the pieces' parity matching the dash index
    let mut pieces_k: Vec<usize> = Vec::new();
    for w in pts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let len = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
        let mut t = 0.0;
        while len - t > left {
            t += left;
            let p = (a.0 + (b.0 - a.0) * t / len, a.1 + (b.1 - a.1) * t / len);
            cur.push(p);
            out.push(std::mem::replace(&mut cur, vec![p]));
            pieces_k.push(k);
            k = (k + 1) % dash.len();
            left = dash[k];
        }
        left -= len - t;
        cur.push(b);
    }
    out.push(cur);
    pieces_k.push(k);
    // re-index so that on pieces are even: pad with empty pieces
    let mut res = Vec::new();
    for (piece, kk) in out.into_iter().zip(pieces_k) {
        if (res.len() % 2) != (kk % 2) {
            res.push(Vec::new());
        }
        res.push(piece);
    }
    res
}
