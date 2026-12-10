// SPDX-License-Identifier: MIT
//! A terminal tab: Alacritty's terminal emulator (alacritty_terminal) on a
//! pseudo-terminal running the user's shell, drawn with the built-in DejaVu
//! Sans Mono. Keys become the bytes xterm would send; the mouse selects
//! text, or is reported to programs that ask for it.

use crate::net::{Msg, Notify};
use crate::ui::{mix, Canvas, Kit, MONO};
use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg as LoopMsg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Rgb};
use std::collections::HashMap;
use std::sync::Arc;
use winit::event::KeyEvent;
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;

pub type TermEvent = Event;

pub const BG: u32 = 0x16181d;
pub const FG: u32 = 0xd8dde6;
const CURSOR: u32 = 0x7fb0ff;
const SELECTION: u32 = 0x3a4a66;

const ANSI: [u32; 16] = [
    0x2a2e36, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xc8ccd4, // normal
    0x5c6370, 0xf07f88, 0xb0d98f, 0xf0d090, 0x7fc1ff, 0xd895ef, 0x6fd0dc, 0xffffff, // bright
];

fn dim(c: u32) -> u32 {
    mix(BG, c, 170)
}

/// Colour number i: the 16 above, the 6x6x6 cube, the greys, then the
/// named ones (foreground, background, cursor, dim ...).
fn palette(i: usize) -> u32 {
    match i {
        0..=15 => ANSI[i],
        16..=231 => {
            let v = |n: usize| if n == 0 { 0 } else { (55 + n * 40) as u32 };
            let n = i - 16;
            v(n / 36) << 16 | v(n / 6 % 6) << 8 | v(n % 6)
        }
        232..=255 => {
            let g = (8 + (i - 232) * 10) as u32;
            g << 16 | g << 8 | g
        }
        256 => FG,
        257 => BG,
        258 => CURSOR,
        259..=266 => dim(ANSI[i - 259]),
        267 => 0xffffff,
        268 => dim(FG),
        _ => FG,
    }
}

fn rgb(c: Rgb) -> u32 {
    (c.r as u32) << 16 | (c.g as u32) << 8 | c.b as u32
}

#[derive(Clone)]
pub struct Listener {
    id: u64,
    notify: Notify,
}

impl EventListener for Listener {
    fn send_event(&self, e: Event) {
        (self.notify)(Msg::Term(self.id, e));
    }
}

struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

/// A cell's size, in device pixels, and the font size that fills it.
#[derive(Clone, Copy, PartialEq)]
pub struct CellSize {
    pub w: i32,
    pub h: i32,
    pub ascent: i32,
    pub px: f32,
}

impl CellSize {
    /// Cells for DejaVu Sans Mono at pt points, s device pixels a point.
    pub fn new(kit: &Kit, pt: f32, s: i32) -> CellSize {
        let px = pt * s as f32;
        let (a, d) = kit.line(MONO, px);
        CellSize { w: kit.advance(MONO, px, 'M').round() as i32, h: (a + d).ceil() as i32 + s, ascent: a.round() as i32 + s / 2, px }
    }
}

pub struct TermTab {
    pub term: Arc<FairMutex<Term<Listener>>>,
    tx: EventLoopSender,
    pub cols: usize,
    pub rows: usize,
    pub title: String,
    /// the button held for a selection, and when and where the last click was
    selecting: bool,
    last_click: Option<(std::time::Instant, usize, usize, u32)>,
    /// the button reported to the program as held, if any
    reported: Option<u8>,
}

