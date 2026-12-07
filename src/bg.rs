//! Background shells: runs a long command in a pseudo-terminal (Unix) or job object (Windows)
//! and exposes its screen to the UI through a `vt100` parser.

#[cfg(unix)]
use std::fs::File;
use std::io;
#[cfg(unix)]
use std::io::Read;
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::process::Child;
#[cfg(unix)]
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use ratatui::buffer::Buffer;
use ratatui::style::{Color, Style};

use crate::pal::{BASE, CY, FA, LI, RD};
use crate::{grad, hsh, live, pulse};

const NAMES: &[(&str, &str)] = &[
    ("cava", "cava"),
    ("lavat", "lavat"),
    ("pipes", "pipes.sh"),
    ("pipes.sh", "pipes.sh"),
    ("asciiquarium", "asciiquarium"),
    ("aquarium", "asciiquarium"),
    ("cbonsai", "cbonsai"),
    ("bonsai", "cbonsai"),
    ("cmatrix", "matrix"),
    ("matrix", "matrix"),
    ("unimatrix", "unimatrix"),
    ("neo-matrix", "neo-matrix"),
    ("neo", "neo-matrix"),
    ("tty-clock", "tty-clock"),
    ("clock", "tty-clock"),
    ("weathr", "weathr"),
    ("weather", "weathr"),
    ("rain", "rain"),
    ("terminal-rain", "rain"),
    ("thunder", "rain"),
    ("globe", "globe"),
    ("snow", "snow"),
    ("snowfall", "snow"),
    ("stars", "stars"),
    ("starfield", "stars"),
    ("eye", "eye"),
    ("auge", "eye"),
];

static MS: AtomicU32 = AtomicU32::new(u32::MAX);

/// Records the last mouse position (column, row) so the `eye` background can look at it.
pub fn mouse(x: u16, y: u16) {
    MS.store((x as u32) << 16 | y as u32, Ordering::Relaxed);
}

/// Backgrounds that noname draws itself, so they need no external program and also work on Windows.
pub const NATIVE: [&str; 5] = ["stars", "matrix", "rain", "snow", "eye"];
/// Backgrounds offered in the picker: the built-in ones plus the external programs that can run in a pty.
pub const PICK: [&str; 15] = [
    "stars",
    "matrix",
    "rain",
    "snow",
    "eye",
    "cava",
    "lavat",
    "pipes.sh",
    "asciiquarium",
    "cbonsai",
    "unimatrix",
    "neo-matrix",
    "tty-clock",
    "weathr",
    "globe",
];

/// The names that can be chosen right now: `off` plus every `PICK` entry that is built in or installed.
pub fn avail() -> Vec<&'static str> {
    let mut v = vec!["off"];
    v.extend(PICK.iter().copied().filter(|k| exists(k)));
    v
}

/// The `PICK` entries that are not installed on this machine.
pub fn missing() -> Vec<&'static str> {
    PICK.iter().copied().filter(|k| !exists(k)).collect()
}

fn pkg(k: &str) -> (&'static str, &'static str, &'static str) {
    match k {
        "cava" => ("cava", "cava", "cava"),
        "lavat" => ("lavat", "", "lavat"),
        "pipes.sh" => ("pipes.sh", "pipes-sh", "pipes-sh"),
        "asciiquarium" => ("asciiquarium", "asciiquarium", "asciiquarium"),
        "cbonsai" => ("cbonsai", "cbonsai", "cbonsai"),
        "unimatrix" => ("unimatrix", "", ""),
        "neo-matrix" => ("neo-matrix", "", "neo"),
        "tty-clock" => ("tty-clock", "tty-clock", "tty-clock"),
        "weathr" => ("weathr-bin", "", ""),
        "globe" => ("", "", ""),
        _ => ("", "", ""),
    }
}

fn has(b: &str) -> bool {
    which(b).is_some()
}

/// Install hint for background `k`: the package-manager command for this system, or a `cargo install` line.
/// On Windows it only says that the built-in backgrounds work.
pub fn hint(k: &str) -> String {
    if cfg!(windows) {
        return "only the built-in backgrounds work on windows: stars matrix rain snow eye".into();
    }
    let (ar, de, br) = pkg(k);
    if k == "globe" {
        return "cargo install globe-cli".into();
    }
    if k == "weathr" && !has("pacman") {
        return "cargo install weathr".into();
    }
    if has("pacman") && !ar.is_empty() {
        let aur = matches!(
            ar,
            "lavat" | "pipes.sh" | "unimatrix" | "neo-matrix" | "weathr-bin" | "cbonsai"
        );
        let h = if aur {
            if has("paru") {
                "paru"
            } else if has("yay") {
                "yay"
            } else {
                "an AUR helper:"
            }
        } else {
            "sudo pacman"
        };
        return format!("{h} -S {ar}");
    }
    if has("apt") && !de.is_empty() {
        return format!("sudo apt install {de}");
    }
    if has("dnf") && !de.is_empty() {
        return format!("sudo dnf install {de}");
    }
    if has("brew") && !br.is_empty() {
        return format!("brew install {br}");
    }
    format!("install {k} with your package manager")
}

