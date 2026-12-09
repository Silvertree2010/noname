//! Runs one slash command in interactive Claude Code on noname's terminal and returns
//! as soon as the command is done, instead of leaving the user inside Claude Code.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long the finished state must hold before the command counts as done.
const CALM: Duration = Duration::from_millis(500);

/// Time from the first empty prompt box until a finished state counts, so an old echo of the
/// same command in a resumed session's history does not end the run before the command ran.
const WARM: Duration = Duration::from_millis(1500);

fn bottom(sc: &str) -> Vec<&str> {
    let v: Vec<&str> = sc
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    v[v.len().saturating_sub(16)..].to_vec()
}

/// Whether a menu, dialog or panel is open at the bottom of the screen.
fn menu(sc: &str) -> bool {
    bottom(sc).iter().any(|l| {
        l.contains("Esc to cancel")
            || l.contains("Esc to close")
            || l.contains("Esc to go back")
            || l.contains("Enter to confirm")
            || l.contains("Enter to continue")
            || l.contains("to navigate")
            || l.contains("to select")
    })
}

/// Whether the open menu belongs to the command, not to the folder trust question at start.
fn panel(sc: &str) -> bool {
    menu(sc) && !sc.contains("trust this folder") && !sc.contains("trust the files")
}

/// Claude Code's prompt box near the bottom: a `❯` line between two rules. `Some(true)` when it is empty.
fn bx(sc: &str) -> Option<bool> {
    let b = bottom(sc);
    let rule = |l: Option<&&str>| l.is_some_and(|l| l.starts_with('─'));
    (1..b.len().saturating_sub(1)).rev().find_map(|i| {
        let l = b[i];
        let r = l.strip_prefix('❯').or_else(|| l.strip_prefix('>'))?;
        (rule(b.get(i - 1)) && rule(b.get(i + 1))).then(|| r.trim().is_empty())
    })
}

/// Whether the prompt box left the screen. A panel taller than the window can push its key hints
/// off screen, so this counts as a panel once the box was shown; text typed into the box does not.
fn gone(sc: &str) -> bool {
    bx(sc).is_none() && !sc.contains("trust this folder")
}

/// Whether the screen shows Claude Code's empty prompt box with no menu or panel open.
fn idle(sc: &str) -> bool {
    !menu(sc) && bx(sc) == Some(true)
}

/// Index of the line where Claude Code echoes `/cmd` into its history, if it is there.
fn echo(ls: &[&str], cmd: &str) -> Option<usize> {
    let name = cmd.split(' ').next().unwrap_or(cmd);
    ls.iter().rposition(|l| {
        let t = l.trim_start();
        t.strip_prefix('❯')
            .or_else(|| t.strip_prefix('>'))
            .map(str::trim_start)
            .and_then(|r| r.strip_prefix('/'))
            .is_some_and(|r| r == name || r.starts_with(&format!("{name} ")))
    })
}

/// Claude Code's notice for a command it does not know, which it shows without an echo.
fn unknown<'a>(sc: &'a str, cmd: &str) -> Option<&'a str> {
    let name = cmd.split(' ').next().unwrap_or(cmd);
    let n = format!("Unknown command: /{name}");
    sc.lines()
        .map(|l| l.trim().trim_start_matches('∷').trim())
        .find(|l| {
            l.starts_with(&n)
                && l[n.len()..]
                    .chars()
                    .next()
                    .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '-')
        })
}

/// The text Claude Code printed under the echoed command, without the `⎿` markers.
fn output(sc: &str, cmd: &str) -> String {
    let ls: Vec<&str> = sc.lines().collect();
    let Some(i) = echo(&ls, cmd) else {
        return unknown(sc, cmd).unwrap_or_default().to_string();
    };
    let mut o = vec![];
    for l in &ls[i + 1..] {
        let t = l.trim();
        if t.starts_with('─') || t.starts_with('❯') {
            break;
        }
        let t = t.trim_start_matches('⎿').trim();
        // the effort hint Claude Code draws at the right edge above the prompt box
        if !t.is_empty() && !t.starts_with(['◐', '◑', '◒', '◓', '○', '●']) {
            o.push(t.to_string());
        }
    }
    o.join("\n")
}

/// Whether the command has run and Claude Code is back at its empty prompt: either its panel
/// was open (`seen`) and is closed now, or it printed its result under its echo, or it does not
/// know the command.
fn done(sc: &str, cmd: &str, seen: bool) -> bool {
    idle(sc)
        && (seen
            || echo(&sc.lines().collect::<Vec<_>>(), cmd).is_some()
            || unknown(sc, cmd).is_some())
}

