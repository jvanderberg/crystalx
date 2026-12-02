// SPDX-License-Identifier: MIT
//! The screen's visual: 24-bit TrueColor (the default), or a fixed palette
//! for small displays: depth 2 StaticGray (four greys) or depth 4
//! StaticColor (the sixteen VGA colours).
//!
//! A pixel of a window, or of a pixmap of the screen's depth, is then an
//! index into the palette. Colours asked for get the nearest entry, which
//! a static visual allows. Nothing is anti-aliased there: a palette has no
//! colours between two others, so a pixel is drawn if over half covered.
//!
//! One screen per process, chosen at start-up: `set` before the server is
//! made, `get` everywhere else.

use std::sync::OnceLock;

/// X's visual classes, as the protocol numbers them.
pub const STATIC_GRAY: u8 = 0;
pub const STATIC_COLOR: u8 = 2;
pub const TRUE_COLOR: u8 = 4;

pub struct Visual {
    pub depth: u8,
    pub class: u8,
    /// 0xRRGGBB for each pixel value; empty for TrueColor
    pub palette: Vec<u32>,
}

static VISUAL: OnceLock<Visual> = OnceLock::new();

/// The VGA text palette, in its attribute order (as the Linux console).
const VGA16: [u32; 16] = [
    0x000000, 0x0000aa, 0x00aa00, 0x00aaaa, 0xaa0000, 0xaa00aa, 0xaa5500, 0xaaaaaa,
    0x555555, 0x5555ff, 0x55ff55, 0x55ffff, 0xff5555, 0xff55ff, 0xffff55, 0xffffff,
];
const GRAY4: [u32; 4] = [0x000000, 0x555555, 0xaaaaaa, 0xffffff];

impl Visual {
    fn of(depth: u8) -> Option<Visual> {
        match depth {
            24 => Some(Visual { depth, class: TRUE_COLOR, palette: Vec::new() }),
            4 => Some(Visual { depth, class: STATIC_COLOR, palette: VGA16.to_vec() }),
            2 => Some(Visual { depth, class: STATIC_GRAY, palette: GRAY4.to_vec() }),
            _ => None,
        }
    }

    pub fn indexed(&self) -> bool {
        !self.palette.is_empty()
    }

    /// The pixels the protocol's screen calls black and white.
    pub fn black(&self) -> u32 {
        0
    }
    pub fn white(&self) -> u32 {
        if self.indexed() {
            self.palette.len() as u32 - 1
        } else {
            0xffffff
        }
    }

    /// The colour of a pixel of the screen's depth, 0xRRGGBB.
    #[inline]
    pub fn rgb(&self, px: u32) -> u32 {
        if self.indexed() {
            self.palette[(px as usize) & (self.palette.len() - 1)]
        } else {
            px & 0xffffff
        }
    }

    /// The pixel nearest a colour (8 bits a channel).
    pub fn nearest(&self, r: u8, g: u8, b: u8) -> u32 {
        if !self.indexed() {
            return (r as u32) << 16 | (g as u32) << 8 | b as u32;
        }
        if self.class == STATIC_GRAY {
            // luma, then the nearest of the evenly spaced greys
            let y = (r as u32 * 299 + g as u32 * 587 + b as u32 * 114 + 500) / 1000;
            let n = self.palette.len() as u32 - 1;
            return (y * n + 127) / 255;
        }
        let mut best = (u32::MAX, 0);
        for (i, &c) in self.palette.iter().enumerate() {
            let d = |sh: u32, v: u8| {
                let e = ((c >> sh) & 255) as i32 - v as i32;
                (e * e) as u32
            };
            // weighted as the eye sees the channels' differences
            let dist = 2 * d(16, r) + 4 * d(8, g) + 3 * d(0, b);
            if dist < best.0 {
                best = (dist, i as u32);
            }
        }
        best.1
    }

    #[cfg(test)]
    fn nearest_rgb(&self, rgb: u32) -> u32 {
        self.nearest((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
    }

    /// How a drawable of this depth stores colour: through the palette if
    /// it is the screen's depth and the screen is indexed.
    #[inline]
    pub fn paletted(&self, depth: u8) -> bool {
        self.indexed() && depth == self.depth
    }
}

/// Choose the screen's depth (2, 4 or 24); once, before anything asks.
pub fn set(depth: u8) -> Result<(), String> {
    let v = Visual::of(depth).ok_or_else(|| format!("no visual of depth {depth} (2, 4 or 24)"))?;
    VISUAL.set(v).map_err(|_| "the visual is already chosen".to_string())
}

/// The screen's visual (TrueColor if none was chosen).
pub fn get() -> &'static Visual {
    VISUAL.get_or_init(|| Visual::of(24).unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_colour() {
        let v = Visual::of(4).unwrap();
        assert_eq!(v.nearest(0, 0, 0), 0);
        assert_eq!(v.nearest(255, 255, 255), 15);
        assert_eq!(v.nearest(0xaa, 0, 0), 4);
        // Athena's grey (#d3d3d3 or so) goes to light grey, not white
        assert_eq!(v.nearest(0xc0, 0xc0, 0xc0), 7);
        for (i, &c) in v.palette.iter().enumerate() {
            assert_eq!(v.nearest_rgb(c), i as u32);
        }
    }

    #[test]
    fn nearest_grey() {
        let v = Visual::of(2).unwrap();
        assert_eq!(v.nearest(0, 0, 0), 0);
        assert_eq!(v.nearest(255, 255, 255), 3);
        assert_eq!(v.nearest(0x55, 0x55, 0x55), 1);
        assert_eq!(v.nearest(0xaa, 0xaa, 0xaa), 2);
        // pure blue is dark
        assert_eq!(v.nearest(0, 0, 255), 0);
        for (i, &c) in v.palette.iter().enumerate() {
            assert_eq!(v.nearest_rgb(c), i as u32);
        }
    }
}
