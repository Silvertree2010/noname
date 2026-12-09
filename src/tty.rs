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

/// Time Claude Code gets to start and take the command, so an old echo of the same command
/// in a resumed session's history does not end the run before it began.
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

/// Whether the screen shows Claude Code's empty prompt box with no menu or panel open.
fn idle(sc: &str) -> bool {
    let b = bottom(sc);
    !menu(sc)
        && b.iter().any(|l| *l == "❯" || *l == ">")
        && b.iter().any(|l| l.contains("shift+tab"))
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

/// The text Claude Code printed under the echoed command, without the `⎿` markers.
fn output(sc: &str, cmd: &str) -> String {
    let ls: Vec<&str> = sc.lines().collect();
    let Some(i) = echo(&ls, cmd) else {
        return String::new();
    };
    let mut o = vec![];
    for l in &ls[i + 1..] {
        let t = l.trim();
        if t.starts_with('─') || t.starts_with('❯') {
            break;
        }
        let t = t.trim_start_matches('⎿').trim();
        if !t.is_empty() {
            o.push(t.to_string());
        }
    }
    o.join("\n")
}

/// Whether the command has run and Claude Code is back at its empty prompt: either its panel
/// was open (`seen`) and is closed now, or it printed its result under its echo.
fn done(sc: &str, cmd: &str, seen: bool) -> bool {
    idle(sc) && (seen || echo(&sc.lines().collect::<Vec<_>>(), cmd).is_some())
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
    let mut ch = c.spawn()?;
    drop(s);
    let pid = ch.id() as i32;
    crate::live::track_pid(pid);
    ratatui::crossterm::terminal::enable_raw_mode()?;
    let ps = Arc::new(Mutex::new(vt100::Parser::new(w.ws_row, w.ws_col, 0)));
    let stop = Arc::new(AtomicBool::new(false));
    let mut rd = File::from(m.try_clone()?);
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
    let mut wr = File::from(m.try_clone()?);
    let mut last = String::new();
    let mut seen = false;
    let mut was = false;
    let t0 = Instant::now();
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
        let mut pf = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: poll on one pollfd that lives on the stack for the whole call.
        if unsafe { libc::poll(&mut pf, 1, 30) } > 0 && pf.revents & libc::POLLIN != 0 {
            // SAFETY: reads into a stack buffer of the given length from stdin, which stays open.
            let n = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 && wr.write_all(&buf[..n as usize]).is_err() {
                break None;
            }
        }
        let sc = ps.lock().map(|p| p.screen().contents()).unwrap_or_default();
        if sc != last {
            let i = idle(&sc);
            // a panel taller than the window can push its key hints off screen, so the prompt box
            // going away after it was shown counts as a panel too
            seen |= panel(&sc) || (was && !i && !sc.contains("trust this folder"));
            was |= i;
            last = sc;
        }
        if t0.elapsed() >= WARM && done(&last, cmd, seen) {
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
    crate::sys::term(pid);
    wait(&mut ch, Duration::from_secs(1));
    crate::live::reap_pub(&mut ch);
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
    ratatui::crossterm::terminal::disable_raw_mode()?;
    Ok(r.unwrap_or_else(|| output(&last, cmd)))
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
        assert!(!done(start, "release-notes", false));
        assert!(done(start, "release-notes", true));
        let trust = "Yes, I trust this folder\nEnter to confirm · Esc to cancel";
        assert!(!panel(trust));
    }

    #[test]
    fn output_is_the_text_under_the_command() {
        assert_eq!(output(DONE, "color"), "Session color set to: cyan");
        assert_eq!(output(DONE, "color red"), "Session color set to: cyan");
        assert_eq!(output(DONE, "login"), "");
    }
}
