// SPDX-License-Identifier: MIT
//! Listening sockets and client threads. Each client has a thread that
//! reads and one that writes; everything they get goes to the server's one
//! thread as a Msg, so the server never blocks on a socket.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::thread;

#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};

pub enum Stream {
    Tcp(TcpStream),
    #[cfg(unix)]
    Unix(UnixStream),
}

impl Stream {
    /// From another machine: TCP, from an address that isn't this one (an
    /// IPv4 one mapped into IPv6 too, as a dual-stack listener gives it).
    /// A tunnel, such as ssh's, arrives from this machine and counts as
    /// local.
    pub fn remote(&self) -> bool {
        match self {
            Stream::Tcp(s) => s
                .peer_addr()
                .map_or(true, |a| !a.ip().to_canonical().is_loopback()),
            #[cfg(unix)]
            Stream::Unix(_) => false,
        }
    }

    fn try_clone(&self) -> io::Result<Stream> {
        Ok(match self {
            Stream::Tcp(s) => Stream::Tcp(s.try_clone()?),
            #[cfg(unix)]
            Stream::Unix(s) => Stream::Unix(s.try_clone()?),
        })
    }
    /// Stop reading: the reader thread sees the end and says so.
    pub fn shutdown(&self) {
        let _ = match self {
            Stream::Tcp(s) => s.shutdown(Shutdown::Read),
            #[cfg(unix)]
            Stream::Unix(s) => s.shutdown(Shutdown::Read),
        };
    }
    fn close(&self) {
        let _ = match self {
            Stream::Tcp(s) => s.shutdown(Shutdown::Both),
            #[cfg(unix)]
            Stream::Unix(s) => s.shutdown(Shutdown::Both),
        };
    }
}

impl Read for Stream {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Tcp(s) => s.read(b),
            #[cfg(unix)]
            Stream::Unix(s) => s.read(b),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Tcp(s) => s.write(b),
            #[cfg(unix)]
            Stream::Unix(s) => s.write(b),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub enum Msg {
    /// a new connection, with its serial number and display number
    Accept(u64, Stream, u32),
    Data(u64, Vec<u8>),
    Closed(u64),
    /// a line of the control language (stdin)
    Cmd(String),
    /// something a terminal tab's shell did (the tabbed window only)
    Term(u64, crate::term::TermEvent),
}

pub type Notify = Arc<dyn Fn(Msg) + Send + Sync>;

static SERIAL: AtomicU64 = AtomicU64::new(1);

fn accepted(s: Stream, n: u32, notify: &Notify) {
    notify(Msg::Accept(SERIAL.fetch_add(1, Ordering::Relaxed), s, n));
}

/// The local socket of display n.
#[cfg(unix)]
pub fn socket_path(n: u32) -> String {
    format!("/tmp/.X11-unix/X{n}")
}

/// Listen on display n's local socket (on Windows, TCP on 127.0.0.1).
fn listen_local(n: u32, notify: &Notify) -> io::Result<String> {
    #[cfg(unix)]
    {
        let dir = "/tmp/.X11-unix";
        if std::fs::metadata(dir).is_err() {
            std::fs::create_dir_all(dir)?;
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o1777));
        }
        let path = socket_path(n);
        if UnixStream::connect(&path).is_ok() {
            return Err(io::Error::new(io::ErrorKind::AddrInUse, format!("display :{n} is in use ({path})")));
        }
        let _ = std::fs::remove_file(&path);
        let l = UnixListener::bind(&path)?;
        let nt = notify.clone();
        thread::spawn(move || {
            for s in l.incoming().flatten() {
                accepted(Stream::Unix(s), n, &nt);
            }
        });
        Ok(path)
    }
    #[cfg(not(unix))]
    {
        listen_tcp(n, "127.0.0.1", notify)
    }
}

fn listen_tcp(n: u32, addr: &str, notify: &Notify) -> io::Result<String> {
    let l = TcpListener::bind((addr, 6000 + n as u16))?;
    let nt = notify.clone();
    thread::spawn(move || {
        for s in l.incoming().flatten() {
            let _ = s.set_nodelay(true);
            accepted(Stream::Tcp(s), n, &nt);
        }
    });
    Ok(format!("{}:{}", addr, 6000 + n))
}

/// Listen for display n: the local socket, and TCP if addr is given.
pub fn listen(n: u32, tcp: Option<String>, notify: Notify) -> io::Result<Vec<String>> {
    let mut said = vec![listen_local(n, &notify)?];
    if let Some(addr) = tcp {
        #[cfg(unix)]
        said.push(listen_tcp(n, &addr, &notify)?);
        #[cfg(not(unix))]
        if addr != "127.0.0.1" {
            said.push(listen_tcp(n, &addr, &notify)?);
        }
    }
    Ok(said)
}

/// Listen on the first free display from n on (local only); its number.
pub fn listen_free(from: u32, notify: &Notify) -> io::Result<u32> {
    for n in from..from + 200 {
        if listen_local(n, notify).is_ok() {
            return Ok(n);
        }
    }
    Err(io::Error::new(io::ErrorKind::AddrInUse, "no free display number"))
}

/// Remove display n's socket (when the server stops).
pub fn unlisten(n: u32) {
    #[cfg(unix)]
    let _ = std::fs::remove_file(socket_path(n));
    #[cfg(not(unix))]
    let _ = n;
}

/// Start a client's reader and writer; returns where to send its bytes and
/// a handle to shut it down with.
pub fn start(serial: u64, s: Stream, notify: Notify) -> io::Result<(Sender<Vec<u8>>, Stream)> {
    let mut rd = s.try_clone()?;
    let mut wr = s.try_clone()?;
    let (tx, rx) = channel::<Vec<u8>>();
    thread::spawn(move || {
        let mut buf = vec![0u8; 1 << 16];
        loop {
            match rd.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => notify(Msg::Data(serial, buf[..n].to_vec())),
            }
        }
        notify(Msg::Closed(serial));
    });
    thread::spawn(move || {
        for b in rx {
            if wr.write_all(&b).is_err() {
                break;
            }
        }
        wr.close();
    });
    Ok((tx, s))
}
