// SPDX-License-Identifier: MIT
//! The front end: each top-level X window as a window of the system
//! (winit), shown through a CPU framebuffer (softbuffer), and the system's
//! input and clipboard fed back to the server.

use crate::net::{Msg, Notify};
use crate::proto::*;
use crate::server::{FeCmd, Server};
use crate::window::Cursor;
use crate::{handle, keymap, platform, start, ui, Args};
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, OwnedDisplayHandle};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::window::{CursorIcon, CustomCursor, Window, WindowAttributes, WindowId, WindowLevel};

struct OsWin {
    w: Rc<Window>,
    surf: softbuffer::Surface<OwnedDisplayHandle, Rc<Window>>,
    last_present: Instant,
}

struct App {
    args: Args,
    notify: Notify,
    stdin: Option<fn(Notify)>,
    srv: Option<Server>,
    ctx: Option<softbuffer::Context<OwnedDisplayHandle>>,
    wins: HashMap<u32, OsWin>,
    ids: HashMap<WindowId, u32>,
    clip: Option<arboard::Clipboard>,
    last_clip: Option<String>,
    next_poll: Instant,
    mods: ModifiersState,
    scroll: HashMap<u32, (f64, f64)>,
    emulated: Option<u8>,
    custom: HashMap<u32, CustomCursor>,
    placed: i32,
}

impl App {
    /// The window (and the point in it) to tell the server the pointer is
    /// over, from where it is in top. While a button is down the system
    /// reports the pointer to the window the press was in, wherever it
    /// goes; the server's grab decides who hears of it, so it is told of
    /// the top level really there: a menu the press popped up, say.
    fn under_drag(&mut self, top: u32, x: f64, y: f64) -> (u32, f64, f64) {
        let srv = self.srv();
        let Some(w) = srv.wins.get(&top) else { return (top, x, y) };
        if srv.input.buttons == 0 {
            return (top, x, y);
        }
        let (rx, ry) = (w.x as f64 + x, w.y as f64 + y);
        // only override-redirect windows (menus): they're above the rest on
        // the screen too, whereas the X stacking order of the others
        // needn't be the system's
        let over = srv.wins[&ROOT].children.iter().rev().copied().find(|t| {
            let w = &srv.wins[t];
            let (ww, wh) = ((w.w + 2 * w.bw) as f64, (w.h + 2 * w.bw) as f64);
            w.mapped && w.override_redirect && rx >= w.x as f64 && ry >= w.y as f64 && rx < w.x as f64 + ww && ry < w.y as f64 + wh
        });
        match over.map(|t| (t, &srv.wins[&t])) {
            Some((t, w)) => (t, rx - w.x as f64, ry - w.y as f64),
            None => (top, x, y),
        }
    }

    fn srv(&mut self) -> &mut Server {
        self.srv.as_mut().unwrap()
    }

    /// Carry out what the server asked of the window system, and show what changed.
    fn sync(&mut self, el: &ActiveEventLoop) {
        if self.srv.is_none() {
            return;
        }
        let cmds: Vec<FeCmd> = std::mem::take(&mut self.srv().fe);
        for c in cmds {
            match c {
                FeCmd::Show(id) => self.show(el, id),
                FeCmd::Hide(id) => {
                    if let Some(o) = self.wins.get(&id) {
                        o.w.set_visible(false);
                    }
                }
                FeCmd::Destroy(id) => {
                    if let Some(o) = self.wins.remove(&id) {
                        self.ids.remove(&o.w.id());
                    }
                }
                FeCmd::Configure(id) => self.configure(id),
                FeCmd::Title(id) => {
                    let t = self.srv().title(id);
                    if let Some(o) = self.wins.get(&id) {
                        o.w.set_title(&t);
                    }
                }
                FeCmd::Hints(id) => self.hints(id),
                FeCmd::Cursor(id) => self.cursor(el, id),
                FeCmd::Raise(_) => {}
                FeCmd::Focus(id) => {
                    if let Some(o) = self.wins.get(&id) {
                        o.w.focus_window();
                    }
                }
                FeCmd::Bell => platform::beep(),
                FeCmd::Clipboard(text) => {
                    if let Some(cb) = self.clip.as_mut() {
                        let _ = cb.set_text(text.clone());
                    }
                    self.last_clip = Some(text);
                }
            }
        }
        let dirty: Vec<u32> = self.srv().dirty.drain().collect();
        for d in dirty {
            match self.wins.get(&d) {
                Some(o) if o.last_present.elapsed() >= ui::FRAME => self.redraw(d),
                Some(o) => o.w.request_redraw(),
                None => {}
            }
        }
        self.srv().flush();
    }

