// SPDX-License-Identifier: MIT
//! crystalX: a small, portable X11 server that shows each X window as a
//! window of the desktop it runs on. See README.md.

mod auth;
mod control;
mod gui;
mod net;
mod tabs;
mod term;
#[cfg(unix)]
mod web_server;

use crystalx::{keymap, platform, png, proto, server, ui, visual, window};
use net::{Msg, Notify, Stream};
use server::{ClientSink, Server};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};

struct NetSink {
    tx: mpsc::Sender<Vec<u8>>,
    stream: Stream,
}

impl ClientSink for NetSink {
    fn send(&mut self, data: Vec<u8>) -> bool {
        self.tx.send(data).is_ok()
    }
    fn shutdown(&mut self) {
        self.stream.shutdown();
    }
}

pub struct Args {
    pub display: u32,
    /// :N was given
    pub display_set: bool,
    /// each X window a window of the system, not a tab
    pub windows: bool,
    pub web: Option<String>,
    pub web_dir: Option<PathBuf>,
    pub shell: Option<String>,
    pub tcp: Option<String>,
    pub scale: Option<i32>,
    pub headless: bool,
    pub size: (i32, i32),
    pub verbose: bool,
    pub trace: bool,
    pub primary: bool,
    pub emulate_middle: bool,
}

const USAGE: &str = "usage: crystalx [--windows] [--web [ADDR:PORT]] [:N] [--tcp [ADDR]] [--scale N] [--depth N]
               [--headless [--size WxH]] [--no-primary] [--no-emulate-middle] [--verbose]
  (default)       a window of tabs: terminals, and the X programs run from them
  --windows       just the X server: each X window a window of its own
  --web [ADDR]    serve crystalX in a browser over HTTP/WebSocket (default 0.0.0.0:8080)
  --web-dir DIR   serve web assets (index.html, app.js, crystalx.wasm) from DIR
  --shell PATH    shell executable to spawn in --web terminal tabs (default $SHELL)
  :N              display number: the socket /tmp/.X11-unix/XN (default :1;
                  with tabs, terminals get :N on up and :N itself only if given)
  --tcp [ADDR]    also listen on TCP port 6000+N at ADDR (default 127.0.0.1);
                  with --windows, anyone who can reach it can use the display
  --scale N       device pixels per X pixel (default: the screen's, rounded up)
  --depth N       the screen's depth: 24 (TrueColor, the default), 4 (the 16
                  VGA colours) or 2 (four greys)
  --headless      no windows: draw in memory (for tests; see README)
  --size WxH      the headless screen (default 1920x1080)
  --no-primary    don't copy the PRIMARY selection to the clipboard
  --no-emulate-middle  don't treat Option-click as the middle button (macOS)
  --verbose       log clients, fonts and errors
  --trace         and every request";

fn parse_args() -> Args {
    let mut a = Args {
        display: 1,
        display_set: false,
        windows: false,
        web: None,
        web_dir: None,
        shell: None,
        tcp: None,
        scale: None,
        headless: false,
        size: (1920, 1080),
        verbose: false,
        trace: false,
        primary: true,
        emulate_middle: cfg!(target_os = "macos"),
    };
    let v: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < v.len() {
        let s = v[i].as_str();
        let next = |i: &mut usize| -> Option<String> {
            if *i + 1 < v.len() && !v[*i + 1].starts_with('-') && !v[*i + 1].starts_with(':') {
                *i += 1;
                Some(v[*i].clone())
            } else {
                None
            }
        };
        match s {
            _ if s.starts_with(':') => {
                a.display = s[1..].parse().unwrap_or_else(|_| die(USAGE));
                a.display_set = true;
            }
            "--windows" => a.windows = true,
            "--web" => {
                let addr = if i + 1 < v.len() && !v[i + 1].starts_with('-') {
                    let cand = &v[i + 1];
                    if cand.starts_with(':') && cand[1..].parse::<u16>().is_ok() {
                        i += 1;
                        format!("0.0.0.0{cand}")
                    } else if cand.contains(':') {
                        i += 1;
                        cand.clone()
                    } else {
                        "0.0.0.0:8080".into()
                    }
                } else {
                    "0.0.0.0:8080".into()
                };
                a.web = Some(addr);
            }
            "--web-dir" => a.web_dir = Some(PathBuf::from(next(&mut i).unwrap_or_else(|| die(USAGE)))),
            "--shell" => a.shell = Some(next(&mut i).unwrap_or_else(|| die(USAGE))),
            "--tcp" => a.tcp = Some(next(&mut i).unwrap_or_else(|| "127.0.0.1".into())),
            "--scale" => a.scale = next(&mut i).and_then(|x| x.parse().ok()).filter(|x| (1..=4).contains(x)).or_else(|| die(USAGE)),
            "--depth" => {
                let d = next(&mut i).and_then(|x| x.parse::<u8>().ok()).unwrap_or_else(|| die(USAGE));
                if let Err(e) = visual::set(d) {
                    die::<()>(&format!("crystalx: {e}"));
                }
            }
            "--headless" => a.headless = true,
            "--size" => {
                let t = next(&mut i).unwrap_or_default();
                let p: Vec<i32> = t.split('x').filter_map(|x| x.parse().ok()).collect();
                if p.len() != 2 {
                    die::<()>(USAGE);
                }
                a.size = (p[0], p[1]);
            }
            "--verbose" | "-v" => a.verbose = true,
            "--trace" => {
                a.verbose = true;
                a.trace = true
            }
            "--no-primary" => a.primary = false,
            "--no-emulate-middle" => a.emulate_middle = false,
            "--help" | "-h" => {
                println!("{USAGE}");
                std::process::exit(0)
            }
            _ => die(USAGE),
        }
        i += 1;
    }
    a
}

