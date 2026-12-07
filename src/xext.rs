// SPDX-License-Identifier: MIT
//! crystalX's own extensions for clients far away: fewer bytes for the same
//! drawing. A client uses them only when QueryExtension says they are there,
//! so every other X server, and every client that doesn't know them, works
//! as before.
//!
//! **COMPRESS-REQUESTS** (version 1.0), offered only to a client that is on
//! another machine (TCP from elsewhere, or the board behind a browser):
//!
//! - 0 QueryVersion: client major (CARD16), minor (CARD16). Reply: server
//!   major (CARD16) at 8, minor (CARD16) at 10, the methods it takes
//!   (CARD32, bit N for method N) at 12.
//! - 1 Compressed: method (CARD8) at 4, 3 unused, the requests' length
//!   (CARD32) at 8, the compressed length (CARD32) at 12, then that many
//!   bytes, padded to 4. Method 1 is an LZ4 block (the block format of
//!   lz4.org, no frame). The requests are ordinary ones, whole, in the
//!   client's byte order, BIG-REQUESTS lengths and all, and are handled as
//!   if they had come one by one: each has its sequence number, replies,
//!   events and errors, and the Compressed request has no sequence number
//!   of its own. One that doesn't decompress to whole requests (or holds
//!   another Compressed request) closes the connection, since the stream
//!   can't be read after it.
//!
//! **INDEXED-IMAGE** (version 1.0): an image of 8-bit indices into a
//! palette, a quarter of a TrueColor image's bytes.
//!
//! - 0 QueryVersion: as above, without the methods.
//! - 1 SetPalette: palette (an ID of the client's), then up to 256 pixel
//!   values (CARD32), entry 0 first. Makes the palette, or replaces all of
//!   an existing one's entries.
//! - 2 FreePalette: palette.
//! - 3 PutImage: drawable, gc, palette (CARD32 each), x, y (INT16), width,
//!   height (CARD16), then the indices, a byte each, each row padded to 4.
//!   Each index becomes the palette's pixel value (0 past its end), masked
//!   to the drawable's depth, and the pixels are drawn as a ZPixmap
//!   PutImage at the drawable's depth draws them, through the gc.
//! - Error 0 (the first error QueryExtension gives): BadPalette.

use crate::draw::XImage;
use crate::proto::*;
use crate::raster::depth_mask;
use crate::server::{need, Server};

/// COMPRESS-REQUESTS methods
const METHOD_LZ4: u8 = 1;
/// The most a Compressed request may hold: more is surely a broken client.
const MAX_INSIDE: usize = 16 << 20;
const MAX_PALETTE: usize = 256;

/// The requests a Compressed request holds, or None if it is broken.
pub fn decompress(rq: &[u8]) -> Option<Vec<u8>> {
    if rq.len() < 16 || rq[4] != METHOD_LZ4 {
        return None;
    }
    let (n, clen) = (g32(rq, 8) as usize, g32(rq, 12) as usize);
    // (rq.len() - 16, not 16 + clen: that overflows a 32-bit usize)
    if n > MAX_INSIDE || clen > rq.len() - 16 {
        return None;
    }
    let mut out = vec![0u8; n];
    match lz4_flex::block::decompress_into(&rq[16..16 + clen], &mut out) {
        Ok(got) if got == n => Some(out),
        _ => None,
    }
}

/// A version reply: major 1, minor 0, and what follows at 12.
fn version_reply(more: u32) -> Vec<u8> {
    let mut r = vec![0u8; 32];
    s16(&mut r, 8, 1);
    s16(&mut r, 10, 0);
    s32(&mut r, 12, more);
    r
}

impl Server {
    pub fn compress_request(&mut self, cid: u32, rq: &[u8]) -> XRes {
        match rq[1] {
            0 => {
                self.reply(cid, version_reply(1 << METHOD_LZ4));
                Ok(())
            }
            // Compressed is unwrapped before requests are handled: here, it
            // was inside another
            _ => Err(err(BAD_REQUEST, 0)),
        }
    }