    fn show(&mut self, el: &ActiveEventLoop, id: u32) {
        if let Some(o) = self.wins.get(&id) {
            o.w.set_visible(true);
            return;
        }
        let srv = self.srv.as_ref().unwrap();
        let Some(x) = srv.wins.get(&id) else { return };
        let ovr = x.override_redirect;
        let (mut px, mut py) = (x.x, x.y);
        if !ovr && px == 0 && py == 0 {
            // somewhere sensible, a little further along each time
            px = 120 + 28 * (self.placed % 10);
            py = 90 + 28 * (self.placed % 10);
            self.placed += 1;
        }
        let mut a = WindowAttributes::default()
            .with_title(srv.title(id))
            .with_inner_size(LogicalSize::new(x.w as f64, x.h as f64))
            .with_position(LogicalPosition::new(px as f64, py as f64))
            .with_decorations(!ovr)
            .with_visible(true);
        if ovr {
            a = a.with_window_level(WindowLevel::AlwaysOnTop).with_active(false).with_resizable(false);
        }
        let w = match el.create_window(a) {
            Ok(w) => Rc::new(w),
            Err(e) => {
                eprintln!("crystalx: can't open a window: {e}");
                return;
            }
        };
        platform::srgb_window(&w);
        let surf = match softbuffer::Surface::new(self.ctx.as_ref().unwrap(), w.clone()) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("crystalx: can't draw in a window: {e}");
                return;
            }
        };
        self.ids.insert(w.id(), id);
        self.wins.insert(id, OsWin { w: w.clone(), surf, last_present: Instant::now() });
        self.hints(id);
        if let Ok(p) = w.inner_position() {
            let l = p.to_logical::<f64>(w.scale_factor());
            self.srv().input_move(id, l.x.round() as i32, l.y.round() as i32);
        }
        w.request_redraw();
    }

    fn configure(&mut self, id: u32) {
        let Some(o) = self.wins.get(&id) else { return };
        let Some(x) = self.srv.as_ref().unwrap().wins.get(&id) else { return };
        let _ = o.w.request_inner_size(LogicalSize::new(x.w as f64, x.h as f64));
        // X positions are of the inside; the system's of the frame
        let sf = o.w.scale_factor();
        let off = match (o.w.inner_position(), o.w.outer_position()) {
            (Ok(i), Ok(out)) => ((i.x - out.x) as f64 / sf, (i.y - out.y) as f64 / sf),
            _ => (0.0, 0.0),
        };
        o.w.set_outer_position(LogicalPosition::new(x.x as f64 - off.0, x.y as f64 - off.1));
    }

    fn hints(&mut self, id: u32) {
        let Some(o) = self.wins.get(&id) else { return };
        let Some(p) = self.srv.as_ref().unwrap().prop(id, ATOM_WM_NORMAL_HINTS) else { return };
        let v: Vec<u32> = (0..18).map(|i| g32(&p.data, i * 4)).collect();
        let flags = v[0];
        if flags & 16 != 0 {
            o.w.set_min_inner_size(Some(LogicalSize::new(v[5].max(1) as f64, v[6].max(1) as f64)));
        }
        if flags & 32 != 0 && v[7] > 0 && v[8] > 0 {
            o.w.set_max_inner_size(Some(LogicalSize::new(v[7] as f64, v[8] as f64)));
            if flags & 16 != 0 && v[5] == v[7] && v[6] == v[8] {
                o.w.set_resizable(false);
            }
        }
        if flags & 64 != 0 && v[9] > 1 && v[10] > 1 {
            o.w.set_resize_increments(Some(LogicalSize::new(v[9] as f64, v[10] as f64)));
        }
    }

    fn cursor(&mut self, el: &ActiveEventLoop, id: u32) {
        let Some(o) = self.wins.get(&id) else { return };
        let srv = self.srv.as_ref().unwrap();
        let cid = srv.input.cursor_shown.1;
        match srv.current_cursor().as_deref() {
            None => o.w.set_cursor(CursorIcon::Default),
            Some(Cursor::Shape(g)) => o.w.set_cursor(ui::cursor_icon(*g)),
            Some(Cursor::Image { w, h, hx, hy, rgba, scale }) => {
                if let std::collections::hash_map::Entry::Vacant(e) = self.custom.entry(cid) {
                    let (px, lw, lh, chx, chy) = ui::cursor_rgba(*w, *h, *hx, *hy, rgba, *scale as u32);
                    if let Ok(src) = CustomCursor::from_rgba(px, lw, lh, chx, chy) {
                        e.insert(el.create_custom_cursor(src));
                    }
                }
                match self.custom.get(&cid) {
                    Some(c) => o.w.set_cursor(c.clone()),
                    None => o.w.set_cursor(CursorIcon::Default),
                }
            }
        }
    }

    fn redraw(&mut self, id: u32) {
        let srv = self.srv.as_ref().unwrap();
        let s = srv.scale as f64;
        let Some((cw, ch, px)) = srv.compose(id) else { return };
        let Some(o) = self.wins.get_mut(&id) else { return };
        o.last_present = Instant::now();
        let size = o.w.inner_size();
        let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) else { return };
        if o.surf.resize(w, h).is_err() {
            return;
        }
        let Ok(mut buf) = o.surf.buffer_mut() else { return };
        ui::blit(&mut buf, size.width as usize, size.height as usize, o.w.scale_factor(), &px, cw, ch, s);
        let _ = buf.present();
    }

    fn poll_clipboard(&mut self) {
        let Some(cb) = self.clip.as_mut() else { return };
        if let Ok(t) = cb.get_text() {
            if self.last_clip.as_deref() != Some(t.as_str()) {
                self.last_clip = Some(t.clone());
                self.srv().os_clipboard(t);
            }
        }
    }
}

