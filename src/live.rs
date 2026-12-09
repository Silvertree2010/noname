//! The default engine: a long-lived `claude` process spoken to over stream-json on stdin and stdout.

use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread;

use serde_json::{Value, json};

use super::*;
use crate::codex::one;

pub(crate) struct Lv {
    inp: ChildStdin,
    rx: Receiver<Value>,
    ch: Child,
    rid: u64,
    tm: HashMap<String, usize>,
    sm: HashMap<String, String>,
    bm: HashMap<u64, usize>,
    areq: Option<(String, Value, Value)>,
    pq: VecDeque<Value>,
    dead: bool,
    ld: String,
    lb: usize,
    sid: String,
    args: Vec<String>,
    brx: Option<Receiver<Value>>,
    bch: Option<Child>,
    tb: usize,
    uid: HashMap<usize, String>,
    rwp: Option<(usize, bool)>,
    rc: bool,
    c0: f64,
    w0: f32,
    pub cmds: Vec<(String, String)>,
    cms: Vec<Cmr>,
    #[cfg(unix)]
    cs: Option<crate::cm::Sess>,
    #[cfg_attr(windows, allow(dead_code))]
    cre: bool,
}

struct Cmr {
    rid: String,
    mid: Value,
    run: crate::cm::Run,
    tid: String,
}

fn init() -> Value {
    let mut v = json!({"subtype": "initialize", "hooks": null, "perTaskStopAffordance": true});
    if cfg!(unix) {
        v["sdkMcpServers"] = json!([crate::cm::SRV]);
        v["sdkMcpServerConfigs"] = json!({crate::cm::SRV: {"timeout": 7_200_000}});
    }
    v
}

/// Slash commands that `claude -p` answers with "isn't available in this environment"
/// (measured with Claude Code 2.1.337); more are learned at run time from `unavailable_headless`.
static TTY: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

const TTY0: [(&str, &str); 18] = [
    ("login", "sign in or switch Anthropic accounts"),
    ("logout", "sign out from your Anthropic account"),
    ("add-dir", "add a working directory"),
    ("branch", "branch the conversation at this point"),
    (
        "export",
        "export the conversation to a file or the clipboard",
    ),
    ("hooks", "manage hook configurations"),
    ("ide", "manage IDE integrations"),
    ("keybindings", "edit Claude Code keybindings"),
    ("memory", "edit Claude memory files"),
    ("permissions", "manage allow and deny tool permission rules"),
    ("plugin", "manage Claude Code plugins"),
    ("privacy-settings", "view and update privacy settings"),
    ("release-notes", "view Claude Code release notes"),
    ("rewind", "restore code or conversation to an earlier point"),
    ("sandbox", "configure the bash sandbox"),
    ("statusline", "set up Claude Code's status line"),
    ("terminal-setup", "set up terminal key bindings"),
    ("vim", "toggle vim editing in Claude Code"),
];

/// Whether the slash command `c` only works in interactive Claude Code.
pub(crate) fn needs_tty(c: &str) -> bool {
    TTY0.iter().any(|x| x.0 == c) || TTY.lock().is_ok_and(|v| v.iter().any(|x| x == c))
}

fn learn_tty(c: &str) {
    if let Ok(mut v) = TTY.lock()
        && !v.iter().any(|x| x == c)
    {
        v.push(c.to_string());
    }
}

/// The session Claude Code switched to while running a command (`/branch` prints "You're now in
/// the new one (<id>)"): the first session id in `out` other than `sid` that `has` a transcript.
fn moved(out: &str, sid: &str, has: impl Fn(&str) -> bool) -> Option<String> {
    let flat: String = out.lines().map(str::trim).collect::<Vec<_>>().join("");
    let ok = |w: &str| {
        w.len() == 36
            && w.char_indices().all(|(i, c)| {
                if [8, 13, 18, 23].contains(&i) {
                    c == '-'
                } else {
                    c.is_ascii_hexdigit()
                }
            })
    };
    [out, flat.as_str()].into_iter().find_map(|t| {
        t.split(|c: char| !(c.is_ascii_hexdigit() || c == '-'))
            .find(|w| ok(w) && *w != sid && has(w))
            .map(str::to_string)
    })
}

/// Runs `/cmd` in interactive Claude Code on this terminal with the extra `args` from `lhandoff`.
/// Returns what the command printed. On Unix it comes back by itself once the command is done;
/// on Windows it waits until the user leaves Claude Code.
pub(crate) fn interactive(cmd: &str, args: &[String]) -> io::Result<String> {
    let mut c = Command::new(crate::sys::bin("claude"));
    tokenv(&mut c);
    c.args(args);
    c.arg(format!("/{cmd}")).envs_remove_list();
    #[cfg(unix)]
    return crate::tty::relay(&mut c, cmd);
    #[cfg(windows)]
    c.status().map(|_| String::new())
}

static CMODE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(u8::MAX);

/// Whether new messages go to a Claude Code session with Code Mode on.
pub(crate) fn codemode() -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let mut m = CMODE.load(Relaxed);
    if m == u8::MAX {
        m = defcode() as u8;
        CMODE.store(m, Relaxed);
    }
    cfg!(unix) && m == 1
}

/// Turns Code Mode on or off for this run.
pub(crate) fn setcodemode(on: bool) {
    CMODE.store(on as u8, std::sync::atomic::Ordering::Relaxed);
}

/// Whether Code Mode is on when noname starts.
pub(crate) fn defcode() -> bool {
    std::fs::read_to_string(crate::sys::cfgfile("codemode")).is_ok_and(|x| x.trim() == "on")
}

/// Saves whether Code Mode is on when noname starts.
pub(crate) fn setdefcode(on: bool) {
    crate::wcfg(
        &crate::sys::cfgfile("codemode"),
        if on { "on" } else { "off" },
    );
}

static PROF: std::sync::Mutex<Option<Option<String>>> = std::sync::Mutex::new(None);

/// Whether `n` can name a profile: letters, digits, `-` and `_`, so it stays one folder under home.
pub(crate) fn profok(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 64
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Profile name from user input: `None` for the default (`default`, `~` or empty), `Err` when the name is not allowed.
pub(crate) fn profname(s: &str) -> Result<Option<String>, ()> {
    let s = s.trim();
    let s = s.strip_prefix(".claude-").unwrap_or(s);
    match s {
        "" | "default" | "~" => Ok(None),
        x if profok(x) => Ok(Some(x.to_string())),
        _ => Err(()),
    }
}

/// The profile noname starts with, saved in `/noname`.
pub(crate) fn defprofile() -> Option<String> {
    std::fs::read_to_string(crate::sys::cfgfile("profile"))
        // lint-allow(swallowed-error): no profile file means the default profile
        .ok()
        // lint-allow(swallowed-error): a hand-edited name that is not allowed falls back to the default profile
        .and_then(|x| profname(&x).ok().flatten())
}

/// Saves the profile noname starts with; `None` is the default profile.
pub(crate) fn setdefprofile(n: Option<&str>) {
    crate::wcfg(&crate::sys::cfgfile("profile"), n.unwrap_or("default"));
}

/// Active profile of this run; `None` is the default config folder.
pub(crate) fn profile() -> Option<String> {
    let Ok(mut p) = PROF.lock() else {
        return None;
    };
    p.get_or_insert_with(defprofile).clone()
}

/// Sets the active profile; only takes effect for engines started afterwards.
pub(crate) fn setprofile(n: Option<String>) {
    if let Ok(mut p) = PROF.lock() {
        *p = Some(n);
    }
}

/// Config folder of profile `n`: `~/.claude-<n>`.
pub(crate) fn profdir(n: &str) -> String {
    let h = crate::sys::home();
    if cfg!(windows) {
        format!("{h}\\.claude-{n}")
    } else {
        format!("{h}/.claude-{n}")
    }
}

/// Claude Code's config folder for this run: the active profile's, else `CLAUDE_CONFIG_DIR`, else `~/.claude`.
pub(crate) fn claude_dir() -> String {
    if let Some(n) = profile() {
        return profdir(&n);
    }
    std::env::var("CLAUDE_CONFIG_DIR")
        .ok()
        .filter(|x| !x.is_empty())
        .unwrap_or_else(|| {
            let h = crate::sys::home();
            if cfg!(windows) {
                format!("{h}\\.claude")
            } else {
                format!("{h}/.claude")
            }
        })
}

/// Names of the existing profiles, sorted: every `~/.claude-<name>` folder.
pub(crate) fn profiles() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(crate::sys::home())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| {
            e.file_name()
                .to_str()
                .and_then(|x| x.strip_prefix(".claude-"))
                .filter(|x| profok(x))
                .map(str::to_string)
        })
        .collect();
    v.sort();
    v
}

static KIDS: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());
static TOK: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn tsvc() -> String {
    std::env::var("NONAME_WORK_TOKEN").unwrap_or_else(|_| "noname-work".into())
}

/// Plugin command that `/switch` stands in for (`NONAME_SWITCH_CMD`): hidden from the menu, and
/// `/switch` is only offered while that plugin is loaded. Unset: offered whenever a work token exists.
fn swcmd() -> Option<String> {
    std::env::var("NONAME_SWITCH_CMD")
        .ok()
        .filter(|v| !v.trim().is_empty())
}

trait StripEnv {
    fn envs_remove_list(&mut self) -> &mut Self;
}

impl StripEnv for Command {
    /// Drops the variables named in `NONAME_STRIP_ENV` (comma separated) from the engine's environment.
    fn envs_remove_list(&mut self) -> &mut Self {
        for k in std::env::var("NONAME_STRIP_ENV")
            .unwrap_or_default()
            .split(',')
        {
            let k = k.trim();
            if !k.is_empty() {
                self.env_remove(k);
            }
        }
        self
    }
}

pub(crate) fn work_token() -> Option<String> {
    let s = tsvc();
    #[cfg(windows)]
    let t = crate::sys::cred(&s);
    #[cfg(not(windows))]
    let t = keyring(&s);
    t
}

#[cfg(not(windows))]
fn keyring(s: &str) -> Option<String> {
    let o = if cfg!(target_os = "macos") {
        Command::new("security")
            .args(["find-generic-password", "-s", s, "-w"])
            .stderr(Stdio::null())
            .output()
            .ok()?
    } else {
        Command::new("secret-tool")
            .args(["lookup", "service", s])
            .stderr(Stdio::null())
            .output()
            .ok()?
    };
    let t = String::from_utf8_lossy(&o.stdout).trim().to_string();
    if o.status.success() && !t.is_empty() {
        Some(t)
    } else {
        None
    }
}

#[cfg(unix)]
pub(crate) fn tokenv_pub(c: &mut Command) {
    tokenv(c)
}

fn tokenv(c: &mut Command) {
    if let Some(n) = profile() {
        c.env("CLAUDE_CONFIG_DIR", profdir(&n));
    }
    match TOK.lock().ok().and_then(|t| t.clone()) {
        Some(t) => {
            c.env("CLAUDE_CODE_OAUTH_TOKEN", t);
        }
        None => {
            c.env_remove("CLAUDE_CODE_OAUTH_TOKEN");
        }
    }
}

