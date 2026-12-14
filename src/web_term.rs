// SPDX-License-Identifier: MIT
//! Pure-Rust VT100/xterm terminal emulator for the web front end, built on
//! `vte` and drawn into crystalX's `Canvas` with the embedded DejaVu Sans Mono.

use crate::ui::{mix, Canvas, Kit, MONO};
use std::collections::VecDeque;
use vte::{Params, Parser, Perform};

pub const BG: u32 = 0x16181d;
pub const FG: u32 = 0xd8dde6;
const CURSOR: u32 = 0x7fb0ff;
const SELECTION: u32 = 0x3a4a66;
const MAX_SCROLLBACK: usize = 2000;

const ANSI: [u32; 16] = [
    0x2a2e36, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xc8ccd4, // normal
    0x5c6370, 0xf07f88, 0xb0d98f, 0xf0d090, 0x7fc1ff, 0xd895ef, 0x6fd0dc, 0xffffff, // bright
];

const F_BOLD: u8 = 1;
const F_DIM: u8 = 2;
const F_ITALIC: u8 = 4;
const F_UNDERLINE: u8 = 8;
const F_INVERSE: u8 = 16;
const F_HIDDEN: u8 = 32;

// Modifier bitmask shared with JS & web_app:
pub const MOD_SHIFT: u8 = 1;
pub const MOD_CTRL: u8 = 2;
pub const MOD_ALT: u8 = 4;
pub const MOD_META: u8 = 8;

fn color256(i: u16) -> u32 {
    match i {
        0..=15 => ANSI[i as usize],
        16..=231 => {
            let v = |n: u16| if n == 0 { 0 } else { (55 + n * 40) as u32 };
            let n = i - 16;
            v(n / 36) << 16 | v(n / 6 % 6) << 8 | v(n % 6)
        }
        232..=255 => {
            let g = (8 + (i - 232) * 10) as u32;
            g << 16 | g << 8 | g
        }
        _ => FG,
    }
}

#[derive(Clone, Copy)]
struct Cell {
    ch: char,
    fg: u32,
    bg: u32,
    flags: u8,
}

impl Default for Cell {
    fn default() -> Self {
        Cell { ch: ' ', fg: FG, bg: BG, flags: 0 }
    }
}

#[derive(Clone, Copy)]
pub struct CellSize {
    pub w: i32,
    pub h: i32,
    pub ascent: i32,
    pub px: f32,
}

impl CellSize {
    pub fn new(kit: &Kit, pt: f32, s: i32) -> CellSize {
        let px = pt * s as f32;
        let (a, d) = kit.line(MONO, px);
        CellSize {
            w: kit.advance(MONO, px, 'M').round().max(1.0) as i32,
            h: (a + d).ceil().max(1.0) as i32 + s,
            ascent: a.round() as i32 + s / 2,
            px,
        }
    }
}

#[derive(Clone, Copy)]
struct SavedCursor {
    row: usize,
    col: usize,
    fg: u32,
    bg: u32,
    flags: u8,
    wrap_next: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SelPoint {
    /// Absolute line index: 0..scrollback.len() are scrollback, scrollback.len().. are screen rows.
    line: usize,
    col: usize,
}

struct State {
    cols: usize,
    rows: usize,
    grid: Vec<Vec<Cell>>,
    scrollback: VecDeque<Vec<Cell>>,
    alt_grid: Option<(Vec<Vec<Cell>>, SavedCursor, usize, usize)>,
    scroll_offset: usize,
    row: usize,
    col: usize,
    wrap_next: bool,
    scroll_top: usize,
    scroll_bot: usize,
    fg: u32,
    bg: u32,
    flags: u8,
    saved: SavedCursor,
    cursor_visible: bool,
    autowrap: bool,
    app_cursor: bool,
    bracketed_paste: bool,
    mouse_mode: u16, // 0 = off, 1000 = normal, 1002 = drag, 1003 = any
    mouse_sgr: bool,
    focus_reporting: bool,
    title: String,
    dirty: bool,
    bell: bool,
    replies: Vec<Vec<u8>>,
}

impl State {
    fn new(cols: usize, rows: usize) -> State {
        let cols = cols.max(2);
        let rows = rows.max(1);
        State {
            cols,
            rows,
            grid: vec![vec![Cell::default(); cols]; rows],
            scrollback: VecDeque::new(),
            alt_grid: None,
            scroll_offset: 0,
            row: 0,
            col: 0,
            wrap_next: false,
            scroll_top: 0,
            scroll_bot: rows - 1,
            fg: FG,
            bg: BG,
            flags: 0,
            saved: SavedCursor { row: 0, col: 0, fg: FG, bg: BG, flags: 0, wrap_next: false },
            cursor_visible: true,
            autowrap: true,
            app_cursor: false,
            bracketed_paste: false,
            mouse_mode: 0,
            mouse_sgr: false,
            focus_reporting: false,
            title: "shell".into(),
            dirty: true,
            bell: false,
            replies: Vec::new(),
        }
    }

    fn blank_cell(&self) -> Cell {
        Cell { ch: ' ', fg: self.fg, bg: self.bg, flags: 0 }
    }

