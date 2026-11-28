// SPDX-License-Identifier: MIT
//! XKEYBOARD, the part programs read: the keyboard of keymap.rs (one group,
//! US) as XKB describes it, its state, its names and the bell. Xlib turns
//! keys into characters with it when the server has it, and the XKB tools
//! (setxkbmap, xkbcomp, xkbwatch, xkbvleds, xkbbell) won't run without it.
//! Nothing changes the keyboard: the requests that would are accepted and
//! leave it as it is. The wire layouts are those of xserver's xkb/xkb.c.

use crate::keymap;
use crate::proto::*;
use crate::server::{need, Prop, Server};

/// The core keyboard's device id, as Xorg numbers it.
const DEVICE: u8 = 3;
const MIN_KEY: u8 = 8;
const MAX_KEY: u8 = 255;
const NUM_KEYS: u8 = MAX_KEY - MIN_KEY + 1;

const SHIFT: u8 = 1;
const LOCK: u8 = 2;
const MOD2: u8 = 0x10;

// GetMap components
const KEY_TYPES: u16 = 1 << 0;
const KEY_SYMS: u16 = 1 << 1;
const MODIFIER_MAP: u16 = 1 << 2;
const EXPLICIT: u16 = 1 << 3;
const KEY_ACTIONS: u16 = 1 << 4;
const KEY_BEHAVIORS: u16 = 1 << 5;
const VIRTUAL_MODS: u16 = 1 << 6;
const VIRTUAL_MOD_MAP: u16 = 1 << 7;

// GetKbdByName components
const GBN_TYPES: u16 = 1 << 0;
const GBN_CLIENT_SYMBOLS: u16 = 1 << 2;
const GBN_SERVER_SYMBOLS: u16 = 1 << 3;
const GBN_SYMBOLS: u16 = GBN_CLIENT_SYMBOLS | GBN_SERVER_SYMBOLS;
const GBN_COMPAT_MAP: u16 = 1 << 1;
const GBN_INDICATOR_MAP: u16 = 1 << 4;
const GBN_KEY_NAMES: u16 = 1 << 5;
const GBN_GEOMETRY: u16 = 1 << 6;
const GBN_OTHER_NAMES: u16 = 1 << 7;

// GetNames components
const KEY_TYPE_NAMES: u32 = 1 << 6;
const KT_LEVEL_NAMES: u32 = 1 << 7;
const INDICATOR_NAMES: u32 = 1 << 8;
const KEY_NAMES: u32 = 1 << 9;
const KEY_ALIASES: u32 = 1 << 10;
const VIRTUAL_MOD_NAMES: u32 = 1 << 11;
const GROUP_NAMES: u32 = 1 << 12;
const RG_NAMES: u32 = 1 << 13;
const ALL_NAMES: u32 = 0x3fff;

// events, by xkbType
const STATE_NOTIFY: usize = 2;
const INDICATOR_STATE_NOTIFY: usize = 4;
const BELL_NOTIFY: usize = 8;

/// PerClientFlags: a held key's repeats come as presses alone.
pub const DETECTABLE_AUTO_REPEAT: u32 = 1;
const ALL_CLIENT_FLAGS: u32 = 0x1f;

/// What a client has asked of XKB.
#[derive(Default)]
pub struct XkbClient {
    /// it sent UseExtension
    pub on: bool,
    pub flags: u32,
    /// the details of each event (by xkbType) it selected
    pub select: [u32; 12],
}

struct KeyType {
    name: &'static str,
    mods: u8,
    levels: &'static [&'static str],
    /// (modifiers, level)
    map: &'static [(u8, u8)],
}

/// The four types XKB requires, in its order. No key here is KEYPAD's (the
/// keypad types the same with Num Lock or without), but it must be there.
const TYPES: [KeyType; 4] = [
    KeyType { name: "ONE_LEVEL", mods: 0, levels: &["Any"], map: &[] },
    KeyType { name: "TWO_LEVEL", mods: SHIFT, levels: &["Base", "Shift"], map: &[(SHIFT, 1)] },
    KeyType { name: "ALPHABETIC", mods: SHIFT | LOCK, levels: &["Base", "Caps"], map: &[(SHIFT, 1), (LOCK, 1)] },
    KeyType { name: "KEYPAD", mods: SHIFT | MOD2, levels: &["Base", "Number"], map: &[(SHIFT, 1), (MOD2, 1)] },
];

/// name, the modifiers in which state lights it, which modifiers
const LEDS: [(&str, u8, u8); 3] = [("Caps Lock", USE_LOCKED, LOCK), ("Num Lock", USE_LOCKED, MOD2), ("Scroll Lock", 0, 0)];
const USE_LOCKED: u8 = 1 << 2;

