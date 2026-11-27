// SPDX-License-Identifier: MIT
//! What a terminal tab's shell is given so that X programs, local or run
//! through ssh, find their way back to it: a display of its own, the
//! cookie that lets them in, and an `ssh` that forwards X by itself.
//!
//! Everything lives in a private directory made at start-up:
//!
//!   Xauthority   the cookie, for local X programs (XAUTHORITY)
//!   bin/ssh      runs the real ssh with X forwarding, when used from a
//!                terminal (not when git or a script runs ssh)
//!   bin/xauth    what ssh asks xauth for ("list DISPLAY"): the cookie, so
//!                ssh can hand it to crystalX in place of the one the remote
//!                programs were given
//!   zsh/.zshenv  puts the user's own zsh start-up back, then puts bin/
//!                first on PATH again after macOS's path_helper moved it

use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::io;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;

pub struct Session {
    pub dir: PathBuf,
    pub cookie: [u8; 16],
    /// bin/, when there is an ssh to wrap
    pub bin: Option<PathBuf>,
}

fn random16() -> [u8; 16] {
    let mut out = [0u8; 16];
    #[cfg(unix)]
    {
        use std::io::Read;
        if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut out)).is_ok() {
            return out;
        }
    }
    // else std's hasher keys, which are random for each RandomState
    for half in out.chunks_mut(8) {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        half.copy_from_slice(&h.finish().to_le_bytes());
    }
    out
}

#[cfg(unix)]
fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// An Xauthority file of one entry that fits every display of this host.
fn xauthority(cookie: &[u8; 16]) -> Vec<u8> {
    let mut v = Vec::new();
    let mut field = |b: &[u8]| {
        v.extend_from_slice(&(b.len() as u16).to_be_bytes());
        v.extend_from_slice(b);
    };
    // FamilyWild: any address; no number: any display
    let mut out = 0xffffu16.to_be_bytes().to_vec();
    field(b"");
    field(b"");
    field(b"MIT-MAGIC-COOKIE-1");
    field(cookie);
    out.extend_from_slice(&v);
    out
}

/// The program called name on PATH.
#[cfg(unix)]
fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file())
}

#[cfg(unix)]
fn quote(p: &Path) -> String {
    format!("'{}'", p.display().to_string().replace('\'', r"'\''"))
}

#[cfg(unix)]
fn write_exec(p: &Path, text: &str) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(p, text)?;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755))
}

impl Session {
    pub fn new() -> io::Result<Session> {
        let dir = std::env::temp_dir().join(format!("crystalx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        let cookie = random16();
        std::fs::write(dir.join("Xauthority"), xauthority(&cookie))?;
        #[allow(unused_mut)]
        let mut s = Session { dir, cookie, bin: None };
        #[cfg(unix)]
        s.shims()?;
        Ok(s)
    }

    #[cfg(unix)]
    fn shims(&mut self) -> io::Result<()> {
        let Some(ssh) = which("ssh") else { return Ok(()) };
        let bin = self.dir.join("bin");
        std::fs::create_dir_all(&bin)?;
        let xauth = bin.join("xauth");
        write_exec(
            &bin.join("ssh"),
            &format!(
                "#!/bin/sh\n\
                 # crystalX: ssh with X forwarded to this tab's display, when used\n\
                 # from the terminal (not when git or a script runs it)\n\
                 if [ -t 0 ] && [ -t 1 ] && [ -n \"$DISPLAY\" ]; then\n\
                 \x20 exec {ssh} -o ForwardX11=yes -o ForwardX11Trusted=yes -o XAuthLocation={xauth} \"$@\"\n\
                 fi\n\
                 exec {ssh} \"$@\"\n",
                ssh = quote(&ssh),
                xauth = quote(&xauth),
            ),
        )?;
        write_exec(
            &xauth,
            &format!(
                "#!/bin/sh\n\
                 # crystalX: what ssh asks xauth for, \"list DISPLAY\": the cookie\n\
                 for a; do\n\
                 \x20 if [ \"$a\" = list ]; then echo \"crystalx/unix:0  MIT-MAGIC-COOKIE-1  {}\"; exit 0; fi\n\
                 done\n\
                 exit 1\n",
                hex(&self.cookie)
            ),
        )?;
        let zsh = self.dir.join("zsh");
        std::fs::create_dir_all(&zsh)?;
        std::fs::write(
            zsh.join(".zshenv"),
            "# crystalX: the user's own zsh start-up, then its ssh first on PATH\n\
             if [[ -n $CRYSTALX_ZDOTDIR ]]; then ZDOTDIR=$CRYSTALX_ZDOTDIR; else unset ZDOTDIR; fi\n\
             unset CRYSTALX_ZDOTDIR\n\
             [[ -f ${ZDOTDIR:-$HOME}/.zshenv ]] && source ${ZDOTDIR:-$HOME}/.zshenv\n\
             _crystalx_path() {\n\
             \x20 path=($CRYSTALX_BIN ${path:#$CRYSTALX_BIN})\n\
             \x20 precmd_functions=(${precmd_functions:#_crystalx_path})\n\
             }\n\
             precmd_functions+=(_crystalx_path)\n",
        )?;
        self.bin = Some(bin);
        Ok(())
    }

    /// The environment of a terminal tab whose display is n.
    pub fn env(&self, n: u32) -> HashMap<String, String> {
        let mut e = HashMap::new();
        let display = if cfg!(unix) { format!(":{n}") } else { format!("localhost:{n}") };
        e.insert("DISPLAY".into(), display);
        e.insert("XAUTHORITY".into(), self.dir.join("Xauthority").display().to_string());
        e.insert("TERM".into(), "xterm-256color".into());
        e.insert("COLORTERM".into(), "truecolor".into());
        e.insert("TERM_PROGRAM".into(), "crystalX".into());
        if std::env::var_os("LANG").is_none() && cfg!(target_os = "macos") {
            e.insert("LANG".into(), "en_US.UTF-8".into());
        }
        if let Some(bin) = &self.bin {
            let b = bin.display().to_string();
            let path = std::env::var("PATH").unwrap_or_default();
            e.insert("PATH".into(), format!("{b}:{path}"));
            e.insert("CRYSTALX_BIN".into(), b.clone());
            let shell = std::env::var("SHELL").unwrap_or_default();
            if shell.ends_with("zsh") {
                if let Ok(z) = std::env::var("ZDOTDIR") {
                    e.insert("CRYSTALX_ZDOTDIR".into(), z);
                }
                e.insert("ZDOTDIR".into(), self.dir.join("zsh").display().to_string());
            } else if shell.ends_with("bash") {
                // once, before the first prompt: after the start-up files
                e.insert(
                    "PROMPT_COMMAND".into(),
                    "PATH=\"$CRYSTALX_BIN:${PATH//$CRYSTALX_BIN:/}\"; unset PROMPT_COMMAND".into(),
                );
            }
        }
        e
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