impl TermTab {
    pub fn spawn(id: u64, cols: usize, rows: usize, cell: CellSize, env: HashMap<String, String>, notify: Notify) -> std::io::Result<TermTab> {
        let listener = Listener { id, notify };
        let term = Term::new(Config::default(), &Size { cols, rows }, listener.clone());
        let term = Arc::new(FairMutex::new(term));
        let opts = tty::Options {
            shell: None,
            working_directory: std::env::var_os("HOME").map(Into::into),
            drain_on_exit: true,
            env,
            #[cfg(windows)]
            escape_args: true,
        };
        let ws = WindowSize { num_lines: rows as u16, num_cols: cols as u16, cell_width: cell.w as u16, cell_height: cell.h as u16 };
        let pty = tty::new(&opts, ws, id)?;
        let el = EventLoop::new(term.clone(), listener, pty, true, false)?;
        let tx = el.channel();
        el.spawn();
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "shell".into());
        let title = shell.rsplit('/').next().unwrap_or("shell").to_string();
        Ok(TermTab { term, tx, cols, rows, title, selecting: false, last_click: None, reported: None })
    }

    pub fn write(&self, b: impl Into<Vec<u8>>) {
        let _ = self.tx.send(LoopMsg::Input(b.into().into()));
    }

    pub fn resize(&mut self, cols: usize, rows: usize, cell: CellSize) {
        let (cols, rows) = (cols.max(2), rows.max(1));
        if (cols, rows) == (self.cols, self.rows) {
            return;
        }
        self.cols = cols;
        self.rows = rows;
        self.term.lock().resize(Size { cols, rows });
        let ws = WindowSize { num_lines: rows as u16, num_cols: cols as u16, cell_width: cell.w as u16, cell_height: cell.h as u16 };
        let _ = self.tx.send(LoopMsg::Resize(ws));
    }

    pub fn window_size(&self, cell: CellSize) -> WindowSize {
        WindowSize { num_lines: self.rows as u16, num_cols: self.cols as u16, cell_width: cell.w as u16, cell_height: cell.h as u16 }
    }

    pub fn mode(&self) -> TermMode {
        *self.term.lock().mode()
    }

    pub fn color(&self, i: usize) -> Rgb {
        let t = self.term.lock();
        match t.colors()[i] {
            Some(c) => c,
            None => {
                let v = palette(i);
                Rgb { r: (v >> 16) as u8, g: (v >> 8) as u8, b: v as u8 }
            }
        }
    }

    pub fn focus(&self, on: bool) {
        let mode = {
            let mut t = self.term.lock();
            t.is_focused = on;
            *t.mode()
        };
        if mode.contains(TermMode::FOCUS_IN_OUT) {
            self.write(if on { &b"\x1b[I"[..] } else { &b"\x1b[O"[..] });
        }
    }

    /// Text typed or pasted: to the program, scrolled back to the bottom.
    pub fn send_text(&self, s: &str, paste: bool) {
        let mode = {
            let mut t = self.term.lock();
            t.scroll_display(Scroll::Bottom);
            t.selection = None;
            *t.mode()
        };
        if paste && mode.contains(TermMode::BRACKETED_PASTE) {
            let clean = s.replace('\x1b', "");
            self.write(format!("\x1b[200~{clean}\x1b[201~"));
        } else if paste {
            self.write(s.replace("\r\n", "\r").replace('\n', "\r"));
        } else {
            self.write(s.as_bytes().to_vec());
        }
    }

    pub fn copy(&self) -> Option<String> {
        self.term.lock().selection_to_string().filter(|s| !s.is_empty())
    }

    /// A key, as the bytes xterm sends for it; false if it means nothing
    /// to a terminal.
    pub fn key(&self, ev: &KeyEvent, mods: ModifiersState, option_is_meta: bool) -> bool {
        let Some(b) = key_bytes(ev, mods, self.mode(), option_is_meta) else { return false };
        {
            let mut t = self.term.lock();
            t.scroll_display(Scroll::Bottom);
            t.selection = None;
        }
        self.write(b);
        true
    }

    // ---- the mouse ----

    fn wants_mouse(&self, shift: bool) -> bool {
        !shift && self.mode().intersects(TermMode::MOUSE_MODE)
    }

    fn report(&self, button: u8, col: usize, row: usize, press: bool, mods: ModifiersState) {
        let mode = self.mode();
        let mut b = button as u32;
        if mods.shift_key() {
            b += 4;
        }
        if mods.alt_key() {
            b += 8;
        }
        if mods.control_key() {
            b += 16;
        }
        if mode.contains(TermMode::SGR_MOUSE) {
            self.write(format!("\x1b[<{};{};{}{}", b, col + 1, row + 1, if press { 'M' } else { 'm' }));
        } else {
            let b = if press { b } else { 3 + (b & !3) };
            let c = |v: usize| (32 + 1 + v.min(222)) as u8;
            self.write(vec![0x1b, b'[', b'M', 32 + b as u8, c(col), c(row)]);
        }
    }

    fn point(&self, col: usize, row: usize) -> Point {
        let off = self.term.lock().grid().display_offset() as i32;
        Point::new(Line(row as i32 - off), Column(col.min(self.cols - 1)))
    }

    /// A button at cell (col, row), side: which half of the cell.
    pub fn button(&mut self, button: u8, press: bool, col: usize, row: usize, right_half: bool, mods: ModifiersState) {
        let (col, row) = (col.min(self.cols - 1), row.min(self.rows - 1));
        if self.wants_mouse(mods.shift_key()) || (!press && self.reported.is_some()) {
            let b = match button {
                1 => 0,
                2 => 1,
                3 => 2,
                _ => return,
            };
            self.reported = if press { Some(b) } else { None };
            self.report(b, col, row, press, mods);
            return;
        }
        if button != 1 {
            return;
        }
        let side = if right_half { Side::Right } else { Side::Left };
        if press {
            let now = std::time::Instant::now();
            let n = match self.last_click {
                Some((t, c, r, n)) if now.duration_since(t).as_millis() < 400 && c == col && r == row => n % 3 + 1,
                _ => 1,
            };
            self.last_click = Some((now, col, row, n));
            let ty = match n {
                2 => SelectionType::Semantic,
                3 => SelectionType::Lines,
                _ => SelectionType::Simple,
            };
            let p = self.point(col, row);
            let mut t = self.term.lock();
            t.selection = Some(Selection::new(ty, p, side));
            if n > 1 {
                if let Some(s) = t.selection.as_mut() {
                    s.update(p, side);
                }
            }
            self.selecting = true;
        } else {
            self.selecting = false;
        }
    }

    /// The pointer moved to cell (col, row).
    pub fn motion(&mut self, col: usize, row: usize, right_half: bool, mods: ModifiersState) {
        let (col, row) = (col.min(self.cols - 1), row.min(self.rows - 1));
        if let Some(b) = self.reported {
            if self.mode().intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) {
                self.report(b + 32, col, row, true, mods);
            }
            return;
        }
        if self.selecting {
            let p = self.point(col, row);
            let side = if right_half { Side::Right } else { Side::Left };
            if let Some(s) = self.term.lock().selection.as_mut() {
                s.update(p, side);
            }
        }
    }

    /// The wheel: lines, up positive.
    pub fn wheel(&mut self, lines: i32, col: usize, row: usize, mods: ModifiersState) {
        if lines == 0 {
            return;
        }
        let mode = self.mode();
        if self.wants_mouse(mods.shift_key()) {
            for _ in 0..lines.abs() {
                self.report(if lines > 0 { 64 } else { 65 }, col.min(self.cols - 1), row.min(self.rows - 1), true, mods);
            }
        } else if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
            let k = if mode.contains(TermMode::APP_CURSOR) { "\x1bO" } else { "\x1b[" };
            let s: String = (0..lines.abs()).map(|_| format!("{k}{}", if lines > 0 { 'A' } else { 'B' })).collect();
            self.write(s);
        } else {
            self.term.lock().scroll_display(Scroll::Delta(lines));
        }
    }

    // ---- drawing ----

    /// The grid at (x0, y0) in device pixels.
    pub fn render(&self, kit: &Kit, cv: &mut Canvas, x0: i32, y0: i32, cell: CellSize, focused: bool) {
        let t = self.term.lock();
        render_term(&t, self.rows, kit, cv, x0, y0, cell, focused);
    }
}