    pub fn indexed_request(&mut self, cid: u32, rq: &[u8]) -> XRes {
        match rq[1] {
            0 => {
                self.reply(cid, version_reply(0));
                Ok(())
            }
            1 => {
                need(rq, 8)?;
                let id = g32(rq, 4);
                let n = (rq.len() - 8) / 4;
                if n > MAX_PALETTE {
                    return Err(err(BAD_LENGTH, 0));
                }
                if !self.palettes.contains_key(&id) {
                    self.new_id(cid, id)?;
                } else if id >> CLIENT_SHIFT != cid {
                    // only its own client changes a palette
                    return Err(err(BAD_ACCESS, id));
                }
                let entries = (0..n).map(|i| g32(rq, 8 + 4 * i)).collect();
                self.palettes.insert(id, entries);
                Ok(())
            }
            2 => {
                need(rq, 8)?;
                let id = g32(rq, 4);
                self.palettes
                    .remove(&id)
                    .map(|_| ())
                    .ok_or(err(INDEXED_FIRST_ERROR, id))
            }
            3 => {
                need(rq, 24)?;
                let (d, gcid, pid) = (g32(rq, 4), g32(rq, 8), g32(rq, 12));
                let (x, y, w, h) = (
                    gi16(rq, 16),
                    gi16(rq, 18),
                    g16(rq, 20) as i32,
                    g16(rq, 22) as i32,
                );
                let (pix, win) = self.drawable(d)?;
                let gc = self.gc(gcid)?;
                let pal = self
                    .palettes
                    .get(&pid)
                    .ok_or(err(INDEXED_FIRST_ERROR, pid))?;
                if w == 0 || h == 0 {
                    return Ok(());
                }
                let stride = pad4(w as usize);
                let data = &rq[24..];
                need(data, stride * h as usize)?;
                let m = depth_mask(pix.borrow().depth);
                let mut px = Vec::with_capacity((w * h) as usize);
                for row in data.chunks(stride).take(h as usize) {
                    px.extend(
                        row[..w as usize]
                            .iter()
                            .map(|&i| pal.get(i as usize).copied().unwrap_or(0) & m),
                    );
                }
                self.draw_pixels(&pix, win, &gc, XImage { px, w, h, x, y });
                Ok(())
            }
            _ => Err(err(BAD_REQUEST, 0)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compressed(inside: &[u8]) -> Vec<u8> {
        let c = lz4_flex::block::compress(inside);
        let mut rq = vec![EXT_COMPRESS, 1, 0, 0, METHOD_LZ4, 0, 0, 0];
        rq.extend_from_slice(&(inside.len() as u32).to_le_bytes());
        rq.extend_from_slice(&(c.len() as u32).to_le_bytes());
        rq.extend_from_slice(&c);
        rq
    }

    #[test]
    fn decompresses_what_lz4_made() {
        let inside: Vec<u8> = (0..5000u32).map(|i| (i % 7) as u8).collect();
        assert_eq!(
            decompress(&compressed(&inside)).as_deref(),
            Some(&inside[..])
        );
    }

    #[test]
    fn refuses_broken_ones() {
        let inside = vec![1u8; 100];
        let mut rq = compressed(&inside);
        rq[4] = 2; // a method it doesn't know
        assert!(decompress(&rq).is_none());
        let mut rq = compressed(&inside);
        rq[8] = 99; // the wrong length
        assert!(decompress(&rq).is_none());
        let rq = compressed(&inside);
        assert!(decompress(&rq[..rq.len() - 1]).is_none());
        let mut rq = compressed(&inside);
        rq[12..16].copy_from_slice(&0xffff_fff0u32.to_le_bytes()); // past the end, by far
        assert!(decompress(&rq).is_none());
    }
}