/// Waits up to `d` for `ch` to end.
fn wait(ch: &mut std::process::Child, d: Duration) {
    let t = Instant::now();
    while matches!(ch.try_wait(), Ok(None)) && t.elapsed() < d {
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn winsize() -> libc::winsize {
    let (c, r) = ratatui::crossterm::terminal::size().unwrap_or((80, 24));
    libc::winsize {
        ws_row: r.max(1),
        ws_col: c.max(1),
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

/// Runs `c` (an interactive `claude … /cmd`) in a pty mirrored to this terminal. Keys go to it,
/// its screen comes back, and it is stopped once `/cmd` finished. Returns what the command printed.
pub(crate) fn relay(c: &mut Command, cmd: &str) -> io::Result<String> {
    let mut w = winsize();
    let (mut m, mut s) = (0, 0);
    // SAFETY: openpty writes two descriptors into `m` and `s`; the termios pointer may be null
    // and the winsize pointer points at a live local.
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
    // SAFETY: openpty succeeded, so both are open descriptors that nothing else owns.
    let (m, s) = unsafe { (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };
    for fd in [m.as_raw_fd(), s.as_raw_fd()] {
        // SAFETY: fcntl on a descriptor owned above; it only sets close-on-exec.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    let mut rd = File::from(m.try_clone()?);
    let mut wr = File::from(m.try_clone()?);
    c.stdin(Stdio::from(s.try_clone()?))
        .stdout(Stdio::from(s.try_clone()?))
        .stderr(Stdio::from(s.try_clone()?));
    // SAFETY: runs in the forked child before exec and only calls async-signal-safe functions.
    unsafe {
        c.pre_exec(|| {
            libc::setsid();
            libc::ioctl(0, libc::TIOCSCTTY as _, 0);
            Ok(())
        });
    }
    ratatui::crossterm::terminal::enable_raw_mode()?;
    let mut ch = match c.spawn() {
        Ok(ch) => ch,
        Err(e) => {
            ratatui::crossterm::terminal::disable_raw_mode()?;
            return Err(e);
        }
    };
    drop(s);
    let pid = ch.id() as i32;
    crate::live::track_pid(pid);
    let ps = Arc::new(Mutex::new(vt100::Parser::new(w.ws_row, w.ws_col, 0)));
    let stop = Arc::new(AtomicBool::new(false));
    let (p2, s2) = (ps.clone(), stop.clone());
    let th = std::thread::spawn(move || {
        let mut b = [0u8; 16384];
        let mut o = io::stdout();
        while let Ok(n) = rd.read(&mut b) {
            if n == 0 || s2.load(Ordering::SeqCst) {
                break;
            }
            if o.write_all(&b[..n]).and_then(|()| o.flush()).is_err() {
                break;
            }
            if let Ok(mut p) = p2.lock() {
                p.process(&b[..n]);
            }
        }
    });
    let mut last = String::new();
    let mut seen = false;
    let mut w0: Option<Instant> = None;
    let mut g0: Option<Instant> = None;
    let mut ok: Option<Instant> = None;
    let mut buf = [0u8; 4096];
    let r = loop {
        if !matches!(ch.try_wait(), Ok(None)) {
            break None;
        }
        let nw = winsize();
        if (nw.ws_row, nw.ws_col) != (w.ws_row, w.ws_col) {
            w = nw;
            // SAFETY: ioctl on the master descriptor owned above with a pointer to a live winsize.
            unsafe { libc::ioctl(m.as_raw_fd(), libc::TIOCSWINSZ, &w) };
            if let Ok(mut p) = ps.lock() {
                p.set_size(w.ws_row, w.ws_col);
            }
        }
        match stdin(&mut buf, 30) {
            Ok(0) => {}
            Ok(n) => {
                if wr.write_all(&buf[..n]).is_err() {
                    break None;
                }
            }
            Err(_) => break None,
        }
        let sc = ps.lock().map(|p| p.screen().contents()).unwrap_or_default();
        if sc != last {
            seen |= panel(&sc);
            if w0.is_none() && idle(&sc) {
                w0 = Some(Instant::now());
            }
            last = sc;
        }
        // Claude Code redraws without the box for a moment while it starts; a panel stays
        if w0.is_some() && gone(&last) {
            seen |= g0.get_or_insert_with(Instant::now).elapsed() >= CALM;
        } else {
            g0 = None;
        }
        if w0.is_some_and(|t| t.elapsed() >= WARM) && done(&last, cmd, seen) {
            if ok.get_or_insert_with(Instant::now).elapsed() >= CALM {
                break Some(output(&last, cmd));
            }
        } else {
            ok = None;
        }
    };
    // a clean /exit lets Claude Code restore the terminal and not count the run as a crash
    if r.is_some() && wr.write_all(b"/exit\r").is_ok() {
        wait(&mut ch, Duration::from_secs(3));
    }
    if matches!(ch.try_wait(), Ok(None)) {
        crate::sys::term(pid);
        wait(&mut ch, Duration::from_secs(1));
    }
    crate::live::reap_pub(&mut ch);
    // let the reader pass on what Claude Code wrote while it shut down (its terminal resets)
    let t = Instant::now();
    while !th.is_finished() && t.elapsed() < Duration::from_millis(500) {
        std::thread::sleep(Duration::from_millis(10));
    }
    stop.store(true, Ordering::SeqCst);
    drop(wr);
    drop(m);
    if th.is_finished() {
        th.join()
            .map_err(|_| io::Error::other("the pty reader panicked"))?;
    }
    let mut o = io::stdout();
    write!(o, "\x1b[?1004l\x1b[?2004l\x1b[<u\r\n")?;
    o.flush()?;
    // answers of the terminal to Claude Code's queries may still arrive; they are not keys for noname
    std::thread::sleep(Duration::from_millis(80));
    while matches!(stdin(&mut buf, 0), Ok(n) if n > 0) {}
    ratatui::crossterm::terminal::disable_raw_mode()?;
    Ok(r.unwrap_or_else(|| output(&last, cmd)))
}

/// Reads what is waiting on stdin within `ms` milliseconds; `Ok(0)` when nothing came.
/// An error means stdin is closed or broken.
fn stdin(buf: &mut [u8], ms: i32) -> io::Result<usize> {
    let mut pf = libc::pollfd {
        fd: 0,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: poll on one pollfd that lives on the stack for the whole call.
    let p = unsafe { libc::poll(&mut pf, 1, ms) };
    if p <= 0 {
        return Ok(0);
    }
    if pf.revents & libc::POLLIN == 0 {
        return Err(io::Error::from(io::ErrorKind::BrokenPipe));
    }
    // SAFETY: reads at most `buf.len()` bytes into `buf` from stdin, which stays open.
    let n = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
    match n {
        0 => Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
        n if n > 0 => Ok(n as usize),
        _ => {
            let e = io::Error::last_os_error();
            match e.kind() {
                io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock => Ok(0),
                _ => Err(e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DONE: &str = "\
 ▐▛███▜▌   Claude Code v2.1.337
❯ /color
  ⎿  Session color set to: cyan
────────────────────────────────
❯
────────────────────────────────
  ⏵⏵ bypass permissions on (shift+tab to cycle)";

    #[test]
    fn done_needs_echo_and_empty_prompt() {
        assert!(done(DONE, "color", false));
        assert!(!done(DONE, "login", false));
        let open =
            "  Version 2.1.337\n  ↑/↓ to navigate · Enter to view · Esc to close\n  shift+tab";
        assert!(panel(open));
        assert!(!done(open, "release-notes", true));
        let start = "────\n❯\n────\n  ⏵⏵ bypass permissions on (shift+tab to cycle)";
        let plain = "────\n❯\u{a0}\n────\n  ? for shortcuts";
        assert!(idle(plain));
        assert!(!done(start, "release-notes", false));
        assert!(done(start, "release-notes", true));
        let typed = "────\n❯ hello\n────\n  ⏵⏵ bypass permissions on (shift+tab to cycle)";
        assert!(!idle(typed) && !gone(typed) && !panel(typed));
        assert!(gone("  Current week\n  ███ 6% used"));
        let trust = "Yes, I trust this folder\nEnter to confirm · Esc to cancel";
        assert!(!panel(trust));
    }

    #[test]
    fn output_is_the_text_under_the_command() {
        assert_eq!(output(DONE, "color"), "Session color set to: cyan");
        let eff = DONE.replace(
            "────────────────────────────────\n❯\n",
            "  ◐ medium · /effort\n────────────────────────────────\n❯\n",
        );
        assert_eq!(output(&eff, "color"), "Session color set to: cyan");
        assert_eq!(output(DONE, "color red"), "Session color set to: cyan");
        assert_eq!(output(DONE, "login"), "");
        let unk = "∷ Unknown command: /vim\n────\n❯\n────\n  ⏸ manual mode on";
        assert!(done(unk, "vim", false));
        assert!(!done(unk, "vi", false));
        assert_eq!(output(unk, "vim"), "Unknown command: /vim");
    }
}