fn render_term<T: EventListener>(term: &Term<T>, rows: usize, kit: &Kit, cv: &mut Canvas, x0: i32, y0: i32, cell: CellSize, focused: bool) {
    let content = term.renderable_content();
    let colors = content.colors;
    let off = content.display_offset as i32;
    let resolve = |c: Color| -> u32 {
        match c {
            Color::Spec(v) => rgb(v),
            Color::Named(n) => colors[n as usize].map_or_else(|| palette(n as usize), rgb),
            Color::Indexed(i) => colors[i as usize].map_or_else(|| palette(i as usize), rgb),
        }
    };
    let bg_default = colors[NamedColor::Background as usize].map_or(BG, rgb);
    let sel = content.selection;
    let cursor = content.cursor;
    for ind in content.display_iter {
        let row = ind.point.line.0 + off;
        let col = ind.point.column.0 as i32;
        let cellv = ind.cell;
        if row < 0 || row >= rows as i32 {
            continue;
        }
        let f = cellv.flags;
        if f.contains(Flags::WIDE_CHAR_SPACER) {
            continue;
        }
        let mut fg = resolve(cellv.fg);
        let mut bg = resolve(cellv.bg);
        if f.contains(Flags::DIM) {
            fg = mix(bg_default, fg, 170);
        }
        if f.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        if f.contains(Flags::HIDDEN) {
            fg = bg;
        }
        let selected = sel.as_ref().is_some_and(|s| s.contains(ind.point));
        if selected {
            bg = SELECTION;
        }
        let wide = if f.contains(Flags::WIDE_CHAR) { 2 } else { 1 };
        let (x, y) = (x0 + col * cell.w, y0 + row * cell.h);
        let w = cell.w * wide;
        let is_cursor = cursor.point == ind.point && cursor.shape != CursorShape::Hidden;
        if bg != bg_default {
            cv.fill(x, y, w, cell.h, bg);
        }
        if is_cursor && focused && cursor.shape == CursorShape::Block {
            cv.fill(x, y, w, cell.h, colors[NamedColor::Cursor as usize].map_or(CURSOR, rgb));
            fg = bg_default;
        }
        let c = cellv.c;
        if c != ' ' && c != '\t' && c != '\0' && !cv.box_char(c, x, y, w, cell.h, fg) {
            let face = MONO + f.contains(Flags::BOLD) as usize + 2 * f.contains(Flags::ITALIC) as usize;
            if let Some(fc) = kit.face_for(face, c) {
                let g = kit.glyph(fc, cell.px, c);
                // centred in its cell(s), whatever the face's width
                let dx = ((w as f32 - g.adv) / 2.0).round() as i32;
                cv.glyph(&g, x + dx, y + cell.ascent, fg);
            }
        }
        if f.intersects(Flags::ALL_UNDERLINES) {
            cv.fill(x, y + cell.ascent + cell.h / 10, w, (cell.h / 16).max(1), fg);
        }
        if f.contains(Flags::STRIKEOUT) {
            cv.fill(x, y + cell.ascent * 2 / 3, w, (cell.h / 16).max(1), fg);
        }
        if is_cursor {
            let cc = colors[NamedColor::Cursor as usize].map_or(CURSOR, rgb);
            let t = (cell.h / 12).max(1);
            match cursor.shape {
                CursorShape::Block if focused => {}
                CursorShape::Beam => cv.fill(x, y, t.max(2), cell.h, cc),
                CursorShape::Underline => cv.fill(x, y + cell.h - t * 2, w, t * 2, cc),
                CursorShape::Hidden => {}
                _ => {
                    cv.fill(x, y, w, t, cc);
                    cv.fill(x, y + cell.h - t, w, t, cc);
                    cv.fill(x, y, t, cell.h, cc);
                    cv.fill(x + w - t, y, t, cell.h, cc);
                }
            }
        }
    }
}

