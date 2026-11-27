// SPDX-License-Identifier: MIT
//! Colour names, from X's rgb.txt (The Open Group's MIT-style licence; see
//! the README), and the numeric forms: #rgb, #rrggbb, #rrrrggggbbbb and
//! rgb:r/g/b.

use std::collections::HashMap;
use std::sync::OnceLock;

const RGB_TXT: &str = include_str!("rgb.txt");

fn table() -> &'static HashMap<String, (u8, u8, u8)> {
    static T: OnceLock<HashMap<String, (u8, u8, u8)>> = OnceLock::new();
    T.get_or_init(|| {
        let mut m = HashMap::new();
        for line in RGB_TXT.lines() {
            let mut it = line.split_whitespace();
            let (Some(r), Some(g), Some(b)) = (it.next(), it.next(), it.next()) else { continue };
            let (Ok(r), Ok(g), Ok(b)) = (r.parse(), g.parse(), b.parse()) else { continue };
            let name: String = it.collect::<Vec<_>>().join(" ").to_ascii_lowercase();
            m.insert(name, (r, g, b));
        }
        m
    })
}

fn hex_scaled(s: &str) -> Option<u8> {
    let v = u32::from_str_radix(s, 16).ok()?;
    let bits = 4 * s.len() as u32;
    if s.is_empty() || bits > 16 {
        return None;
    }
    Some(((v as u64 * 255 + ((1u64 << bits) - 1) / 2) / ((1u64 << bits) - 1)) as u8)
}

pub fn lookup(name: &str) -> Option<(u8, u8, u8)> {
    let n = name.trim().to_ascii_lowercase();
    if let Some(h) = n.strip_prefix('#') {
        let k = h.len() / 3;
        if h.len() % 3 != 0 || k == 0 || k > 4 {
            return None;
        }
        // #rgb forms take the top bits: #f00 is 0xf000
        let c = |i: usize| -> Option<u8> {
            let v = u32::from_str_radix(&h[i * k..(i + 1) * k], 16).ok()?;
            Some(((v << (16 - 4 * k as u32)) >> 8) as u8)
        };
        return Some((c(0)?, c(1)?, c(2)?));
    }
    if let Some(rest) = n.strip_prefix("rgb:") {
        let p: Vec<&str> = rest.split('/').collect();
        if p.len() == 3 {
            return Some((hex_scaled(p[0])?, hex_scaled(p[1])?, hex_scaled(p[2])?));
        }
        return None;
    }
    let t = table();
    t.get(&n).copied().or_else(|| t.get(&n.replace(' ', "")).copied())
}
