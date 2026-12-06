// SPDX-License-Identifier: MIT
//! Device-side web server (`crystalx --web [ADDR:PORT]`): serves the
//! WebAssembly crystalX client over HTTP and multiplexes local PTYs and
//! per-terminal `/tmp/.X11-unix/XN` sockets over a single binary WebSocket.
//!
//! Zero external HTTP/WebSocket crates: uses `std::net::TcpListener`, RFC 6455
//! framing, POSIX PTYs (`posix_openpt`), and `libc::poll`.

use crate::auth::Session;
use crystalx::web_proto::*;
use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, CString};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

const EMBED_INDEX: &[u8] = include_bytes!("../web/index.html");
const EMBED_APP_JS: &[u8] = include_bytes!("../web/app.js");
#[cfg(has_embedded_wasm)]
const EMBED_WASM: Option<&[u8]> = Some(include_bytes!("../web/crystalx.wasm"));
#[cfg(not(has_embedded_wasm))]
const EMBED_WASM: Option<&[u8]> = None;

static NEXT_DISPLAY: AtomicU32 = AtomicU32::new(10);

pub struct WebConfig {
    pub bind: String,
    pub web_dir: Option<PathBuf>,
    pub display_from: u32,
    pub shell: Option<String>,
    pub verbose: bool,
}

pub fn run(cfg: WebConfig) -> io::Result<()> {
    // Ignore SIGPIPE so a closed browser or X11 socket never terminates the daemon.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    NEXT_DISPLAY.store(cfg.display_from.max(1), Ordering::Relaxed);
    let session = Arc::new(Session::new()?);
    let listener = TcpListener::bind(&cfg.bind)?;
    let local = listener.local_addr()?;
    let cfg = Arc::new(cfg);

    eprintln!("crystalx: web server listening on http://{local}/");
    if local.ip().is_unspecified() {
        eprintln!("crystalx: open http://127.0.0.1:{}/ (or http://<device-ip>:{}/)", local.port(), local.port());
    }
    if resolve_asset(&cfg, "crystalx.wasm").is_none() {
        eprintln!(
            "crystalx: warning: crystalx.wasm not found yet; build it with:\n  \
             cargo build -p crystalx-wasm --target wasm32-unknown-unknown --release"
        );
    }

    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let _ = stream.set_nodelay(true);
        let cfg = cfg.clone();
        let session = session.clone();
        thread::spawn(move || {
            if let Err(e) = handle_http(stream, &cfg, session) {
                if cfg.verbose {
                    eprintln!("crystalx: web conn error: {e}");
                }
            }
        });
    }
    Ok(())
}

fn resolve_asset(cfg: &WebConfig, name: &str) -> Option<Vec<u8>> {
    if let Some(dir) = &cfg.web_dir {
        if let Ok(b) = std::fs::read(dir.join(name)) {
            return Some(b);
        }
    }
    if let Ok(b) = std::fs::read(Path::new("web").join(name)) {
        return Some(b);
    }
    if name == "crystalx.wasm" {
        for p in [
            "target/wasm32-unknown-unknown/release/crystalx_wasm.wasm",
            "target/wasm32-unknown-unknown/debug/crystalx_wasm.wasm",
        ] {
            if let Ok(b) = std::fs::read(p) {
                return Some(b);
            }
        }
        if let Some(b) = EMBED_WASM {
            return Some(b.to_vec());
        }
        return None;
    }
    match name {
        "index.html" => Some(EMBED_INDEX.to_vec()),
        "app.js" => Some(EMBED_APP_JS.to_vec()),
        _ => None,
    }
}