const SET_MODS: u8 = 1;
const LOCK_MODS: u8 = 3;

/// The symbol interpretations, xkeyboard-config's "complete" reduced to
/// what this keyboard has: (keysym, how the modifiers match, the action,
/// its modifiers). The last is for any key with modifiers: it sets them
/// (flags: clear locks, use the key's modifiers).
const INTERPRETS: [(u32, u8, u8, u8); 3] = [
    (0xffe5, 1, LOCK_MODS, LOCK), // Caps_Lock, AnyOfOrNone(all)
    (0xff7f, 1, LOCK_MODS, MOD2), // Num_Lock
    (0, 2, SET_MODS, 0),          // Any, AnyOf(all)
];

/// The component names: keycodes, geometry, symbols, physical symbols,
/// types, compat.
const COMPONENTS: [&str; 6] = ["evdev+aliases(qwerty)", "pc(pc105)", "pc+us+inet(evdev)", "pc+us+inet(evdev)", "complete", "complete"];

/// Key names, as xkeyboard-config's evdev keycodes give them (the rest are
/// I and the keycode, from 120 up).
const KEY_NAMES_BY_CODE: &[(u8, [u8; 4])] = &[
    (9, *b"ESC\0"), (10, *b"AE01"), (11, *b"AE02"), (12, *b"AE03"), (13, *b"AE04"), (14, *b"AE05"),
    (15, *b"AE06"), (16, *b"AE07"), (17, *b"AE08"), (18, *b"AE09"), (19, *b"AE10"), (20, *b"AE11"),
    (21, *b"AE12"), (22, *b"BKSP"), (23, *b"TAB\0"), (24, *b"AD01"), (25, *b"AD02"), (26, *b"AD03"),
    (27, *b"AD04"), (28, *b"AD05"), (29, *b"AD06"), (30, *b"AD07"), (31, *b"AD08"), (32, *b"AD09"),
    (33, *b"AD10"), (34, *b"AD11"), (35, *b"AD12"), (36, *b"RTRN"), (37, *b"LCTL"), (38, *b"AC01"),
    (39, *b"AC02"), (40, *b"AC03"), (41, *b"AC04"), (42, *b"AC05"), (43, *b"AC06"), (44, *b"AC07"),
    (45, *b"AC08"), (46, *b"AC09"), (47, *b"AC10"), (48, *b"AC11"), (49, *b"TLDE"), (50, *b"LFSH"),
    (51, *b"BKSL"), (52, *b"AB01"), (53, *b"AB02"), (54, *b"AB03"), (55, *b"AB04"), (56, *b"AB05"),
    (57, *b"AB06"), (58, *b"AB07"), (59, *b"AB08"), (60, *b"AB09"), (61, *b"AB10"), (62, *b"RTSH"),
    (63, *b"KPMU"), (64, *b"LALT"), (65, *b"SPCE"), (66, *b"CAPS"), (67, *b"FK01"), (68, *b"FK02"),
    (69, *b"FK03"), (70, *b"FK04"), (71, *b"FK05"), (72, *b"FK06"), (73, *b"FK07"), (74, *b"FK08"),
    (75, *b"FK09"), (76, *b"FK10"), (77, *b"NMLK"), (78, *b"SCLK"), (79, *b"KP7\0"), (80, *b"KP8\0"),
    (81, *b"KP9\0"), (82, *b"KPSU"), (83, *b"KP4\0"), (84, *b"KP5\0"), (85, *b"KP6\0"), (86, *b"KPAD"),
    (87, *b"KP1\0"), (88, *b"KP2\0"), (89, *b"KP3\0"), (90, *b"KP0\0"), (91, *b"KPDL"), (92, *b"LVL3"),
    (94, *b"LSGT"), (95, *b"FK11"), (96, *b"FK12"), (97, *b"AB11"), (98, *b"KATA"), (99, *b"HIRA"),
    (100, *b"HENK"), (101, *b"HKTG"), (102, *b"MUHE"), (103, *b"JPCM"), (104, *b"KPEN"), (105, *b"RCTL"),
    (106, *b"KPDV"), (107, *b"PRSC"), (108, *b"RALT"), (109, *b"LNFD"), (110, *b"HOME"), (111, *b"UP\0\0"),
    (112, *b"PGUP"), (113, *b"LEFT"), (114, *b"RGHT"), (115, *b"END\0"), (116, *b"DOWN"), (117, *b"PGDN"),
    (118, *b"INS\0"), (119, *b"DELE"), (121, *b"MUTE"), (122, *b"VOL-"), (123, *b"VOL+"), (124, *b"POWR"),
    (125, *b"KPEQ"), (127, *b"PAUS"), (130, *b"HNGL"), (131, *b"HJCV"), (132, *b"AE13"), (133, *b"LWIN"),
    (134, *b"RWIN"), (135, *b"COMP"), (136, *b"STOP"), (137, *b"AGAI"), (138, *b"PROP"), (139, *b"UNDO"),
    (140, *b"FRNT"), (141, *b"COPY"), (142, *b"OPEN"), (143, *b"PAST"), (144, *b"FIND"), (145, *b"CUT\0"),
    (146, *b"HELP"), (191, *b"FK13"), (192, *b"FK14"), (193, *b"FK15"), (194, *b"FK16"), (195, *b"FK17"),
    (196, *b"FK18"), (197, *b"FK19"), (198, *b"FK20"), (199, *b"FK21"), (200, *b"FK22"), (201, *b"FK23"),
    (202, *b"FK24"), (203, *b"LVL5"), (204, *b"ALT\0"), (205, *b"META"), (206, *b"SUPR"), (207, *b"HYPR"),
];