pub(crate) fn killall() {
    let ks = KIDS.lock().map(|k| k.clone()).unwrap_or_default();
    #[cfg(windows)]
    if !crate::sys::killjob() {
        for k in &ks {
            crate::sys::kill(*k);
        }
    }
    #[cfg(unix)]
    {
        for k in &ks {
            crate::sys::term(*k);
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
        for k in &ks {
            crate::sys::kill(*k);
        }
    }
}

/// Kills every child process group at once with SIGKILL, for an exit that cannot wait.
#[cfg(unix)]
pub(crate) fn killnow() {
    for k in KIDS.lock().map(|k| k.clone()).unwrap_or_default() {
        crate::sys::kill(k);
    }
}

#[cfg(unix)]
pub(crate) fn track_pid(id: i32) {
    if let Ok(mut k) = KIDS.lock() {
        k.push(id);
    }
}

pub(crate) fn untrack_pid(id: i32) {
    if let Ok(mut k) = KIDS.lock() {
        k.retain(|x| *x != id);
    }
}

pub(crate) fn track_child(c: &Child) {
    track(c)
}

fn track(c: &Child) {
    crate::sys::adopt(c);
    if let Ok(mut k) = KIDS.lock() {
        k.push(c.id() as i32);
    }
}

pub(crate) fn reap_pub(c: &mut Child) {
    reap(c)
}

pub(crate) fn guard_pub(c: &mut Command) {
    guard(c);
}

#[cfg(unix)]
fn zomb(c: &mut Child) -> Option<bool> {
    let mut si: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let r = unsafe {
        libc::waitid(
            libc::P_PID,
            c.id() as libc::id_t,
            &mut si,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if r != 0 {
        return None;
    }
    Some(unsafe { si.si_pid() } != 0)
}

#[cfg(windows)]
fn zomb(c: &mut Child) -> Option<bool> {
    match c.try_wait() {
        Ok(Some(_)) => Some(true),
        Ok(None) => Some(false),
        Err(_) => None,
    }
}

pub(crate) fn exited(c: &mut Child) -> bool {
    zomb(c) != Some(false)
}

fn reap(c: &mut Child) {
    untrack_pid(c.id() as i32);
    match zomb(c) {
        None => return,
        Some(false) => {
            crate::sys::term(c.id() as i32);
            for _ in 0..20 {
                if zomb(c) != Some(false) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        Some(true) => {}
    }
    crate::sys::kill(c.id() as i32);
    let _ = c.wait();
}

fn guard(c: &mut Command) -> &mut Command {
    crate::sys::guard(c)
}

impl Drop for Lv {
    fn drop(&mut self) {
        reap(&mut self.ch);
        if let Some(c) = &mut self.bch {
            reap(c);
        }
    }
}

/// Set once the session has been in bypass mode, which keeps bypass in the Shift+Tab cycle.
static BYP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

const PM: [&str; 5] = [
    "default",
    "acceptEdits",
    "plan",
    "auto",
    "bypassPermissions",
];

fn rd(r: impl io::Read + Send + 'static) -> Receiver<Value> {
    let (tx, rx) = channel();
    thread::spawn(move || {
        for l in BufReader::new(r).lines() {
            // lint-allow(swallowed-error): a read error ends the stream like EOF, and the receiver sees the channel close
            let Ok(l) = l else { break };
            if let Ok(v) = serde_json::from_str::<Value>(&l)
                && tx.send(v).is_err()
            {
                break;
            }
        }
        let _ = tx.send(json!({"type": "_eof"}));
    });
    rx
}

fn spawn(args: &[String]) -> io::Result<(Child, ChildStdin, Receiver<Value>)> {
    let mut cm = Command::new(crate::sys::bin("claude"));
    tokenv(&mut cm);
    let mut c = guard(&mut cm)
        .args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--permission-prompt-tool",
            "stdio",
            "--allow-dangerously-skip-permissions",
            "--replay-user-messages",
            "--prompt-suggestions",
            "true",
            "--include-hook-events",
        ])
        .args(args)
        .args(
            if resumes(args)
                && !args
                    .iter()
                    .any(|x| x == "--settings" || x.starts_with("--settings="))
            {
                vec![
                    "--settings".to_string(),
                    json!({"env": {"CLAUDE_CODE_EXPERIMENTAL_CODE_MODE": "1"}}).to_string(),
                ]
            } else {
                vec![]
            },
        )
        .env("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING", "1")
        .envs_remove_list()
        .env("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION", "true")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    track(&c);
    let i = c.stdin.take().expect("stdin is piped above");
    let rx = rd(c.stdout.take().expect("stdout is piped above"));
    Ok((c, i, rx))
}

fn with_opt(args: &[String], n: &str, v: &str) -> Vec<String> {
    let mut o = vec![];
    let mut it = args.iter();
    while let Some(x) = it.next() {
        if x == n {
            it.next();
        } else if !x.strip_prefix(n).is_some_and(|r| r.starts_with('=')) {
            o.push(x.clone());
        }
    }
    o.extend([n.into(), v.into()]);
    o
}

fn with_model(args: &[String], v: &str) -> Vec<String> {
    with_opt(args, "--model", v)
}

fn with_mode(args: &[String], m: &str) -> Vec<String> {
    let a: Vec<String> = args
        .iter()
        .filter(|x| *x != "--dangerously-skip-permissions")
        .cloned()
        .collect();
    with_opt(&a, "--permission-mode", m)
}

fn fval(args: &[String], ns: &[&str]) -> Option<String> {
    let mut r = None;
    for (i, x) in args.iter().enumerate() {
        for n in ns {
            if x == n {
                r = Some(
                    args.get(i + 1)
                        .filter(|v| !v.starts_with('-'))
                        .cloned()
                        .unwrap_or_default(),
                );
            } else if let Some(v) = x.strip_prefix(n).and_then(|v| v.strip_prefix('=')) {
                r = Some(v.to_string());
            }
        }
    }
    r
}

fn resumes(args: &[String]) -> bool {
    fval(args, &["-r", "--resume", "-c", "--continue"]).is_some()
}

fn fresh(args: &[String]) -> Vec<String> {
    let mut o = vec![];
    let mut it = args.iter().peekable();
    while let Some(x) = it.next() {
        let (n, eq) = match x.split_once('=') {
            Some((n, _)) if n.starts_with('-') => (n, true),
            _ => (x.as_str(), false),
        };
        match n {
            "-c" | "--continue" | "--fork-session" => {}
            "-r" | "--resume" if !eq => {
                if it.peek().is_some_and(|v| !v.starts_with('-')) {
                    it.next();
                }
            }
            "--session-id" | "--resume-session-at" if !eq => {
                it.next();
            }
            "-r" | "--resume" | "--session-id" | "--resume-session-at" => {}
            _ => o.push(x.clone()),
        }
    }
    o
}

pub(crate) fn mnm(id: &str) -> String {
    let s = id.trim_start_matches("claude-");
    let s = s.split('[').next().unwrap_or(s);
    let ps: Vec<&str> = s.split('-').filter(|x| x.len() < 8).collect();
    let nm: Vec<&str> = ps
        .iter()
        .copied()
        .filter(|x| !x.chars().all(|c| c.is_ascii_digit()))
        .collect();
    let vr: Vec<&str> = ps
        .iter()
        .copied()
        .filter(|x| x.chars().all(|c| c.is_ascii_digit()))
        .collect();
    if vr.is_empty() {
        nm.join(" ")
    } else {
        format!("{} {}", nm.join(" "), vr.join("."))
    }
}

fn rel(p: &str) -> String {
    let h = crate::sys::home();
    let cwd = std::env::current_dir()
        .map(|d| d.to_string_lossy().to_string())
        .unwrap_or_default();
    if let Some(r) = p.strip_prefix(&format!("{cwd}{}", std::path::MAIN_SEPARATOR)) {
        return r.to_string();
    }
    crate::sys::tilde(p, &h).unwrap_or_else(|| p.to_string())
}

#[cfg_attr(windows, allow(dead_code))]
fn noimg(s: &str) -> String {
    let mut o = String::new();
    let mut r = s;
    while let Some(i) = r.find("[image #") {
        o.push_str(&r[..i]);
        match imgtok(&r[i..]) {
            Some((_, l)) => r = &r[i + l..],
            None => {
                o.push('[');
                r = &r[i + 1..];
            }
        }
    }
    o.push_str(r);
    o.trim().to_string()
}

pub(crate) fn strip_pub(s: &str) -> String {
    strip(s)
}

fn strip(s: &str) -> String {
    let mut o = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\x1b' {
            if it.peek() == Some(&'[') {
                it.next();
                while let Some(&n) = it.peek() {
                    it.next();
                    if ('@'..='~').contains(&n) {
                        break;
                    }
                }
            } else if it.peek() == Some(&']') {
                // OSC (hyperlink, title): runs to BEL or ESC \
                it.next();
                while let Some(n) = it.next() {
                    if n == '\x07' {
                        break;
                    }
                    if n == '\x1b' {
                        if it.peek() == Some(&'\\') {
                            it.next();
                        }
                        break;
                    }
                }
            } else {
                it.next();
            }
        } else if c == '\r' {
            if it.peek() != Some(&'\n') {
                if let Some(p) = o.rfind('\n') {
                    o.truncate(p + 1);
                } else {
                    o.clear();
                }
            }
        } else if c == '\t' {
            o.push_str("    ");
        } else if !c.is_control() || c == '\n' {
            o.push(c);
        }
    }
    o
}

impl App {
    /// The Claude session id, empty until claude reports it.
    pub(crate) fn session_id(&self) -> String {
        self.lv.as_ref().map(|l| l.sid.clone()).unwrap_or_default()
    }

    fn subtxt(&mut self, p: &str, s: &str) {
        let Some(i) = self.lv.as_ref().and_then(|l| l.tm.get(p).copied()) else {
            return;
        };
        if let Some(B::Tl(t)) = self.bs.get_mut(i) {
            for l in s.lines().filter(|l| !l.trim().is_empty()) {
                t.body.push(Ln::C(0, one(l, 200)));
            }
            if t.body.len() > 600 {
                t.body.drain(..t.body.len() - 600);
            }
        }
    }

    fn subact(&mut self, p: &str, line: String) {
        if let Some(i) = self.lv.as_ref().and_then(|l| l.tm.get(p).copied())
            && let Some(B::Tl(t)) = self.bs.get_mut(i)
        {
            t.body.push(Ln::P(one(&line, 200)));
            if t.body.len() > 600 {
                t.body.remove(0);
            }
        }
        if let Some(t) = self.tasks.iter_mut().find(|t| t.tool == p) {
            t.acts.push(one(&line, 200));
            if t.acts.len() > 50 {
                t.acts.remove(0);
            }
            t.last = one(&line, 200);
        }
    }

    pub(crate) fn fsuggest(&mut self, q: &str) -> bool {
        if self.lv.is_none() {
            return false;
        }
        self.ctrl("fsg", json!({"subtype": "file_suggestions", "query": q}));
        true
    }

    /// Value of the model that `/model <q>` names: exact value, exact display name, or a unique-enough prefix/word such as "opus".
    fn pickmodel(&self, q: &str) -> Option<String> {
        let nm = |s: &str| {
            s.to_lowercase()
                .replace(['-', '.'], " ")
                .trim_start_matches("claude ")
                .to_string()
        };
        let q = nm(q);
        if q.is_empty() {
            return None;
        }
        let by = |f: &dyn Fn(&ModelEntry) -> bool| {
            self.models.iter().find(|m| f(m)).map(|m| m.0.clone())
        };
        by(&|m| nm(&m.0) == q)
            .or_else(|| by(&|m| nm(&m.1) == q))
            .or_else(|| by(&|m| nm(&m.1).split(' ').next() == Some(q.as_str())))
            .or_else(|| by(&|m| nm(&m.0).starts_with(&q) || nm(&m.1).starts_with(&q)))
    }

    pub(crate) fn setmodel(&mut self, v: &str) {
        let d = self
            .models
            .iter()
            .find(|m| m.0 == v)
            .map(|m| m.1.clone())
            .unwrap_or_else(|| mnm(v));
        if let Some(i) = MID_ALL.iter().position(|x| v.starts_with(x.0)) {
            self.model = i;
        }
        self.mname = d.to_lowercase().replace(' ', "-");
        if let Some(l) = &mut self.lv {
            // /clear and resume restart claude with these args, so they must carry the new model
            l.args = with_model(&l.args, v);
            l.cre = true;
            self.ctrl("mdl", json!({"subtype": "set_model", "model": v}));
        }
        self.toast(format!("model  {d}"));
    }

    /// Ask claude which model and effort are really in force; the reply (`get-` id) corrects what is shown.
    /// Asked only once a switch has been answered (`mdl-`/`eff-` reply): claude finishes those out of order, so an earlier ask can return the old values.
    pub(crate) fn syncset(&mut self) {
        self.ctrl("get", json!({"subtype": "get_settings"}));
    }

    pub(crate) fn seteffort(&mut self, v: &str) {
        self.effs = v.to_string();
        if let Some(l) = &mut self.lv {
            l.cre = true;
        }
        if self.lv.is_some() {
            self.ctrl(
                "eff",
                json!({"subtype": "apply_flag_settings", "settings": {"effortLevel": v}}),
            );
        }
        self.toast(format!("effort  {v}"));
    }

    pub(crate) fn mcpact(&mut self, name: &str, toggle: bool) {
        if self.lv.is_none() {
            return;
        }
        let st = self
            .pk
            .as_ref()
            .and_then(|p| p.items.iter().find(|x| x.2 == name))
            .map(|x| x.1.clone())
            .unwrap_or_default();
        if toggle {
            let en = st.starts_with("disabled");
            self.ctrl(
                "mct",
                json!({"subtype": "mcp_toggle", "serverName": name, "enabled": en}),
            );
            self.toast(format!(
                "{}  {name}",
                if en { "enabling" } else { "disabling" }
            ));
        } else {
            self.ctrl(
                "mcr",
                json!({"subtype": "mcp_reconnect", "serverName": name}),
            );
            self.toast(format!("reconnecting  {name}"));
        }
    }

    pub(crate) fn tpoll(&mut self, i: usize) {
        let Some(t) = self.tasks.get(i) else { return };
        if t.kind > 1 || self.lv.is_none() {
            return;
        }
        let id = t.id.clone();
        self.ctrl(
            &format!("tko{i}"),
            json!({"subtype": "get_task_output", "task_id": id}),
        );
    }

    pub(crate) fn tstop(&mut self, i: usize) {
        let Some(t) = self.tasks.get(i) else { return };
        let (id, d) = (t.id.clone(), t.desc.clone());
        if t.kind == 4 {
            if t.st == 0 {
                self.cmend(&id, "stopped by the user".into(), /* err = */ true);
                if let Some(t) = self.tasks.get_mut(i) {
                    t.st = 3;
                }
                self.toast(format!("stopping  {}", one(&d, 30)));
            }
            return;
        }
        if self.lv.is_none() {
            if let Some(t) = self.tasks.get_mut(i) {
                t.st = 3;
                t.t1 = self.t.max(1);
            }
            return;
        }
        self.ctrl("stp", json!({"subtype": "stop_task", "task_id": id}));
        self.toast(format!("stopping  {}", one(&d, 30)));
    }

    pub(crate) fn tbg(&mut self) {
        if self.lv.is_some() && self.busy {
            self.ctrl("bgt", json!({"subtype": "background_tasks"}));
            self.toast("moved to background");
        }
    }
}

fn sv(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

fn mk(name: &str, i: &Value) -> Tool {
    let (k, nm) = match name {
        "Read" | "NotebookRead" => (Tk::Read, "read".to_string()),
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => (
            Tk::Edit,
            if name == "Write" {
                "write".into()
            } else {
                "edit".into()
            },
        ),
        "Bash" | "Monitor" => (Tk::Bash, "bash".into()),
        "Grep" | "Glob" | "LSP" => (Tk::Grep, name.to_lowercase()),
        "WebSearch" | "WebFetch" => (Tk::Web, "web".into()),
        "Task" | "Agent" | "Workflow" => (Tk::Task, "agent".into()),
        "mcp__noname__code_agent" => (Tk::Task, "code agent".into()),
        n if n.starts_with("mcp__") => {
            let p: Vec<&str> = n.split("__").collect();
            (
                Tk::Oth,
                p.get(1)
                    .map(|x| x.trim_start_matches("claude_ai_").to_lowercase())
                    .unwrap_or_else(|| "mcp".into()),
            )
        }
        n => (Tk::Oth, n.to_lowercase()),
    };
    let a = match name {
        "Read" | "Edit" | "MultiEdit" | "Write" => rel(&sv(i, "file_path")),
        "NotebookEdit" | "NotebookRead" => rel(&sv(i, "notebook_path")),
        "Bash" => one(&sv(i, "command"), 140),
        "Monitor" => one(&sv(i, "description"), 140),
        "Grep" => {
            let p = sv(i, "path");
            if p.is_empty() {
                sv(i, "pattern")
            } else {
                format!("{}  {}", sv(i, "pattern"), rel(&p))
            }
        }
        "Glob" => sv(i, "pattern"),
        "WebSearch" => sv(i, "query"),
        "WebFetch" => sv(i, "url"),
        "Task" | "Agent" => {
            let ty = sv(i, "subagent_type").to_lowercase();
            let d = sv(i, "description");
            if ty.is_empty() || ty == "general-purpose" {
                d
            } else {
                format!("{ty}: {d}")
            }
        }
        "Skill" => sv(i, "skill"),
        "TodoWrite" => "todos".into(),
        "mcp__noname__code_agent" => one(&sv(i, "task"), 140),
        _ => {
            let s = i.to_string();
            if s == "{}" || s == "null" {
                String::new()
            } else {
                one(&s, 90)
            }
        }
    };
    let mut body = vec![];
    match name {
        "Edit" => {
            for l in sv(i, "old_string").lines() {
                body.push(Ln::D(0, l.into()));
            }
            for l in sv(i, "new_string").lines() {
                body.push(Ln::A(0, l.into()));
            }
        }
        "MultiEdit" => {
            for e in i
                .get("edits")
                .and_then(|x| x.as_array())
                .cloned()
                .unwrap_or_default()
            {
                for l in sv(&e, "old_string").lines() {
                    body.push(Ln::D(0, l.into()));
                }
                for l in sv(&e, "new_string").lines() {
                    body.push(Ln::A(0, l.into()));
                }
            }
        }
        "Write" => {
            for l in sv(i, "content").lines().take(40) {
                body.push(Ln::A(0, l.into()));
            }
        }
        _ => {}
    }
    let sum = if k == Tk::Edit {
        let ad = body.iter().filter(|x| matches!(x, Ln::A(..))).count();
        let de = body.iter().filter(|x| matches!(x, Ln::D(..))).count();
        format!("+{ad} -{de}")
    } else {
        String::new()
    };
    Tool {
        k,
        nm,
        a,
        sum,
        body,
        st: St::Run,
        t0: 0,
        t1: 0,
    }
}

#[cfg(unix)]
pub(crate) fn pdir_pub(cwd: &str) -> String {
    pdir(cwd)
}

fn pdir(cwd: &str) -> String {
    format!("{}/projects/{}", claude_dir(), esc(cwd))
}

fn esc(cwd: &str) -> String {
    let u: Vec<u16> = cwd.encode_utf16().collect();
    let e: String = u
        .iter()
        .map(|&c| match char::from_u32(c as u32) {
            Some(c) if c.is_ascii_alphanumeric() => c,
            _ => '-',
        })
        .collect();
    if e.len() <= 200 {
        return e;
    }
    let h = u.iter().fold(0i32, |h, &c| {
        (h << 5).wrapping_sub(h).wrapping_add(c as i32)
    });
    format!("{}-{}", &e[..200], b36((h as i64).unsigned_abs()))
}

fn b36(mut n: u64) -> String {
    let d = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut o = vec![];
    loop {
        o.push(d[(n % 36) as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    o.reverse();
    String::from_utf8(o).unwrap_or_default()
}

fn newest(cwd: &str) -> Option<String> {
    let mut v: Vec<(std::time::SystemTime, String)> = std::fs::read_dir(pdir(cwd))
        // lint-allow(swallowed-error): a project folder that cannot be read has no sessions to resume
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|e| {
            Some((
                e.metadata().ok()?.modified().ok()?,
                e.path().file_stem()?.to_string_lossy().to_string(),
            ))
        })
        .collect();
    v.sort();
    v.pop().map(|x| x.1)
}

fn rerr(e: &Value) -> Option<String> {
    let st = sv(e, "subtype");
    let es: Vec<String> = e["errors"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|x| {
                    x.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| x.to_string())
                })
                .filter(|x| !x.trim().is_empty())
                .collect()
        })
        .unwrap_or_default();
    let kind = st.strip_prefix("error_").unwrap_or(&st).replace('_', " ");
    if !es.is_empty() {
        Some(format!("{kind}: {}", one(&es.join("; "), 300)))
    } else if st.starts_with("error") || e["is_error"] == true {
        Some(if kind.is_empty() {
            "error".into()
        } else {
            kind
        })
    } else {
        None
    }
}

fn rtext(c: &Value) -> String {
    match c.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(|x| x.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

impl App {
    /// Builds an `App` that uses the default engine: a long-lived `claude` process. `args` are passed on to `claude`.
    ///
    /// # Errors
    ///
    /// Returns an error when the current folder cannot be read or when the `claude` program cannot be started.
    pub fn live(args: Vec<String>) -> io::Result<App> {
        let mut a = App::new();
        a.bs.clear();
        a.todo.clear();
        a.ctx = -1.0;
        a.h5 = -1.0;
        a.d7 = -1.0;
        a.mname = "…".into();
        a.effs = String::new();
        a.cwd = rel(&std::env::current_dir()?.to_string_lossy());
        a.wk = work_token().map(|_| ());
        a.work = TOK.lock().ok().is_some_and(|t| t.is_some());
        a.bgw = std::fs::read_to_string(crate::bgfile())
            // lint-allow(swallowed-error): no background file simply means no background is set
            .ok()
            .and_then(|x| crate::bg::canon(&x))
            .filter(|k| crate::bg::exists(k));
        a.br = Command::new("git")
            .args(["branch", "--show-current"])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default();
        let mut args = args;
        if !args
            .iter()
            .any(|x| x.starts_with("--permission-mode") || x == "--dangerously-skip-permissions")
            && let Some(i) = crate::defmode().filter(|i| *i > 0)
        {
            args.extend(["--permission-mode".into(), PM[i].into()]);
            a.mode = i;
        }
        if !args
            .iter()
            .any(|x| x == "--effort" || x.starts_with("--effort="))
            && let Some(e) = crate::defeff()
        {
            args.extend(["--effort".into(), e.into()]);
            a.effs = e.into();
        }
        let (ch, inp, rx) = spawn(&args).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                io::Error::new(
                    e.kind(),
                    "claude not found, install Claude Code first: https://claude.com/claude-code",
                )
            } else {
                e
            }
        })?;
        a.lv = Some(Lv {
            inp,
            rx,
            ch,
            rid: 0,
            tm: HashMap::new(),
            sm: HashMap::new(),
            bm: HashMap::new(),
            areq: None,
            pq: VecDeque::new(),
            dead: false,
            ld: String::new(),
            lb: 0,
            sid: String::new(),
            args,
            brx: None,
            bch: None,
            tb: 0,
            uid: HashMap::new(),
            rwp: None,
            rc: false,
            c0: 0.0,
            w0: -1.0,
            cmds: vec![],
            cms: vec![],
            #[cfg(unix)]
            cs: None,
            cre: false,
        });
        a.ctrl("init", init());
        let ar = a.lv.as_ref().map(|l| l.args.clone()).unwrap_or_default();
        let cwd = std::env::current_dir()?.to_string_lossy().to_string();
        let rid = if let Some(v) = fval(&ar, &["-r", "--resume"]) {
            Some(v).filter(|v| !v.is_empty())
        } else if fval(&ar, &["-c", "--continue"]).is_some() {
            newest(&cwd)
        } else {
            None
        };
        if let Some(id) = rid {
            if let Some(l) = &mut a.lv {
                l.sid = id.clone();
            }
            a.load(&id, &cwd);
            if let Some(p) = crate::proj::of_session(&id) {
                a.setproj(&p);
            }
        }
        a.ctrl("use", json!({"subtype": "get_usage"}));
        a.ctrl("ctx", json!({"subtype": "get_context_usage"}));
        Ok(a)
    }

    /// The slash commands for the command menu as (name, description) pairs: those reported by the Claude session when known, else a built-in list, plus noname's own commands.
    pub fn cmds(&self) -> Vec<(String, String)> {
        let mut v = match &self.lv {
            Some(l) if !l.cmds.is_empty() => l.cmds.clone(),
            _ if self.is_codex() => {
                let mut v = vec![(
                    "clear".to_string(),
                    format!("start a new {} thread", self.eng()),
                )];
                if self.is_opencode() {
                    v.extend(crate::opencode::builtins());
                    v.extend(crate::opencode::cmds());
                }
                v
            }
            _ => CMDS
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
        };
        v.retain(|x| x.0 != "theme");
        #[cfg(feature = "voice")]
        {
            v.retain(|x| x.0 != "voice");
            v.push((
                "voice".into(),
                "dictate: whisper or parakeet, runs on this machine".into(),
            ));
        }
        if self.lv.is_some() {
            let learned = TTY.lock().map(|t| t.clone()).unwrap_or_default();
            let tty = TTY0
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .chain(learned.into_iter().map(|a| (a, String::new())));
            for (a, b) in tty {
                if !v.iter().any(|x| x.0 == a) {
                    v.push((
                        a,
                        format!("{b} · opens Claude Code")
                            .trim_start_matches(" · ")
                            .to_string(),
                    ));
                }
            }
        }
        v.retain(|x| x.0 != "phone");
        v.push((
            "phone".into(),
            "talk on the phone, the text lands in this input (off to stop)".into(),
        ));
        v.push(("noname".into(), "noname settings".into()));
        if cfg!(unix) && self.lv.is_some() {
            v.push((
                "codemode".into(),
                format!(
                    "Claude Code Code Mode for this session, now {}",
                    if codemode() { "on" } else { "off" }
                ),
            ));
        }
        v.push((
            "default-permission".into(),
            "permission mode new sessions start in".into(),
        ));
        v.push((
            "theme".into(),
            crate::pal::all()
                .iter()
                .map(|t| t.name)
                .collect::<Vec<_>>()
                .join(" "),
        ));
        v.push(("background".into(), crate::bg::LIST.into()));
        v.push((
            "resume".into(),
            "pick an older session in this folder".into(),
        ));
        v.retain(|x| x.0 != "copy");
        v.push((
            "copy".into(),
            "copy the last answer  ·  /copy code for the last code block".into(),
        ));
        for (c, d) in [
            ("model", "pick a model"),
            ("effort", "pick the effort level"),
            ("tasks", "background shells, monitors, agents and workflows"),
            ("mcp", "mcp servers: reconnect, enable or disable"),
            ("diff", "all changes in this workspace"),
            ("rename", "name this session"),
            (
                "remote-control",
                "continue this session from claude.ai or the app  ·  /rc",
            ),
            ("project", "project of this chat, shown in the window title"),
            (
                "clear-folder",
                "folder that /clear moves session files to (see /noname)",
            ),
        ] {
            if self.lv.is_some() || matches!(c, "model" | "effort" | "tasks" | "project") {
                v.retain(|x| x.0 != c);
                v.push((c.into(), d.into()));
            }
        }
        if self.lv.is_some() {
            v.retain(|x| x.0 != "profile");
            v.push((
                "profile".into(),
                format!(
                    "claude config folder, before the first message  ·  now {}",
                    profile().as_deref().unwrap_or("default")
                ),
            ));
        }
        if self.swok() {
            let pc = swcmd();
            v.retain(|x| Some(&x.0) != pc.as_ref());
            v.push((
                "switch".into(),
                "switch between personal and work account".into(),
            ));
        }
        v
    }

    fn swok(&self) -> bool {
        self.wk.is_some()
            && swcmd().is_none_or(|p| {
                self.lv
                    .as_ref()
                    .is_some_and(|l| l.cmds.iter().any(|c| c.0 == p))
            })
    }

    /// Whether messages go to a Claude Code session with Code Mode on.
    pub fn code_on(&self) -> bool {
        self.lv.is_some() && codemode()
    }

    /// Whether the Claude engine is the one in use.
    pub fn is_live(&self) -> bool {
        self.lv.is_some()
    }

    fn send(&mut self, v: Value) {
        if let Some(l) = &mut self.lv {
            let _ = writeln!(l.inp, "{v}");
            // lint-allow(drop-call-result): a dead claude is noticed through its closed output, not here
            let _ = l.inp.flush();
        }
    }

    /// Fills the Status, Config and Stats tabs of the open settings panel from what Claude answered so far.
    pub(crate) fn spages(&mut self) {
        if self.pk.as_ref().is_none_or(|k| k.kind != 5) {
            return;
        }
        let sid = self.lv.as_ref().map(|l| l.sid.clone()).unwrap_or_default();
        let model = if self.mname.is_empty() || self.mname == "…" {
            String::new()
        } else {
            self.mname.clone()
        };
        let mode = MODES.get(self.mode).copied().unwrap_or("");
        let here = crate::usage::Here {
            sid: &sid,
            cwd: &self.cwd,
            model: &model,
            effort: &self.effs,
            mode,
        };
        let status = crate::usage::status_lines(&self.cinfo, &self.cset, &self.cmcp, &here);
        let config = crate::usage::config_lines(&self.cset);
        let dir = claude_dir();
        let tz = crate::sys::utc_offset();
        let today = (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
            + tz)
            .div_euclid(86_400);
        // Claude Code's cache plus the days after its last count, read once per opening of the panel
        if self.pk.as_ref().is_some_and(|k| k.st.is_null()) {
            let st: Value = std::fs::read_to_string(format!("{dir}/stats-cache.json"))
                .ok()
                .and_then(|x| serde_json::from_str(&x).ok())
                // lint-allow(result-to-default): a missing or unreadable stats cache is recomputed from the sessions
                .unwrap_or(Value::Null);
            let after = st["lastComputedDate"]
                .as_str()
                .and_then(crate::usage::day_of)
                .unwrap_or(today - 1)
                .min(today - 1);
            let lv = crate::usage::live(&dir, after, tz);
            let all = crate::usage::merge(&st, &lv, today);
            if let Some(k) = &mut self.pk {
                k.st = all;
            }
        }
        let (range, view) = self.pk.as_ref().map_or((0, 0), |k| (k.range, k.view));
        let stats = self.pk.as_ref().map_or(vec![], |k| {
            crate::usage::stats_lines(&k.st, today, mnm, range, view)
        });
        if let Some(k) = &mut self.pk {
            k.pages[0] = status;
            k.pages[1] = config;
            k.pages[3] = stats;
        }
    }

    fn ctrl(&mut self, tag: &str, req: Value) {
        let Some(l) = &mut self.lv else { return };
        l.rid += 1;
        let id = format!("{tag}-{}", l.rid);
        self.send(json!({"type": "control_request", "request_id": id, "request": req}));
    }

    pub(crate) fn lsubmit(&mut self, s: String) {
        #[cfg(unix)]
        if codemode() {
            self.kmsubmit(s);
            return;
        }
        if !self.revive() {
            return;
        }
        if !self.busy {
            self.t0 = self.t;
        }
        self.bs.push(B::U(s.clone(), self.clock()));
        let w = self.d7;
        if let Some(l) = &mut self.lv {
            l.tb = self.bs.len();
            l.w0 = w;
        }
        self.busy = true;
        self.sb = None;
        let c = match self.content(&s) {
            Some(v) => {
                let mut c: Vec<Value> = v.into_iter().map(|(m, b)| json!({"type": "image", "source": {"type": "base64", "media_type": m, "data": crate::img::b64(b)}})).collect();
                c.push(json!({"type": "text", "text": self.expand(&s)}));
                Value::Array(c)
            }
            None => Value::String(self.expand(&s)),
        };
        self.send(json!({"type": "user", "message": {"role": "user", "content": c}}));
    }

    pub(crate) fn lcmd(&mut self, r: &str) {
        let (c, arg) = r.split_once(' ').unwrap_or((r, ""));
        match c {
            "btw" if !arg.trim().is_empty() => self.lbtw(arg.trim()),
            #[cfg(unix)]
            "codemode" => self.lcode(arg),
            "clear" | "new" => {
                let args: Vec<String> =
                    self.lv.as_ref().map(|l| fresh(&l.args)).unwrap_or_default();
                let old = self.session_id();
                if let Ok(mut n) = App::live(args) {
                    n.tc = self.t;
                    n.t = self.t;
                    n.hist = std::mem::take(&mut self.hist);
                    n.pst = std::mem::take(&mut self.pst);
                    // assigning drops the previous state, which stops its claude before the sweep starts,
                    // so nothing writes to the files while they are moved or deleted
                    *self = n;
                    if !old.is_empty() {
                        self.swr = crate::sweep::start(&old);
                    }
                }
            }
            "clear-folder" => match crate::sweep::set_folder(arg) {
                Ok(f) => self.toast(format!("move folder  {f}")),
                Err(e) => self.toast(format!("move folder  {e}")),
            },
            "model" if arg.is_empty() => self.modelpicker(),
            "model" if self.pickmodel(arg.trim()).is_some() => {
                // switch right here, so the name on screen changes at once instead of at the next turn
                let v = self.pickmodel(arg.trim()).unwrap_or_default();
                self.setmodel(&v);
            }
            "effort" if arg.is_empty() => self.effortpicker(),
            "effort" => self.seteffort(arg.trim()),
            "mcp" if arg.is_empty() => {
                self.ctrl("mcs", json!({"subtype": "mcp_status"}));
                self.pk = Some(Pk {
                    kind: 2,
                    title: "mcp".into(),
                    ..Default::default()
                });
            }
            "usage" | "stats" | "status" | "config" | "settings" if arg.is_empty() => {
                self.ctrl("usg", json!({"subtype": "get_usage"}));
                self.ctrl("get", json!({"subtype": "get_settings"}));
                self.ctrl("smc", json!({"subtype": "mcp_status"}));
                let tab = crate::usage::tab_of(c);
                let mut pages = vec![vec![]; crate::usage::TABS.len()];
                pages[2] = vec![('m', "loading…".into())];
                self.pk = Some(Pk {
                    kind: 5,
                    title: "settings".into(),
                    tab,
                    pages,
                    ..Default::default()
                });
                self.spages();
            }
            "diff" if arg.is_empty() => {
                self.ctrl("dif", json!({"subtype": "get_workspace_diff"}));
                self.pk = Some(Pk {
                    kind: 3,
                    title: "diff".into(),
                    ..Default::default()
                });
            }
            #[cfg(unix)]
            "rename" if !arg.trim().is_empty() && self.code_on() => self.cmslash(r),
            "rename" if !arg.trim().is_empty() => {
                let t = arg.trim().to_string();
                self.ctrl(
                    "ren",
                    json!({"subtype": "rename_session", "title": t, "source": "host"}),
                );
                self.stitle = t;
            }
            "remote-control" | "rc" if self.lv.is_some() => {
                let on = match arg.trim() {
                    "on" => true,
                    "off" => false,
                    _ => !self.lv.as_ref().is_some_and(|l| l.rc),
                };
                self.toast(if on {
                    "remote control  connecting…"
                } else {
                    "remote control  off"
                });
                if !on && let Some(l) = &mut self.lv {
                    l.rc = false;
                }
                self.ctrl(
                    if on { "rcn" } else { "rcf" },
                    json!({"subtype": "remote_control", "enabled": on}),
                );
            }
            "quit" | "exit" => self.quit = true,
            "profile" => self.lprofile(arg),
            "switch" if self.swok() => self.lswitch(),
            x if self.swok() && swcmd().as_deref() == Some(x) => self.lswitch(),
            "resume" | "continue" if arg.is_empty() => {
                let v = self.sessions();
                if v.is_empty() {
                    self.toast("no sessions here");
                } else {
                    self.rs = Some((v, 0));
                }
            }
            "resume" => self.lresume(arg.trim()),
            x if needs_tty(x) || (self.code_on() && self.headless_lacks(x)) => {
                if self.busy {
                    self.toast(format!(
                        "/{x} opens Claude Code, try again when the turn is done"
                    ));
                } else {
                    self.ext = Some(r.to_string());
                }
            }
            #[cfg(unix)]
            _ if self.code_on() => self.cmslash(r),
            _ => {
                if !self.revive() {
                    return;
                }
                if c == "effort" && !arg.is_empty() {
                    self.effs = arg.to_string();
                }
                if !self.busy {
                    self.t0 = self.t;
                }
                self.bs.push(B::Sys(format!("/{r}")));
                let w = self.d7;
                if let Some(l) = &mut self.lv {
                    l.tb = self.bs.len();
                    l.w0 = w;
                }
                self.busy = true;
                self.send(json!({"type": "user", "message": {"role": "user", "content": format!("/{r}")}}));
            }
        }
    }

    /// Whether `claude -p` did not list `c` among its commands. In Code Mode the hidden pty gives no
    /// "isn't available" notice, so such commands go to visible Claude Code instead.
    fn headless_lacks(&self, c: &str) -> bool {
        self.lv
            .as_ref()
            .is_some_and(|l| !l.cmds.is_empty() && !l.cmds.iter().any(|x| x.0 == c))
    }

    /// Stops the engine before interactive Claude Code takes the terminal, so only one process
    /// writes the session. Returns the arguments for it: the session to resume (when it has a
    /// transcript), the model and the permission mode of this session.
    pub(crate) fn lhandoff(&mut self) -> Vec<String> {
        let cwd = std::env::current_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        self.busy = false;
        self.sb = None;
        let mode = PM[self.mode];
        let byp = self.bypok();
        let Some(l) = &mut self.lv else {
            return vec![];
        };
        #[cfg(unix)]
        {
            l.cs = None;
        }
        reap(&mut l.ch);
        l.dead = true;
        l.areq = None;
        l.pq.clear();
        if l.sid.is_empty()
            || !std::path::Path::new(&format!("{}/{}.jsonl", pdir(&cwd), l.sid)).exists()
        {
            l.sid.clear();
        }
        let mut a = vec![];
        if !l.sid.is_empty() {
            a.extend(["--resume".to_string(), l.sid.clone()]);
        }
        if let Some(m) = fval(&l.args, &["--model"]).filter(|v| !v.is_empty()) {
            a.extend(["--model".to_string(), m]);
        }
        if byp {
            a.push("--allow-dangerously-skip-permissions".into());
        }
        a.extend(["--permission-mode".to_string(), mode.to_string()]);
        a
    }

    /// Restarts the engine after interactive Claude Code ran `/cmd`, so a new login or setting applies.
    pub(crate) fn lback(&mut self, cmd: &str, r: io::Result<String>) {
        let cwd = std::env::current_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let to = r.as_ref().ok().and_then(|o| {
            moved(o, &self.session_id(), |id| {
                std::path::Path::new(&format!("{}/{id}.jsonl", pdir(&cwd))).exists()
            })
        });
        if let (Some(id), Some(l)) = (&to, &mut self.lv) {
            l.sid = id.clone();
        }
        if self.session_id().is_empty() {
            self.lcmd("clear");
        } else {
            self.revive();
        }
        match r {
            Ok(o) => {
                self.bs.push(B::Sys(format!("/{cmd} ran in Claude Code")));
                if !o.trim().is_empty() {
                    self.bs.push(B::T(o));
                }
            }
            Err(e) => self
                .bs
                .push(B::Sys(format!("/{cmd}: Claude Code could not start: {e}"))),
        }
    }

    fn lbtw(&mut self, q: &str) {
        let sid = self.lv.as_ref().map(|l| l.sid.clone()).unwrap_or_default();
        let mut c = Command::new(crate::sys::bin("claude"));
        c.args([
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--no-session-persistence",
            "--tools",
            "",
        ]);
        if !sid.is_empty() {
            c.args(["--resume", &sid, "--fork-session"]);
            c.args([
                "--settings".to_string(),
                json!({"env": {"CLAUDE_CODE_EXPERIMENTAL_CODE_MODE": "1"}}).to_string(),
            ]);
        }
        c.arg(format!(
            "Side question, answer briefly in 1-3 sentences without tools: {q}"
        ));
        c.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        tokenv(&mut c);
        guard(&mut c);
        let Ok(mut ch) = c.spawn() else {
            self.toast("btw failed");
            return;
        };
        track(&ch);
        let rx = rd(ch.stdout.take().expect("stdout is piped above"));
        if let Some(l) = &mut self.lv {
            if let Some(mut o) = l.bch.take() {
                reap(&mut o);
            }
            l.brx = Some(rx);
            l.bch = Some(ch);
        }
        self.btw = Some(Btw {
            q: q.into(),
            a: String::new(),
            full: String::new(),
            fin: false,
        });
    }

    /// Up to 50 older sessions of the current folder, newest first, as (id, title, details) where the details are age, message count and git branch. The current session is left out.
    pub fn sessions(&self) -> Vec<(String, String, String)> {
        let cwd = std::env::current_dir()
            .map(|d| d.to_string_lossy().to_string())
            .unwrap_or_default();
        let cur = self.lv.as_ref().map(|l| l.sid.clone()).unwrap_or_default();
        let Ok(rd) = std::fs::read_dir(pdir(&cwd)) else {
            return vec![];
        };
        let now = std::time::SystemTime::now();
        let mut v: Vec<(std::time::SystemTime, String, String, String)> = vec![];
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_none_or(|x| x != "jsonl") {
                continue;
            }
            let id = p
                .file_stem()
                .map(|x| x.to_string_lossy().to_string())
                .unwrap_or_default();
            if id == cur {
                continue;
            }
            // lint-allow(swallowed-error): a session file without a readable mtime cannot be ordered, skip it
            let Ok(m) = e.metadata().and_then(|m| m.modified()) else {
                continue;
            };
            // lint-allow(swallowed-error): an unreadable session file is left out of the list
            let Ok(f) = std::fs::read_to_string(&p) else {
                continue;
            };
            let (mut first, mut ct, mut at, mut sm, mut br) = (
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
            );
            let mut n = 0usize;
            for l in f.lines() {
                if !(l.contains("\"type\":\"user\"")
                    || l.contains("\"type\":\"assistant\"")
                    || l.contains("title\"")
                    || l.contains("\"summary\""))
                {
                    continue;
                }
                // lint-allow(swallowed-error): a line that is not JSON is not an event, skip it
                let Ok(o) = serde_json::from_str::<Value>(l) else {
                    continue;
                };
                match o["type"].as_str().unwrap_or("") {
                    "custom-title" => ct = sv(&o, "customTitle"),
                    "ai-title" => at = sv(&o, "aiTitle"),
                    "summary" => sm = sv(&o, "summary"),
                    "assistant" if o["isSidechain"] != true => n += 1,
                    "user" if o["isSidechain"] != true && o["isMeta"] != true => {
                        let c = &o["message"]["content"];
                        let t = match c {
                            Value::String(t) => t.clone(),
                            Value::Array(a) => a
                                .iter()
                                .filter(|x| x["type"] == "text")
                                .filter_map(|x| x["text"].as_str())
                                .collect::<Vec<_>>()
                                .join(" "),
                            _ => String::new(),
                        };
                        if t.is_empty() || t.starts_with('<') || t.starts_with("[Request") {
                            continue;
                        }
                        n += 1;
                        if first.is_empty() {
                            first = t;
                        }
                        let b = sv(&o, "gitBranch");
                        if !b.is_empty() && b != "HEAD" {
                            br = b;
                        }
                    }
                    _ => {}
                }
            }
            let title = [ct, at, sm, first]
                .into_iter()
                .find(|x| !x.trim().is_empty())
                .unwrap_or_default();
            if title.is_empty() {
                continue;
            }
            let s = now.duration_since(m).map(|d| d.as_secs()).unwrap_or(0);
            let age = if s < 60 {
                "just now".to_string()
            } else if s < 3600 {
                format!("{}m ago", s / 60)
            } else if s < 86400 {
                format!("{}h ago", s / 3600)
            } else {
                format!("{}d ago", s / 86400)
            };
            let mut meta = format!("{age}  ·  {n} messages");
            if !br.is_empty() {
                meta += &format!("  ·  {br}");
            }
            let title = match crate::proj::of_session(&id) {
                Some(p) => format!("[{p}] {title}"),
                None => title,
            };
            v.push((m, id, one(&title, 120), meta));
        }
        v.sort_by_key(|a| std::cmp::Reverse(a.0));
        v.into_iter()
            .take(50)
            .map(|(_, id, t, m)| (id, t, m))
            .collect()
    }

    pub(crate) fn lswitch(&mut self) {
        let to_work = !self.work;
        let tok = if to_work {
            match work_token() {
                Some(t) => Some(t),
                None => {
                    self.bs
                        .push(B::Sys(format!("no work token in the keyring ({})", tsvc())));
                    return;
                }
            }
        } else {
            None
        };
        if let Ok(mut t) = TOK.lock() {
            *t = tok;
        }
        let sid = self.lv.as_ref().map(|l| l.sid.clone()).unwrap_or_default();
        if sid.is_empty() {
            self.work = to_work;
            self.lcmd("clear");
            self.work = to_work;
        } else {
            self.lresume(&sid);
            self.work = to_work;
        }
        self.toast(if to_work {
            "account  work"
        } else {
            "account  personal"
        });
    }

    /// Whether nothing went to the engine yet: no message, no engine command and no resumed session.
    pub(crate) fn unsent(&self) -> bool {
        !self.busy
            && self.lv.as_ref().is_some_and(|l| !resumes(&l.args))
            && !self
                .bs
                .iter()
                .any(|b| matches!(b, B::U(..)) || matches!(b, B::Sys(x) if x.starts_with('/')))
    }

    /// Active profile name for the footer; `None` for the default folder or another engine.
    pub fn prof(&self) -> Option<String> {
        self.lv.as_ref().and(profile())
    }

    /// `/profile [name]`: restarts Claude with the config folder `~/.claude-<name>`, creating it when missing.
    /// Without a name it opens the picker. Refused once the session has started.
    pub(crate) fn lprofile(&mut self, arg: &str) {
        if !self.unsent() {
            self.toast("profile can only be changed before the first message");
            return;
        }
        if arg.trim().is_empty() {
            self.profpicker();
            return;
        }
        let Ok(n) = profname(arg) else {
            self.toast("profile names use letters, digits, - and _");
            return;
        };
        if let Some(n) = &n
            && let Err(e) = std::fs::create_dir_all(profdir(n))
        {
            self.toast(format!("cannot create {}: {e}", profdir(n)));
            return;
        }
        setprofile(n.clone());
        self.lcmd("clear");
        self.toast(format!("profile  {}", n.as_deref().unwrap_or("default")));
    }

    /// Opens the profile picker: the default folder and every `~/.claude-<name>`.
    pub(crate) fn profpicker(&mut self) {
        let cur = profile().unwrap_or_else(|| "default".into());
        let home = crate::sys::home();
        let items: Vec<(String, String, String)> = std::iter::once("default".to_string())
            .chain(profiles())
            .map(|n| {
                let d = if n == "default" {
                    format!("{home}/.claude")
                } else {
                    profdir(&n)
                };
                (n.clone(), rel(&d), n)
            })
            .collect();
        let sel = items.iter().position(|x| x.2 == cur).unwrap_or(0);
        self.pk = Some(crate::Pk {
            kind: 6,
            title: "profile  ·  /profile <name> makes a new one".into(),
            items,
            sel,
            ..Default::default()
        });
    }

    pub(crate) fn lresume(&mut self, id: &str) {
        let mut o: Vec<String> = self.lv.as_ref().map(|l| fresh(&l.args)).unwrap_or_default();
        o.extend(["--resume".into(), id.to_string()]);
        match App::live(o) {
            Ok(mut n) => {
                n.t = self.t;
                n.hist = std::mem::take(&mut self.hist);
                n.pst = std::mem::take(&mut self.pst);
                n.bgw = self.bgw;
                *self = n;
            }
            Err(_) => self.toast("resume failed"),
        }
    }

    /// Whether this session was started in bypass mode, which is what lets Shift+Tab reach it.
    pub(crate) fn bypok(&self) -> bool {
        // lmode rewrites the args, so the first sight of bypass is remembered
        BYP.load(std::sync::atomic::Ordering::Relaxed)
            || crate::defmode() == Some(4)
            || self.lv.as_ref().is_some_and(|l| {
                l.args.iter().any(|x| {
                    x == "--dangerously-skip-permissions"
                        || x == "--allow-dangerously-skip-permissions"
                        || x == "--permission-mode=bypassPermissions"
                }) || l
                    .args
                    .windows(2)
                    .any(|w| w[0] == "--permission-mode" && w[1] == "bypassPermissions")
            })
    }

    pub(crate) fn lmode(&mut self) {
        let m = PM[self.mode];
        if self.bypok() {
            BYP.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(l) = &mut self.lv {
            l.args = with_mode(&l.args, m);
            l.cre = true;
        }
        self.ctrl("pm", json!({"subtype": "set_permission_mode", "mode": m}));
    }

    pub(crate) fn lstop(&mut self) {
        #[cfg(unix)]
        if let Some(c) = self.lv.as_mut().and_then(|l| l.cs.as_mut()) {
            c.int();
            self.busy = false;
        }
        self.ctrl("int", json!({"subtype": "interrupt"}));
        self.ldeny("The user interrupted.");
        if self.ask.is_some() {
            self.lanswer('n');
        }
        if self.qa.is_some() {
            self.qdone(/* ok = */ false);
        }
        for b in self.bs.iter_mut() {
            if let B::Tl(t) = b
                && t.st == St::Run
            {
                t.st = St::Err;
                t.t1 = self.t;
                t.sum = "interrupted".into();
            }
        }
        self.sb = None;
        if self.ldead() {
            self.busy = false;
        }
        self.bs.push(B::Sys("interrupted".into()));
    }

    fn ldead(&mut self) -> bool {
        self.lv
            .as_mut()
            .is_some_and(|l| l.dead || exited(&mut l.ch))
    }

    fn revive(&mut self) -> bool {
        if !self.ldead() {
            return true;
        }
        let sid = self.session_id();
        if sid.is_empty() {
            self.lcmd("clear");
        } else {
            self.lresume(&sid);
        }
        if self.ldead() {
            self.bs.push(B::Sys(
                "claude is not running and could not be restarted".into(),
            ));
            return false;
        }
        true
    }

    fn lgone(&mut self, why: &str) {
        let ids: Vec<String> = self
            .lv
            .as_ref()
            .map(|l| l.cms.iter().map(|c| c.tid.clone()).collect())
            .unwrap_or_default();
        for id in &ids {
            self.cmend(id, why.to_string(), /* err = */ true);
        }
        let now = self.t.max(1);
        for t in self.tasks.iter_mut().filter(|t| t.st == 0) {
            t.st = 3;
            t.t1 = now;
        }
    }

    pub(crate) fn lqa(&mut self, q: Qa, ok: bool) {
        if q.plan {
            let a = q.ans.first().map(|x| x.1.clone()).unwrap_or_default();
            let m = match a.as_str() {
                "yes, auto mode" => Some(3),
                "yes, accept edits" => Some(1),
                "yes, approve edits" => Some(0),
                "yes, bypass permissions" => Some(4),
                _ => None,
            };
            let r = match m {
                Some(i) if ok => {
                    self.mode = i;
                    self.tm = self.t.max(1);
                    if let Some(l) = &mut self.lv {
                        l.args = with_mode(&l.args, PM[i]);
                    }
                    json!({"behavior": "allow", "updatedInput": q.inp, "updatedPermissions": [{"type": "setMode", "mode": PM[i], "destination": "session"}]})
                }
                _ if ok && a != "no, keep planning" => {
                    json!({"behavior": "deny", "message": format!("The user wants to keep planning: {a}")})
                }
                _ => json!({"behavior": "deny", "message": "The user wants to keep planning."}),
            };
            self.send(json!({"type": "control_response", "response": {"subtype": "success", "request_id": q.id, "response": r}}));
            self.lnext();
            return;
        }
        let r = if ok {
            let mut inp = q.inp.clone();
            let m: serde_json::Map<String, Value> =
                q.ans.iter().map(|(a, b)| (a.clone(), json!(b))).collect();
            inp["answers"] = Value::Object(m);
            json!({"behavior": "allow", "updatedInput": inp})
        } else {
            json!({"behavior": "deny", "message": "The user dismissed the question."})
        };
        self.send(json!({"type": "control_response", "response": {"subtype": "success", "request_id": q.id, "response": r}}));
        self.lnext();
    }

    pub(crate) fn lanswer(&mut self, c: char) {
        let Some(i) = self.ask.take() else { return };
        if let B::Ask(a) = &mut self.bs[i] {
            a.ans = Some(c);
        }
        let Some((id, inp, sug)) = self.lv.as_mut().and_then(|l| l.areq.take()) else {
            return;
        };
        let r = match c {
            'n' => json!({"behavior": "deny", "message": "The user denied this action."}),
            'a' => json!({"behavior": "allow", "updatedInput": inp, "updatedPermissions": sug}),
            _ => json!({"behavior": "allow", "updatedInput": inp}),
        };
        self.send(json!({"type": "control_response", "response": {"subtype": "success", "request_id": id, "response": r}}));
        self.lnext();
    }

    pub(crate) fn pump(&mut self) {
        let evs: Vec<Value> = match &self.lv {
            Some(l) => l.rx.try_iter().collect(),
            None => return,
        };
        for e in evs {
            self.ev(e);
        }
        let bev: Vec<Value> = match self.lv.as_ref().and_then(|l| l.brx.as_ref()) {
            Some(r) => r.try_iter().collect(),
            None => vec![],
        };
        for e in bev {
            self.bev(e);
        }
        self.cmpoll();
        #[cfg(unix)]
        self.cspoll();
    }

    #[cfg(unix)]
    fn kmsubmit(&mut self, s: String) {
        if let Some(c) = self.lv.as_mut().and_then(|l| l.cs.as_mut())
            && c.ask
        {
            c.key(&s);
            self.bs.push(B::Sys(format!("answered  {}", s.trim())));
            return;
        }
        let im: Vec<(&'static str, Vec<u8>)> = self
            .content(&s)
            .unwrap_or_default()
            .into_iter()
            .map(|(m, b)| (m, b.to_vec()))
            .collect();
        let mut txt = self.expand(&s);
        if !im.is_empty() {
            txt = noimg(&txt);
        }
        self.bs.push(B::U(s, self.clock()));
        self.cmsend(&txt, &im);
    }

    #[cfg(unix)]
    fn cmslash(&mut self, r: &str) {
        if let Some(c) = self.lv.as_ref().and_then(|l| l.cs.as_ref())
            && c.busy
        {
            self.toast("code mode is busy, try again when the turn is done");
            return;
        }
        self.bs.push(B::Sys(format!("/{r}")));
        self.cmsend(&format!("/{r}"), &[]);
    }

    #[cfg(unix)]
    fn cmsend(&mut self, txt: &str, im: &[(&'static str, Vec<u8>)]) {
        if !self.busy {
            self.t0 = self.t;
        }
        let im: Vec<(&str, &[u8])> = im.iter().map(|(m, b)| (*m, b.as_slice())).collect();
        let w = self.d7;
        let mode = PM[self.mode];
        let effs = self.effs.clone();
        let cwd = std::env::current_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        let n = self.bs.len();
        let Some(l) = &mut self.lv else { return };
        l.tb = n;
        l.w0 = w;
        if l.cre && l.cs.as_ref().is_some_and(|c| !c.busy) {
            l.cs = None;
        }
        if let Some(c) = &mut l.cs {
            c.send(txt, &im);
            self.busy = true;
            self.sb = None;
            return;
        }
        l.cre = false;
        let mut f: Vec<String> = vec!["--permission-mode".into(), mode.into()];
        if let Some(v) = fval(&l.args, &["--model"]).filter(|v| !v.is_empty()) {
            f.extend(["--model".into(), v]);
        }
        let ef = Some(effs)
            .filter(|v| EFF.contains(&v.as_str()))
            .or_else(|| fval(&l.args, &["--effort"]).filter(|v| !v.is_empty()));
        if let Some(v) = ef {
            f.extend(["--effort".into(), v]);
        }
        let old = Some(l.sid.clone()).filter(|x| {
            !x.is_empty() && std::path::Path::new(&format!("{}/{x}.jsonl", pdir(&cwd))).exists()
        });
        match crate::cm::Sess::start(old.as_deref(), &f, &cwd, txt, &im) {
            Ok(c) => {
                l.sid = c.id.clone();
                l.cs = Some(c);
                self.busy = true;
                self.sb = None;
            }
            Err(e) => {
                self.bs
                    .push(B::Sys(format!("code mode could not start: {e}")));
            }
        }
    }

    #[cfg(unix)]
    fn cspoll(&mut self) {
        let evs = match self.lv.as_mut().and_then(|l| l.cs.as_mut()) {
            Some(c) => c.poll(),
            None => return,
        };
        for e in evs {
            match e {
                crate::cm::Se::Ev(v) => {
                    if v["type"] == "assistant" {
                        for c in v["message"]["content"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default()
                        {
                            match c["type"].as_str().unwrap_or("") {
                                "text" if !sv(&c, "text").trim().is_empty() => {
                                    self.bs.push(B::T(sv(&c, "text")))
                                }
                                "thinking" if !sv(&c, "thinking").trim().is_empty() => {
                                    self.bs.push(B::Th(sv(&c, "thinking")))
                                }
                                _ => {}
                            }
                        }
                    }
                    self.ev(v);
                }
                crate::cm::Se::Done(mut v) => {
                    v["type"] = "result".into();
                    v["result"] = "".into();
                    self.ev(v);
                }
                crate::cm::Se::Out(t) => self
                    .bs
                    .push(B::T(format!("```\n{}\n```", t.replace("```", "'''")))),
                crate::cm::Se::Ask(t) => self.bs.push(B::Sys(format!(
                    "code mode is asking for permission, answer with the option number or n:\n{t}"
                ))),
                crate::cm::Se::Fail(m) => {
                    if let Some(l) = &mut self.lv {
                        l.cs = None;
                    }
                    self.busy = false;
                    self.sb = None;
                    self.bs.push(B::Sys(m));
                }
            }
        }
    }

    #[cfg(unix)]
    pub(crate) fn lcode(&mut self, arg: &str) {
        let on = match arg.trim() {
            "on" => true,
            "off" => false,
            _ => !codemode(),
        };
        setcodemode(on);
        if !on {
            let c = self.lv.as_mut().and_then(|l| l.cs.take());
            if let Some(c) = c {
                let id = c.id.clone();
                let used = c.turns > 0 || c.busy;
                drop(c);
                self.busy = false;
                if used {
                    self.lresume(&id);
                }
            }
        }
        self.toast(if on {
            "code mode  on"
        } else {
            "code mode  off"
        });
    }

    fn creq(&mut self, e: &Value) {
        let r = &e["request"];
        if sv(r, "tool_name") == "AskUserQuestion" {
            let qs: Vec<Qq> = r["input"]["questions"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|x| Qq {
                    q: sv(x, "question"),
                    h: sv(x, "header"),
                    opts: x["options"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .iter()
                        .map(|o| (sv(o, "label"), sv(o, "description")))
                        .collect(),
                    multi: x["multiSelect"] == true,
                })
                .collect();
            let id = sv(e, "request_id");
            if qs.is_empty() {
                self.send(json!({"type": "control_response", "response": {"subtype": "success", "request_id": id, "response": {"behavior": "allow", "updatedInput": r["input"].clone()}}}));
            } else {
                let n = qs[0].opts.len();
                self.qa = Some(Qa {
                    id,
                    inp: r["input"].clone(),
                    qs,
                    i: 0,
                    sel: 0,
                    pick: vec![false; n],
                    ans: vec![],
                    plan: false,
                });
            }
        } else if sv(r, "tool_name") == "ExitPlanMode" {
            let plan = sv(&r["input"], "plan");
            if !plan.trim().is_empty() {
                self.bs.push(B::T(plan.trim().to_string()));
            }
            let opts = vec![
                (
                    "yes, auto mode".to_string(),
                    "Claude works on its own, the classifier checks risky steps".to_string(),
                ),
                (
                    "yes, accept edits".to_string(),
                    "edits go through, commands still ask".to_string(),
                ),
                (
                    "yes, approve edits".to_string(),
                    "you approve each edit and command".to_string(),
                ),
                (
                    "yes, bypass permissions".to_string(),
                    "no questions at all".to_string(),
                ),
                ("no, keep planning".to_string(), String::new()),
            ];
            let id = sv(e, "request_id");
            self.qa = Some(Qa {
                id,
                inp: r["input"].clone(),
                qs: vec![Qq {
                    q: "Ready to code?".into(),
                    h: "plan".into(),
                    opts,
                    multi: false,
                }],
                i: 0,
                sel: 0,
                pick: vec![false; 5],
                ans: vec![],
                plan: true,
            });
        } else {
            let name = sv(r, "tool_name");
            let t = mk(&name, &r["input"]);
            let cmd = if t.a.is_empty() {
                t.nm.clone()
            } else {
                format!("{}  {}", t.nm, t.a)
            };
            self.bs.push(B::Ask(Ask { cmd, ans: None }));
            self.ask = Some(self.bs.len() - 1);
            if let Some(l) = &mut self.lv {
                l.areq = Some((
                    sv(e, "request_id"),
                    r["input"].clone(),
                    r.get("permission_suggestions")
                        .cloned()
                        .unwrap_or(json!([])),
                ));
            }
        }
    }

    fn lnext(&mut self) {
        while self.ask.is_none() && self.qa.is_none() {
            let Some(e) = self.lv.as_mut().and_then(|l| l.pq.pop_front()) else {
                return;
            };
            self.creq(&e);
        }
    }

    fn lcancel(&mut self, id: &str) {
        if let Some(l) = &mut self.lv {
            l.pq.retain(|x| sv(x, "request_id") != id);
        }
        if self
            .lv
            .as_ref()
            .and_then(|l| l.areq.as_ref())
            .is_some_and(|a| a.0 == id)
        {
            if let Some(l) = &mut self.lv {
                l.areq = None;
            }
            if let Some(i) = self.ask.take()
                && let Some(B::Ask(a)) = self.bs.get_mut(i)
            {
                a.ans = Some('n');
            }
        }
        if self.qa.as_ref().is_some_and(|q| q.id == id) {
            self.qa = None;
            self.bs.push(B::Sys("question withdrawn".into()));
        }
        self.lnext();
    }

    fn ldeny(&mut self, why: &str) {
        let ids: Vec<String> = self
            .lv
            .as_mut()
            .map(|l| l.pq.drain(..).map(|x| sv(&x, "request_id")).collect())
            .unwrap_or_default();
        for id in ids {
            self.send(json!({"type": "control_response", "response": {"subtype": "success", "request_id": id, "response": {"behavior": "deny", "message": why}}}));
        }
    }

    fn mres(&mut self, rid: &str, m: Value) {
        self.send(json!({"type": "control_response", "response": {"subtype": "success", "request_id": rid, "response": {"mcp_response": m}}}));
    }

    fn mcp(&mut self, e: &Value) {
        let rid = sv(e, "request_id");
        let r = &e["request"];
        let m = &r["message"];
        let mid = m.get("id").cloned().unwrap_or(json!(0));
        let ok = |v: Value| json!({"jsonrpc": "2.0", "id": mid.clone(), "result": v});
        if sv(r, "server_name") != crate::cm::SRV {
            self.mres(&rid, json!({"jsonrpc": "2.0", "id": mid.clone(), "error": {"code": -32601, "message": "unknown server"}}));
            return;
        }
        match sv(m, "method").as_str() {
            "initialize" => {
                let pv = m["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18").to_string();
                self.mres(&rid, ok(json!({"protocolVersion": pv, "capabilities": {"tools": {}}, "serverInfo": {"name": crate::cm::SRV, "version": env!("CARGO_PKG_VERSION")}})));
            }
            "tools/list" => self.mres(&rid, ok(json!({"tools": crate::cm::tools()}))),
            "tools/call" => self.cmcall(rid, mid, &m["params"]),
            "notifications/cancelled" => {
                let q = m["params"]["requestId"].clone();
                let gone: Vec<String> = self
                    .lv
                    .as_ref()
                    .map(|l| l.cms.iter().filter(|c| c.mid == q).map(|c| c.tid.clone()).collect())
                    .unwrap_or_default();
                if let Some(l) = &mut self.lv {
                    l.cms.retain(|c| c.mid != q);
                }
                let now = self.t.max(1);
                for t in self.tasks.iter_mut().filter(|t| gone.contains(&t.id)) {
                    t.st = 3;
                    t.t1 = now;
                }
                self.mres(&rid, json!({"jsonrpc": "2.0", "id": 0, "result": {}}));
            }
            x if x.starts_with("notifications/") => self.mres(&rid, json!({"jsonrpc": "2.0", "id": 0, "result": {}})),
            _ => self.mres(&rid, json!({"jsonrpc": "2.0", "id": mid.clone(), "error": {"code": -32601, "message": "method not found"}})),
        }
    }

    fn cmcall(&mut self, rid: String, mid: Value, p: &Value) {
        let fail = |t: String| json!({"jsonrpc": "2.0", "id": mid.clone(), "result": {"content": [{"type": "text", "text": t}], "isError": true}});
        if sv(p, "name") != crate::cm::TOOL {
            self.mres(&rid, fail(format!("unknown tool {}", sv(p, "name"))));
            return;
        }
        let task = sv(&p["arguments"], "task");
        if task.trim().is_empty() {
            self.mres(&rid, fail("task is empty".into()));
            return;
        }
        let model = sv(&p["arguments"], "model");
        let mode = match self.mode {
            1 => "acceptEdits",
            3 => "auto",
            4 => "bypassPermissions",
            _ => "default",
        };
        let cwd = std::env::current_dir()
            .map(|d| d.to_string_lossy().to_string())
            .unwrap_or_else(|_| ".".into());
        let run = match crate::cm::Run::start(&task, Some(model.as_str()), mode, &cwd) {
            Ok(r) => r,
            Err(e) => {
                self.mres(&rid, fail(format!("could not start the code agent: {e}")));
                return;
            }
        };
        let used: Vec<String> = self
            .tasks
            .iter()
            .filter(|t| t.kind == 4)
            .map(|t| t.tool.clone())
            .collect();
        let tu = self
            .lv
            .as_ref()
            .and_then(|l| {
                l.tm.iter()
                    .filter(|(k, i)| {
                        !used.contains(k)
                            && matches!(self.bs.get(**i), Some(B::Tl(t)) if t.nm == "code agent" && t.st == St::Run)
                    })
                    .max_by_key(|(_, i)| **i)
                    .map(|(k, _)| k.clone())
            })
            .unwrap_or_default();
        let tid = format!("cm-{rid}");
        self.tasks.push(Task {
            id: tid.clone(),
            kind: 4,
            desc: one(&task, 200),
            t0: self.t.max(1),
            tool: tu,
            ..Default::default()
        });
        if let Some(l) = &mut self.lv {
            l.cms.push(Cmr { rid, mid, run, tid });
        }
    }

    fn cmpoll(&mut self) {
        let mut evs = vec![];
        if let Some(l) = &mut self.lv {
            for c in &mut l.cms {
                for e in c.run.poll() {
                    evs.push((c.tid.clone(), c.run.tools, e));
                }
            }
        }
        for (tid, n, e) in evs {
            let tu = self
                .tasks
                .iter()
                .find(|t| t.id == tid)
                .map(|t| t.tool.clone())
                .unwrap_or_default();
            if let Some(t) = self.tasks.iter_mut().find(|t| t.id == tid) {
                t.tools = n;
            }
            match e {
                crate::cm::Ev::Act(a) => {
                    if tu.is_empty() {
                        if let Some(t) = self.tasks.iter_mut().find(|t| t.id == tid) {
                            t.acts.push(one(&a, 200));
                            if t.acts.len() > 50 {
                                t.acts.remove(0);
                            }
                            t.last = one(&a, 200);
                        }
                    } else {
                        self.subact(&tu, a);
                    }
                }
                crate::cm::Ev::Done(x) => self.cmend(&tid, x, /* err = */ false),
                crate::cm::Ev::Fail(x) => self.cmend(&tid, x, /* err = */ true),
            }
        }
    }

    fn cmend(&mut self, tid: &str, x: String, err: bool) {
        let Some(c) = self.lv.as_mut().and_then(|l| {
            let i = l.cms.iter().position(|c| c.tid == tid)?;
            Some(l.cms.remove(i))
        }) else {
            return;
        };
        let now = self.t.max(1);
        if let Some(t) = self.tasks.iter_mut().find(|t| t.id == tid) {
            t.st = if err { 2 } else { 1 };
            t.t1 = now;
            t.last = one(x.lines().next().unwrap_or(""), 200);
            t.out = x.clone();
        }
        let m = json!({"jsonrpc": "2.0", "id": c.mid, "result": {"content": [{"type": "text", "text": x}], "isError": err}});
        self.mres(&c.rid, m);
    }

    fn bev(&mut self, e: Value) {
        let Some(b) = &mut self.btw else { return };
        match e["type"].as_str().unwrap_or("") {
            "stream_event" => {
                let d = &e["event"]["delta"];
                if d["type"] == "text_delta" {
                    b.full.push_str(d["text"].as_str().unwrap_or(""));
                }
            }
            "result" => {
                if b.full.is_empty() {
                    b.full = e["result"].as_str().unwrap_or("(no answer)").to_string();
                }
                b.fin = true;
            }
            "_eof" => {
                b.fin = true;
                if let Some(mut c) = self.lv.as_mut().and_then(|l| l.bch.take()) {
                    reap(&mut c);
                }
            }
            _ => {}
        }
    }

    fn ev(&mut self, e: Value) {
        let ty = e["type"].as_str().unwrap_or("").to_string();
        if let Some(p) = e.get("parent_tool_use_id").and_then(|v| v.as_str()) {
            let mut p = p.to_string();
            if let Some(r) = self.lv.as_ref().and_then(|l| l.sm.get(&p).cloned()) {
                p = r;
            }
            if e["type"] == "assistant" {
                for c in e["message"]["content"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                {
                    match c["type"].as_str().unwrap_or("") {
                        "tool_use" => {
                            let n = sv(&c, "name");
                            if matches!(n.as_str(), "Task" | "Agent") {
                                let id = sv(&c, "id");
                                if let Some(l) = &mut self.lv {
                                    l.sm.insert(id, p.clone());
                                }
                            }
                            let t = mk(&n, &c["input"]);
                            self.subact(&p, format!("{} {}", t.nm, t.a).trim().to_string());
                        }
                        "text" => self.subtxt(&p, &sv(&c, "text")),
                        _ => {}
                    }
                }
            }
            return;
        }
        match ty.as_str() {
            "system" => match e["subtype"].as_str().unwrap_or("") {
                "bridge_state" => match e["state"].as_str().unwrap_or("") {
                    "connected" => self.toast("remote control  connected"),
                    "reconnecting" => self.toast("remote control  reconnecting…"),
                    "failed" | "disconnected" | "ended" | "off" | "policy_disabled" => {
                        if let Some(l) = &mut self.lv {
                            l.rc = false;
                        }
                        self.toast(format!("remote control  {}", sv(&e, "state")));
                    }
                    _ => {}
                },
                "init" => {
                    let sid = sv(&e, "session_id");
                    let cwd = sv(&e, "cwd");
                    let (rs, ld, lb) = self
                        .lv
                        .as_ref()
                        .map(|l| {
                            (
                                resumes(&l.args) && !l.args.iter().any(|x| x == "--fork-session"),
                                l.ld.clone(),
                                l.lb,
                            )
                        })
                        .unwrap_or_default();
                    if let Some(l) = &mut self.lv {
                        l.sid = sid.clone();
                    }
                    if !self.proj.is_empty() {
                        crate::proj::save_session(&sid, &self.proj);
                    }
                    if rs && !sid.is_empty() && ld != sid {
                        let ok =
                            std::path::Path::new(&format!("{}/{sid}.jsonl", pdir(&cwd))).exists();
                        if ok && !ld.is_empty() && self.bs.len() == lb {
                            self.bs.clear();
                            if let Some(l) = &mut self.lv {
                                l.tm.clear();
                                l.uid.clear();
                            }
                            self.load(&sid, &cwd);
                        } else if ok && ld.is_empty() {
                            self.load(&sid, &cwd);
                        }
                    }
                    if let Some(l) = &mut self.lv {
                        l.ld = sid.clone();
                    }
                    let m = sv(&e, "model");
                    if let Some(i) = MID_ALL.iter().position(|x| m.starts_with(x.0)) {
                        self.model = i;
                    }
                    self.mname = mnm(&m);
                    let pm = sv(&e, "permissionMode");
                    if let Some(i) = PM.iter().position(|x| *x == pm) {
                        self.mode = i;
                    }
                }
                "compact_boundary" => self.bs.push(B::Sys("conversation compacted".into())),
                "local_command_output" => {
                    let c = strip(&sv(&e, "content"));
                    if !c.trim().is_empty() {
                        self.bs.push(B::T(c.trim().to_string()));
                    }
                }
                "api_retry" | "api_error" => {
                    let (at, mx) = (
                        e["attempt"]
                            .as_u64()
                            .or(e["retry_attempt"].as_u64())
                            .unwrap_or(0),
                        e["max_retries"].as_u64().unwrap_or(0),
                    );
                    let ms = e["retry_delay_ms"]
                        .as_u64()
                        .or(e["retry_in_ms"].as_u64())
                        .unwrap_or(0);
                    let st = e["error_status"].as_u64().or(e["error"]["status"].as_u64());
                    let why = match st {
                        Some(429) => "rate limited".to_string(),
                        Some(529) => "overloaded".to_string(),
                        Some(s) => format!("error {s}"),
                        None => "connection error".to_string(),
                    };
                    self.retry = Some((
                        format!("{why}  ·  attempt {at}/{mx}"),
                        self.t + ms * 30 / 1000,
                    ));
                }
                "model_fallback" => {
                    let c = sv(&e, "content");
                    let f = sv(&e, "fallback_model");
                    self.bs.push(B::Sys(if c.is_empty() {
                        format!(
                            "switched to {} ({})",
                            mnm(&f),
                            sv(&e, "trigger").replace('_', " ")
                        )
                    } else {
                        one(&c, 200)
                    }));
                }
                "notification" => {
                    let t = sv(&e, "text");
                    if !t.is_empty() {
                        self.toast(one(&t, 60));
                    }
                }
                "permission_denied" => {
                    let r = sv(&e, "decision_reason_type");
                    let t = mk(&sv(&e, "tool_name"), &Value::Null);
                    self.bs.push(B::Sys(format!(
                        "{} denied{}",
                        t.nm,
                        if r.is_empty() {
                            String::new()
                        } else {
                            format!(" by {r}")
                        }
                    )));
                }
                "session_title_changed" => self.stitle = one(&sv(&e, "title"), 80),
                "hook_started" => {
                    let id = sv(&e, "hook_id");
                    let now = self.t;
                    self.hooks.retain(|h| h.0 != id);
                    self.hooks.push((id, sv(&e, "hook_event"), now));
                }
                "hook_response" => {
                    let id = sv(&e, "hook_id");
                    self.hooks.retain(|h| h.0 != id);
                    let code = e["exit_code"].as_i64().unwrap_or(0);
                    if sv(&e, "outcome") == "error" || code == 2 {
                        let er = strip(&sv(&e, "stderr"));
                        let er = er
                            .lines()
                            .find(|l| !l.trim().is_empty())
                            .unwrap_or("")
                            .to_string();
                        self.bs.push(B::Sys(format!(
                            "hook {} {}{}",
                            sv(&e, "hook_event"),
                            if code == 2 { "blocked" } else { "failed" },
                            if er.is_empty() {
                                String::new()
                            } else {
                                format!(": {}", one(&er, 120))
                            }
                        )));
                    }
                }
                "stop_hook_summary" => {
                    let errs: Vec<String> = e["hook_errors"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|x| x.as_str().map(|s| one(s, 120)))
                        .collect();
                    if e["prevented_continuation"] == true {
                        self.bs.push(B::Sys(format!(
                            "stop hook kept going{}",
                            errs.first().map(|x| format!(": {x}")).unwrap_or_default()
                        )));
                    } else if let Some(x) = errs.first() {
                        self.bs.push(B::Sys(format!("stop hook error: {x}")));
                    }
                }
                "task_started" => {
                    let id = sv(&e, "task_id");
                    let ty = sv(&e, "task_type");
                    let kind = match ty.as_str() {
                        "local_bash" => 0,
                        t if t.starts_with("monitor") => 1,
                        t if t.contains("workflow") => 3,
                        _ => 2,
                    };
                    let name = sv(&e, "workflow_name");
                    let mut desc = sv(&e, "description");
                    if desc.is_empty() {
                        desc = name.clone();
                    }
                    let now = self.t.max(1);
                    let tool = sv(&e, "tool_use_id");
                    match self.tasks.iter_mut().find(|t| t.id == id) {
                        Some(t) => {
                            // a restart runs again: fresh start time, no old end time
                            t.desc = one(&desc, 200);
                            t.st = 0;
                            t.t0 = now;
                            t.t1 = 0;
                        }
                        None => self.tasks.push(Task {
                            id,
                            kind,
                            desc: one(&desc, 200),
                            t0: now,
                            tool,
                            name: one(&name, 60),
                            ..Default::default()
                        }),
                    }
                }
                "task_progress" => {
                    let id = sv(&e, "task_id");
                    if let Some(t) = self.tasks.iter_mut().find(|t| t.id == id) {
                        let s = sv(&e, "summary");
                        let l = sv(&e, "last_tool_name");
                        if !s.is_empty() {
                            t.last = one(&s, 200);
                        } else if !l.is_empty() {
                            t.last = l;
                        }
                        t.tools = e["usage"]["tool_uses"].as_u64().unwrap_or(t.tools);
                        t.toks = e["usage"]["total_tokens"].as_u64().unwrap_or(t.toks);
                        let mut ph = String::new();
                        for r in e["workflow_progress"]
                            .as_array()
                            .map(|v| v.as_slice())
                            .unwrap_or(&[])
                        {
                            if r["type"] != "workflow_agent" {
                                continue;
                            }
                            let ix = r["index"].as_u64().unwrap_or(0);
                            let n = match r["state"].as_str().unwrap_or("") {
                                "done" => 1,
                                "error" => 2,
                                _ => 0,
                            };
                            if n == 0 {
                                ph = sv(r, "phaseTitle");
                            }
                            match t.wf.iter_mut().find(|x| x.0 == ix) {
                                Some(x) => x.1 = x.1.max(n),
                                None => t.wf.push((ix, n)),
                            }
                        }
                        if !ph.is_empty() {
                            t.phase = one(&ph, 80);
                        }
                    }
                }
                "task_updated" | "task_notification" => {
                    let id = sv(&e, "task_id");
                    let st = if e["subtype"] == "task_updated" {
                        sv(&e["patch"], "status")
                    } else {
                        sv(&e, "status")
                    };
                    let now = self.t.max(1);
                    if let Some(t) = self.tasks.iter_mut().find(|t| t.id == id) {
                        let n = match st.as_str() {
                            "" => t.st,
                            "running" | "pending" => 0,
                            "completed" | "done" | "success" => 1,
                            "failed" | "error" => 2,
                            _ => 3,
                        };
                        if n != 0 && t.st == 0 {
                            t.t1 = now;
                        }
                        t.st = n;
                        let s = sv(&e, "summary");
                        if !s.is_empty() {
                            t.last = one(&s, 200);
                        }
                        let d = sv(&e["patch"], "description");
                        if !d.is_empty() {
                            t.desc = one(&d, 200);
                        }
                    }
                }
                _ => {}
            },
            "stream_event" => {
                self.retry = None;
                self.se(&e["event"])
            }
            "assistant" if e["local_command_outcome"]["kind"] == "unavailable_headless" => {
                let tb = self.lv.as_ref().map(|l| l.tb).unwrap_or(0);
                let c = self
                    .bs
                    .iter()
                    .skip(tb.saturating_sub(1))
                    .rev()
                    .find_map(|b| match b {
                        B::Sys(x) => x.strip_prefix('/').map(str::to_string),
                        _ => None,
                    });
                if let Some(c) = c {
                    learn_tty(c.split(' ').next().unwrap_or(""));
                    self.ext = Some(c);
                }
            }
            "assistant" => {
                // the model that really answered; keeps the name on screen true whatever changed it
                let m = sv(&e["message"], "model");
                if e["parent_tool_use_id"].is_null() && m.starts_with("claude-") {
                    if let Some(i) = MID_ALL.iter().position(|x| m.starts_with(x.0)) {
                        self.model = i;
                    }
                    self.mname = mnm(&m);
                }
                for c in e["message"]["content"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                {
                    if c["type"] == "tool_use" {
                        self.tuse(&c);
                    }
                }
            }
            "user" => {
                let c = &e["message"]["content"];
                let txt = c.is_string()
                    || c.as_array()
                        .is_some_and(|a| a.iter().any(|x| x["type"] == "text"));
                // a message typed in claude.ai or the app while remote control is on: replayed
                // like our own, but with an origin
                if txt && e["origin"]["kind"] == "human" && e["isSynthetic"] != true {
                    let t = if let Some(t) = c.as_str() {
                        t.to_string()
                    } else {
                        c.as_array()
                            .map(|a| {
                                a.iter()
                                    .filter(|x| x["type"] == "text")
                                    .filter_map(|x| x["text"].as_str())
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            })
                            .unwrap_or_default()
                    };
                    if !t.trim().is_empty() && !t.trim_start().starts_with('<') {
                        self.bs.push(B::U(t, self.clock()));
                    }
                }
                if txt {
                    let u = sv(&e, "uuid");
                    if !u.is_empty()
                        && let Some(i) = self.bs.iter().rposition(|b| matches!(b, B::U(..)))
                        && let Some(l) = &mut self.lv
                    {
                        l.uid.entry(i).or_insert(u);
                    }
                }
                if let Some(a) = e["message"]["content"].as_array() {
                    for c in a.clone() {
                        if c["type"] == "tool_result" {
                            self.tres(&c, &e["tool_use_result"]);
                        }
                    }
                }
            }
            "control_request" => {
                let r = &e["request"];
                if r["subtype"] == "mcp_message" {
                    self.mcp(&e);
                } else if r["subtype"] == "can_use_tool" {
                    if self.ask.is_some() || self.qa.is_some() {
                        if let Some(l) = &mut self.lv {
                            l.pq.push_back(e.clone());
                        }
                    } else {
                        self.creq(&e);
                    }
                } else {
                    let id = sv(&e, "request_id");
                    self.send(json!({"type": "control_response", "response": {"subtype": "error", "request_id": id, "error": "unsupported"}}));
                }
            }
            "control_cancel_request" => self.lcancel(&sv(&e, "request_id")),
            "control_response" => {
                let r = &e["response"];
                let id = sv(r, "request_id");
                let p = &r["response"];
                if id.starts_with("init") {
                    self.cinfo = p.clone();
                    if let (Some(l), Some(cs)) = (&mut self.lv, p["commands"].as_array()) {
                        l.cmds = cs
                            .iter()
                            .map(|c| (sv(c, "name"), one(&sv(c, "description"), 60)))
                            .collect();
                    }
                    let ar = self.lv.as_ref().map(|l| l.args.clone()).unwrap_or_default();
                    let want = fval(&ar, &["--model"])
                        .filter(|x| !x.is_empty())
                        .unwrap_or_else(|| "default".into());
                    if let Some(ms) = p["models"].as_array() {
                        let v: Vec<(String, String, String, Vec<String>)> = ms
                            .iter()
                            .filter(|m| m["disabled"] != true)
                            .map(|m| {
                                (
                                    sv(m, "value"),
                                    sv(m, "displayName"),
                                    sv(m, "description"),
                                    m["supportedEffortLevels"]
                                        .as_array()
                                        .cloned()
                                        .unwrap_or_default()
                                        .iter()
                                        .filter_map(|x| x.as_str().map(str::to_string))
                                        .collect(),
                                )
                            })
                            .collect();
                        if !v.is_empty() {
                            let mut v = v;
                            for (id, d) in MID_ALL.iter() {
                                if !v.iter().any(|m| m.0 == *id || m.1 == *d) {
                                    v.push((
                                        id.to_string(),
                                        d.to_string(),
                                        String::new(),
                                        EFF.iter().map(|x| x.to_string()).collect(),
                                    ));
                                }
                            }
                            self.models = v;
                        }
                        let m = ms
                            .iter()
                            .find(|m| sv(m, "value") == want)
                            .map(|m| sv(m, "resolvedModel"))
                            .filter(|x| !x.is_empty())
                            .unwrap_or(want.clone());
                        if self.mname == "…" {
                            self.mname = mnm(&m);
                            if let Some(i) = MID_ALL.iter().position(|x| m.starts_with(x.0)) {
                                self.model = i;
                            }
                        }
                    }
                    let pm = sv(p, "current_permission_mode");
                    if let Some(i) = PM.iter().position(|x| *x == pm) {
                        self.mode = i;
                    }
                    self.syncset();
                } else if id.starts_with("mdl-") || id.starts_with("eff-") {
                    self.syncset();
                } else if id.starts_with("smc-") {
                    self.cmcp = p.clone();
                    self.spages();
                } else if id.starts_with("get-") {
                    if p.is_object() {
                        self.cset = p.clone();
                    }
                    let ap = &p["applied"];
                    let ef = sv(ap, "effort");
                    if !ef.is_empty() {
                        self.effs = ef;
                    }
                    let m = sv(ap, "model");
                    if m.starts_with("claude-") {
                        if let Some(i) = MID_ALL.iter().position(|x| m.starts_with(x.0)) {
                            self.model = i;
                        }
                        self.mname = mnm(&m);
                    }
                    self.spages();
                } else if id.starts_with("rwf") {
                    let n = p["filesChanged"]
                        .as_array()
                        .map(|x| x.len())
                        .or_else(|| p["files_changed"].as_array().map(|x| x.len()));
                    match n {
                        Some(n) => self.toast(format!("restored {n} files")),
                        None if r["subtype"] == "error" => {
                            self.toast(format!("files not restored  {}", one(&sv(r, "error"), 40)))
                        }
                        None => self.toast("files restored"),
                    }
                    if let Some((i, conv)) = self.lv.as_mut().and_then(|l| l.rwp.take())
                        && conv
                    {
                        self.rconv(i);
                    }
                } else if let Some(r) = id.strip_prefix("tko") {
                    let i: usize = r
                        .split('-')
                        .next()
                        .and_then(|x| x.parse().ok())
                        .unwrap_or(usize::MAX);
                    let o = p["output"]
                        .as_str()
                        .map(str::to_string)
                        .or_else(|| {
                            p.as_object().and_then(|m| {
                                m.values().find_map(|v| v.as_str().map(str::to_string))
                            })
                        })
                        .unwrap_or_default();
                    if let Some(t) = self.tasks.get_mut(i) {
                        t.out = strip(&o);
                    }
                } else if id.starts_with("fsg") {
                    self.fsug = p["suggestions"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .iter()
                        .map(|x| sv(x, "path"))
                        .filter(|x| !x.is_empty())
                        .take(12)
                        .collect();
                    self.ms = 0;
                } else if id.starts_with("mcs") {
                    let rows: Vec<(String, String, String)> = p["mcpServers"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .iter()
                        .map(|x| {
                            let st = sv(x, "status");
                            let er = sv(x, "error");
                            let n = x["tools"].as_array().map(|t| t.len()).unwrap_or(0);
                            let r = if st == "connected" && n > 0 {
                                format!("{n} tools  connected")
                            } else if !er.is_empty() {
                                format!("{st}  {}", one(&er, 40))
                            } else {
                                st
                            };
                            (sv(x, "name"), r, sv(x, "name"))
                        })
                        .collect();
                    if let Some(k) = &mut self.pk
                        && k.kind == 2
                    {
                        k.sel = k.sel.min(rows.len().saturating_sub(1));
                        k.items = rows;
                    }
                } else if id.starts_with("mcr") || id.starts_with("mct") {
                    if r["subtype"] == "error" {
                        self.toast(one(&sv(r, "error"), 60));
                    }
                    self.ctrl("mcs", json!({"subtype": "mcp_status"}));
                } else if id.starts_with("dif") {
                    let d = p["diff"].clone();
                    let rows: Vec<(String, String, String)> = d["perFileStats"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .iter()
                        .map(|x| {
                            let st = sv(x, "status");
                            let r = if x["isBinary"] == true {
                                "binary".to_string()
                            } else {
                                format!(
                                    "+{} -{}",
                                    x["added"].as_u64().unwrap_or(0),
                                    x["removed"].as_u64().unwrap_or(0)
                                )
                            };
                            let path = sv(x, "path");
                            let label = if x["isUntracked"] == true {
                                format!("{path}  new")
                            } else if !st.is_empty() && st != "modified" {
                                format!("{path}  {st}")
                            } else {
                                path.clone()
                            };
                            (label, r, path)
                        })
                        .collect();
                    let s = &d["stats"];
                    if let Some(k) = &mut self.pk
                        && k.kind == 3
                    {
                        k.title = format!(
                            "diff  {} files  +{} -{}",
                            s["filesCount"].as_u64().unwrap_or(0),
                            s["linesAdded"].as_u64().unwrap_or(0),
                            s["linesRemoved"].as_u64().unwrap_or(0)
                        );
                        k.items = rows;
                    }
                    if r["subtype"] == "error" {
                        self.toast(one(&sv(r, "error"), 60));
                    }
                    self.diff = Some(d);
                } else if id.starts_with("rcn") {
                    if r["subtype"] == "error" {
                        self.toast(format!("remote control  {}", one(&sv(r, "error"), 60)));
                    } else {
                        if let Some(l) = &mut self.lv {
                            l.rc = true;
                        }
                        let u = sv(p, "session_url");
                        self.bs.push(B::Sys(if u.is_empty() {
                            "remote control on".into()
                        } else {
                            format!("remote control on  {u}")
                        }));
                        self.toast("remote control  on");
                    }
                } else if id.starts_with("rcf") {
                    if r["subtype"] == "error" {
                        self.toast(format!("remote control  {}", one(&sv(r, "error"), 60)));
                    } else {
                        self.bs.push(B::Sys("remote control off".into()));
                    }
                } else if id.starts_with("stp") {
                    if r["subtype"] == "error" {
                        self.toast(format!("not stopped  {}", one(&sv(r, "error"), 40)));
                    }
                } else if id.starts_with("ctx") {
                    let t = p["totalTokens"].as_f64().unwrap_or(0.0);
                    let m = p["maxTokens"].as_f64().unwrap_or(0.0);
                    #[cfg(unix)]
                    let t = self
                        .lv
                        .as_ref()
                        .and_then(|l| l.cs.as_ref())
                        .filter(|c| c.tok > 0 && codemode())
                        .map_or(t, |c| c.tok as f64);
                    if m > 0.0 {
                        self.ctx = (t / m * 100.0) as f32;
                    }
                } else if id.starts_with("usg") {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0);
                    let l = if r["subtype"] == "error" {
                        vec![('r', one(&sv(r, "error"), 80))]
                    } else {
                        crate::usage::lines(p, now)
                    };
                    if let Some(k) = &mut self.pk
                        && k.kind == 5
                    {
                        k.pages[2] = l;
                    }
                    let rl = &p["rate_limits"];
                    if let Some(u) = rl["five_hour"]["utilization"].as_f64() {
                        self.h5 = u as f32;
                    }
                    if let Some(u) = rl["seven_day"]["utilization"].as_f64() {
                        self.d7 = u as f32;
                    }
                } else if id.starts_with("use") {
                    let rl = &p["rate_limits"];
                    if let Some(u) = rl["five_hour"]["utilization"].as_f64() {
                        self.h5 = u as f32;
                    }
                    if let Some(u) = rl["seven_day"]["utilization"].as_f64() {
                        self.d7 = u as f32;
                    }
                }
            }
            "prompt_suggestion" => {
                let x = sv(&e, "suggestion");
                if !x.trim().is_empty() && self.inp.is_empty() {
                    self.sug = Some(x.trim().to_string());
                }
            }
            "rate_limit_event" => {
                let i = &e["rate_limit_info"];
                if let Some(u) = i["utilization"].as_f64() {
                    match i["rateLimitType"].as_str().unwrap_or("") {
                        "five_hour" => self.h5 = (u * 100.0) as f32,
                        "seven_day" => self.d7 = (u * 100.0) as f32,
                        _ => {}
                    }
                }
            }
            "result" => {
                self.busy = false;
                self.sb = None;
                self.syncset();
                let tb = self.lv.as_ref().map(|l| l.tb).unwrap_or(0);
                let txt = sv(&e, "result");
                let quiet = !self
                    .bs
                    .iter()
                    .skip(tb)
                    .any(|b| matches!(b, B::T(_) | B::Tl(_)));
                if self.ext.is_some() {
                    // the "isn't available" notice: the command runs in interactive Claude Code instead
                } else if (quiet || e["is_error"] == true) && !txt.trim().is_empty() {
                    self.bs.push(B::T(txt));
                } else if txt.trim().is_empty()
                    && let Some(x) = rerr(&e)
                {
                    self.bs.push(B::Sys(x));
                }
                for b in self.bs.iter_mut() {
                    if let B::Tl(t) = b
                        && t.st == St::Run
                    {
                        t.st = St::Ok;
                        t.t1 = self.t;
                    }
                }
                let tot = e["total_cost_usd"].as_f64().unwrap_or(0.0);
                let u = &e["usage"];
                // cache reads repeat the whole context on every call, so they are shown apart
                let n = |k: &str| u[k].as_u64().unwrap_or(0);
                let cached = n("cache_read_input_tokens");
                let tok = n("input_tokens") + n("cache_creation_input_tokens") + n("output_tokens");
                let secs = e["duration_ms"].as_f64().unwrap_or(0.0) as f32 / 1000.0;
                let (c0, w0) = self.lv.as_ref().map(|l| (l.c0, l.w0)).unwrap_or((0.0, 0.0));
                let dw = if w0 >= 0.0 { self.d7 - w0 } else { 0.0 };
                if tok + cached > 0 {
                    let usd = if e["total_cost_usd"].is_null() {
                        -1.0
                    } else {
                        (tot - c0).max(0.0)
                    };
                    let mut r = rcfmt(secs, tok, cached, usd, dw);
                    let ne = self.tedits();
                    if ne > 0 {
                        r += &format!("  ·  {ne} edit{}", if ne == 1 { "" } else { "s" });
                    }
                    self.bs.push(B::Rc(r, self.t.max(1)));
                }
                if let Some(l) = &mut self.lv
                    && tot > 0.0
                {
                    l.c0 = tot;
                }
                self.ctrl("ctx", json!({"subtype": "get_context_usage"}));
                self.ctrl("use", json!({"subtype": "get_usage"}));
            }
            "_eof" => {
                self.busy = false;
                if let Some(l) = &mut self.lv {
                    reap(&mut l.ch);
                    l.dead = true;
                    l.areq = None;
                    l.pq.clear();
                }
                self.lgone("stopped: the Claude session ended");
                if let Some(i) = self.ask.take()
                    && let Some(B::Ask(a)) = self.bs.get_mut(i)
                {
                    a.ans = Some('n');
                }
                self.qa = None;
                self.sb = None;
                self.bs.push(B::Sys("claude exited".into()));
            }
            _ => {}
        }
    }

    fn load(&mut self, sid: &str, cwd: &str) {
        // lint-allow(swallowed-error): a transcript that cannot be read leaves the chat as it is
        let Ok(f) = std::fs::read_to_string(format!("{}/{sid}.jsonl", pdir(cwd))) else {
            return;
        };
        if let Some(l) = &mut self.lv {
            l.ld = sid.to_string();
        }
        let keep = std::mem::take(&mut self.bs);
        for l in f.lines() {
            // lint-allow(swallowed-error): a line that is not JSON is not an event, skip it
            let Ok(o) = serde_json::from_str::<Value>(l) else {
                continue;
            };
            if o["isSidechain"] == true || o["isMeta"] == true {
                continue;
            }
            let c = &o["message"]["content"];
            match o["type"].as_str().unwrap_or("") {
                "user" => match c {
                    Value::String(t) if t.starts_with('<') => {
                        if let Some(x) = t
                            .split("<command-name>")
                            .nth(1)
                            .and_then(|r| r.split('<').next())
                        {
                            self.bs.push(B::Sys(x.to_string()));
                        }
                    }
                    Value::String(t) if t.starts_with("[Request interrupted") => {
                        self.bs.push(B::Sys("interrupted".into()))
                    }
                    Value::String(t) => {
                        self.bs.push(B::U(t.clone(), String::new()));
                        let i = self.bs.len() - 1;
                        let u = sv(&o, "uuid");
                        if let Some(l) = &mut self.lv {
                            l.uid.insert(i, u);
                        }
                    }
                    Value::Array(a) => {
                        for x in a.clone() {
                            match x["type"].as_str().unwrap_or("") {
                                "tool_result" => self.tres(&x, &o["toolUseResult"]),
                                "text" if sv(&x, "text").starts_with("[Request interrupted") => {
                                    self.bs.push(B::Sys("interrupted".into()))
                                }
                                "text" if !sv(&x, "text").starts_with('<') => {
                                    self.bs.push(B::U(sv(&x, "text"), String::new()))
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                },
                "assistant" => {
                    for x in c.as_array().cloned().unwrap_or_default() {
                        match x["type"].as_str().unwrap_or("") {
                            "text" => self.bs.push(B::T(sv(&x, "text"))),
                            "tool_use" => self.tuse(&x),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        for b in self.bs.iter_mut() {
            if let B::Tl(t) = b {
                t.t0 = 0;
                t.t1 = 0;
                if t.st == St::Run {
                    t.st = St::Ok;
                }
            }
        }
        self.bs
            .push(B::Sys(format!("resumed  {}", &sid[..8.min(sid.len())])));
        self.bs.extend(keep);
        let n = self.bs.len();
        if let Some(l) = &mut self.lv {
            l.tb = n;
            l.lb = n;
        }
    }

    pub(crate) fn lrewind(&mut self, i: usize, mode: usize) {
        let u = self.lv.as_ref().and_then(|l| l.uid.get(&i).cloned());
        let Some(u) = u else {
            self.toast("cannot rewind this message");
            return;
        };
        if mode == 1 {
            self.rconv(i);
            return;
        }
        if let Some(l) = &mut self.lv {
            l.rwp = Some((i, mode == 0));
        }
        self.ctrl(
            "rwf",
            json!({"subtype": "rewind_files", "user_message_id": u}),
        );
    }

    fn rconv(&mut self, i: usize) {
        let Some(l) = &self.lv else { return };
        let u = l.uid.get(&i).cloned().unwrap_or_default();
        let sid = l.sid.clone();
        let base = fresh(&l.args);
        let cwd = std::env::current_dir()
            .map(|d| d.to_string_lossy().to_string())
            .unwrap_or_default();
        let par = std::fs::read_to_string(format!("{}/{sid}.jsonl", pdir(&cwd)))
            // lint-allow(swallowed-error): an unreadable transcript aborts the rewind with a toast below
            .ok()
            .and_then(|f| {
                f.lines()
                    .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                    .find(|o| sv(o, "uuid") == u)
                    .map(|o| sv(&o, "parentUuid"))
            });
        let Some(par) = par.or_else(|| sid.is_empty().then(String::new)) else {
            self.toast("rewind failed: the message is not in the session transcript");
            return;
        };
        let mut ex = base.clone();
        if !par.is_empty() && !sid.is_empty() {
            ex.extend([
                "--resume".into(),
                sid.clone(),
                "--resume-session-at".into(),
                par.clone(),
                "--fork-session".into(),
            ]);
        }
        let Ok((ch, inp, rx)) = spawn(&ex) else {
            self.toast("rewind failed");
            return;
        };
        let txt = match self.bs.get(i) {
            Some(B::U(t, _)) => t.clone(),
            _ => String::new(),
        };
        let cmds = l.cmds.clone();
        let uid: HashMap<usize, String> = l
            .uid
            .iter()
            .filter(|(k, _)| **k < i)
            .map(|(k, v)| (*k, v.clone()))
            .collect();
        self.lgone("stopped: the conversation was rewound");
        self.lv = Some(Lv {
            inp,
            rx,
            ch,
            rid: 0,
            tm: HashMap::new(),
            sm: HashMap::new(),
            bm: HashMap::new(),
            areq: None,
            pq: VecDeque::new(),
            dead: false,
            ld: sid.clone(),
            lb: 0,
            sid: if par.is_empty() { String::new() } else { sid },
            args: base,
            brx: None,
            bch: None,
            tb: 0,
            uid,
            rwp: None,
            rc: false,
            c0: 0.0,
            w0: -1.0,
            cmds,
            cms: vec![],
            #[cfg(unix)]
            cs: None,
            cre: false,
        });
        self.bs.truncate(i);
        self.ask = None;
        self.qa = None;
        self.sb = None;
        self.busy = false;
        self.inp = txt;
        self.cur = self.inp.chars().count();
        self.ctrl("init", init());
        self.toast("rewound");
    }

    fn se(&mut self, ev: &Value) {
        let idx = ev["index"].as_u64().unwrap_or(0);
        match ev["type"].as_str().unwrap_or("") {
            "message_start" => {
                if let Some(l) = &mut self.lv {
                    l.bm.clear();
                }
                self.busy = true;
            }
            "content_block_start" => {
                let cb = &ev["content_block"];
                let b = match cb["type"].as_str().unwrap_or("") {
                    "text" => B::T(String::new()),
                    "thinking" | "redacted_thinking" => B::Th(String::new()),
                    "tool_use" => {
                        let mut t = mk(&sv(cb, "name"), &json!({}));
                        t.t0 = self.t.max(1);
                        let id = sv(cb, "id");
                        self.bs.push(B::Tl(t));
                        let i = self.bs.len() - 1;
                        if let Some(l) = &mut self.lv {
                            l.tm.insert(id, i);
                            l.bm.insert(idx, i);
                        }
                        self.sel = Some(i);
                        return;
                    }
                    _ => return,
                };
                self.bs.push(b);
                let i = self.bs.len() - 1;
                self.sb = Some(i);
                if let Some(l) = &mut self.lv {
                    l.bm.insert(idx, i);
                }
            }
            "content_block_delta" => {
                let Some(i) = self.lv.as_ref().and_then(|l| l.bm.get(&idx).copied()) else {
                    return;
                };
                let d = &ev["delta"];
                let add = match d["type"].as_str().unwrap_or("") {
                    "text_delta" => sv(d, "text"),
                    "thinking_delta" => sv(d, "thinking"),
                    _ => return,
                };
                if let Some(B::T(s) | B::Th(s)) = self.bs.get_mut(i) {
                    s.push_str(&add);
                }
            }
            "content_block_stop" => {
                let i = self.lv.as_ref().and_then(|l| l.bm.get(&idx).copied());
                if i.is_some() && self.sb == i {
                    self.sb = None;
                }
            }
            _ => {}
        }
    }

    fn tuse(&mut self, c: &Value) {
        let id = sv(c, "id");
        let name = sv(c, "name");
        let mut t = mk(&name, &c["input"]);
        if name == "TodoWrite"
            && let Some(ts) = c["input"]["todos"].as_array()
        {
            self.todo = ts
                .iter()
                .map(|x| {
                    let s = match x["status"].as_str().unwrap_or("") {
                        "completed" => 2,
                        "in_progress" => 1,
                        _ => 0,
                    };
                    (s, sv(x, "content"))
                })
                .collect();
            t.a = format!("{} items", self.todo.len());
        }
        let ex = self.lv.as_ref().and_then(|l| l.tm.get(&id).copied());
        match ex {
            Some(i) => {
                if let Some(B::Tl(o)) = self.bs.get_mut(i) {
                    t.t0 = o.t0;
                    t.st = o.st;
                    t.t1 = o.t1;
                    if o.st != St::Run {
                        t.sum = o.sum.clone();
                        if t.k != Tk::Edit {
                            t.body = o.body.clone();
                        }
                    }
                    *o = t;
                }
            }
            None => {
                t.t0 = self.t.max(1);
                self.bs.push(B::Tl(t));
                let i = self.bs.len() - 1;
                if let Some(l) = &mut self.lv {
                    l.tm.insert(id, i);
                }
            }
        }
    }

    fn tres(&mut self, c: &Value, m: &Value) {
        let id = sv(c, "tool_use_id");
        let Some(i) = self.lv.as_ref().and_then(|l| l.tm.get(&id).copied()) else {
            return;
        };
        let err = c["is_error"] == true;
        let txt = rtext(c);
        let now = self.t.max(1);
        if let Some(B::Tl(t)) = self.bs.get_mut(i) {
            t.t1 = now;
            if t.t0 == 0 {
                t.t0 = now;
            }
            let ls: Vec<&str> = txt.lines().filter(|l| !l.trim().is_empty()).collect();
            if err {
                t.st = St::Err;
                t.sum = one(ls.first().copied().unwrap_or("error"), 48);
                t.body = ls.iter().take(8).map(|l| Ln::P(one(l, 200))).collect();
                return;
            }
            t.st = St::Ok;
            match t.k {
                Tk::Edit => {}
                Tk::Task => {
                    if m["status"] == "async_launched" {
                        t.sum = "background".into();
                        return;
                    }
                    let n = m["totalToolUseCount"]
                        .as_u64()
                        .unwrap_or(t.body.iter().filter(|x| matches!(x, Ln::P(_))).count() as u64);
                    let mut s = vec![];
                    if n > 0 {
                        s.push(if n == 1 {
                            "1 tool".to_string()
                        } else {
                            format!("{n} tools")
                        });
                    }
                    if let Some(k) = m["totalTokens"].as_u64() {
                        s.push(format!("{:.1}k tok", k as f32 / 1000.0));
                    }
                    let ms = m["totalDurationMs"].as_u64().unwrap_or(if t.t1 > t.t0 {
                        (t.t1 - t.t0) * 33
                    } else {
                        0
                    });
                    if ms > 0 {
                        let sc = ms / 1000;
                        s.push(if sc >= 60 {
                            format!("{}m {}s", sc / 60, sc % 60)
                        } else {
                            format!("{sc}s")
                        });
                    }
                    t.sum = if s.is_empty() {
                        "done".into()
                    } else {
                        s.join(" · ")
                    };
                }
                Tk::Read => t.sum = format!("{} lines", txt.lines().count()),
                Tk::Grep => t.sum = format!("{} results", ls.len()),
                Tk::Bash => {
                    t.sum = match ls.last() {
                        Some(l) if !l.starts_with('(') => one(l, 48),
                        _ => "ok".into(),
                    };
                    t.body = ls
                        .iter()
                        .rev()
                        .take(400)
                        .rev()
                        .map(|l| Ln::P(one(l, 200)))
                        .collect();
                }
                _ => {
                    t.sum = if ls.is_empty() {
                        "done".into()
                    } else {
                        format!("{} lines", ls.len())
                    };
                    t.body = ls.iter().take(12).map(|l| Ln::P(one(l, 200))).collect();
                }
            }
        }
    }
}

#[cfg(test)]
mod model_tests {
    use super::*;

    #[test]
    fn model_command_names_resolve() {
        let a = App::new();
        for (q, want) in [
            ("opus", "claude-opus-5-5"),
            ("Opus 5.5", "claude-opus-5-5"),
            ("sonnet", "claude-sonnet-5-5"),
            ("haiku-5-5", "claude-haiku-5-5"),
            ("claude-fable-5-1", "claude-fable-5-1"),
        ] {
            assert_eq!(a.pickmodel(q).as_deref(), Some(want), "{q}");
        }
        assert_eq!(a.pickmodel("nonsense"), None);
        assert_eq!(a.pickmodel(""), None);
    }

    #[test]
    fn setmodel_changes_the_name_at_once() {
        let mut a = App::new();
        a.setmodel("claude-opus-5-5");
        assert_eq!(a.mname, "opus-5.5");
        a.setmodel("claude-haiku-5-5");
        assert_eq!(a.mname, "haiku-5.5");
    }

    #[test]
    fn with_model_replaces_the_model_flag() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            with_model(&s(&["-c"]), "opus"),
            s(&["-c", "--model", "opus"])
        );
        assert_eq!(
            with_model(&s(&["--model", "haiku", "-c", "--model=sonnet"]), "opus"),
            s(&["-c", "--model", "opus"])
        );
    }
}

#[cfg(test)]
mod arg_tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn profile_names() {
        assert_eq!(profname("work"), Ok(Some("work".into())));
        assert_eq!(profname(" .claude-octo_1 "), Ok(Some("octo_1".into())));
        assert_eq!(profname("default"), Ok(None));
        assert_eq!(profname(""), Ok(None));
        assert_eq!(profname("../x"), Err(()));
        assert_eq!(profname("a b"), Err(()));
        assert_eq!(profname(&"x".repeat(65)), Err(()));
    }

    #[test]
    fn profile_dir_is_under_home() {
        let d = profdir("work");
        assert!(d.starts_with(&crate::sys::home()));
        assert!(d.ends_with(".claude-work"));
    }

    #[test]
    fn profile_refused_without_a_fresh_claude_session() {
        let mut a = App::new();
        a.lprofile("work");
        assert!(
            a.toast
                .as_ref()
                .is_some_and(|t| t.0.starts_with("profile can only be changed"))
        );
        assert!(a.pk.is_none());
    }

    #[test]
    fn fresh_drops_session_flags() {
        assert_eq!(
            fresh(&s(&[
                "--session-id",
                "abc",
                "--model",
                "opus",
                "-r",
                "x",
                "--resume=y",
                "-c",
                "--session-id=z",
                "--resume-session-at",
                "u",
                "--fork-session",
                "--continue",
                "-r",
                "--verbose",
            ])),
            s(&["--model", "opus", "--verbose"])
        );
    }

    #[test]
    fn noimg_drops_image_tokens() {
        assert_eq!(noimg("[image #1]  what is this?"), "what is this?");
        assert_eq!(noimg("a [image #2] b\nc"), "a  b\nc");
        assert_eq!(noimg("[image #x] keep"), "[image #x] keep");
    }

    #[test]
    fn fval_reads_both_forms() {
        let r = ["-r", "--resume"];
        assert_eq!(fval(&s(&["--resume=abc"]), &r).as_deref(), Some("abc"));
        assert_eq!(fval(&s(&["-r", "abc"]), &r).as_deref(), Some("abc"));
        assert_eq!(fval(&s(&["-r", "--x"]), &r).as_deref(), Some(""));
        assert_eq!(
            fval(&s(&["--model=opus"]), &["--model"]).as_deref(),
            Some("opus")
        );
        assert_eq!(fval(&s(&["--models"]), &["--model"]), None);
        assert!(resumes(&s(&["--continue"])));
        assert!(!resumes(&s(&["--model", "x"])));
    }

    #[test]
    fn with_mode_replaces_the_mode() {
        let a = s(&[
            "--permission-mode",
            "bypassPermissions",
            "--dangerously-skip-permissions",
            "--permission-mode=auto",
            "-c",
        ]);
        assert_eq!(
            with_mode(&a, "default"),
            s(&["-c", "--permission-mode", "default"])
        );
    }

    #[test]
    fn esc_matches_claude() {
        assert_eq!(esc("/tmp/a😀b.c"), "-tmp-a--b-c");
        let p = format!("/home/u/{}x😀y", "verylongdirectoryname_".repeat(10));
        let want = format!(
            "-home-u-{}verylongdirector-s9azil",
            "verylongdirectoryname-".repeat(8)
        );
        assert_eq!(esc(&p), want);
    }

    #[test]
    fn result_errors_are_shown() {
        let e = json!({"type": "result", "subtype": "error_max_turns", "is_error": true, "errors": ["Reached maximum number of turns (3)"]});
        assert_eq!(
            rerr(&e).as_deref(),
            Some("max turns: Reached maximum number of turns (3)")
        );
        let e = json!({"type": "result", "subtype": "error_during_execution", "is_error": true});
        assert_eq!(rerr(&e).as_deref(), Some("during execution"));
        assert_eq!(rerr(&json!({"subtype": "success"})), None);
    }
}

#[cfg(all(test, unix))]
mod queue_tests {
    use super::*;

    fn fake() -> (App, Child) {
        let mut cat = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("cat runs");
        let inp = cat.stdin.take().expect("piped");
        let ch = Command::new("sleep").arg("30").spawn().expect("sleep runs");
        let (_tx, rx) = channel();
        let mut a = App::new();
        a.lv = Some(Lv {
            inp,
            rx,
            ch,
            rid: 0,
            tm: HashMap::new(),
            sm: HashMap::new(),
            bm: HashMap::new(),
            areq: None,
            pq: VecDeque::new(),
            dead: false,
            ld: String::new(),
            lb: 0,
            sid: String::new(),
            args: vec![],
            brx: None,
            bch: None,
            tb: 0,
            uid: HashMap::new(),
            rwp: None,
            rc: false,
            c0: 0.0,
            w0: 0.0,
            cmds: vec![],
            cms: vec![],
            #[cfg(unix)]
            cs: None,
            cre: false,
        });
        (a, cat)
    }

    #[test]
    fn remote_control_shows_link_and_messages_from_elsewhere() {
        let (mut a, _c) = fake();
        a.ev(json!({"type": "control_response", "response": {"subtype": "success", "request_id": "rcn-1", "response": {"session_url": "https://claude.ai/code/session_x"}}}));
        assert!(a.lv.as_ref().is_some_and(|l| l.rc));
        assert!(
            matches!(a.bs.last(), Some(B::Sys(s)) if s.contains("https://claude.ai/code/session_x"))
        );
        let n = a.bs.len();
        a.ev(json!({"type": "user", "message": {"role": "user", "content": "own"}, "uuid": "u1", "isReplay": true}));
        assert_eq!(a.bs.len(), n);
        a.ev(json!({"type": "user", "message": {"role": "user", "content": "from the phone"}, "uuid": "u2", "isReplay": true, "origin": {"kind": "human"}}));
        assert!(matches!(a.bs.last(), Some(B::U(t, _)) if t == "from the phone"));
        a.ev(json!({"type": "system", "subtype": "bridge_state", "state": "failed"}));
        assert!(a.lv.as_ref().is_some_and(|l| !l.rc));
    }

    #[test]
    fn branch_output_names_the_new_session() {
        let a = "30187420-b158-4e51-bcf6-dd2cc2b20f21";
        let b = "83a32a14-9d5d-49ae-af09-b2ede8890b8b";
        let out = format!(
            "Branched session. You're now in the new one ({a}). Back to the original:\n{b}, or claude -r {b}"
        );
        assert_eq!(moved(&out, b, |_| true).as_deref(), Some(a));
        assert_eq!(moved(&out, b, |x| x != a), None);
        let wrapped = format!("now in the new one ({}\n     {})", &a[..20], &a[20..]);
        assert_eq!(moved(&wrapped, b, |_| true).as_deref(), Some(a));
        assert_eq!(moved("Session color set to: cyan", b, |_| true), None);
    }

    #[test]
    fn interactive_only_commands_go_to_claude_code() {
        let (mut a, _c) = fake();
        assert!(a.cmds().iter().any(|c| c.0 == "memory"));
        a.busy = true;
        a.lcmd("login");
        assert!(a.ext.is_none());
        a.busy = false;
        a.lcmd("login");
        assert_eq!(a.ext.as_deref(), Some("login"));
        a.ext = None;
        a.lcmd("frobnicate now");
        assert!(a.ext.is_none());
        a.ev(json!({"type": "assistant", "message": {"model": "<synthetic>", "content": [{"type": "text", "text": "/frobnicate isn't available in this environment."}]}, "local_command_outcome": {"kind": "unavailable_headless"}}));
        assert_eq!(a.ext.as_deref(), Some("frobnicate now"));
        assert!(needs_tty("frobnicate"));
        assert!(a.cmds().iter().any(|c| c.0 == "frobnicate"));
        a.ev(json!({"type": "result", "subtype": "success", "result": "/frobnicate isn't available in this environment.", "total_cost_usd": 0.0, "duration_ms": 0, "usage": {}}));
        assert!(
            !a.bs
                .iter()
                .any(|b| matches!(b, B::T(t) if t.contains("isn't available")))
        );
    }

    fn result(a: &mut App) {
        a.ev(json!({"type": "result", "subtype": "success", "total_cost_usd": 0.0, "duration_ms": 1000, "usage": {"input_tokens": 10, "output_tokens": 5}}));
    }

    fn last_rc(a: &App) -> String {
        a.bs.iter()
            .rev()
            .find_map(|b| {
                if let B::Rc(r, _) = b {
                    Some(r.clone())
                } else {
                    None
                }
            })
            .unwrap_or_default()
    }

    #[test]
    fn week_delta_counts_from_a_passed_through_command() {
        let (mut a, cat) = fake();
        a.d7 = 40.0;
        a.lcmd("compact");
        a.d7 = 42.0;
        result(&mut a);
        assert!(last_rc(&a).contains("+2% week"), "{}", last_rc(&a));
        drop(sent(a, cat));
    }

    #[test]
    fn a_restarted_task_runs_again() {
        let (mut a, cat) = fake();
        let start = |d: &str| json!({"type": "system", "subtype": "task_started", "task_id": "t1", "task_type": "local_bash", "description": d});
        a.t = 10;
        a.ev(start("first"));
        a.tasks[0].t1 = 20;
        a.tasks[0].st = 1;
        a.t = 30;
        a.ev(start("line one\nline two"));
        let t = &a.tasks[0];
        assert_eq!((t.st, t.t0, t.t1), (0, 30, 0));
        assert!(!t.desc.contains('\n'));
        drop(sent(a, cat));
    }

    fn sent(mut a: App, mut cat: Child) -> Vec<Value> {
        drop(a.lv.take());
        let mut o = String::new();
        if let Some(mut r) = cat.stdout.take() {
            let _ = io::Read::read_to_string(&mut r, &mut o);
        }
        let _ = cat.wait();
        o.lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    fn perm(id: &str) -> Value {
        json!({"type": "control_request", "request_id": id, "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "ls"}}})
    }

    fn resp(v: &[Value]) -> Vec<(String, String)> {
        v.iter()
            .filter(|x| x["type"] == "control_response")
            .map(|x| {
                (
                    sv(&x["response"], "request_id"),
                    sv(&x["response"]["response"], "behavior"),
                )
            })
            .collect()
    }

    #[test]
    fn overlapping_requests_are_answered_one_by_one() {
        let (mut a, cat) = fake();
        a.ev(perm("a"));
        a.ev(perm("b"));
        a.ev(json!({"type": "control_request", "request_id": "q", "request": {"subtype": "can_use_tool", "tool_name": "AskUserQuestion", "input": {"questions": [{"question": "x?", "header": "h", "options": [{"label": "1"}]}]}}}));
        assert!(a.ask.is_some());
        assert!(a.qa.is_none());
        a.lanswer('y');
        assert!(a.ask.is_some());
        a.lanswer('n');
        assert!(a.ask.is_none());
        let q = a.qa.take().expect("question shown");
        a.lqa(q, false);
        let v = sent(a, cat);
        assert_eq!(
            resp(&v),
            vec![
                ("a".into(), "allow".into()),
                ("b".into(), "deny".into()),
                ("q".into(), "deny".into())
            ]
        );
    }

    #[test]
    fn cancel_and_interrupt_close_pending_requests() {
        let (mut a, cat) = fake();
        a.ev(perm("a"));
        a.ev(perm("b"));
        a.ev(perm("c"));
        a.ev(json!({"type": "control_cancel_request", "request_id": "a"}));
        assert!(a.ask.is_some());
        a.ev(json!({"type": "control_cancel_request", "request_id": "c"}));
        a.ev(perm("d"));
        a.lstop();
        assert!(a.ask.is_none());
        let v = sent(a, cat);
        assert_eq!(
            resp(&v),
            vec![("d".into(), "deny".into()), ("b".into(), "deny".into())]
        );
    }

    #[test]
    fn mode_changes_reach_the_restart_args() {
        let (mut a, cat) = fake();
        if let Some(l) = &mut a.lv {
            l.args = vec!["--permission-mode".into(), "bypassPermissions".into()];
        }
        a.mode = 0;
        a.lmode();
        let ar = a.lv.as_ref().map(|l| l.args.clone()).unwrap_or_default();
        let _ = sent(a, cat);
        assert_eq!(ar, vec!["--permission-mode".to_string(), "default".into()]);
    }

    #[test]
    fn dead_engine_clears_busy_on_stop() {
        let (mut a, cat) = fake();
        a.ev(json!({"type": "_eof"}));
        a.busy = true;
        a.lstop();
        assert!(!a.busy);
        let _ = sent(a, cat);
    }
}

#[cfg(test)]
mod strip_tests {
    use super::strip;

    #[test]
    fn osc_sequences_are_removed_whole() {
        assert_eq!(
            strip("a\x1b]8;;https://x.y\x1b\\link\x1b]8;;\x1b\\ b"),
            "alink b"
        );
        assert_eq!(strip("\x1b]0;title\x07ok"), "ok");
        assert_eq!(strip("\x1b[1mbold\x1b[0m"), "bold");
    }
}