fn handle_http(mut stream: TcpStream, cfg: &WebConfig, session: Arc<Session>) -> io::Result<()> {
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 2048];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > 16384 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "HTTP header too large"));
        }
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
    };

    let head = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = head.lines();
    let req_line = lines.next().unwrap_or("");
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_path = parts.next().unwrap_or("/");
    let path = raw_path.split('?').next().unwrap_or("/");

    let mut headers: HashMap<String, String> = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    if method != "GET" {
        return send_http(&mut stream, "405 Method Not Allowed", "text/plain", b"Method Not Allowed");
    }

    if path == "/ws" {
        let upgrade = headers.get("upgrade").map(|s| s.to_ascii_lowercase()).unwrap_or_default();
        let Some(ws_key) = headers.get("sec-websocket-key") else {
            return send_http(&mut stream, "400 Bad Request", "text/plain", b"Missing Sec-WebSocket-Key");
        };
        if upgrade != "websocket" {
            return send_http(&mut stream, "400 Bad Request", "text/plain", b"Expected Upgrade: websocket");
        }
        let accept = ws_accept_key(ws_key);
        let resp = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        stream.write_all(resp.as_bytes())?;
        stream.flush()?;
        let leftover = buf[header_end..].to_vec();
        return run_ws_session(stream, leftover, cfg, session);
    }

    let (asset, ct) = match path {
        "/" | "/index.html" => ("index.html", "text/html; charset=utf-8"),
        "/app.js" => ("app.js", "application/javascript; charset=utf-8"),
        "/crystalx.wasm" => ("crystalx.wasm", "application/wasm"),
        _ => return send_http(&mut stream, "404 Not Found", "text/plain", b"Not Found"),
    };

    match resolve_asset(cfg, asset) {
        Some(body) => send_http(&mut stream, "200 OK", ct, &body),
        None => send_http(
            &mut stream,
            "404 Not Found",
            "text/plain",
            b"crystalx.wasm not built yet. Run: cargo build -p crystalx-wasm --target wasm32-unknown-unknown --release",
        ),
    }
}