impl ApplicationHandler<Msg> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.ctx.is_none() {
            match softbuffer::Context::new(el.owned_display_handle()) {
                Ok(c) => self.ctx = Some(c),
                Err(e) => {
                    eprintln!("crystalx: no framebuffer: {e}");
                    el.exit();
                    return;
                }
            }
        }
        if self.srv.is_none() {
            // available_monitors() can come back empty (macOS, some
            // sessions) while primary_monitor() is right: use both
            let primary = el.primary_monitor();
            let mons: Vec<_> = el.available_monitors().chain(primary.clone()).collect();
            let maxs = mons.iter().map(|m| m.scale_factor()).fold(1.0, f64::max);
            let scale = self.args.scale.unwrap_or(maxs.ceil() as i32).clamp(1, 4);
            let screen = primary
                .or_else(|| mons.first().cloned())
                .map(|m| {
                    let l = m.size().to_logical::<f64>(m.scale_factor());
                    (l.width as i32, l.height as i32)
                })
                .unwrap_or((1920, 1080));
            self.srv = Some(start(&self.args, scale, screen, self.notify.clone(), true));
            self.clip = arboard::Clipboard::new().ok();
            self.poll_clipboard();
            if let Some(f) = self.stdin.take() {
                f(self.notify.clone());
            }
        }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, msg: Msg) {
        let notify = self.notify.clone();
        if let Some(s) = self.srv.as_mut() {
            if !handle(s, msg, &notify) {
                el.exit();
            }
        }
        self.sync(el);
    }

    fn new_events(&mut self, _el: &ActiveEventLoop, cause: StartCause) {
        if matches!(cause, StartCause::ResumeTimeReached { .. }) && self.srv.is_some() {
            self.poll_clipboard();
            self.next_poll = Instant::now() + Duration::from_millis(500);
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        self.sync(el);
        if Instant::now() >= self.next_poll {
            self.next_poll = Instant::now() + Duration::from_millis(500);
        }
        el.set_control_flow(ControlFlow::WaitUntil(self.next_poll));
    }

    fn window_event(&mut self, el: &ActiveEventLoop, wid: WindowId, ev: WindowEvent) {
        let Some(&top) = self.ids.get(&wid) else { return };
        if self.srv.is_none() {
            return;
        }
        let sf = self.wins.get(&top).map_or(1.0, |o| o.w.scale_factor());
        match ev {
            WindowEvent::RedrawRequested => self.redraw(top),
            WindowEvent::CloseRequested => self.srv().input_close(top),
            WindowEvent::Resized(p) => {
                let l = p.to_logical::<f64>(sf);
                self.srv().input_resize(top, l.width.round() as i32, l.height.round() as i32);
                if let Some(o) = self.wins.get(&top) {
                    o.w.request_redraw();
                }
            }
            WindowEvent::Moved(_) => {
                if let Some(Ok(p)) = self.wins.get(&top).map(|o| o.w.inner_position()) {
                    let l: LogicalPosition<f64> = PhysicalPosition::new(p.x, p.y).to_logical(sf);
                    self.srv().input_move(top, l.x.round() as i32, l.y.round() as i32);
                }
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                if let Some(o) = self.wins.get(&top) {
                    o.w.request_redraw();
                }
            }
            WindowEvent::Focused(f) => self.srv().input_focus(top, f),
            WindowEvent::CursorMoved { position, .. } => {
                let l = position.to_logical::<f64>(sf);
                let (t, x, y) = self.under_drag(top, l.x, l.y);
                self.srv().input_motion(t, x, y);
            }
            WindowEvent::CursorLeft { .. } => self.srv().input_leave(top),
            WindowEvent::ModifiersChanged(m) => {
                self.mods = m.state();
                let b = ui::mod_bits(self.mods);
                self.srv().input_mods(b);
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let press = state == ElementState::Pressed;
                let mut b = match button {
                    MouseButton::Left => 1,
                    MouseButton::Middle => 2,
                    MouseButton::Right => 3,
                    MouseButton::Back => 8,
                    MouseButton::Forward => 9,
                    MouseButton::Other(n) => (n.min(200) + 10) as u8,
                };
                if b == 1 && self.args.emulate_middle {
                    // Option-click is the middle button, for a trackpad
                    if press && self.mods.alt_key() {
                        self.emulated = Some(2);
                    }
                    if let Some(e) = self.emulated {
                        b = e;
                        if !press {
                            self.emulated = None;
                        }
                    }
                }
                self.srv().input_button(top, b, press);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x as f64 * ui::WHEEL_STEP, y as f64 * ui::WHEEL_STEP),
                    MouseScrollDelta::PixelDelta(p) => {
                        let l = p.to_logical::<f64>(sf);
                        (l.x, l.y)
                    }
                };
                let acc = self.scroll.entry(top).or_insert((0.0, 0.0));
                acc.0 += dx;
                acc.1 += dy;
                let mut clicks = Vec::new();
                while acc.1.abs() >= ui::WHEEL_STEP {
                    clicks.push(if acc.1 > 0.0 { 4 } else { 5 });
                    acc.1 -= ui::WHEEL_STEP * acc.1.signum();
                }
                while acc.0.abs() >= ui::WHEEL_STEP {
                    clicks.push(if acc.0 > 0.0 { 6 } else { 7 });
                    acc.0 -= ui::WHEEL_STEP * acc.0.signum();
                }
                for c in clicks {
                    self.srv().input_button(top, c, true);
                    self.srv().input_button(top, c, false);
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let PhysicalKey::Code(code) = event.physical_key else { return };
                let press = event.state == ElementState::Pressed;
                if press && self.mods.super_key() {
                    match code {
                        KeyCode::KeyQ => {
                            el.exit();
                            return;
                        }
                        KeyCode::KeyW => {
                            self.srv().input_close(top);
                            return;
                        }
                        _ => {}
                    }
                }
                if let Some(kc) = keymap::from_winit(code) {
                    if event.repeat && press {
                        // X's auto-repeat: a release, then a press
                        self.srv().input_key(kc, false);
                    }
                    self.srv().input_key(kc, press);
                }
            }
            _ => {}
        }
        self.sync(el);
    }
}