    fn blank_row(&self) -> Vec<Cell> {
        vec![self.blank_cell(); self.cols]
    }

    fn scroll_up(&mut self, n: usize) {
        let top = self.scroll_top.min(self.rows - 1);
        let bot = self.scroll_bot.min(self.rows - 1);
        if top > bot {
            return;
        }
        let n = n.min(bot - top + 1);
        for _ in 0..n {
            let line = self.grid.remove(top);
            if top == 0 && self.alt_grid.is_none() {
                self.scrollback.push_back(line);
                if self.scrollback.len() > MAX_SCROLLBACK {
                    self.scrollback.pop_front();
                }
            }
            self.grid.insert(bot, self.blank_row());
        }
    }

    fn scroll_down(&mut self, n: usize) {
        let top = self.scroll_top.min(self.rows - 1);
        let bot = self.scroll_bot.min(self.rows - 1);
        if top > bot {
            return;
        }
        let n = n.min(bot - top + 1);
        for _ in 0..n {
            self.grid.remove(bot);
            self.grid.insert(top, self.blank_row());
        }
    }

    fn line_feed(&mut self) {
        self.wrap_next = false;
        if self.row == self.scroll_bot {
            self.scroll_up(1);
        } else if self.row + 1 < self.rows {
            self.row += 1;
        }
    }

    fn reverse_index(&mut self) {
        self.wrap_next = false;
        if self.row == self.scroll_top {
            self.scroll_down(1);
        } else if self.row > 0 {
            self.row -= 1;
        }
    }

    fn save_cursor(&mut self) {
        self.saved = SavedCursor {
            row: self.row,
            col: self.col,
            fg: self.fg,
            bg: self.bg,
            flags: self.flags,
            wrap_next: self.wrap_next,
        };
    }

    fn restore_cursor(&mut self) {
        self.row = self.saved.row.min(self.rows - 1);
        self.col = self.saved.col.min(self.cols - 1);
        self.fg = self.saved.fg;
        self.bg = self.saved.bg;
        self.flags = self.saved.flags;
        self.wrap_next = self.saved.wrap_next;
    }

    fn enter_alt(&mut self) {
        if self.alt_grid.is_some() {
            return;
        }
        let saved = SavedCursor {
            row: self.row,
            col: self.col,
            fg: self.fg,
            bg: self.bg,
            flags: self.flags,
            wrap_next: self.wrap_next,
        };
        let main = std::mem::replace(&mut self.grid, vec![vec![Cell::default(); self.cols]; self.rows]);
        self.alt_grid = Some((main, saved, self.scroll_top, self.scroll_bot));
        self.row = 0;
        self.col = 0;
        self.wrap_next = false;
        self.scroll_top = 0;
        self.scroll_bot = self.rows - 1;
        self.scroll_offset = 0;
    }

    fn leave_alt(&mut self) {
        if let Some((main, saved, top, bot)) = self.alt_grid.take() {
            self.grid = main;
            self.row = saved.row.min(self.rows - 1);
            self.col = saved.col.min(self.cols - 1);
            self.fg = saved.fg;
            self.bg = saved.bg;
            self.flags = saved.flags;
            self.wrap_next = saved.wrap_next;
            self.scroll_top = top.min(self.rows - 1);
            self.scroll_bot = bot.min(self.rows - 1);
            self.scroll_offset = 0;
        }
    }

    fn resize(&mut self, new_cols: usize, new_rows: usize) {
        let new_cols = new_cols.max(2);
        let new_rows = new_rows.max(1);
        if new_cols == self.cols && new_rows == self.rows {
            return;
        }
        for row in &mut self.grid {
            row.resize(new_cols, Cell::default());
        }
        if new_rows > self.rows {
            let add = new_rows - self.rows;
            if self.alt_grid.is_none() {
                // Pull lines back from scrollback if available
                let pull = add.min(self.scrollback.len());
                for _ in 0..pull {
                    if let Some(mut line) = self.scrollback.pop_back() {
                        line.resize(new_cols, Cell::default());
                        self.grid.insert(0, line);
                        self.row += 1;
                    }
                }
            }
            while self.grid.len() < new_rows {
                self.grid.push(vec![Cell::default(); new_cols]);
            }
        } else if new_rows < self.rows {
            let drop_n = self.rows - new_rows;
            if self.alt_grid.is_none() {
                // Push top rows into scrollback if cursor would fall below bottom
                let overflow = (self.row + 1).saturating_sub(new_rows);
                for _ in 0..overflow {
                    let line = self.grid.remove(0);
                    self.scrollback.push_back(line);
                    if self.scrollback.len() > MAX_SCROLLBACK {
                        self.scrollback.pop_front();
                    }
                }
                self.row = self.row.saturating_sub(overflow);
                let _ = drop_n;
            }
            self.grid.truncate(new_rows);
        }
        if let Some((ref mut main, _, ref mut top, ref mut bot)) = self.alt_grid {
            for r in main.iter_mut() {
                r.resize(new_cols, Cell::default());
            }
            main.resize(new_rows, vec![Cell::default(); new_cols]);
            *top = 0;
            *bot = new_rows - 1;
        }
        self.cols = new_cols;
        self.rows = new_rows;
        self.row = self.row.min(new_rows - 1);
        self.col = self.col.min(new_cols - 1);
        self.scroll_top = 0;
        self.scroll_bot = new_rows - 1;
        self.wrap_next = false;
        self.scroll_offset = self.scroll_offset.min(self.scrollback.len());
        self.dirty = true;
    }