fn send_http(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) -> io::Result<()> {
    let hdr = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-cache\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(hdr.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

// ---- RFC 6455 WebSocket framing + SHA-1 + Base64 ----

fn ws_accept_key(key: &str) -> String {
    let mut input = Vec::with_capacity(key.len() + 36);
    input.extend_from_slice(key.trim().as_bytes());
    input.extend_from_slice(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    base64_encode(&sha1(&input))
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, &word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn base64_encode(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for c in input.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | (*c.get(2).unwrap_or(&0) as u32);
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(if c.len() > 1 { T[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if c.len() > 2 { T[(n & 63) as usize] as char } else { '=' });
    }
    out
}

fn ws_write_frame(stream: &mut TcpStream, opcode: u8, payload: &[u8]) -> io::Result<()> {
    let mut hdr = Vec::with_capacity(10);
    hdr.push(0x80 | (opcode & 0x0f));
    let len = payload.len();
    if len < 126 {
        hdr.push(len as u8);
    } else if len <= 65535 {
        hdr.push(126);
        hdr.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        hdr.push(127);
        hdr.extend_from_slice(&(len as u64).to_be_bytes());
    }
    stream.write_all(&hdr)?;
    stream.write_all(payload)?;
    Ok(())
}

struct WsReader<R: Read> {
    r: R,
    buf: Vec<u8>,
    pos: usize,
}

impl<R: Read> WsReader<R> {
    fn new(r: R, leftover: Vec<u8>) -> Self {
        WsReader { r, buf: leftover, pos: 0 }
    }

    fn read_exact_bytes(&mut self, n: usize) -> io::Result<Vec<u8>> {
        let mut out = vec![0u8; n];
        let mut filled = 0;
        if self.pos < self.buf.len() {
            let take = (self.buf.len() - self.pos).min(n);
            out[..take].copy_from_slice(&self.buf[self.pos..self.pos + take]);
            self.pos += take;
            filled += take;
            if self.pos == self.buf.len() {
                self.buf.clear();
                self.pos = 0;
            }
        }
        if filled < n {
            self.r.read_exact(&mut out[filled..])?;
        }
        Ok(out)
    }

    /// Read one complete WebSocket message (reassembling fragmented frames).
    fn read_message(&mut self) -> io::Result<Option<(u8, Vec<u8>)>> {
        let mut msg_op = 0u8;
        let mut msg = Vec::new();
        loop {
            let hdr = match self.read_exact_bytes(2) {
                Ok(h) => h,
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(e) => return Err(e),
            };
            let fin = (hdr[0] & 0x80) != 0;
            let op = hdr[0] & 0x0f;
            let masked = (hdr[1] & 0x80) != 0;
            let mut len = (hdr[1] & 0x7f) as u64;
            if len == 126 {
                let b = self.read_exact_bytes(2)?;
                len = u16::from_be_bytes([b[0], b[1]]) as u64;
            } else if len == 127 {
                let b = self.read_exact_bytes(8)?;
                len = u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
            }
            if len > 64 * 1024 * 1024 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "WebSocket frame too large"));
            }
            let mask = if masked {
                let b = self.read_exact_bytes(4)?;
                Some([b[0], b[1], b[2], b[3]])
            } else {
                None
            };
            let mut payload = self.read_exact_bytes(len as usize)?;
            if let Some(m) = mask {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= m[i & 3];
                }
            }
            // Control frames may be interleaved inside fragmented data frames
            if op >= 0x8 {
                return Ok(Some((op, payload)));
            }
            if op != 0 {
                msg_op = op;
            }
            msg.extend_from_slice(&payload);
            if fin {
                return Ok(Some((msg_op, msg)));
            }
        }
    }
}

// ---- Per-browser PTY + X11 Unix socket multiplexer ----

enum WsIn {
    Msg(Vec<u8>),
    Closed,
}

struct TermProc {
    master_fd: RawFd,
    pid: libc::pid_t,
    display: u32,
    listener: UnixListener,
    socket_path: String,
    write_buf: VecDeque<u8>,
}

impl Drop for TermProc {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.master_fd);
            libc::kill(-self.pid, libc::SIGHUP);
            let mut status = 0;
            libc::waitpid(self.pid, &mut status, libc::WNOHANG);
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

struct XConn {
    stream: UnixStream,
    write_buf: VecDeque<u8>,
}

fn hostname_label() -> String {
    let mut buf = [0u8; 256];
    let ok = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) == 0 };
    if ok {
        let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        if let Ok(s) = std::str::from_utf8(&buf[..len]) {
            let short = s.split('.').next().unwrap_or(s).trim();
            if !short.is_empty() {
                return short.to_string();
            }
        }
    }
    "device".into()
}

fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        if libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn set_cloexec(fd: RawFd) {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        }
    }
}

fn set_winsize(fd: RawFd, cols: u16, rows: u16) {
    let ws = libc::winsize {
        ws_row: rows.max(1),
        ws_col: cols.max(2),
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    unsafe {
        libc::ioctl(fd, libc::TIOCSWINSZ, &ws);
    }
}

fn bind_free_x11_display() -> io::Result<(u32, UnixListener, String)> {
    let dir = "/tmp/.X11-unix";
    if std::fs::metadata(dir).is_err() {
        std::fs::create_dir_all(dir)?;
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o1777));
    }
    for _ in 0..256 {
        let n = NEXT_DISPLAY.fetch_add(1, Ordering::Relaxed);
        let path = format!("{dir}/X{n}");
        if UnixStream::connect(&path).is_ok() {
            continue;
        }
        let _ = std::fs::remove_file(&path);
        if let Ok(listener) = UnixListener::bind(&path) {
            listener.set_nonblocking(true)?;
            set_cloexec(listener.as_raw_fd());
            return Ok((n, listener, path));
        }
    }
    Err(io::Error::new(io::ErrorKind::AddrInUse, "no free X11 display"))
}