impl Drop for TermTab {
    fn drop(&mut self) {
        let _ = self.tx.send(LoopMsg::Shutdown);
    }
}

/// What xterm sends for a key, in the terminal's present modes.
fn key_bytes(ev: &KeyEvent, mods: ModifiersState, mode: TermMode, option_is_meta: bool) -> Option<Vec<u8>> {
    let (shift, ctrl) = (mods.shift_key(), mods.control_key());
    let alt = mods.alt_key() && option_is_meta;
    let m = 1 + shift as u8 + 2 * alt as u8 + 4 * ctrl as u8;
    let esc = |s: &str| -> Vec<u8> {
        let mut v = Vec::new();
        if alt {
            v.push(0x1b);
        }
        v.extend_from_slice(s.as_bytes());
        v
    };
    let cursor = |l: char| -> Vec<u8> {
        if m > 1 {
            format!("\x1b[1;{m}{l}").into_bytes()
        } else if mode.contains(TermMode::APP_CURSOR) {
            format!("\x1bO{l}").into_bytes()
        } else {
            format!("\x1b[{l}").into_bytes()
        }
    };
    let tilde = |n: u8| -> Vec<u8> {
        if m > 1 {
            format!("\x1b[{n};{m}~").into_bytes()
        } else {
            format!("\x1b[{n}~").into_bytes()
        }
    };
    let ss3 = |l: char| -> Vec<u8> {
        if m > 1 {
            format!("\x1b[1;{m}{l}").into_bytes()
        } else {
            format!("\x1bO{l}").into_bytes()
        }
    };
    if let Key::Named(k) = &ev.logical_key {
        let b = match k {
            NamedKey::Enter => esc("\r"),
            NamedKey::Tab if shift => b"\x1b[Z".to_vec(),
            NamedKey::Tab => esc("\t"),
            NamedKey::Backspace => esc(if ctrl { "\x08" } else { "\x7f" }),
            NamedKey::Escape => esc("\x1b"),
            NamedKey::Space if ctrl => esc("\0"),
            NamedKey::Space => esc(" "),
            NamedKey::ArrowUp => cursor('A'),
            NamedKey::ArrowDown => cursor('B'),
            NamedKey::ArrowRight => cursor('C'),
            NamedKey::ArrowLeft => cursor('D'),
            NamedKey::Home => cursor('H'),
            NamedKey::End => cursor('F'),
            NamedKey::Insert => tilde(2),
            NamedKey::Delete => tilde(3),
            NamedKey::PageUp => tilde(5),
            NamedKey::PageDown => tilde(6),
            NamedKey::F1 => ss3('P'),
            NamedKey::F2 => ss3('Q'),
            NamedKey::F3 => ss3('R'),
            NamedKey::F4 => ss3('S'),
            NamedKey::F5 => tilde(15),
            NamedKey::F6 => tilde(17),
            NamedKey::F7 => tilde(18),
            NamedKey::F8 => tilde(19),
            NamedKey::F9 => tilde(20),
            NamedKey::F10 => tilde(21),
            NamedKey::F11 => tilde(23),
            NamedKey::F12 => tilde(24),
            _ => return None,
        };
        return Some(b);
    }
    let bare = match ev.key_without_modifiers() {
        Key::Character(s) => s.chars().next(),
        _ => None,
    };
    if ctrl {
        let c = bare?.to_ascii_lowercase();
        let code = match c {
            'a'..='z' => c as u8 - b'a' + 1,
            '@' | '2' | ' ' => 0,
            '[' | '3' => 27,
            '\\' | '4' => 28,
            ']' | '5' => 29,
            '^' | '6' => 30,
            '_' | '-' | '/' | '7' => 31,
            '?' | '8' => 127,
            _ => return ev.text.as_ref().map(|t| esc(t)),
        };
        let mut v = Vec::new();
        if alt {
            v.push(0x1b);
        }
        v.push(code);
        return Some(v);
    }
    if alt {
        let c = bare?;
        let c = if shift { c.to_ascii_uppercase() } else { c };
        return Some(esc(&c.to_string()));
    }
    ev.text.as_ref().map(|t| t.as_bytes().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::vte::ansi::Processor;

    #[test]
    fn box_drawing_spans_cell_padding_at_all_dpi_scales() {
        let kit = Kit::new();
        let notify: Notify = Arc::new(|_| {});
        for scale in 1..=4 {
            let cell = CellSize::new(&kit, 13.0, scale);
            let mut term = Term::new(Config::default(), &Size { cols: 8, rows: 5 }, Listener { id: 0, notify: notify.clone() });
            let mut proc: Processor = Processor::new();
            proc.advance(&mut term, "\x1b[?25l┌──┬──┐\r\n│  │  │\r\n├──┼──┤\r\n│  │  │\r\n└──┴──┘".as_bytes());
            let fw = cell.w * 8;
            let fh = cell.h * 5;
            let mut frame = vec![BG; (fw * fh) as usize];
            {
                let mut cv = Canvas::new(fw, fh, &mut frame);
                render_term(&term, 5, &kit, &mut cv, 0, 0, cell, false);
            }
            let row1_mid = cell.h + cell.h / 2;
            let left_xs: Vec<i32> = (0..cell.w).filter(|&x| frame[(row1_mid * fw + x) as usize] == FG).collect();
            assert!(!left_xs.is_empty(), "scale {scale}: left border missing");
            let top_ys: Vec<i32> = (0..cell.h).filter(|&y| frame[(y * fw + cell.w + cell.w / 2) as usize] == FG).collect();
            let bot_ys: Vec<i32> = (4 * cell.h..5 * cell.h)
                .filter(|&y| frame[(y * fw + cell.w + cell.w / 2) as usize] == FG)
                .collect();
            assert!(!top_ys.is_empty() && !bot_ys.is_empty());
            for &x in &left_xs {
                for y in top_ys[0]..=*bot_ys.last().unwrap() {
                    assert_eq!(frame[(y * fw + x) as usize], FG, "scale {scale}: vertical gap at ({x}, {y})");
                }
            }
        }
    }
}