fn key_name(kc: u8) -> [u8; 4] {
    if let Some(k) = KEY_NAMES_BY_CODE.iter().find(|k| k.0 == kc) {
        return k.1;
    }
    let mut n = [0u8; 4];
    if kc >= 120 {
        n.copy_from_slice(format!("I{kc}").as_bytes());
    }
    n
}

/// A key's type and keysyms (none for a key without any).
fn key(kc: u8) -> (u8, Vec<u32>) {
    let [a, b] = keymap::keysyms(kc);
    if a == 0 && b == 0 {
        (0, Vec::new())
    } else if a == b {
        (0, vec![a])
    } else if (b'a' as u32..=b'z' as u32).contains(&a) && b == a - 32 {
        (2, vec![a, b])
    } else {
        (1, vec![a, b])
    }
}

/// The modifiers a key sets.
fn modmap(kc: u8) -> u8 {
    let m = keymap::modifier_map();
    (0..8).filter(|&i| m[2 * i] == kc || m[2 * i + 1] == kc).fold(0, |a, i| a | 1 << i)
}

/// The lights: Caps Lock and Num Lock follow their modifiers.
fn leds_of(mods: u8) -> u32 {
    (mods & LOCK != 0) as u32 | ((mods & MOD2 != 0) as u32) << 1
}

/// A range of keys a request asks for, checked as CHK_KEY_RANGE does.
fn key_range(first: u8, n: u8) -> Result<(u8, u8), XErr> {
    if n > 0 && (first < MIN_KEY || first as u32 + n as u32 - 1 > MAX_KEY as u32) {
        return Err(err(BAD_VALUE, first as u32));
    }
    Ok((first, n))
}

/// A string as XKB counts it: a length, then the bytes, padded.
fn counted(v: &mut Vec<u8>, s: &str) {
    p16(v, s.len() as u16);
    v.extend_from_slice(s.as_bytes());
    pad(v);
}

/// What a GetMap reply carries: (first, count) of types, and of keys for
/// each of the keys' parts; the virtual modifiers asked about.
#[derive(Default)]
struct MapParts {
    types: (u8, u8),
    syms: (u8, u8),
    acts: (u8, u8),
    behaviors: (u8, u8),
    vmods: u16,
    explicit: (u8, u8),
    modmap: (u8, u8),
    vmodmap: (u8, u8),
}

/// A key's actions, one for each of its keysyms: modifier keys set (or
/// lock) their modifiers, the rest do nothing XKB need know of.
fn actions(kc: u8) -> Vec<[u8; 8]> {
    let mods = modmap(kc);
    if mods == 0 {
        return Vec::new();
    }
    let (_, syms) = key(kc);
    let act = |s: u32| match s {
        0xffe5 | 0xff7f => [LOCK_MODS, 0, mods, mods, 0, 0, 0, 0],
        _ => [SET_MODS, 5, mods, mods, 0, 0, 0, 0], // clear locks, use the key's modifiers
    };
    syms.into_iter().map(act).collect()
}

/// A bell that rang, for BellNotify.
pub struct Bell {
    pub class: u8,
    pub id: u8,
    pub percent: i8,
    pub pitch: u16,
    pub duration: u16,
    pub name: u32,
    pub window: u32,
    pub event_only: bool,
}

/// Fill in a reply's header: it goes inside another (GetKbdByName's).
fn seal(mut r: Vec<u8>, seq: u16) -> Vec<u8> {
    r[0] = 1;
    s16(&mut r, 2, seq);
    let n = ((r.len() - 32) / 4) as u32;
    s32(&mut r, 4, n);
    r
}