fn spawn_pty(
    shell_override: Option<&str>,
    env: &HashMap<String, String>,
    cols: u16,
    rows: u16,
) -> io::Result<(RawFd, libc::pid_t)> {
    let master = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY) };
    if master < 0 {
        return Err(io::Error::last_os_error());
    }
    set_cloexec(master);
    if unsafe { libc::grantpt(master) } != 0 || unsafe { libc::unlockpt(master) } != 0 {
        let err = io::Error::last_os_error();
        unsafe { libc::close(master) };
        return Err(err);
    }
    let slave_name = unsafe {
        let p = libc::ptsname(master);
        if p.is_null() {
            let err = io::Error::last_os_error();
            libc::close(master);
            return Err(err);
        }
        CStr::from_ptr(p).to_owned()
    };

    let shell_path = shell_override
        .map(str::to_string)
        .or_else(|| std::env::var("SHELL").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "/bin/sh".into());
    let shell_c = CString::new(shell_path.as_bytes()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "bad shell"))?;
    let base = Path::new(&shell_path)
        .file_name()
        .map(|s| s.as_bytes())
        .unwrap_or(b"sh");
    let mut argv0_bytes = Vec::with_capacity(base.len() + 1);
    argv0_bytes.push(b'-');
    argv0_bytes.extend_from_slice(base);
    let argv0_c = CString::new(argv0_bytes).unwrap_or_else(|_| shell_c.clone());

    let mut env_pairs: Vec<(CString, CString)> = Vec::with_capacity(env.len());
    for (k, v) in env {
        if let (Ok(kc), Ok(vc)) = (CString::new(k.as_bytes()), CString::new(v.as_bytes())) {
            env_pairs.push((kc, vc));
        }
    }

    let pid = unsafe { libc::fork() };
    if pid < 0 {
        let err = io::Error::last_os_error();
        unsafe { libc::close(master) };
        return Err(err);
    }
    if pid == 0 {
        // Child process
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
            libc::setsid();
            let slave = libc::open(slave_name.as_ptr(), libc::O_RDWR);
            if slave < 0 {
                libc::_exit(126);
            }
            libc::ioctl(slave, libc::TIOCSCTTY as _, 0);
            set_winsize(slave, cols, rows);
            libc::dup2(slave, 0);
            libc::dup2(slave, 1);
            libc::dup2(slave, 2);
            if slave > 2 {
                libc::close(slave);
            }
            // Close any inherited fds >= 3
            let max_fd = libc::sysconf(libc::_SC_OPEN_MAX);
            let limit = if max_fd > 3 && max_fd < 4096 { max_fd as i32 } else { 1024 };
            for fd in 3..limit {
                libc::close(fd);
            }
            for (k, v) in &env_pairs {
                libc::setenv(k.as_ptr(), v.as_ptr(), 1);
            }
            let argv = [argv0_c.as_ptr(), std::ptr::null()];
            libc::execv(shell_c.as_ptr(), argv.as_ptr());
            libc::_exit(127);
        }
    }

    set_winsize(master, cols, rows);
    set_nonblocking(master)?;
    Ok((master, pid))
}

