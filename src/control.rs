// SPDX-License-Identifier: MIT
//! A line-oriented control language on stdin, for tests and scripts:
//!
//!   list                      the top-level windows
//!   dump DIR                  each shown top level as DIR/<id>.png (device pixels)
//!   move X Y                  the pointer to (X, Y) on the root
//!   down B | up B | click B   a mouse button
//!   key [ctrl+][shift+][alt+]NAME   press and release a key (a, Return, F1 ...)
//!   type TEXT                 type the text
//!   focus ID                  give a top level the keyboard
//!   mods [shift] [ctrl] [alt]  modifiers held for what follows (none: let go)
//!   quit

use crate::keymap;
use crate::proto::*;
use crate::server::Server;

fn keysym(name: &str) -> Option<u32> {
    let named = [
        ("return", 0xff0d),
        ("enter", 0xff0d),
        ("backspace", 0xff08),
        ("tab", 0xff09),
        ("escape", 0xff1b),
        ("space", 0x20),
        ("up", 0xff52),
        ("down", 0xff54),
        ("left", 0xff51),
        ("right", 0xff53),
        ("home", 0xff50),
        ("end", 0xff57),
        ("pageup", 0xff55),
        ("pagedown", 0xff56),
        ("insert", 0xff63),
        ("delete", 0xffff),
    ];
    let l = name.to_ascii_lowercase();
    if let Some(&(_, k)) = named.iter().find(|n| n.0 == l) {
        return Some(k);
    }
    if let Some(f) = l.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        return Some(0xffbe + f - 1);
    }
    let mut c = name.chars();
    match (c.next(), c.next()) {
        (Some(ch), None) => Some(ch as u32),
        _ => None,
    }
}

fn press(srv: &mut Server, kc: u8, mods: u16) {
    srv.input_mods(mods);
    srv.input_key(kc, true);
}

fn release(srv: &mut Server, kc: u8, mods: u16) {
    srv.input_mods(mods);
    srv.input_key(kc, false);
}

fn key(srv: &mut Server, spec: &str) {
    let mut mods = 0u16;
    let mut held = Vec::new();
    let parts: Vec<&str> = spec.split('+').collect();
    let (name, mod_names) = parts.split_last().unwrap();
    for m in mod_names {
        let (bit, ev) = match m.to_ascii_lowercase().as_str() {
            "shift" => (1, 42),
            "ctrl" | "control" => (4, 29),
            "alt" | "meta" => (8, 56),
            "super" | "cmd" => (64, 125),
            _ => continue,
        };
        press(srv, ev + 8, mods);
        mods |= bit;
        held.push((ev + 8, bit));
    }
    let Some(sym) = keysym(name) else {
        eprintln!("crystalx: no key {name:?}");
        return;
    };
    let Some((kc, shift)) = keymap::for_keysym(sym) else {
        eprintln!("crystalx: no key types {name:?}");
        return;
    };
    if shift && mods & 1 == 0 {
        press(srv, 50, mods);
        mods |= 1;
        held.push((50, 1));
    }
    press(srv, kc, mods);
    release(srv, kc, mods);
    for (k, bit) in held.into_iter().rev() {
        release(srv, k, mods);
        mods &= !bit;
    }
    srv.input_mods(0);
}

pub fn run(srv: &mut Server, line: &str) -> bool {
    let mut it = line.splitn(2, ' ');
    let cmd = it.next().unwrap_or("");
    let rest = it.next().unwrap_or("").trim();
    let nums: Vec<f64> = rest.split_whitespace().filter_map(|x| x.parse().ok()).collect();
    match cmd {
        "" => {}
        "quit" => return false,
        "list" => {
            let tops: Vec<u32> = srv.wins[&ROOT].children.clone();
            for t in tops {
                if t == SERVER_WIN {
                    continue;
                }
                let w = &srv.wins[&t];
                println!("{:#x} {}x{}+{}+{} {} {:?}", t, w.w, w.h, w.x, w.y, if w.mapped { "mapped" } else { "unmapped" }, srv.title(t));
            }
        }
        "dump" => {
            let dir = if rest.is_empty() { "." } else { rest };
            let _ = std::fs::create_dir_all(dir);
            let tops: Vec<u32> = srv.wins[&ROOT].children.clone();
            for t in tops {
                if !srv.viewable(t) || t == SERVER_WIN {
                    continue;
                }
                if let Some((w, h, px)) = srv.compose(t) {
                    let path = format!("{dir}/{t:x}.png");
                    match std::fs::write(&path, crate::png::encode(w as u32, h as u32, &px)) {
                        Ok(()) => println!("{path}"),
                        Err(e) => eprintln!("crystalx: {path}: {e}"),
                    }
                }
            }
        }
        "move" if nums.len() == 2 => {
            let (x, y) = (nums[0], nums[1]);
            // the top-most shown top level under the point
            let tops: Vec<u32> = srv.wins[&ROOT].children.clone();
            let mut hit = 0;
            for t in tops {
                let w = &srv.wins[&t];
                if w.mapped && x >= w.x as f64 && y >= w.y as f64 && x < (w.x + w.w) as f64 && y < (w.y + w.h) as f64 {
                    hit = t;
                }
            }
            srv.input.ptr = (x, y);
            if hit == 0 {
                srv.input_motion(0, 0.0, 0.0);
            } else {
                let w = &srv.wins[&hit];
                let (lx, ly) = (x - w.x as f64, y - w.y as f64);
                srv.input_motion(hit, lx, ly);
            }
        }
        "down" | "up" | "click" if nums.len() == 1 => {
            let b = nums[0] as u8;
            let top = srv.input.ptr_top;
            if cmd != "up" {
                srv.input_button(top, b, true);
            }
            if cmd != "down" {
                srv.input_button(top, b, false);
            }
        }
        "key" => key(srv, rest),
        "type" => {
            for ch in rest.chars() {
                let k = if ch == ' ' { "space".to_string() } else { ch.to_string() };
                key(srv, &k);
            }
        }
        "mods" => {
            let mut m = 0;
            for w in rest.split_whitespace() {
                m |= match w {
                    "shift" => 1,
                    "ctrl" => 4,
                    "alt" => 8,
                    "super" => 64,
                    _ => 0,
                };
            }
            srv.input_mods(m);
        }
        "focus" => {
            if let Ok(id) = u32::from_str_radix(rest.trim_start_matches("0x"), 16) {
                srv.input_focus(id, true);
            }
        }
        _ => eprintln!("crystalx: unknown command {line:?}"),
    }
    true
}