fn die<T>(m: &str) -> T {
    eprintln!("{m}");
    std::process::exit(2)
}

/// Make the server, listening for clients on display :N if listen.
pub fn start(args: &Args, scale: i32, screen: (i32, i32), notify: Notify, listen: bool) -> Server {
    // millimetres as if 96 X pixels made an inch
    let mm = (screen.0 * 254 / 960, screen.1 * 254 / 960);
    let mut srv = Server::new(scale, screen, mm);
    srv.verbose = args.verbose;
    srv.trace = args.trace;
    srv.sync_primary = args.primary;
    if !listen {
        return srv;
    }
    match net::listen(args.display, args.tcp.clone(), notify) {
        Ok(at) => eprintln!(
            "crystalx: display :{} at {} ({}x{} X pixels, scale {})",
            args.display,
            at.join(" and "),
            screen.0,
            screen.1,
            scale
        ),
        Err(e) => die::<()>(&format!("crystalx: can't listen: {e}")),
    }
    srv
}

/// Handle one message from the network or stdin; false to quit.
pub fn handle(srv: &mut Server, msg: Msg, notify: &Notify) -> bool {
    match msg {
        Msg::Accept(serial, stream, display) => match srv.free_client_id() {
            Some(cid) => {
                let remote = stream.remote();
                match net::start(serial, stream, notify.clone()) {
                    Ok((tx, s)) => {
                        srv.connect(cid, Box::new(NetSink { tx, stream: s }), display, remote);
                        srv.conns.insert(serial, cid);
                        if srv.verbose {
                            eprintln!("crystalx: client {cid} connected");
                        }
                    }
                    Err(e) => eprintln!("crystalx: {e}"),
                }
            }
            None => eprintln!("crystalx: too many clients"),
        },
        Msg::Data(serial, b) => {
            if let Some(&cid) = srv.conns.get(&serial) {
                srv.data(cid, &b);
            }
        }
        Msg::Closed(serial) => {
            if let Some(cid) = srv.conns.remove(&serial) {
                srv.close_client(cid);
            }
        }
        Msg::Cmd(line) => {
            if !control::run(srv, &line) {
                return false;
            }
        }
        Msg::Term(..) => {}
    }
    srv.flush();
    true
}

fn stdin_commands(notify: Notify) {
    std::thread::spawn(move || {
        let mut line = String::new();
        while std::io::stdin().read_line(&mut line).is_ok_and(|n| n > 0) {
            notify(Msg::Cmd(line.trim().to_string()));
            line.clear();
        }
    });
}

fn main() {
    let args = parse_args();
    if let Some(bind) = args.web {
        #[cfg(unix)]
        {
            let cfg = web_server::WebConfig {
                bind,
                web_dir: args.web_dir,
                display_from: if args.display_set { args.display } else { 10 },
                shell: args.shell,
                verbose: args.verbose,
            };
            if let Err(e) = web_server::run(cfg) {
                die::<()>(&format!("crystalx: web server: {e}"));
            }
            return;
        }
        #[cfg(not(unix))]
        {
            let _ = bind;
            die::<()>("crystalx: --web is only supported on Unix systems");
        }
    }
    if args.headless {
        let (tx, rx) = mpsc::channel::<Msg>();
        let tx = Mutex::new(tx);
        let notify: Notify = Arc::new(move |m| {
            let _ = tx.lock().unwrap().send(m);
        });
        let mut srv = start(&args, args.scale.unwrap_or(2), args.size, notify.clone(), true);
        stdin_commands(notify.clone());
        for m in rx {
            if !handle(&mut srv, m, &notify) {
                break;
            }
            srv.fe.clear();
            srv.dirty.clear();
        }
        return;
    }
    platform::enable_global_pointer(true);
    if args.windows {
        gui::run(args, stdin_commands);
    } else {
        tabs::run(args, stdin_commands);
    }
}