impl Server {
    /// The root's _XKB_RULES_NAMES, which setxkbmap reads the layout from.
    pub fn xkb_init(&mut self) {
        let name = self.intern("_XKB_RULES_NAMES", false);
        let data = b"evdev\0pc105\0us\0\0\0".to_vec();
        if let Some(root) = self.wins.get_mut(&ROOT) {
            root.props.push(Prop { name, ty: ATOM_STRING, format: 8, data });
        }
    }

    pub fn xkb_request(&mut self, cid: u32, rq: &[u8]) -> XRes {
        let on = self.clients.get(&cid).is_some_and(|c| c.xkb.on);
        if rq[1] != 0 && !on {
            return Err(err(BAD_ACCESS, 0));
        }
        if rq[1] != 0 && rq[1] != 101 {
            need(rq, 8)?;
            let dev = g16(rq, 4);
            // the core keyboard (or pointer), by name or by number
            if !matches!(dev, 0x100 | 0x200 | 3) {
                return Err(err(XKB_FIRST_ERROR, 0xff00_0000 | dev as u32));
            }
        }
        match rq[1] {
            0 => self.xkb_use(cid, rq),
            1 => self.xkb_select(cid, rq),
            3 => {
                need(rq, 28)?;
                if !(-100..=100).contains(&(rq[10] as i8)) {
                    return Err(err(BAD_VALUE, rq[10] as u32));
                }
                let b = Bell {
                    class: g16(rq, 6) as u8,
                    id: g16(rq, 8) as u8,
                    percent: rq[10] as i8,
                    pitch: g16(rq, 14),
                    duration: g16(rq, 16),
                    name: g32(rq, 20),
                    window: g32(rq, 24),
                    event_only: rq[12] != 0,
                };
                if !b.event_only {
                    self.fe.push(crate::server::FeCmd::Bell);
                }
                self.xkb_bell(b);
                Ok(())
            }
            4 => {
                let mut r = vec![0u8; 32];
                r[1] = DEVICE;
                let mods = (self.input.mods & 0xff) as u8;
                r[8] = mods;
                r[9] = mods & !LOCK;
                r[11] = mods & LOCK;
                r[18..23].fill(mods); // compat, grab, compat grab, lookup, compat lookup
                s16(&mut r, 24, self.input.buttons);
                self.reply(cid, r);
                Ok(())
            }
            // LatchLockState, SetControls, SetMap, SetCompatMap,
            // SetIndicatorMap, SetNamedIndicator, SetNames, SetGeometry,
            // SetDeviceInfo: the keyboard stays as it is
            5 | 7 | 9 | 11 | 14 | 16 | 18 | 20 | 25 => Ok(()),
            6 => {
                let mut r = vec![0u8; 92];
                r[1] = DEVICE;
                r[8] = 1; // mouse keys' button
                r[9] = 1; // groups
                for (o, v) in [(20, 660), (22, 40), (24, 300), (26, 300), (28, 160), (30, 40), (32, 30), (34, 30), (36, 500), (40, 120)] {
                    s16(&mut r, o, v);
                }
                s32(&mut r, 56, 1 | 1 << 9); // repeat keys, audible bell
                r[60..92].fill(0xff); // every key repeats
                self.reply(cid, r);
                Ok(())
            }
            8 => self.xkb_get_map(cid, rq),
            10 => {
                need(rq, 12)?;
                let (groups, all, first, n) = (rq[6], rq[7] != 0, g16(rq, 8), g16(rq, 10));
                let (first, n) = if all { (0, INTERPRETS.len() as u16) } else { (first, n) };
                if first as usize + n as usize > INTERPRETS.len() {
                    return Err(err(BAD_VALUE, INTERPRETS.len() as u32));
                }
                let r = Self::compat_reply(groups, first, n);
                self.reply(cid, r);
                Ok(())
            }
            12 => {
                let mut r = vec![0u8; 32];
                r[1] = DEVICE;
                s32(&mut r, 8, self.leds());
                self.reply(cid, r);
                Ok(())
            }
            13 => {
                need(rq, 12)?;
                let r = Self::indicator_reply(g32(rq, 8));
                self.reply(cid, r);
                Ok(())
            }
            15 => {
                need(rq, 16)?;
                let atom = g32(rq, 12);
                let mut r = vec![0u8; 32];
                r[1] = DEVICE;
                s32(&mut r, 8, atom);
                r[15] = 255; // XkbNoIndicator
                r[28] = 1; // supported
                let led = LEDS.iter().position(|l| atom != 0 && self.intern(l.0, true) == atom);
                if let Some(i) = led {
                    r[12] = 1;
                    r[13] = (self.leds() >> i & 1) as u8;
                    r[14] = 1;
                    r[15] = i as u8;
                    r[19] = LEDS[i].1;
                    r[20] = LEDS[i].2;
                    r[21] = LEDS[i].2;
                }
                self.reply(cid, r);
                Ok(())
            }
            17 => {
                need(rq, 12)?;
                let which = g32(rq, 8);
                if which & !ALL_NAMES != 0 {
                    return Err(err(BAD_VALUE, which));
                }
                let r = self.names_reply(which, true);
                self.reply(cid, r);
                Ok(())
            }
            19 => {
                need(rq, 12)?;
                let mut r = vec![0u8; 32];
                r[1] = DEVICE;
                s32(&mut r, 8, g32(rq, 8)); // no geometry by that name
                self.reply(cid, r);
                Ok(())
            }
            21 => {
                need(rq, 28)?;
                let (change, value) = (g32(rq, 8), g32(rq, 12));
                if change & !ALL_CLIENT_FLAGS != 0 || value & !change != 0 {
                    return Err(err(BAD_VALUE, change));
                }
                let c = self.clients.get_mut(&cid).ok_or(err(BAD_ACCESS, 0))?;
                c.xkb.flags = c.xkb.flags & !change | value;
                let flags = c.xkb.flags;
                let mut r = vec![0u8; 32];
                s32(&mut r, 8, ALL_CLIENT_FLAGS);
                s32(&mut r, 12, flags);
                self.reply(cid, r);
                Ok(())
            }
            22 => {
                let mut r = vec![0u8; 32]; // no keymap files to list
                r[1] = DEVICE;
                self.reply(cid, r);
                Ok(())
            }
            23 => self.xkb_get_kbd_by_name(cid, rq),
            24 => {
                need(rq, 16)?;
                let wanted = g16(rq, 6);
                let mut r = vec![0u8; 32];
                r[1] = DEVICE;
                s16(&mut r, 8, wanted & 1); // no button actions, no indicator feedbacks
                s16(&mut r, 10, 0x1e);
                r[21] = 1; // its own state
                s16(&mut r, 24, 0xff00); // XkbXINone
                let kind = self.intern("KEYBOARD", false);
                s32(&mut r, 28, kind);
                counted(&mut r, "Virtual core keyboard");
                self.reply(cid, r);
                Ok(())
            }
            101 => {
                self.reply(cid, vec![0u8; 32]);
                Ok(())
            }
            _ => Err(err(BAD_REQUEST, 0)),
        }
    }