/// On Linux: a Wayland session, and nothing that could reach an X server.
pub fn wayland_only() {
    if cfg!(all(unix, not(target_os = "macos"))) {
        let set = |v| std::env::var_os(v).is_some_and(|x| !x.is_empty());
        if !set("WAYLAND_DISPLAY") && !set("WAYLAND_SOCKET") {
            eprintln!("crystalx: on Linux it needs a Wayland session (WAYLAND_DISPLAY isn't set); or try --headless");
            std::process::exit(1);
        }
        // Wayland only: nothing in this process (the clipboard, above all)
        // may fall back to an X server, which could be crystalX itself.
        // Done before any thread starts.
        std::env::remove_var("DISPLAY");
    }
}

pub fn run(args: Args, stdin: fn(Notify)) {
    wayland_only();
    let el = match EventLoop::<Msg>::with_user_event().build() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("crystalx: no window system ({e}); try --headless");
            std::process::exit(1);
        }
    };
    let proxy = Mutex::new(el.create_proxy());
    let notify: Notify = Arc::new(move |m| {
        let _ = proxy.lock().unwrap().send_event(m);
    });
    let mut app = App {
        args,
        notify,
        stdin: Some(stdin),
        srv: None,
        ctx: None,
        wins: HashMap::new(),
        ids: HashMap::new(),
        clip: None,
        last_clip: None,
        next_poll: Instant::now() + Duration::from_millis(500),
        mods: ModifiersState::empty(),
        scroll: HashMap::new(),
        emulated: None,
        custom: HashMap::new(),
        placed: 0,
    };
    if let Err(e) = el.run_app(&mut app) {
        eprintln!("crystalx: {e}");
    }
}