fn make_pipe() -> io::Result<(RawFd, RawFd)> {
    let mut fds = [0 as RawFd; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    set_nonblocking(fds[0])?;
    set_nonblocking(fds[1])?;
    set_cloexec(fds[0]);
    set_cloexec(fds[1]);
    Ok((fds[0], fds[1]))
}

fn wake(fd: RawFd) {
    let b = [1u8];
    unsafe {
        libc::write(fd, b.as_ptr() as *const libc::c_void, 1);
    }
}

fn drain_pipe(fd: RawFd) {
    let mut b = [0u8; 64];
    loop {
        let n = unsafe { libc::read(fd, b.as_mut_ptr() as *mut libc::c_void, b.len()) };
        if n <= 0 {
            break;
        }
    }
}

fn run_ws_session(stream: TcpStream, leftover: Vec<u8>, cfg: &WebConfig, session: Arc<Session>) -> io::Result<()> {
    let reader_stream = stream.try_clone()?;
    let writer = Arc::new(Mutex::new(stream));
    let (wake_r, wake_w) = make_pipe()?;
    let (tx, rx) = mpsc::channel::<WsIn>();

    // Send S_HELLO with the session MIT-MAGIC-COOKIE-1 and device hostname
    {
        let label = hostname_label();
        let mut hello = Vec::with_capacity(17 + label.len());
        hello.push(S_HELLO);
        hello.extend_from_slice(&session.cookie);
        hello.extend_from_slice(label.as_bytes());
        let mut w = writer.lock().unwrap();
        ws_write_frame(&mut w, 0x2, &hello)?;
    }

    let writer_for_reader = writer.clone();
    thread::spawn(move || {
        let mut ws = WsReader::new(reader_stream, leftover);
        while let Ok(Some((op, payload))) = ws.read_message() {
            match op {
                0x2 => {
                    if tx.send(WsIn::Msg(payload)).is_err() {
                        break;
                    }
                    wake(wake_w);
                }
                0x9 => {
                    if let Ok(mut w) = writer_for_reader.lock() {
                        let _ = ws_write_frame(&mut w, 0xA, &payload);
                    }
                }
                0x8 => {
                    if let Ok(mut w) = writer_for_reader.lock() {
                        let _ = ws_write_frame(&mut w, 0x8, &[]);
                    }
                    break;
                }
                _ => {}
            }
        }
        let _ = tx.send(WsIn::Closed);
        wake(wake_w);
    });

    let send_ws = |payload: &[u8]| -> bool {
        match writer.lock() {
            Ok(mut w) => ws_write_frame(&mut w, 0x2, payload).is_ok(),
            Err(_) => false,
        }
    };

    let mut terms: HashMap<u32, TermProc> = HashMap::new();
    let mut xconns: HashMap<u32, XConn> = HashMap::new();
    let mut next_conn_id: u32 = 1;
    let mut running = true;

    let mut buf = vec![0u8; 65536];

    while running {
        // Process all queued WebSocket messages first
        while let Ok(ev) = rx.try_recv() {
            match ev {
                WsIn::Closed => {
                    running = false;
                    break;
                }
                WsIn::Msg(msg) => {
                    let Some(&tag) = msg.first() else { continue };
                    match tag {
                        C_OPEN_TERM => {
                            let (Some(term_id), Some(cols), Some(rows)) =
                                (read_u32(&msg, 1), read_u16(&msg, 5), read_u16(&msg, 7))
                            else {
                                continue;
                            };
                            match bind_free_x11_display() {
                                Ok((display, listener, socket_path)) => {
                                    let env = session.env(display);
                                    match spawn_pty(cfg.shell.as_deref(), &env, cols, rows) {
                                        Ok((master_fd, pid)) => {
                                            if cfg.verbose {
                                                eprintln!("crystalx: web term {term_id} pid={pid} display=:{display}");
                                            }
                                            terms.insert(
                                                term_id,
                                                TermProc {
                                                    master_fd,
                                                    pid,
                                                    display,
                                                    listener,
                                                    socket_path,
                                                    write_buf: VecDeque::new(),
                                                },
                                            );
                                            if !send_ws(&msg_u32_u32(S_TERM_OPENED, term_id, display)) {
                                                running = false;
                                                break;
                                            }
                                        }
                                        Err(e) => {
                                            eprintln!("crystalx: spawn_pty failed: {e}");
                                            let _ = std::fs::remove_file(&socket_path);
                                            let _ = send_ws(&msg_u32(S_TERM_CLOSED, term_id));
                                        }
                                    }
                                }
                                Err(e) => {
                                    eprintln!("crystalx: display bind failed: {e}");
                                    let _ = send_ws(&msg_u32(S_TERM_CLOSED, term_id));
                                }
                            }
                        }
                        C_TERM_INPUT => {
                            let Some(term_id) = read_u32(&msg, 1) else { continue };
                            if let Some(t) = terms.get_mut(&term_id) {
                                t.write_buf.extend(&msg[5..]);
                                flush_fd_queue(t.master_fd, &mut t.write_buf);
                            }
                        }
                        C_TERM_RESIZE => {
                            let (Some(term_id), Some(cols), Some(rows)) =
                                (read_u32(&msg, 1), read_u16(&msg, 5), read_u16(&msg, 7))
                            else {
                                continue;
                            };
                            if let Some(t) = terms.get(&term_id) {
                                set_winsize(t.master_fd, cols, rows);
                            }
                        }
                        C_CLOSE_TERM => {
                            let Some(term_id) = read_u32(&msg, 1) else { continue };
                            terms.remove(&term_id);
                        }
                        C_X11_DATA => {
                            let Some(conn_id) = read_u32(&msg, 1) else { continue };
                            if let Some(xc) = xconns.get_mut(&conn_id) {
                                xc.write_buf.extend(&msg[5..]);
                                if !flush_fd_queue(xc.stream.as_raw_fd(), &mut xc.write_buf) {
                                    xconns.remove(&conn_id);
                                    let _ = send_ws(&msg_u32(S_X11_CLOSE, conn_id));
                                }
                            }
                        }
                        C_X11_CLOSE => {
                            let Some(conn_id) = read_u32(&msg, 1) else { continue };
                            xconns.remove(&conn_id);
                        }
                        _ => {}
                    }
                }
            }
        }
        if !running {
            break;
        }

        // Build pollfd table
        #[derive(Clone, Copy)]
        enum Target {
            Wake,
            TermPty(u32),
            TermListen(u32),
            XClient(u32),
        }
        let mut pfds: Vec<libc::pollfd> = Vec::with_capacity(1 + terms.len() * 2 + xconns.len());
        let mut targets: Vec<Target> = Vec::with_capacity(pfds.capacity());

        pfds.push(libc::pollfd { fd: wake_r, events: libc::POLLIN, revents: 0 });
        targets.push(Target::Wake);

        for (&tid, t) in &terms {
            let mut ev = libc::POLLIN;
            if !t.write_buf.is_empty() {
                ev |= libc::POLLOUT;
            }
            pfds.push(libc::pollfd { fd: t.master_fd, events: ev, revents: 0 });
            targets.push(Target::TermPty(tid));

            pfds.push(libc::pollfd { fd: t.listener.as_raw_fd(), events: libc::POLLIN, revents: 0 });
            targets.push(Target::TermListen(tid));
        }

        for (&cid, xc) in &xconns {
            let mut ev = libc::POLLIN;
            if !xc.write_buf.is_empty() {
                ev |= libc::POLLOUT;
            }
            pfds.push(libc::pollfd { fd: xc.stream.as_raw_fd(), events: ev, revents: 0 });
            targets.push(Target::XClient(cid));
        }

        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, 500) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if rc == 0 {
            continue;
        }

        let mut dead_terms = Vec::new();
        let mut dead_xconns = Vec::new();
        let mut new_xconns: Vec<(u32, u32, UnixStream)> = Vec::new();

        for (pfd, target) in pfds.iter().zip(targets.iter()) {
            let rev = pfd.revents;
            if rev == 0 {
                continue;
            }
            match *target {
                Target::Wake => drain_pipe(wake_r),
                Target::TermPty(tid) => {
                    if let Some(t) = terms.get_mut(&tid) {
                        if (rev & libc::POLLOUT) != 0 {
                            flush_fd_queue(t.master_fd, &mut t.write_buf);
                        }
                        if (rev & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
                            let mut closed = false;
                            loop {
                                let n = unsafe { libc::read(t.master_fd, buf.as_mut_ptr() as *mut libc::c_void, 32768) };
                                if n > 0 {
                                    if !send_ws(&msg_u32_bytes(S_TERM_OUTPUT, tid, &buf[..n as usize])) {
                                        running = false;
                                        break;
                                    }
                                } else if n == 0 {
                                    closed = true;
                                    break;
                                } else {
                                    let err = io::Error::last_os_error();
                                    if err.kind() == io::ErrorKind::WouldBlock {
                                        break;
                                    }
                                    // EIO on Linux means slave PTY closed
                                    closed = true;
                                    break;
                                }
                            }
                            if closed {
                                dead_terms.push(tid);
                            }
                        }
                    }
                }
                Target::TermListen(tid) => {
                    if let Some(t) = terms.get(&tid) {
                        loop {
                            match t.listener.accept() {
                                Ok((sock, _)) => {
                                    if sock.set_nonblocking(true).is_ok() {
                                        set_cloexec(sock.as_raw_fd());
                                        let cid = next_conn_id;
                                        next_conn_id = next_conn_id.wrapping_add(1).max(1);
                                        new_xconns.push((cid, t.display, sock));
                                    }
                                }
                                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                                Err(_) => break,
                            }
                        }
                    }
                }
                Target::XClient(cid) => {
                    if let Some(xc) = xconns.get_mut(&cid) {
                        if (rev & libc::POLLOUT) != 0 && !flush_fd_queue(xc.stream.as_raw_fd(), &mut xc.write_buf) {
                            dead_xconns.push(cid);
                            continue;
                        }
                        if (rev & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
                            let mut closed = false;
                            loop {
                                match xc.stream.read(&mut buf) {
                                    Ok(0) => {
                                        closed = true;
                                        break;
                                    }
                                    Ok(n) => {
                                        if !send_ws(&msg_u32_bytes(S_X11_DATA, cid, &buf[..n])) {
                                            running = false;
                                            break;
                                        }
                                    }
                                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                                    Err(_) => {
                                        closed = true;
                                        break;
                                    }
                                }
                            }
                            if closed {
                                dead_xconns.push(cid);
                            }
                        }
                    }
                }
            }
        }

        for (cid, display, sock) in new_xconns {
            xconns.insert(cid, XConn { stream: sock, write_buf: VecDeque::new() });
            if !send_ws(&msg_u32_u32(S_X11_OPEN, cid, display)) {
                running = false;
                break;
            }
        }
        for tid in dead_terms {
            terms.remove(&tid);
            let _ = send_ws(&msg_u32(S_TERM_CLOSED, tid));
        }
        for cid in dead_xconns {
            xconns.remove(&cid);
            let _ = send_ws(&msg_u32(S_X11_CLOSE, cid));
        }
    }

    drop(xconns);
    drop(terms);
    unsafe {
        libc::close(wake_r);
        libc::close(wake_w);
    }
    Ok(())
}

/// Write as many queued bytes as possible to a non-blocking fd. Returns false on fatal error.
fn flush_fd_queue(fd: RawFd, q: &mut VecDeque<u8>) -> bool {
    while !q.is_empty() {
        let (front, _) = q.as_slices();
        let n = unsafe { libc::write(fd, front.as_ptr() as *const libc::c_void, front.len()) };
        if n > 0 {
            q.drain(..n as usize);
        } else if n == 0 {
            return false;
        } else {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock || err.kind() == io::ErrorKind::Interrupted {
                return true;
            }
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6455_websocket_accept_vector() {
        // Exact test vector from RFC 6455 Section 1.3
        assert_eq!(ws_accept_key("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }

    #[test]
    fn websocket_masked_frame_roundtrip() {
        let payload = b"hello crystalx web";
        let mask = [0x37u8, 0xfa, 0x21, 0x3d];
        let mut frame = vec![0x82, 0x80 | (payload.len() as u8)];
        frame.extend_from_slice(&mask);
        for (i, &b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i & 3]);
        }
        let mut rd = WsReader::new(io::empty(), frame);
        let (op, out) = rd.read_message().unwrap().unwrap();
        assert_eq!(op, 0x2);
        assert_eq!(out, payload);
    }
}