    fn xkb_use(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 8)?;
        let (major, minor) = (g16(rq, 4), g16(rq, 6));
        // 0.65, before 1.0 was out, is the same
        let ok = major == 1 || (major == 0 && minor == 65);
        if ok {
            if let Some(c) = self.clients.get_mut(&cid) {
                c.xkb.on = true;
            }
        }
        let mut r = vec![0u8; 32];
        r[1] = ok as u8;
        s16(&mut r, 8, 1);
        s16(&mut r, 10, 0);
        self.reply(cid, r);
        Ok(())
    }

    fn xkb_select(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 16)?;
        let (which, clear, all, affect_map, map) = (g16(rq, 6), g16(rq, 8), g16(rq, 10), g16(rq, 12), g16(rq, 14));
        if which >> 12 != 0 {
            return Err(err(BAD_VALUE, which as u32));
        }
        let c = self.clients.get_mut(&cid).ok_or(err(BAD_ACCESS, 0))?;
        let sel = &mut c.xkb.select;
        if which & 2 != 0 {
            if clear & 2 != 0 {
                sel[1] = 0;
            } else if all & 2 != 0 {
                sel[1] = !0;
            } else {
                sel[1] = sel[1] & !(affect_map as u32) | (affect_map & map) as u32;
            }
        }
        let mut o = 16;
        for (i, s) in sel.iter_mut().enumerate() {
            let bit = 1u16 << i;
            if i == 1 || which & bit == 0 {
                continue;
            }
            // the size of its affect and details fields
            let size = match i {
                0 | 2 | 6 | 10 | 11 => 2,
                3..=5 => 4,
                _ => 1,
            };
            if clear & bit != 0 {
                *s = 0;
            } else if all & bit != 0 {
                *s = !0;
            } else {
                need(rq, o + 2 * size)?;
                let (affect, details) = match size {
                    1 => (rq[o] as u32, rq[o + 1] as u32),
                    2 => (g16(rq, o) as u32, g16(rq, o + 2) as u32),
                    _ => (g32(rq, o), g32(rq, o + 4)),
                };
                *s = *s & !affect | (affect & details);
                o += 2 * size.max(2);
            }
        }
        Ok(())
    }

    fn xkb_get_map(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 28)?;
        let (full, partial) = (g16(rq, 6), g16(rq, 8));
        if full & partial != 0 {
            return Err(err(BAD_MATCH, 0));
        }
        if (full | partial) & !0xff != 0 {
            return Err(err(BAD_VALUE, (full | partial) as u32));
        }
        let keys = |bit: u16, o: usize| {
            if full & bit != 0 {
                Ok((MIN_KEY, NUM_KEYS))
            } else if partial & bit != 0 {
                key_range(rq[o], rq[o + 1])
            } else {
                Ok((0, 0))
            }
        };
        let types = if full & KEY_TYPES != 0 {
            (0, TYPES.len() as u8)
        } else if partial & KEY_TYPES != 0 {
            if rq[10] as usize + rq[11] as usize > TYPES.len() {
                return Err(err(BAD_VALUE, rq[10] as u32));
            }
            (rq[10], rq[11])
        } else {
            (0, 0)
        };
        let vmods = if full & VIRTUAL_MODS != 0 {
            !0
        } else if partial & VIRTUAL_MODS != 0 {
            g16(rq, 18)
        } else {
            0
        };
        let parts = MapParts {
            types,
            syms: keys(KEY_SYMS, 12)?,
            acts: keys(KEY_ACTIONS, 14)?,
            behaviors: keys(KEY_BEHAVIORS, 16)?,
            vmods,
            explicit: keys(EXPLICIT, 20)?,
            modmap: keys(MODIFIER_MAP, 22)?,
            vmodmap: keys(VIRTUAL_MOD_MAP, 24)?,
        };
        self.reply(cid, Self::map_reply(&parts));
        Ok(())
    }

    /// A GetMap reply. The server's side of the keyboard is the modifier
    /// keys' actions: no behaviours, virtual modifiers or explicit parts.
    fn map_reply(m: &MapParts) -> Vec<u8> {
        let keys = |(first, n): (u8, u8)| first as u32..first as u32 + n as u32;
        let mut r = vec![0u8; 40];
        r[1] = DEVICE;
        r[10] = MIN_KEY;
        r[11] = MAX_KEY;
        let mut present = 0;
        if m.types.1 > 0 {
            present |= KEY_TYPES;
            (r[14], r[15]) = m.types;
            for t in &TYPES[m.types.0 as usize..(m.types.0 + m.types.1) as usize] {
                r.extend_from_slice(&[t.mods, t.mods, 0, 0, t.levels.len() as u8, t.map.len() as u8, 0, 0]);
                for &(mods, level) in t.map {
                    r.extend_from_slice(&[1, mods, level, mods, 0, 0, 0, 0]);
                }
            }
        }
        r[16] = TYPES.len() as u8;
        if m.syms.1 > 0 {
            present |= KEY_SYMS;
            (r[17], r[20]) = m.syms;
            let mut total = 0;
            for kc in keys(m.syms) {
                let (kt, syms) = key(kc as u8);
                let width = syms.len().max(1) as u8;
                let groups = !syms.is_empty() as u8;
                r.extend_from_slice(&[kt, 0, 0, 0, groups, width]);
                p16(&mut r, syms.len() as u16);
                for s in &syms {
                    p32(&mut r, *s);
                }
                total += syms.len();
            }
            s16(&mut r, 18, total as u16);
        }
        if m.acts.1 > 0 {
            present |= KEY_ACTIONS;
            (r[21], r[24]) = m.acts;
            let acts: Vec<Vec<[u8; 8]>> = keys(m.acts).map(|kc| actions(kc as u8)).collect();
            r.extend(acts.iter().map(|a| a.len() as u8));
            pad(&mut r);
            r.extend(acts.iter().flatten().flatten());
            s16(&mut r, 22, acts.iter().map(Vec::len).sum::<usize>() as u16);
        }
        if m.behaviors.1 > 0 {
            present |= KEY_BEHAVIORS;
            (r[25], r[26]) = m.behaviors;
        }
        if m.vmods != 0 {
            present |= VIRTUAL_MODS;
            s16(&mut r, 38, m.vmods);
            r.resize(r.len() + pad4(m.vmods.count_ones() as usize), 0);
        }
        if m.explicit.1 > 0 {
            present |= EXPLICIT;
            (r[28], r[29]) = m.explicit;
        }
        if m.modmap.1 > 0 {
            present |= MODIFIER_MAP;
            (r[31], r[32]) = m.modmap;
            let mut n = 0;
            for kc in keys(m.modmap) {
                let mods = modmap(kc as u8);
                if mods != 0 {
                    r.extend_from_slice(&[kc as u8, mods]);
                    n += 1;
                }
            }
            r[33] = n;
            pad(&mut r);
        }
        if m.vmodmap.1 > 0 {
            present |= VIRTUAL_MOD_MAP;
            (r[34], r[35]) = m.vmodmap;
        }
        s16(&mut r, 12, present);
        r
    }

    /// A GetCompatMap reply: n of the symbol interpretations from first,
    /// and each group asked for, mapped to no modifiers.
    fn compat_reply(groups: u8, first: u16, n: u16) -> Vec<u8> {
        let mut r = vec![0u8; 32];
        r[1] = DEVICE;
        r[8] = groups;
        s16(&mut r, 10, first);
        s16(&mut r, 12, n);
        s16(&mut r, 14, INTERPRETS.len() as u16);
        for &(sym, matching, act, mods) in &INTERPRETS[first as usize..(first + n) as usize] {
            p32(&mut r, sym);
            // all modifiers, how they match, no virtual modifier, no flags
            r.extend_from_slice(&[0xff, matching, 0xff, 0]);
            r.extend_from_slice(&[act, if act == SET_MODS { 5 } else { 0 }, mods, mods, 0, 0, 0, 0]);
        }
        r.resize(r.len() + 4 * (groups & 0xf).count_ones() as usize, 0);
        r
    }

    fn indicator_reply(which: u32) -> Vec<u8> {
        let mut r = vec![0u8; 32];
        r[1] = DEVICE;
        s32(&mut r, 8, which);
        s32(&mut r, 12, (1 << LEDS.len()) - 1); // they're real lights
        r[16] = which.count_ones() as u8;
        for i in (0..32).filter(|i| which >> i & 1 != 0) {
            let (_, use_mods, mods) = LEDS.get(i).copied().unwrap_or(("", 0, 0));
            r.extend_from_slice(&[0, 0, 0, use_mods, mods, mods, 0, 0, 0, 0, 0, 0]);
        }
        r
    }

    /// A GetNames reply for which (what there is of it), with the keys'
    /// names over every key if keys.
    fn names_reply(&mut self, mut which: u32, keys: bool) -> Vec<u8> {
        // no virtual modifiers, key aliases or radio groups to name
        which &= !(VIRTUAL_MOD_NAMES | KEY_ALIASES | RG_NAMES);
        let mut r = vec![0u8; 32];
        r[1] = DEVICE;
        r[12] = MIN_KEY;
        r[13] = MAX_KEY;
        r[14] = TYPES.len() as u8;
        if keys {
            r[18] = MIN_KEY;
            r[19] = NUM_KEYS;
        }
        for (i, name) in COMPONENTS.iter().enumerate() {
            if which >> i & 1 != 0 {
                let a = self.intern(name, false);
                p32(&mut r, a);
            }
        }
        if which & KEY_TYPE_NAMES != 0 {
            for t in &TYPES {
                let a = self.intern(t.name, false);
                p32(&mut r, a);
            }
        }
        if which & KT_LEVEL_NAMES != 0 {
            for t in &TYPES {
                p8(&mut r, t.levels.len() as u8);
            }
            pad(&mut r);
            let mut n = 0;
            for l in TYPES.iter().flat_map(|t| t.levels) {
                let a = self.intern(l, false);
                p32(&mut r, a);
                n += 1;
            }
            s16(&mut r, 26, n);
        }
        if which & INDICATOR_NAMES != 0 {
            s32(&mut r, 20, (1 << LEDS.len()) - 1);
            for l in LEDS {
                let a = self.intern(l.0, false);
                p32(&mut r, a);
            }
        }
        if which & GROUP_NAMES != 0 {
            r[15] = 1;
            let a = self.intern("English (US)", false);
            p32(&mut r, a);
        }
        if which & KEY_NAMES != 0 {
            for kc in MIN_KEY..=MAX_KEY {
                r.extend_from_slice(&key_name(kc));
            }
        }
        s32(&mut r, 8, which);
        r
    }

    fn xkb_get_kbd_by_name(&mut self, cid: u32, rq: &[u8]) -> XRes {
        need(rq, 13)?;
        if rq[12] != 0 {
            return Err(err(BAD_MATCH, 0)); // a keymap by name: Xorg won't either
        }
        let (needed, wanted) = (g16(rq, 6), g16(rq, 8));
        if (needed | wanted) & !0xff != 0 {
            return Err(err(BAD_VALUE, (needed | wanted) as u32));
        }
        // whatever the names, the keyboard there is (it can't be replaced)
        let reported = (needed | wanted) & !GBN_GEOMETRY;
        let seq = self.clients.get(&cid).map_or(0, |c| c.seq);
        let mut r = vec![0u8; 32];
        r[1] = DEVICE;
        r[8] = MIN_KEY;
        r[9] = MAX_KEY;
        s16(&mut r, 12, reported);
        s16(&mut r, 14, reported);
        if reported & (GBN_SYMBOLS | GBN_TYPES) != 0 {
            let client = reported & GBN_CLIENT_SYMBOLS != 0;
            let all_keys = if client { (MIN_KEY, NUM_KEYS) } else { (0, 0) };
            let types = if reported & (GBN_TYPES | GBN_CLIENT_SYMBOLS) != 0 { (0, TYPES.len() as u8) } else { (0, 0) };
            let server = if reported & GBN_SERVER_SYMBOLS != 0 { (MIN_KEY, NUM_KEYS) } else { (0, 0) };
            let parts = MapParts {
                types,
                syms: all_keys,
                modmap: all_keys,
                acts: server,
                behaviors: server,
                explicit: server,
                vmodmap: server,
                vmods: if server.1 > 0 { !0 } else { 0 },
            };
            let m = Self::map_reply(&parts);
            r.extend(seal(m, seq));
        }
        if reported & GBN_COMPAT_MAP != 0 {
            r.extend(seal(Self::compat_reply(0xf, 0, INTERPRETS.len() as u16), seq));
        }
        if reported & GBN_INDICATOR_MAP != 0 {
            r.extend(seal(Self::indicator_reply(!0), seq));
        }
        if reported & (GBN_KEY_NAMES | GBN_OTHER_NAMES) != 0 {
            let mut which = if reported & GBN_OTHER_NAMES != 0 { ALL_NAMES } else { 0 };
            let keys = reported & GBN_KEY_NAMES != 0;
            if keys {
                which |= KEY_NAMES;
            } else {
                which &= !KEY_NAMES;
            }
            let n = self.names_reply(which, keys);
            r.extend(seal(n, seq));
        }
        self.reply(cid, r);
        Ok(())
    }

    fn leds(&self) -> u32 {
        leds_of(self.input.mods as u8)
    }

    /// Tell the clients that asked that the modifiers went from old to what
    /// they are now.
    pub fn xkb_mods_changed(&mut self, old: u16) {
        let (was, now) = (old as u8, self.input.mods as u8);
        if was != now {
            let mut changed = 1 | 1 << 8 | 1 << 9 | 1 << 10 | 1 << 11 | 1 << 12; // effective, compat, grab, lookup
            if (was ^ now) & !LOCK != 0 {
                changed |= 1 << 1; // base
            }
            if (was ^ now) & LOCK != 0 {
                changed |= 1 << 3; // locked
            }
            let mut e = event(XKB_FIRST_EVENT);
            e[1] = STATE_NOTIFY as u8;
            s32(&mut e, 4, self.time());
            e[8] = DEVICE;
            e[9] = now;
            e[10] = now & !LOCK;
            e[12] = now & LOCK;
            e[19..24].fill(now);
            s16(&mut e, 24, self.input.buttons);
            s16(&mut e, 26, changed);
            self.xkb_send(STATE_NOTIFY, changed as u32, &e);
        }
        let (leds, old_leds) = (self.leds(), leds_of(was));
        if leds != old_leds {
            let mut e = event(XKB_FIRST_EVENT);
            e[1] = INDICATOR_STATE_NOTIFY as u8;
            s32(&mut e, 4, self.time());
            e[8] = DEVICE;
            s32(&mut e, 12, leds);
            s32(&mut e, 16, leds ^ old_leds);
            self.xkb_send(INDICATOR_STATE_NOTIFY, leds ^ old_leds, &e);
        }
    }

    /// BellNotify, to the clients that asked.
    pub fn xkb_bell(&mut self, b: Bell) {
        // the percent of the base volume, as the core Bell has it
        let base = 50i32;
        let p = b.percent as i32;
        let percent = if p >= 0 { base - base * p / 100 + p } else { base + base * p / 100 };
        let mut e = event(XKB_FIRST_EVENT);
        e[1] = BELL_NOTIFY as u8;
        s32(&mut e, 4, self.time());
        e[8] = DEVICE;
        e[9] = b.class;
        e[10] = b.id;
        e[11] = percent as u8;
        s16(&mut e, 12, if b.pitch == 0 { 400 } else { b.pitch });
        s16(&mut e, 14, if b.duration == 0 { 100 } else { b.duration });
        s32(&mut e, 16, b.name);
        s32(&mut e, 20, b.window);
        e[24] = b.event_only as u8;
        self.xkb_send(BELL_NOTIFY, !0, &e);
    }

    fn xkb_send(&mut self, kind: usize, details: u32, e: &[u8; 32]) {
        let to: Vec<u32> = self.clients.values().filter(|c| c.xkb.on && c.xkb.select[kind] & details != 0).map(|c| c.id).collect();
        for c in to {
            self.send_event(c, e);
        }
    }
}