/// Finds the executable `b` on the path and in the usual user install folders (see `crate::sys::which`).
pub fn which(b: &str) -> Option<std::path::PathBuf> {
    crate::sys::which(b)
}

/// Space-separated names of all backgrounds, shown as the description of the `/background` command.
pub const LIST: &str = "stars matrix rain snow eye cava lavat pipes asciiquarium cbonsai unimatrix neo-matrix tty-clock weathr globe";

/// Maps a typed name or alias (any case, for example `cmatrix` or `clock`) to its canonical background name, or `None` if it is unknown.
pub fn canon(s: &str) -> Option<&'static str> {
    let s = s.trim().to_lowercase();
    NAMES.iter().find(|(a, _)| *a == s).map(|(_, b)| *b)
}

/// Whether background `k` can be used: it is built in, or (on Unix) its program is installed.
pub fn exists(k: &str) -> bool {
    NATIVE.contains(&k) || (cfg!(unix) && which(k).is_some())
}

#[cfg(unix)]
fn argv(k: &'static str) -> Vec<&'static str> {
    match k {
        "cbonsai" => vec!["cbonsai", "-S"],
        "tty-clock" => vec!["tty-clock", "-c", "-s"],
        "weathr" => vec![
            "weathr",
            "--auto-location",
            "--hide-location",
            "--hide-hud",
            "--silent",
        ],
        "globe" => vec!["globe", "-s", "-c", "1"],
        "neo-matrix" => vec!["neo-matrix", "-D", "--charset=ascii"],
        k => vec![k],
    }
}

struct Pr {
    ch: Child,
    #[cfg(unix)]
    m: OwnedFd,
    ps: Arc<Mutex<vt100::Parser>>,
    sz: (u16, u16),
}

#[derive(Clone)]
struct Dr {
    x: u16,
    y: f32,
    v: f32,
    n: u16,
    s: u64,
}

/// A background animation behind the chat: either a built-in one or an external program running in a pty.
pub struct Bg {
    /// Canonical name of the background (one of the `PICK` names).
    pub name: &'static str,
    pr: Option<Pr>,
    ds: Vec<Dr>,
    sz: (u16, u16),
    lt: u64,
    fl: Option<(u64, Vec<(u16, u16)>)>,
    sn: std::collections::HashMap<(u16, u16), u8>,
    gz: (f32, f32),
}

#[cfg(unix)]
fn ws(r: u16, c: u16) -> libc::winsize {
    libc::winsize {
        ws_row: r,
        ws_col: c,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

impl Bg {
    /// Starts background `name` for a screen of `rows` by `cols`. Built-in ones start at once; any other spawns its program in a pty.
    ///
    /// # Errors
    ///
    /// Returns an error for external backgrounds on Windows (no pty there), or when the pty or the program cannot be started.
    pub fn new(name: &'static str, rows: u16, cols: u16) -> io::Result<Bg> {
        if NATIVE.contains(&name) {
            return Ok(Bg {
                name,
                pr: None,
                ds: vec![],
                sz: (0, 0),
                lt: 0,
                fl: None,
                sn: Default::default(),
                gz: (0.0, 0.0),
            });
        }
        #[cfg(windows)]
        {
            let _ = (rows, cols);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "external backgrounds need a unix pty",
            ))
        }
        #[cfg(unix)]
        Self::ext(name, rows, cols)
    }

    #[cfg(unix)]
    fn ext(name: &'static str, rows: u16, cols: u16) -> io::Result<Bg> {
        let (mut m, mut s) = (0, 0);
        let w = ws(rows, cols);
        // SAFETY: `m` and `s` are valid for writes, the name and termios arguments may be null, and
        // `w` is a winsize that lives for the call (the cast to *mut is only the C signature).
        if unsafe {
            libc::openpty(
                &mut m,
                &mut s,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &w as *const _ as *mut _,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        // openpty does not set close-on-exec, so without this every later child (claude, its
        // tool shells, openers) would inherit both ends of this pty and keep them open
        // SAFETY: fcntl on two descriptors openpty just returned; it only sets a flag.
        unsafe {
            libc::fcntl(m, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(s, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        // SAFETY: openpty succeeded, so `m` and `s` are open descriptors that nothing else owns;
        // each OwnedFd takes over exactly one of them and closes it once.
        let m = unsafe { OwnedFd::from_raw_fd(m) };
        // SAFETY: as above.
        let s = unsafe { OwnedFd::from_raw_fd(s) };
        let av = argv(name);
        let mut c = Command::new(
            which(av[0])
                .map(|p| p.into_os_string())
                .unwrap_or_else(|| av[0].into()),
        );
        c.args(&av[1..])
            .env("TERM", "xterm-256color")
            .env("COLUMNS", cols.to_string())
            .env("LINES", rows.to_string())
            .stdin(Stdio::from(s.try_clone()?))
            .stdout(Stdio::from(s.try_clone()?))
            .stderr(Stdio::from(s.try_clone()?));
        // SAFETY: the closure runs in the forked child before exec, so it may only call
        // async-signal-safe functions: setsid, ioctl and prctl are all plain syscalls.
        unsafe {
            c.pre_exec(|| {
                libc::setsid();
                libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                #[cfg(target_os = "linux")]
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                Ok(())
            });
        }
        let ch = c.spawn()?;
        drop(s);
        live::track_pid(ch.id() as i32);
        let ps = Arc::new(Mutex::new(vt100::Parser::new(rows, cols, 0)));
        let p2 = ps.clone();
        let mut f = File::from(m.try_clone()?);
        std::thread::spawn(move || {
            let mut b = [0u8; 16384];
            while let Ok(n) = f.read(&mut b) {
                if n == 0 {
                    break;
                }
                if let Ok(mut p) = p2.lock() {
                    p.process(&b[..n]);
                }
            }
        });
        Ok(Bg {
            name,
            pr: Some(Pr {
                ch,
                m,
                ps,
                sz: (rows, cols),
            }),
            ds: vec![],
            sz: (0, 0),
            lt: 0,
            fl: None,
            sn: Default::default(),
            gz: (0.0, 0.0),
        })
    }

    fn resize(&mut self, r: u16, c: u16) {
        let Some(p) = &mut self.pr else { return };
        if p.sz == (r, c) {
            return;
        }
        p.sz = (r, c);
        #[cfg(unix)]
        // SAFETY: the master descriptor is open while `p` is borrowed, and `w` is a winsize that
        // lives for the call; a failed ioctl only leaves the old size in place.
        unsafe {
            let w = ws(r, c);
            libc::ioctl(p.m.as_raw_fd(), libc::TIOCSWINSZ as _, &w);
        }
        if let Ok(mut x) = p.ps.lock() {
            x.set_size(r, c);
        }
    }

    /// Draws the background into `b` on the cells the interface left empty; `t` is the tick counter that drives the animation.
    /// The pty is resized first when the area changed.
    pub fn paint(&mut self, b: &mut Buffer, t: u64) {
        let a = b.area;
        // the effects take `% width` / `% height` and clamp to `width - 1`
        if a.width == 0 || a.height == 0 {
            return;
        }
        self.resize(a.height, a.width);
        let occ: Vec<bool> = (0..a.height)
            .flat_map(|y| (0..a.width).map(move |x| (x, y)))
            .map(|(x, y)| b[(x, y)].symbol() != " " || b[(x, y)].bg != Color::Reset)
            .collect();
        let at = |x: i32, y: u16| {
            x >= 0 && (x as u16) < a.width && occ[y as usize * a.width as usize + x as usize]
        };
        let free = |_: &Buffer, x: u16, y: u16| -> bool {
            !at(x as i32, y) && !at(x as i32 - 1, y) && !at(x as i32 + 1, y)
        };
        if self.name == "snow" {
            self.snow(b, t, &occ);
            return;
        }
        if self.name == "eye" {
            self.eye(b, t, &occ);
            return;
        }
        if self.name == "matrix" || self.name == "rain" {
            let dt = if self.lt == 0 {
                1.0
            } else {
                (t.saturating_sub(self.lt)).min(10) as f32
            };
            self.lt = t;
            if self.sz != (a.width, a.height) {
                self.sz = (a.width, a.height);
                self.ds.clear();
                self.fl = None;
            }
            let (w, h) = (a.width, a.height);
            let base = BASE();
            let put = |b: &mut Buffer, x: i32, y: i32, ch: &str, c: Color| {
                if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
                    return;
                }
                if !free(b, x as u16, y as u16) {
                    return;
                }
                b[(x as u16, y as u16)]
                    .set_symbol(ch)
                    .set_style(Style::new().fg(c));
            };
            if self.name == "matrix" {
                let want = (w as usize * 2 / 5).max(4);
                while self.ds.len() < want {
                    let k = hsh(t, self.ds.len() as u64 * 977 + 13);
                    self.ds.push(Dr {
                        x: (k % w as u64) as u16,
                        y: -(((k >> 8) % h as u64) as f32),
                        v: 0.25 + ((k >> 16) % 100) as f32 / 160.0,
                        n: 6 + ((k >> 24) % 18) as u16,
                        s: k,
                    });
                }
                const CS: &[u8] =
                    b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ$%#@&*+=<>";
                for d in self.ds.iter_mut() {
                    d.y += d.v * dt;
                    if d.y - d.n as f32 > h as f32 {
                        let k = hsh(d.s, t);
                        *d = Dr {
                            x: (k % w as u64) as u16,
                            y: -(((k >> 8) % 8) as f32),
                            v: 0.25 + ((k >> 16) % 100) as f32 / 160.0,
                            n: 6 + ((k >> 24) % 18) as u16,
                            s: k,
                        };
                    }
                }
                for d in &self.ds {
                    let hy = d.y.floor() as i32;
                    for j in 0..d.n as i32 {
                        let y = hy - j;
                        let f = j as f32 / d.n as f32;
                        let ci = (hsh(
                            d.s ^ y as u64,
                            if j == 0 { t / 4 } else { t / 24 + y as u64 % 7 },
                        ) % CS.len() as u64) as usize;
                        let ch = (CS[ci] as char).to_string();
                        let c = if j == 0 {
                            grad(&[base, crate::pal::WH()], 0.42)
                        } else {
                            grad(
                                &[grad(&[base, LI()], 0.34), grad(&[base, CY()], 0.18), base],
                                (f * 6.0).ceil() / 6.0,
                            )
                        };
                        put(b, d.x as i32, y, &ch, c);
                    }
                }
            } else {
                let want = (w as usize * h as usize / 70).max(8);
                while self.ds.len() < want {
                    let k = hsh(t ^ 0xabc, self.ds.len() as u64 * 131 + 7);
                    self.ds.push(Dr {
                        x: (k % (w as u64 + 20)) as u16,
                        y: -(((k >> 8) % h as u64) as f32),
                        v: 0.7 + ((k >> 16) % 100) as f32 / 120.0,
                        n: 1 + ((k >> 24) % 3) as u16,
                        s: k,
                    });
                }
                for d in self.ds.iter_mut() {
                    d.y += d.v * dt;
                    if d.y > h as f32 + 1.0 {
                        let k = hsh(d.s, t);
                        *d = Dr {
                            x: (k % (w as u64 + 20)) as u16,
                            y: -(((k >> 8) % 6) as f32),
                            v: 0.7 + ((k >> 16) % 100) as f32 / 120.0,
                            n: 1 + ((k >> 24) % 3) as u16,
                            s: k,
                        };
                    }
                }
                for d in &self.ds {
                    let y = d.y.floor() as i32;
                    let x = d.x as i32 - (d.y * 0.35) as i32;
                    let c = grad(&[base, CY()], 0.16 + (d.s % 10) as f32 * 0.012);
                    for j in 0..d.n as i32 {
                        put(
                            b,
                            x + j / 3,
                            y - j,
                            if j == 0 { "/" } else { "'" },
                            grad(&[c, base], j as f32 / (d.n as f32 + 1.0)),
                        );
                    }
                    if y >= h as i32 - 1 {
                        put(b, x - 1, h as i32 - 1, ".", grad(&[base, CY()], 0.12));
                        put(b, x + 1, h as i32 - 1, ",", grad(&[base, CY()], 0.1));
                    }
                }
                if self.fl.is_none() && hsh(t / 30, 99).is_multiple_of(9) && t.is_multiple_of(30) {
                    let mut v = vec![];
                    let mut x = (hsh(t, 5) % w as u64) as i32;
                    for y in 0..(h as i32 * 2 / 3) {
                        x += (hsh(t, y as u64) % 3) as i32 - 1;
                        if x >= 0 && x < w as i32 {
                            v.push((x as u16, y as u16));
                        }
                    }
                    self.fl = Some((t, v));
                }
                if let Some((t0, v)) = &self.fl {
                    let el = t.saturating_sub(*t0);
                    if el > 9 {
                        self.fl = None;
                    } else {
                        let k = if el < 2 || (4..6).contains(&el) {
                            0.55
                        } else {
                            0.2
                        };
                        let c = grad(&[base, crate::pal::WH()], k);
                        for (i, &(x, y)) in v.iter().enumerate() {
                            let p = if i > 0 { v[i - 1].0 } else { x };
                            let ch = if x > p {
                                "\\"
                            } else if x < p {
                                "/"
                            } else {
                                "|"
                            };
                            put(b, x as i32, y as i32, ch, c);
                        }
                    }
                }
            }
            return;
        }
        match &self.pr {
            None => {
                for y in 0..a.height {
                    for x in 0..a.width {
                        let sx = (x as u64 * 2 + t / 90) / 2;
                        let h = hsh(sx * 7919 + y as u64 * 104729, 17);
                        if !h.is_multiple_of(61) || !free(b, x, y) {
                            continue;
                        }
                        let tw = (pulse(t + h % 200, 80.0 + (h % 60) as f32) * 6.0).round() / 6.0;
                        let ch = ["·", ".", "+", "*"][(h / 61 % 4) as usize];
                        let c = grad(
                            &[
                                grad(&[FA(), BASE()], 0.85),
                                if h.is_multiple_of(3) { CY() } else { LI() },
                            ],
                            0.15 + tw * 0.35,
                        );
                        b[(x, y)].set_symbol(ch).set_style(Style::new().fg(c));
                    }
                }
            }
            Some(p) => {
                let ps = p.ps.lock().unwrap_or_else(|e| e.into_inner());
                let sc = ps.screen();
                for y in 0..a.height {
                    for x in 0..a.width {
                        let Some(cl) = sc.cell(y, x) else { continue };
                        let s = cl.contents();
                        let (s, col) = if s.trim().is_empty() {
                            match cl.bgcolor() {
                                vt100::Color::Default => continue,
                                c => {
                                    let (r, g, b) = vc(c);
                                    if r * 0.3 + g * 0.59 + b * 0.11 < 70.0 {
                                        continue;
                                    }
                                    ("█".to_string(), c)
                                }
                            }
                        } else {
                            (safe(&s, x as u64 * 31 + y as u64), cl.fgcolor())
                        };
                        if !free(b, x, y) {
                            continue;
                        }
                        b[(x, y)]
                            .set_symbol(&s)
                            .set_style(Style::new().fg(dim(vc(col), 0.12)));
                    }
                }
            }
        }
    }
}

fn month() -> i32 {
    crate::sys::month()
}

impl Bg {
    fn snow(&mut self, b: &mut Buffer, t: u64, occ: &[bool]) {
        let a = b.area;
        let (w, h) = (a.width, a.height);
        let dt = if self.lt == 0 {
            1.0
        } else {
            (t.saturating_sub(self.lt)).min(10) as f32
        };
        self.lt = t;
        if self.sz != (w, h) {
            self.sz = (w, h);
            self.ds.clear();
            self.sn.clear();
        }
        let base = BASE();
        let oc = |x: i32, y: i32| {
            x >= 0
                && y >= 0
                && x < w as i32
                && y < h as i32
                && occ[y as usize * w as usize + x as usize]
        };
        let sn = &mut self.sn;
        let mut fall: Vec<(u16, u16)> = vec![];
        sn.retain(|&(x, y), _| {
            let ok = !oc(x as i32, y as i32) && (y + 1 >= h || oc(x as i32, y as i32 + 1));
            if !ok {
                fall.push((x, y));
            }
            ok
        });
        for (x, y) in fall {
            let k = hsh(t, x as u64 * 31 + y as u64);
            self.ds.push(Dr {
                x,
                y: y as f32,
                v: 0.18 + (k % 40) as f32 / 200.0,
                n: 0,
                s: k,
            });
        }
        let want = (w as usize * h as usize / 110).max(10);
        while self.ds.len() < want {
            let k = hsh(t ^ 0x5eed, self.ds.len() as u64 * 7919 + 3);
            self.ds.push(Dr {
                x: (k % w as u64) as u16,
                y: -(((k >> 8) % h as u64) as f32),
                v: 0.08 + ((k >> 16) % 100) as f32 / 900.0,
                n: 0,
                s: k,
            });
        }
        let mut keep = vec![];
        for mut d in std::mem::take(&mut self.ds) {
            let ny = d.y + d.v * dt;
            let drift = ((t as f32 * 0.03 + (d.s % 100) as f32).sin() * 0.6).round() as i32;
            let x = (d.x as i32
                + if hsh(d.s, t / 20).is_multiple_of(9) {
                    drift
                } else {
                    0
                })
            .clamp(0, w as i32 - 1);
            d.x = x as u16;
            let (y0, y1) = (d.y.floor() as i32, ny.floor() as i32);
            let mut landed = false;
            for y in y0.max(0)..=y1 {
                if y >= h as i32 {
                    break;
                }
                if oc(x, y) {
                    break;
                }
                let floor = y + 1 >= h as i32 || oc(x, y + 1);
                if floor {
                    let e = sn.entry((x as u16, y as u16)).or_insert(0);
                    if *e < 4 {
                        *e += 1;
                    }
                    landed = true;
                    break;
                }
            }
            if landed {
                continue;
            }
            d.y = ny;
            if d.y < h as f32 + 1.0 {
                keep.push(d);
            }
        }
        self.ds = keep;
        let fc = grad(&[base, crate::pal::WH()], 0.34);
        for d in &self.ds {
            let (x, y) = (d.x as i32, d.y.floor() as i32);
            if y < 0 || y >= h as i32 || oc(x, y) || oc(x - 1, y) || oc(x + 1, y) {
                continue;
            }
            b[(x as u16, y as u16)]
                .set_symbol(if d.s % 3 == 0 { "*" } else { "." })
                .set_style(Style::new().fg(fc));
        }
        let sc = grad(&[base, crate::pal::WH()], 0.62);
        for (&(x, y), &l) in self.sn.iter() {
            if oc(x as i32, y as i32) {
                continue;
            }
            b[(x, y)]
                .set_symbol(["▁", "▂", "▃", "▄"][(l.max(1) - 1) as usize])
                .set_style(Style::new().fg(sc));
        }
        if matches!(month(), 10 | 11) && h > 2 {
            let y = 1u16;
            let cs = [
                crate::pal::RD(),
                crate::pal::GR(),
                CY(),
                crate::pal::PK(),
                LI(),
                crate::pal::WH(),
            ];
            for x in 0..w {
                if oc(x as i32, y as i32) {
                    continue;
                }
                let k = x as u64 / 5;
                if x % 5 == 2 {
                    let c = cs[(k % cs.len() as u64) as usize];
                    let tw = pulse(t + hsh(k, 3) % 90, 45.0 + (hsh(k, 9) % 30) as f32);
                    b[(x, y)]
                        .set_symbol("●")
                        .set_style(Style::new().fg(grad(&[base, c], 0.35 + tw * 0.55)));
                } else {
                    b[(x, y)]
                        .set_symbol("‿")
                        .set_style(Style::new().fg(grad(&[base, crate::pal::FA()], 0.45)));
                }
            }
        }
    }
}

impl Bg {
    fn eye(&mut self, b: &mut Buffer, t: u64, occ: &[bool]) {
        let a = b.area;
        let (w, h) = (a.width, a.height);
        let base = BASE();
        let rd = RD();
        let wh = crate::pal::WH();
        let li = crate::pal::LI();
        let s = (w as f32 * 0.4).min(h as f32 * 1.25).max(4.0);
        let (cx, cy) = (w as f32 / 2.0, h as f32 * 0.48);
        let ms = MS.load(Ordering::Relaxed);
        let (ty, tp) = if ms == u32::MAX {
            let k = hsh(t / 70, 41);
            (
                ((k % 100) as f32 / 100.0 - 0.5) * 0.5,
                (((k >> 8) % 100) as f32 / 100.0 - 0.5) * 0.3,
            )
        } else {
            let dx = ((ms >> 16) as f32 + 0.5 - cx) / s;
            let dy = ((ms & 0xffff) as f32 + 0.5 - cy) * 2.0 / s;
            (
                dx.atan2(1.3).clamp(-0.62, 0.62),
                dy.atan2(1.3).clamp(-0.42, 0.42),
            )
        };
        let mv = (ty - self.gz.0).abs() + (tp - self.gz.1).abs();
        self.gz.0 += (ty - self.gz.0) * 0.28;
        self.gz.1 += (tp - self.gz.1) * 0.28;
        let (sy, cyw) = self.gz.0.sin_cos();
        let (sp, cp) = self.gz.1.sin_cos();
        let ph = t % 170;
        let bo = hsh(t / 170, 7) % 120;
        let op = if ph >= bo && ph < bo + 9 {
            ((ph - bo) as f32 / 4.0 - 1.0).abs().min(1.0).powf(1.5)
        } else {
            1.0
        };
        const RB: f32 = 0.78;
        const CI: f32 = 0.84;
        let si = (1.0 - CI * CI).sqrt();
        let pr = (0.4 + 0.04 * (t as f32 * 0.035).sin() - mv * 0.5).clamp(0.26, 0.46);
        let (icu, icv) = (RB * cp * sy, RB * sp);
        let (hu, hv) = (icu * 0.35 - 0.13, icv * 0.35 - 0.13);
        let mid = |u: f32| 0.06 * (1.0 - u * u).max(0.0);
        let top = |u: f32| {
            let q = (1.0 - u * u).max(0.0);
            mid(u) + (-0.52 * q.powf(0.85) - mid(u)) * op
        };
        let bot = |u: f32| {
            let q = (1.0 - u * u).max(0.0);
            mid(u) + (0.4 * q.powf(1.15) - mid(u)) * op
        };
        let dv = |f: &dyn Fn(f32) -> f32, u: f32| (f(u + 0.01) - f(u - 0.01)) / 0.02;
        let ln = |du: f32, dv: f32| -> &'static str {
            let k = ((dv.atan2(du) / std::f32::consts::FRAC_PI_4).round() as i32).rem_euclid(4);
            ["-", "\\", "|", "/"][k as usize]
        };
        let free = |x: i32, y: i32| {
            if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
                return false;
            }
            let r = y as usize * w as usize;
            let f = |xx: i32| xx < 0 || xx >= w as i32 || !occ[r + xx as usize];
            f(x) && f(x - 1) && f(x + 1)
        };
        let (cu, cv) = (1.0 / s, 2.0 / s);
        let hit = |f: &dyn Fn(f32) -> f32, u: f32, v: f32| {
            let (l, r) = (f(u - cu / 2.0), f(u + cu / 2.0));
            v + cv / 2.0 > l.min(r) && v - cv / 2.0 <= l.max(r)
        };
        const SC: [&str; 4] = [" ", " ", ".", "·"];
        const IR: [&str; 9] = [".", ":", "-", "=", "+", "*", "x", "%", "#"];
        for y in 0..h {
            for x in 0..w {
                if !free(x as i32, y as i32) {
                    continue;
                }
                let u = (x as f32 + 0.5 - cx) / s;
                let v = (y as f32 + 0.5 - cy) * 2.0 / s;
                let put = |b: &mut Buffer, g: &str, c: Color| {
                    b[(x, y)].set_symbol(g).set_style(Style::new().fg(c));
                };
                let q = 1.0 - u * u;
                let ins = u.abs() <= 1.0 && v > top(u) && v < bot(u);
                if u.abs() <= 1.0 && hit(&top, u, v) {
                    put(b, ln(1.0, dv(&top, u)), grad(&[base, wh], 0.3 + 0.15 * q));
                    continue;
                }
                if u.abs() <= 1.0 && hit(&bot, u, v) {
                    put(b, ln(1.0, dv(&bot, u)), grad(&[base, wh], 0.14 + 0.08 * q));
                    continue;
                }
                if !ins {
                    let e = (u * u / 1.9 + v * v / 1.3).sqrt();
                    if e > 1.0 {
                        continue;
                    }
                    let hk = hsh(x as u64 * 7919 + y as u64 * 104729, 23);
                    if (hk % 100) as f32 >= (1.0 - e) * 54.0 {
                        continue;
                    }
                    let c = grad(&[base, grad(&[wh, rd], 0.5)], 0.05 + (1.0 - e) * 0.08);
                    put(b, if hk.is_multiple_of(3) { "▲" } else { "·" }, c);
                    continue;
                }
                let tv = top(u);
                let r2 = u * u + v * v;
                if r2 >= RB * RB {
                    continue;
                }
                let (nx, ny, nz) = (u / RB, v / RB, (RB * RB - r2).sqrt() / RB);
                let x1 = nx * cyw - nz * sy;
                let z1 = nx * sy + nz * cyw;
                let y2 = ny * cp - z1 * sp;
                let z2 = ny * sp + z1 * cp;
                let sd = ((v - tv) / 0.22).clamp(0.0, 1.0);
                let sh = (0.3 + 0.7 * sd) * (0.4 + 0.6 * nz);
                let (gu, gv) = (u - hu, (v - hv) * 0.8);
                let hl = gu * gu + gv * gv;
                if z2 > CI && hl < 0.004 {
                    let c = hl < 0.0013;
                    put(
                        b,
                        if c { "@" } else { "o" },
                        grad(&[base, wh], if c { 0.75 } else { 0.45 }),
                    );
                    continue;
                }
                if z2 > CI {
                    let r = (x1 * x1 + y2 * y2).sqrt() / si;
                    if r < pr || r > 1.0 {
                        continue;
                    }
                    let an = y2.atan2(x1);
                    let st = 0.5
                        + 0.35 * (an * 13.0 + (an * 5.0).sin() * 1.5).sin()
                        + 0.15 * (an * 31.0 + r * 6.0).sin();
                    let rn = (r - pr) / (1.0 - pr);
                    let col = (-(rn - 0.18).powi(2) * 70.0).exp();
                    let lim = ((rn - 0.78) / 0.22).clamp(0.0, 1.0);
                    let l = ((0.25 + 0.5 * st + 0.4 * col) * (1.0 - 0.5 * lim) * (0.5 + 0.5 * sh))
                        .clamp(0.0, 1.0);
                    let hu2 = grad(&[rd, li], 0.45 * (1.0 - rn));
                    let c = grad(&[base, hu2, grad(&[hu2, wh], 0.5)], 0.12 + l * 0.5);
                    let gi = if lim > 0.5 {
                        IR.len() - 1
                    } else {
                        ((l * (IR.len() as f32 - 1.0)).round() as usize).min(IR.len() - 1)
                    };
                    put(b, IR[gi], c);
                    continue;
                }
                let an = v.atan2(u);
                let vn = (an * 31.0 + (r2.sqrt() * 13.0).sin() * 1.8).sin();
                if vn > 0.975 && u.abs() > 0.5 {
                    put(b, "~", grad(&[base, rd], 0.12 + sh * 0.15));
                    continue;
                }
                let ci = ((sh * (SC.len() as f32 - 1.0)).round() as usize).min(SC.len() - 1);
                put(b, SC[ci], grad(&[base, wh], 0.06 + sh * 0.14));
            }
        }
    }
}

impl Drop for Bg {
    fn drop(&mut self) {
        if let Some(p) = &mut self.pr {
            let id = p.ch.id() as i32;
            live::untrack_pid(id);
            crate::sys::term(id);
            for _ in 0..10 {
                if matches!(p.ch.try_wait(), Ok(Some(_))) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            crate::sys::kill(id);
            let _ = p.ch.wait();
        }
    }
}

const P16: [(u8, u8, u8); 16] = [
    (0x22, 0x19, 0x2f),
    (0xf3, 0x8b, 0xa8),
    (0xa6, 0xe3, 0xa1),
    (0xf9, 0xe2, 0xaf),
    (0xb4, 0x97, 0xff),
    (0xd0, 0xa9, 0xff),
    (0x89, 0xdc, 0xeb),
    (0xd9, 0xd0, 0xee),
    (0x3a, 0x2b, 0x52),
    (0xff, 0x9f, 0xba),
    (0xb8, 0xf0, 0xb3),
    (0xff, 0xe7, 0xb8),
    (0xc5, 0xb3, 0xff),
    (0xe0, 0xbf, 0xff),
    (0xa7, 0xe7, 0xf2),
    (0xf7, 0xf2, 0xff),
];

fn safe(s: &str, k: u64) -> String {
    let c = s.chars().next().unwrap_or(' ');
    if c.is_ascii()
        || ('\u{2500}'..='\u{259f}').contains(&c)
        || ('\u{2800}'..='\u{28ff}').contains(&c)
    {
        return c.to_string();
    }
    let a = b"0123456789abcdefABCDEF$%#@&*+=";
    (a[(hsh(k, c as u64) % a.len() as u64) as usize] as char).to_string()
}

fn vc(c: vt100::Color) -> (f32, f32, f32) {
    let (r, g, b) = match c {
        vt100::Color::Default => (0xe9, 0xde, 0xfa),
        vt100::Color::Rgb(r, g, b) => (r, g, b),
        vt100::Color::Idx(i) if i < 16 => P16[i as usize],
        vt100::Color::Idx(i) if i < 232 => {
            let i = i - 16;
            let f = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            (f(i / 36), f(i / 6 % 6), f(i % 6))
        }
        vt100::Color::Idx(i) => {
            let v = 8 + (i - 232) * 10;
            (v, v, v)
        }
    };
    (r as f32, g as f32, b as f32)
}

fn dim(c: (f32, f32, f32), k: f32) -> Color {
    let base = (26.0, 20.0, 38.0);
    let m = |x: f32, b: f32| (b + (x - b) * k) as u8;
    Color::Rgb(m(c.0, base.0), m(c.1, base.1), m(c.2, base.2))
}

#[cfg(test)]
mod paint_tests {
    use super::*;
    use ratatui::layout::Rect;

    #[test]
    fn an_empty_area_does_not_panic() {
        for name in NATIVE {
            for (w, h) in [(0, 0), (0, 5), (5, 0)] {
                let mut bg = Bg::new(name, h, w).unwrap();
                let mut b = Buffer::empty(Rect::new(0, 0, w, h));
                for t in 0..3 {
                    bg.paint(&mut b, t);
                }
            }
        }
    }
}