    fn apply_sgr(&mut self, params: &Params) {
        let mut iter = params.iter();
        let mut any = false;
        while let Some(p) = iter.next() {
            any = true;
            let code = p[0];
            match code {
                0 => {
                    self.fg = FG;
                    self.bg = BG;
                    self.flags = 0;
                }
                1 => self.flags |= F_BOLD,
                2 => self.flags |= F_DIM,
                3 => self.flags |= F_ITALIC,
                4 => self.flags |= F_UNDERLINE,
                7 => self.flags |= F_INVERSE,
                8 => self.flags |= F_HIDDEN,
                21 | 22 => self.flags &= !(F_BOLD | F_DIM),
                23 => self.flags &= !F_ITALIC,
                24 => self.flags &= !F_UNDERLINE,
                27 => self.flags &= !F_INVERSE,
                28 => self.flags &= !F_HIDDEN,
                30..=37 => self.fg = ANSI[(code - 30) as usize],
                39 => self.fg = FG,
                40..=47 => self.bg = ANSI[(code - 40) as usize],
                49 => self.bg = BG,
                90..=97 => self.fg = ANSI[(code - 90 + 8) as usize],
                100..=107 => self.bg = ANSI[(code - 100 + 8) as usize],
                38 | 48 => {
                    let is_fg = code == 38;
                    let color = if p.len() >= 3 && p[1] == 5 {
                        Some(color256(p[2]))
                    } else if p.len() >= 5 && p[1] == 2 {
                        Some(((p[2] as u32 & 255) << 16) | ((p[3] as u32 & 255) << 8) | (p[4] as u32 & 255))
                    } else if p.len() == 1 {
                        match iter.next().map(|x| x[0]) {
                            Some(5) => iter.next().map(|x| color256(x[0])),
                            Some(2) => {
                                let r = iter.next().map(|x| x[0]).unwrap_or(0) as u32;
                                let g = iter.next().map(|x| x[0]).unwrap_or(0) as u32;
                                let b = iter.next().map(|x| x[0]).unwrap_or(0) as u32;
                                Some(((r & 255) << 16) | ((g & 255) << 8) | (b & 255))
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };
                    if let Some(c) = color {
                        if is_fg {
                            self.fg = c;
                        } else {
                            self.bg = c;
                        }
                    }
                }
                _ => {}
            }
        }
        if !any {
            self.fg = FG;
            self.bg = BG;
            self.flags = 0;
        }
    }
}

impl Perform for State {
    fn print(&mut self, c: char) {
        if self.wrap_next {
            self.wrap_next = false;
            self.col = 0;
            self.line_feed();
        }
        let fg = if (self.flags & F_BOLD) != 0 {
            if let Some(idx) = ANSI[..8].iter().position(|&x| x == self.fg) {
                ANSI[idx + 8]
            } else {
                self.fg
            }
        } else {
            self.fg
        };
        self.grid[self.row][self.col] = Cell { ch: c, fg, bg: self.bg, flags: self.flags };
        if self.col + 1 < self.cols {
            self.col += 1;
        } else if self.autowrap {
            self.wrap_next = true;
        }
        self.dirty = true;
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            0x07 => self.bell = true,
            0x08 => {
                self.wrap_next = false;
                if self.col > 0 {
                    self.col -= 1;
                }
            }
            0x09 => {
                self.wrap_next = false;
                self.col = ((self.col / 8) + 1) * 8;
                if self.col >= self.cols {
                    self.col = self.cols - 1;
                }
            }
            0x0a..=0x0c => self.line_feed(),
            0x0d => {
                self.wrap_next = false;
                self.col = 0;
            }
            _ => {}
        }
        self.dirty = true;
    }

    fn esc_dispatch(&mut self, _intermediates: &[u8], _ignore: bool, byte: u8) {
        match byte {
            b'7' => self.save_cursor(),
            b'8' => self.restore_cursor(),
            b'D' => self.line_feed(),
            b'E' => {
                self.col = 0;
                self.line_feed();
            }
            b'M' => self.reverse_index(),
            b'c' => {
                let (c, r) = (self.cols, self.rows);
                *self = State::new(c, r);
            }
            _ => {}
        }
        self.dirty = true;
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], _ignore: bool, action: char) {
        let p = |i: usize, def: usize| -> usize {
            params.iter().nth(i).and_then(|s| s.first().copied()).map(|v| if v == 0 { def } else { v as usize }).unwrap_or(def)
        };
        let p_raw = |i: usize| -> usize { params.iter().nth(i).and_then(|s| s.first().copied()).unwrap_or(0) as usize };
        let private = intermediates.first() == Some(&b'?');

        if private {
            match action {
                'h' | 'l' => {
                    let on = action == 'h';
                    for sub in params.iter() {
                        match sub[0] {
                            1 => self.app_cursor = on,
                            7 => self.autowrap = on,
                            25 => self.cursor_visible = on,
                            47 | 1047 => {
                                if on {
                                    self.enter_alt();
                                } else {
                                    self.leave_alt();
                                }
                            }
                            1049 => {
                                if on {
                                    self.save_cursor();
                                    self.enter_alt();
                                } else {
                                    self.leave_alt();
                                    self.restore_cursor();
                                }
                            }
                            1000 | 1002 | 1003 => {
                                self.mouse_mode = if on { sub[0] } else { 0 };
                            }
                            1004 => self.focus_reporting = on,
                            1006 => self.mouse_sgr = on,
                            2004 => self.bracketed_paste = on,
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            self.dirty = true;
            return;
        }

        match action {
            'A' => {
                self.wrap_next = false;
                let n = p(0, 1);
                let top = if self.row >= self.scroll_top { self.scroll_top } else { 0 };
                self.row = self.row.saturating_sub(n).max(top);
            }
            'B' | 'e' => {
                self.wrap_next = false;
                let n = p(0, 1);
                let bot = if self.row <= self.scroll_bot { self.scroll_bot } else { self.rows - 1 };
                self.row = (self.row + n).min(bot);
            }
            'C' | 'a' => {
                self.wrap_next = false;
                self.col = (self.col + p(0, 1)).min(self.cols - 1);
            }
            'D' => {
                self.wrap_next = false;
                self.col = self.col.saturating_sub(p(0, 1));
            }
            'E' => {
                self.wrap_next = false;
                self.col = 0;
                self.row = (self.row + p(0, 1)).min(self.rows - 1);
            }
            'F' => {
                self.wrap_next = false;
                self.col = 0;
                self.row = self.row.saturating_sub(p(0, 1));
            }
            'G' | '`' => {
                self.wrap_next = false;
                self.col = p(0, 1).saturating_sub(1).min(self.cols - 1);
            }
            'd' => {
                self.wrap_next = false;
                self.row = p(0, 1).saturating_sub(1).min(self.rows - 1);
            }
            'H' | 'f' => {
                self.wrap_next = false;
                self.row = p(0, 1).saturating_sub(1).min(self.rows - 1);
                self.col = p(1, 1).saturating_sub(1).min(self.cols - 1);
            }
            'J' => {
                let blank = self.blank_cell();
                match p_raw(0) {
                    0 => {
                        for c in self.col..self.cols {
                            self.grid[self.row][c] = blank;
                        }
                        for r in (self.row + 1)..self.rows {
                            self.grid[r].fill(blank);
                        }
                    }
                    1 => {
                        for r in 0..self.row {
                            self.grid[r].fill(blank);
                        }
                        for c in 0..=self.col.min(self.cols - 1) {
                            self.grid[self.row][c] = blank;
                        }
                    }
                    2 => {
                        for r in 0..self.rows {
                            self.grid[r].fill(blank);
                        }
                    }
                    3 => {
                        self.scrollback.clear();
                        self.scroll_offset = 0;
                    }
                    _ => {}
                }
            }
            'K' => {
                let blank = self.blank_cell();
                match p_raw(0) {
                    0 => {
                        for c in self.col..self.cols {
                            self.grid[self.row][c] = blank;
                        }
                    }
                    1 => {
                        for c in 0..=self.col.min(self.cols - 1) {
                            self.grid[self.row][c] = blank;
                        }
                    }
                    2 => self.grid[self.row].fill(blank),
                    _ => {}
                }
            }
            'X' => {
                let blank = self.blank_cell();
                let n = p(0, 1);
                for c in self.col..(self.col + n).min(self.cols) {
                    self.grid[self.row][c] = blank;
                }
            }
            '@' => {
                let n = p(0, 1).min(self.cols - self.col);
                let blank = self.blank_cell();
                let row = &mut self.grid[self.row];
                row.truncate(self.cols - n);
                for _ in 0..n {
                    row.insert(self.col, blank);
                }
            }
            'P' => {
                let n = p(0, 1).min(self.cols - self.col);
                let blank = self.blank_cell();
                let row = &mut self.grid[self.row];
                row.drain(self.col..self.col + n);
                row.resize(self.cols, blank);
            }
            'L' => {
                if self.row >= self.scroll_top && self.row <= self.scroll_bot {
                    let n = p(0, 1).min(self.scroll_bot - self.row + 1);
                    for _ in 0..n {
                        self.grid.remove(self.scroll_bot);
                        self.grid.insert(self.row, self.blank_row());
                    }
                }
            }
            'M' => {
                if self.row >= self.scroll_top && self.row <= self.scroll_bot {
                    let n = p(0, 1).min(self.scroll_bot - self.row + 1);
                    for _ in 0..n {
                        self.grid.remove(self.row);
                        self.grid.insert(self.scroll_bot, self.blank_row());
                    }
                }
            }
            'S' => self.scroll_up(p(0, 1)),
            'T' => self.scroll_down(p(0, 1)),
            'r' => {
                let top = p(0, 1).saturating_sub(1).min(self.rows - 1);
                let bot = p(1, self.rows).saturating_sub(1).min(self.rows - 1);
                if top < bot {
                    self.scroll_top = top;
                    self.scroll_bot = bot;
                } else {
                    self.scroll_top = 0;
                    self.scroll_bot = self.rows - 1;
                }
                self.row = 0;
                self.col = 0;
                self.wrap_next = false;
            }
            's' => self.save_cursor(),
            'u' => self.restore_cursor(),
            'm' => self.apply_sgr(params),
            'n' => {
                if p_raw(0) == 6 {
                    let reply = format!("\x1b[{};{}R", self.row + 1, self.col + 1);
                    self.replies.push(reply.into_bytes());
                } else if p_raw(0) == 5 {
                    self.replies.push(b"\x1b[0n".to_vec());
                }
            }
            'c' if intermediates.is_empty() && p_raw(0) == 0 => {
                self.replies.push(b"\x1b[?62;c".to_vec());
            }
            _ => {}
        }
        self.dirty = true;
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        if let Some(first) = params.first() {
            if (*first == b"0" || *first == b"2") && params.len() >= 2 {
                self.title = String::from_utf8_lossy(params[1]).into_owned();
                self.dirty = true;
            }
        }
    }
}

pub struct WebTerm {
    parser: Parser,
    state: State,
    sel_start: Option<SelPoint>,
    sel_end: Option<SelPoint>,
    sel_active: bool,
    selecting: bool,
    mouse_down_btn: Option<u8>,
}

impl WebTerm {
    pub fn new(cols: usize, rows: usize) -> WebTerm {
        WebTerm {
            parser: Parser::new(),
            state: State::new(cols, rows),
            sel_start: None,
            sel_end: None,
            sel_active: false,
            selecting: false,
            mouse_down_btn: None,
        }
    }

    pub fn cols(&self) -> usize {
        self.state.cols
    }

    pub fn rows(&self) -> usize {
        self.state.rows
    }

    pub fn title(&self) -> &str {
        &self.state.title
    }

    pub fn set_title(&mut self, title: String) {
        self.state.title = title;
    }

    pub fn take_bell(&mut self) -> bool {
        std::mem::take(&mut self.state.bell)
    }

    pub fn take_replies(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.state.replies)
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.state, bytes);
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        self.state.resize(cols, rows);
    }

    pub fn scroll_lines(&mut self, delta: i32) {
        if self.state.alt_grid.is_some() {
            return;
        }
        let max = self.state.scrollback.len();
        if delta > 0 {
            self.state.scroll_offset = (self.state.scroll_offset + delta as usize).min(max);
        } else {
            self.state.scroll_offset = self.state.scroll_offset.saturating_sub((-delta) as usize);
        }
        self.state.dirty = true;
    }

    pub fn reset_scroll(&mut self) {
        self.state.scroll_offset = 0;
    }

    pub fn mouse_tracking(&self) -> bool {
        self.state.mouse_mode != 0
    }

    pub fn focus_bytes(&self, focused: bool) -> Option<&'static [u8]> {
        if !self.state.focus_reporting {
            return None;
        }
        Some(if focused { b"\x1b[I" } else { b"\x1b[O" })
    }

    pub fn paste_bytes(&self, text: &str) -> Vec<u8> {
        if self.state.bracketed_paste {
            let mut out = Vec::with_capacity(text.len() + 12);
            out.extend_from_slice(b"\x1b[200~");
            out.extend_from_slice(text.as_bytes());
            out.extend_from_slice(b"\x1b[201~");
            out
        } else {
            text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
        }
    }

    pub fn encode_mouse(&mut self, btn: u8, pressed: bool, col: usize, row: usize, mods: u8) -> Option<Vec<u8>> {
        if self.state.mouse_mode == 0 {
            return None;
        }
        let col = col.min(self.state.cols.saturating_sub(1)) + 1;
        let row = row.min(self.state.rows.saturating_sub(1)) + 1;
        let mut cb = match btn {
            0 => 0u8,
            1 => 1,
            2 => 2,
            4 => 64,
            5 => 65,
            _ => return None,
        };
        if (mods & MOD_SHIFT) != 0 {
            cb |= 4;
        }
        if (mods & MOD_ALT) != 0 {
            cb |= 8;
        }
        if (mods & MOD_CTRL) != 0 {
            cb |= 16;
        }
        if pressed {
            if btn <= 2 {
                self.mouse_down_btn = Some(btn);
            }
        } else if btn <= 2 {
            self.mouse_down_btn = None;
        }
        if self.state.mouse_sgr {
            let ch = if pressed || btn >= 4 { 'M' } else { 'm' };
            Some(format!("\x1b[<{cb};{col};{row}{ch}").into_bytes())
        } else {
            let code = if !pressed && btn <= 2 { 3 } else { cb };
            let cx = (col.min(223) as u8) + 32;
            let cy = (row.min(223) as u8) + 32;
            Some(vec![0x1b, b'[', b'M', code + 32, cx, cy])
        }
    }

    pub fn encode_mouse_move(&self, col: usize, row: usize, mods: u8) -> Option<Vec<u8>> {
        let mode = self.state.mouse_mode;
        if mode < 1002 {
            return None;
        }
        if mode == 1002 && self.mouse_down_btn.is_none() {
            return None;
        }
        let col = col.min(self.state.cols.saturating_sub(1)) + 1;
        let row = row.min(self.state.rows.saturating_sub(1)) + 1;
        let mut cb = self.mouse_down_btn.unwrap_or(3) + 32;
        if (mods & MOD_SHIFT) != 0 {
            cb |= 4;
        }
        if (mods & MOD_ALT) != 0 {
            cb |= 8;
        }
        if (mods & MOD_CTRL) != 0 {
            cb |= 16;
        }
        if self.state.mouse_sgr {
            Some(format!("\x1b[<{cb};{col};{row}M").into_bytes())
        } else {
            let cx = (col.min(223) as u8) + 32;
            let cy = (row.min(223) as u8) + 32;
            Some(vec![0x1b, b'[', b'M', cb + 32, cx, cy])
        }
    }

    fn visible_line(&self, view_row: usize) -> Option<(&[Cell], usize)> {
        let sb_len = if self.state.alt_grid.is_some() { 0 } else { self.state.scrollback.len() };
        let abs = (sb_len + view_row).checked_sub(self.state.scroll_offset)?;
        if abs < sb_len {
            Some((self.state.scrollback[abs].as_slice(), abs))
        } else {
            let r = abs - sb_len;
            self.state.grid.get(r).map(|row| (row.as_slice(), abs))
        }
    }

    pub fn is_selecting(&self) -> bool {
        self.selecting
    }

    pub fn begin_selection(&mut self, col: usize, view_row: usize) {
        if let Some((_, abs)) = self.visible_line(view_row) {
            let pt = SelPoint { line: abs, col: col.min(self.state.cols.saturating_sub(1)) };
            self.sel_start = Some(pt);
            self.sel_end = Some(pt);
            self.sel_active = false;
            self.selecting = true;
        }
    }

    pub fn update_selection(&mut self, col: usize, view_row: usize) {
        if !self.selecting {
            return;
        }
        if let Some((_, abs)) = self.visible_line(view_row) {
            let pt = SelPoint { line: abs, col: col.min(self.state.cols.saturating_sub(1)) };
            if self.sel_start != Some(pt) {
                self.sel_active = true;
            }
            self.sel_end = Some(pt);
        }
    }

    pub fn end_selection(&mut self) {
        self.selecting = false;
        if !self.sel_active {
            self.sel_start = None;
            self.sel_end = None;
        }
    }

    pub fn select_word(&mut self, col: usize, view_row: usize) {
        let Some((row, abs)) = self.visible_line(view_row) else { return };
        if row.is_empty() {
            return;
        }
        let col = col.min(row.len() - 1);
        let is_word = |c: char| !c.is_whitespace() && !matches!(c, '`' | '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | ',' | ';');
        let target = is_word(row[col].ch);
        let mut c0 = col;
        while c0 > 0 && is_word(row[c0 - 1].ch) == target {
            c0 -= 1;
        }
        let mut c1 = col;
        while c1 + 1 < row.len() && is_word(row[c1 + 1].ch) == target {
            c1 += 1;
        }
        self.sel_start = Some(SelPoint { line: abs, col: c0 });
        self.sel_end = Some(SelPoint { line: abs, col: c1 });
        self.sel_active = true;
        self.selecting = false;
    }

    pub fn select_line(&mut self, view_row: usize) {
        let Some((row, abs)) = self.visible_line(view_row) else { return };
        if row.is_empty() {
            return;
        }
        let last = row.len() - 1;
        self.sel_start = Some(SelPoint { line: abs, col: 0 });
        self.sel_end = Some(SelPoint { line: abs, col: last });
        self.sel_active = true;
        self.selecting = false;
    }

    pub fn clear_selection(&mut self) {
        self.sel_start = None;
        self.sel_end = None;
        self.sel_active = false;
        self.selecting = false;
    }

    fn sel_range(&self) -> Option<(SelPoint, SelPoint)> {
        if !self.sel_active {
            return None;
        }
        let (a, b) = (self.sel_start?, self.sel_end?);
        if (a.line, a.col) <= (b.line, b.col) {
            Some((a, b))
        } else {
            Some((b, a))
        }
    }

    pub fn selected_text(&self) -> Option<String> {
        let (start, end) = self.sel_range()?;
        let sb_len = if self.state.alt_grid.is_some() { 0 } else { self.state.scrollback.len() };
        let mut out = String::new();
        for abs in start.line..=end.line {
            let row: &[Cell] = if abs < sb_len {
                &self.state.scrollback[abs]
            } else {
                self.state.grid.get(abs - sb_len)?
            };
            if row.is_empty() {
                continue;
            }
            let last = row.len() - 1;
            let c1 = if abs == end.line { end.col.min(last) } else { last };
            let c0 = if abs == start.line { start.col.min(c1) } else { 0 };
            let mut line: String = row[c0..=c1].iter().map(|c| c.ch).collect();
            let trimmed = line.trim_end_matches(' ');
            line.truncate(trimmed.len());
            out.push_str(&line);
            if abs != end.line {
                out.push('\n');
            }
        }
        if out.is_empty() { None } else { Some(out) }
    }

    pub fn encode_key(&self, key: &str, mods: u8) -> Option<Vec<u8>> {
        let shift = (mods & MOD_SHIFT) != 0;
        let ctrl = (mods & MOD_CTRL) != 0;
        let alt = (mods & MOD_ALT) != 0;
        let xterm_mod = 1 + (shift as u8) + (alt as u8) * 2 + (ctrl as u8) * 4;

        let special: Option<Vec<u8>> = match key {
            "Enter" => Some(vec![b'\r']),
            "Backspace" => Some(if alt { vec![0x1b, 0x7f] } else if ctrl { vec![0x08] } else { vec![0x7f] }),
            "Tab" => Some(if shift { b"\x1b[Z".to_vec() } else { vec![b'\t'] }),
            "Escape" => Some(vec![0x1b]),
            "ArrowUp" | "ArrowDown" | "ArrowRight" | "ArrowLeft" | "Home" | "End" => {
                let ch = match key {
                    "ArrowUp" => b'A',
                    "ArrowDown" => b'B',
                    "ArrowRight" => b'C',
                    "ArrowLeft" => b'D',
                    "Home" => b'H',
                    "End" => b'F',
                    _ => unreachable!(),
                };
                if xterm_mod > 1 {
                    Some(format!("\x1b[1;{xterm_mod}{}", ch as char).into_bytes())
                } else if self.state.app_cursor {
                    Some(vec![0x1b, b'O', ch])
                } else {
                    Some(vec![0x1b, b'[', ch])
                }
            }
            "Insert" | "Delete" | "PageUp" | "PageDown" => {
                let n = match key {
                    "Insert" => 2,
                    "Delete" => 3,
                    "PageUp" => 5,
                    "PageDown" => 6,
                    _ => unreachable!(),
                };
                if xterm_mod > 1 {
                    Some(format!("\x1b[{n};{xterm_mod}~").into_bytes())
                } else {
                    Some(format!("\x1b[{n}~").into_bytes())
                }
            }
            "F1" | "F2" | "F3" | "F4" => {
                let ch = match key {
                    "F1" => 'P',
                    "F2" => 'Q',
                    "F3" => 'R',
                    "F4" => 'S',
                    _ => unreachable!(),
                };
                if xterm_mod > 1 {
                    Some(format!("\x1b[1;{xterm_mod}{ch}").into_bytes())
                } else {
                    Some(format!("\x1bO{ch}").into_bytes())
                }
            }
            "F5" | "F6" | "F7" | "F8" | "F9" | "F10" | "F11" | "F12" => {
                let n = match key {
                    "F5" => 15,
                    "F6" => 17,
                    "F7" => 18,
                    "F8" => 19,
                    "F9" => 20,
                    "F10" => 21,
                    "F11" => 23,
                    "F12" => 24,
                    _ => unreachable!(),
                };
                if xterm_mod > 1 {
                    Some(format!("\x1b[{n};{xterm_mod}~").into_bytes())
                } else {
                    Some(format!("\x1b[{n}~").into_bytes())
                }
            }
            _ => None,
        };
        if special.is_some() {
            return special;
        }

        let mut chars = key.chars();
        let ch = chars.next()?;
        if chars.next().is_some() {
            // Named modifier / Dead / Unidentified key
            return None;
        }
        if ctrl {
            let b = match ch {
                'a'..='z' => Some((ch as u8) - b'a' + 1),
                'A'..='Z' => Some((ch as u8) - b'A' + 1),
                '@' | ' ' | '2' => Some(0x00),
                '[' | '3' => Some(0x1b),
                '\\' | '4' => Some(0x1c),
                ']' | '5' => Some(0x1d),
                '^' | '6' => Some(0x1e),
                '_' | '/' | '7' => Some(0x1f),
                '?' | '8' => Some(0x7f),
                _ => None,
            };
            if let Some(b) = b {
                return Some(if alt { vec![0x1b, b] } else { vec![b] });
            }
        }
        let mut out = Vec::new();
        if alt {
            out.push(0x1b);
        }
        let mut utf8 = [0u8; 4];
        out.extend_from_slice(ch.encode_utf8(&mut utf8).as_bytes());
        Some(out)
    }

    pub fn render(&self, kit: &Kit, cv: &mut Canvas, ox: i32, oy: i32, cell: CellSize, focused: bool) {
        let sel = self.sel_range();
        let show_cursor = self.state.cursor_visible && self.state.scroll_offset == 0;
        for vr in 0..self.state.rows {
            let Some((line, abs)) = self.visible_line(vr) else { continue };
            let y = oy + vr as i32 * cell.h;
            for (c, cl) in line.iter().enumerate() {
                let x = ox + c as i32 * cell.w;
                let in_sel = sel.is_some_and(|(a, b)| (abs, c) >= (a.line, a.col) && (abs, c) <= (b.line, b.col));
                let is_cursor = show_cursor && vr == self.state.row && c == self.state.col;
                let inv = (cl.flags & F_INVERSE) != 0;
                let (mut fg, mut bg) = if inv { (cl.bg, cl.fg) } else { (cl.fg, cl.bg) };
                if (cl.flags & F_DIM) != 0 {
                    fg = mix(bg, fg, 170);
                }
                if in_sel {
                    bg = SELECTION;
                }
                if is_cursor && focused {
                    bg = CURSOR;
                    fg = BG;
                }
                if bg != BG {
                    cv.fill(x, y, cell.w, cell.h, bg);
                }
                if is_cursor && !focused {
                    cv.fill(x, y, cell.w, 1, CURSOR);
                    cv.fill(x, y + cell.h - 1, cell.w, 1, CURSOR);
                    cv.fill(x, y, 1, cell.h, CURSOR);
                    cv.fill(x + cell.w - 1, y, 1, cell.h, CURSOR);
                }
                if cl.ch != ' ' && (cl.flags & F_HIDDEN) == 0 && !cv.box_char(cl.ch, x, y, cell.w, cell.h, fg) {
                    let style = ((cl.flags & F_BOLD) != 0) as usize + (((cl.flags & F_ITALIC) != 0) as usize) * 2;
                    let face = MONO + style;
                    if let Some(f) = kit.face_for(face, cl.ch) {
                        let g = kit.glyph(f, cell.px, cl.ch);
                        cv.glyph(&g, x, y + cell.ascent, fg);
                    }
                }
                if (cl.flags & F_UNDERLINE) != 0 {
                    cv.fill(x, y + cell.ascent + 2, cell.w, 1, fg);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_text_and_ansi_colors() {
        let mut t = WebTerm::new(20, 5);
        t.feed(b"\x1b[32mhello\x1b[0m\r\nworld");
        assert_eq!(t.state.grid[0][0].ch, 'h');
        assert_eq!(t.state.grid[0][0].fg, ANSI[2]);
        assert_eq!(t.state.grid[1][0].ch, 'w');
        assert_eq!(t.state.grid[1][4].ch, 'd');
    }

    #[test]
    fn alt_screen_and_title() {
        let mut t = WebTerm::new(20, 5);
        t.feed(b"main\x1b]2;vim\x07\x1b[?1049hALT");
        assert_eq!(t.title(), "vim");
        assert_eq!(t.state.grid[0][0].ch, 'A');
        t.feed(b"\x1b[?1049l");
        assert_eq!(t.state.grid[0][0].ch, 'm');
    }

    #[test]
    fn dsr_cursor_position_reply() {
        let mut t = WebTerm::new(20, 5);
        t.feed(b"\x1b[3;7H\x1b[6n");
        assert_eq!(t.take_replies(), vec![b"\x1b[3;7R".to_vec()]);
    }

    #[test]
    fn box_drawing_spans_cell_padding_at_all_dpi_scales() {
        let kit = Kit::new();
        for scale in 1..=4 {
            let cell = CellSize::new(&kit, 13.0, scale);
            let mut t = WebTerm::new(8, 5);
            t.feed("┌──┬──┐\r\n│  │  │\r\n├──┼──┤\r\n│  │  │\r\n└──┴──┘".as_bytes());
            let fw = cell.w * 8;
            let fh = cell.h * 5;
            let mut frame = vec![BG; (fw * fh) as usize];
            {
                let mut cv = Canvas::new(fw, fh, &mut frame);
                t.render(&kit, &mut cv, 0, 0, cell, false);
            }
            // Find x column(s) of left border '│' in row 1, and verify zero gaps from row 0 top bar down to row 4 bottom bar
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
            // Verify center tee/cross '┼' vertical column (col 3) is also completely unbroken
            let mid_xs: Vec<i32> = (3 * cell.w..4 * cell.w)
                .filter(|&x| frame[(row1_mid * fw + x) as usize] == FG)
                .collect();
            assert!(!mid_xs.is_empty());
            for &x in &mid_xs {
                for y in top_ys[0]..=*bot_ys.last().unwrap() {
                    assert_eq!(frame[(y * fw + x) as usize], FG, "scale {scale}: middle vertical gap at ({x}, {y})");
                }
            }
        }
    }

    #[test]
    fn hidden_box_drawing_is_not_drawn() {
        let kit = Kit::new();
        let cell = CellSize::new(&kit, 13.0, 2);
        let mut t = WebTerm::new(4, 2);
        t.feed("\x1b[?25l\x1b[8m┌─┐\x1b[0m".as_bytes());
        let fw = cell.w * 4;
        let fh = cell.h * 2;
        let mut frame = vec![BG; (fw * fh) as usize];
        {
            let mut cv = Canvas::new(fw, fh, &mut frame);
            t.render(&kit, &mut cv, 0, 0, cell, false);
        }
        assert!(frame.iter().all(|&p| p == BG));
    }

    #[test]
    fn word_line_and_drag_selection() {
        let mut t = WebTerm::new(30, 3);
        t.feed(b"echo /etc/hostname a\r\nsecond line");
        t.select_word(8, 0);
        assert_eq!(t.selected_text().as_deref(), Some("/etc/hostname"));
        t.select_word(19, 0);
        assert_eq!(t.selected_text().as_deref(), Some("a"));
        t.select_line(1);
        assert_eq!(t.selected_text().as_deref(), Some("second line"));
        // Plain click without dragging clears selection
        t.begin_selection(2, 0);
        t.end_selection();
        assert_eq!(t.selected_text(), None);
        // Drag selection
        t.begin_selection(0, 0);
        t.update_selection(3, 0);
        t.end_selection();
        assert_eq!(t.selected_text().as_deref(), Some("echo"));
    }
}
