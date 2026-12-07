//! A small Language Server Protocol client for the code view: diagnostics, completion and
//! go to definition, with servers such as rust-analyzer, clangd, gopls or pyright found on `PATH`.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};

use serde_json::{Value, json};

use super::buf::Pos;

/// Severity of a diagnostic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Sev {
    /// Drawn with a red underline; the code does not build.
    Error,
    /// Drawn with a yellow underline.
    Warn,
    /// Hints and information, drawn faintly.
    Info,
}

/// One diagnostic in a file, with positions as (line, character index).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diag {
    /// Start.
    pub a: Pos,
    /// End.
    pub b: Pos,
    /// Severity.
    pub sev: Sev,
    /// Message, first line only.
    pub msg: String,
}

/// One completion suggestion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// Text shown in the list.
    pub label: String,
    /// Short detail, such as a type.
    pub detail: String,
    /// Text that replaces the word before the cursor.
    pub text: String,
    /// Text the list is filtered by.
    pub filter: String,
    /// Key the server wants the list sorted by.
    pub sort: String,
}

/// What a server sent that the view has to act on.
#[derive(Debug)]
pub enum Event {
    /// New diagnostics for a file.
    Diags(PathBuf, Vec<Diag>),
    /// Completion suggestions for the request at this position.
    Items(PathBuf, Pos, Vec<Item>),
    /// Where a definition is.
    Def(PathBuf, Pos),
    /// A status line message, such as the server failing.
    Note(String),
}

enum Req {
    Init,
    Complete(PathBuf, Pos),
    Def,
}

/// Command line of the language server for language `lang`, when one is installed.
pub fn server(lang: &str) -> Option<Vec<&'static str>> {
    let cands: &[&[&'static str]] = match lang {
        "rust" => &[&["rust-analyzer"]],
        "c" => &[&["clangd"]],
        "go" => &[&["gopls"]],
        "python" => &[
            &["pyright-langserver", "--stdio"],
            &["basedpyright-langserver", "--stdio"],
            &["pylsp"],
        ],
        "javascript" | "typescript" => &[&["typescript-language-server", "--stdio"]],
        "lua" => &[&["lua-language-server"]],
        "swift" => &[&["sourcekit-lsp"]],
        _ => &[],
    };
    cands
        .iter()
        .find(|c| crate::sys::which(c[0]).is_some())
        .map(|c| c.to_vec())
}

/// A file path as a `file://` URI.
pub fn uri(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let s = if s.starts_with('/') {
        s
    } else {
        format!("/{s}")
    };
    let mut o = String::from("file://");
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~:".contains(&b) {
            o.push(char::from(b));
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

/// The path of a `file://` URI.
pub fn path(u: &str) -> Option<PathBuf> {
    let s = u.strip_prefix("file://")?;
    let mut b = Vec::new();
    let raw = s.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%'
            && i + 2 < raw.len()
            && let Ok(x) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            b.push(x);
            i += 3;
            continue;
        }
        b.push(raw[i]);
        i += 1;
    }
    let s = String::from_utf8(b).ok()?;
    if cfg!(windows) {
        return Some(PathBuf::from(s.trim_start_matches('/')));
    }
    Some(PathBuf::from(s))
}

/// UTF-16 offset of character index `x` in `s`.
pub fn u16col(s: &str, x: usize) -> usize {
    s.chars().take(x).map(char::len_utf16).sum()
}

/// Character index of UTF-16 offset `u` in `s`.
pub fn charcol(s: &str, u: usize) -> usize {
    let mut n = 0;
    for (i, c) in s.chars().enumerate() {
        if n >= u {
            return i;
        }
        n += c.len_utf16();
    }
    s.chars().count()
}

/// A running language server.
pub struct Lsp {
    child: Child,
    inp: ChildStdin,
    rx: Receiver<Value>,
    id: i64,
    reqs: HashMap<i64, Req>,
    ready: bool,
    queue: Vec<Value>,
    ver: HashMap<PathBuf, i64>,
    /// Lines of each open file as last sent, to turn UTF-16 positions back into character indexes.
    lines: HashMap<PathBuf, Vec<String>>,
    err: std::sync::Arc<std::sync::Mutex<String>>,
    opts: Value,
}

/// Settings that keep a server from running code of the project it reads, for folders that are not trusted:
/// rust-analyzer would otherwise run build scripts, proc macros and `cargo check`.
fn safe(cmd: &str) -> Value {
    match cmd {
        "rust-analyzer" => json!({
            "cargo": {"buildScripts": {"enable": false}},
            "procMacro": {"enable": false},
            "checkOnSave": false
        }),
        _ => Value::Null,
    }
}

/// Whether server `cmd` may run code from the project (build scripts, the project's own
/// tsserver, `Package.swift`, go toolchains) even with safe settings, so it only starts in trusted folders.
pub fn needs_trust(cmd: &str) -> bool {
    !matches!(
        cmd,
        "rust-analyzer" | "clangd" | "pyright-langserver" | "basedpyright-langserver" | "pylsp"
    )
}

fn trust_file() -> String {
    crate::sys::cfgfile("trusted")
}

/// Whether the folder `root` was trusted with [`trust`].
pub fn trusted(root: &Path) -> bool {
    std::fs::read_to_string(trust_file()).is_ok_and(|s| s.lines().any(|l| Path::new(l) == root))
}

/// Remembers that language servers may run the code of the project at `root`.
///
/// # Errors
///
/// Fails when the list of trusted folders cannot be written.
pub fn trust(root: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(crate::sys::cfgdir())?;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(trust_file())?;
    writeln!(f, "{}", root.display())
}

fn frame(v: &Value) -> Vec<u8> {
    let b = v.to_string();
    let mut o = format!("Content-Length: {}\r\n\r\n", b.len()).into_bytes();
    o.extend_from_slice(b.as_bytes());
    o
}

fn reader(out: impl Read + Send + 'static, tx: std::sync::mpsc::Sender<Value>) {
    std::thread::spawn(move || {
        let mut r = BufReader::new(out);
        loop {
            let mut len = 0usize;
            loop {
                let mut h = String::new();
                match r.read_line(&mut h) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => {}
                }
                let h = h.trim();
                if h.is_empty() {
                    break;
                }
                if let Some(n) = h.strip_prefix("Content-Length:") {
                    // lint-allow(swallowed-error): a broken header means the stream is out of sync; the reader stops and `poll` reports the server as stopped
                    let Ok(n) = n.trim().parse() else {
                        return;
                    };
                    len = n;
                }
            }
            let mut b = vec![0u8; len];
            if r.read_exact(&mut b).is_err() {
                return;
            }
            if let Ok(v) = serde_json::from_slice::<Value>(&b)
                && tx.send(v).is_err()
            {
                return;
            }
        }
    });
}

impl Lsp {
    /// Starts the server `cmd` for the project at `root` and sends `initialize`; outside `trusted`
    /// folders it gets settings that keep it from running the project's code.
    ///
    /// # Errors
    ///
    /// Fails when the server cannot be started.
    pub fn start(cmd: &[&str], root: &Path, trusted: bool) -> std::io::Result<Lsp> {
        let mut c = Command::new(cmd[0]);
        c.args(&cmd[1..])
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = crate::sys::guard(&mut c).spawn()?;
        crate::live::track_child(&child);
        let inp = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("no stdin"))?;
        let out = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("no stdout"))?;
        let err = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        if let Some(e) = child.stderr.take() {
            let last = err.clone();
            std::thread::spawn(move || {
                for l in BufReader::new(e).lines().map_while(Result::ok) {
                    if !l.trim().is_empty()
                        && let Ok(mut g) = last.lock()
                    {
                        *g = l;
                    }
                }
            });
        }
        let (tx, rx) = channel();
        reader(out, tx);
        let mut l = Lsp {
            child,
            inp,
            rx,
            id: 0,
            reqs: HashMap::new(),
            ready: false,
            queue: Vec::new(),
            ver: HashMap::new(),
            lines: HashMap::new(),
            err,
            opts: if trusted { Value::Null } else { safe(cmd[0]) },
        };
        let caps = json!({
            "general": {"positionEncodings": ["utf-16"]},
            "textDocument": {
                "synchronization": {"didSave": true},
                "publishDiagnostics": {"relatedInformation": false},
                "completion": {"completionItem": {"snippetSupport": false}},
                "definition": {"linkSupport": true}
            },
            "window": {"workDoneProgress": false}
        });
        l.request(
            "initialize",
            json!({
                "processId": std::process::id(),
                "rootUri": uri(root),
                "workspaceFolders": [{"uri": uri(root), "name": root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()}],
                "capabilities": caps,
                "initializationOptions": l.opts,
            }),
            Req::Init,
        )?;
        Ok(l)
    }

    fn write(&mut self, v: &Value) -> std::io::Result<()> {
        self.inp.write_all(&frame(v))?;
        self.inp.flush()
    }

    fn request(&mut self, m: &str, p: Value, r: Req) -> std::io::Result<()> {
        self.id += 1;
        self.reqs.insert(self.id, r);
        let v = json!({"jsonrpc": "2.0", "id": self.id, "method": m, "params": p});
        self.write(&v)
    }

    fn notify(&mut self, m: &str, p: Value) -> std::io::Result<()> {
        let v = json!({"jsonrpc": "2.0", "method": m, "params": p});
        if self.ready {
            self.write(&v)
        } else {
            self.queue.push(v);
            Ok(())
        }
    }

    /// Tells the server about an opened file or sends its new full text.
    ///
    /// # Errors
    ///
    /// Fails when the server's input is closed.
    pub fn sync(&mut self, p: &Path, lang: &str, l: &[String]) -> std::io::Result<()> {
        let text = l.join("\n");
        self.lines.insert(p.to_path_buf(), l.to_vec());
        let id = lang_id(p, lang);
        match self.ver.get_mut(p) {
            Some(v) => {
                *v += 1;
                let v = *v;
                self.notify(
                    "textDocument/didChange",
                    json!({"textDocument": {"uri": uri(p), "version": v}, "contentChanges": [{"text": text}]}),
                )
            }
            None => {
                self.ver.insert(p.to_path_buf(), 1);
                self.notify(
                    "textDocument/didOpen",
                    json!({"textDocument": {"uri": uri(p), "languageId": id, "version": 1, "text": text}}),
                )
            }
        }
    }

    /// Tells the server a file was saved.
    ///
    /// # Errors
    ///
    /// Fails when the server's input is closed.
    pub fn saved(&mut self, p: &Path) -> std::io::Result<()> {
        if !self.ver.contains_key(p) {
            return Ok(());
        }
        self.notify(
            "textDocument/didSave",
            json!({"textDocument": {"uri": uri(p)}}),
        )
    }

    /// Tells the server a file was closed.
    ///
    /// # Errors
    ///
    /// Fails when the server's input is closed.
    pub fn close(&mut self, p: &Path) -> std::io::Result<()> {
        if self.ver.remove(p).is_none() {
            return Ok(());
        }
        self.lines.remove(p);
        self.notify(
            "textDocument/didClose",
            json!({"textDocument": {"uri": uri(p)}}),
        )
    }

    fn pos(&self, p: &Path, at: Pos) -> Value {
        let u = self
            .lines
            .get(p)
            .and_then(|l| l.get(at.0))
            .map_or(at.1, |s| u16col(s, at.1));
        json!({"line": at.0, "character": u})
    }

    fn unpos(&self, p: &Path, v: &Value) -> Pos {
        let y = v["line"]
            .as_u64()
            .map_or(0, |x| usize::try_from(x).unwrap_or(0));
        let c = v["character"]
            .as_u64()
            .map_or(0, |x| usize::try_from(x).unwrap_or(0));
        let x = self
            .lines
            .get(p)
            .and_then(|l| l.get(y))
            .map_or(c, |s| charcol(s, c));
        (y, x)
    }

    /// Asks for completions at `at` in file `p`.
    ///
    /// # Errors
    ///
    /// Fails when the server's input is closed.
    pub fn complete(&mut self, p: &Path, at: Pos) -> std::io::Result<()> {
        if !self.ready {
            return Ok(());
        }
        let ps = json!({"textDocument": {"uri": uri(p)}, "position": self.pos(p, at)});
        self.request(
            "textDocument/completion",
            ps,
            Req::Complete(p.to_path_buf(), at),
        )
    }

    /// Asks where the symbol at `at` in file `p` is defined.
    ///
    /// # Errors
    ///
    /// Fails when the server's input is closed.
    pub fn definition(&mut self, p: &Path, at: Pos) -> std::io::Result<()> {
        if !self.ready {
            return Ok(());
        }
        let ps = json!({"textDocument": {"uri": uri(p)}, "position": self.pos(p, at)});
        self.request("textDocument/definition", ps, Req::Def)
    }

    /// Handles everything the server sent since the last call.
    pub fn poll(&mut self) -> Vec<Event> {
        let mut ev = Vec::new();
        while let Ok(v) = self.rx.try_recv() {
            if let Some(e) = self.handle(&v) {
                ev.push(e);
            }
        }
        if let Ok(Some(s)) = self.child.try_wait() {
            let why = self.err.lock().map(|g| g.clone()).unwrap_or_default();
            let why = if why.is_empty() { s.to_string() } else { why };
            ev.push(Event::Note(format!("language server stopped: {why}")));
        }
        ev
    }

    /// Whether the server process has exited.
    pub fn dead(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }

    fn handle(&mut self, v: &Value) -> Option<Event> {
        let method = v["method"].as_str();
        if let (Some(m), Some(id)) = (method, v.get("id")) {
            let result = if m == "workspace/configuration" {
                let items = v["params"]["items"].as_array().cloned().unwrap_or_default();
                Value::Array(
                    items
                        .iter()
                        .map(|it| match it["section"].as_str() {
                            Some("rust-analyzer") => self.opts.clone(),
                            _ => Value::Null,
                        })
                        .collect(),
                )
            } else {
                Value::Null
            };
            let r = json!({"jsonrpc": "2.0", "id": id, "result": result});
            if let Err(e) = self.write(&r) {
                return Some(Event::Note(format!("language server: {e}")));
            }
            return None;
        }
        if method == Some("textDocument/publishDiagnostics") {
            let p = path(v["params"]["uri"].as_str()?)?;
            let ds = v["params"]["diagnostics"]
                .as_array()?
                .iter()
                .map(|d| Diag {
                    a: self.unpos(&p, &d["range"]["start"]),
                    b: self.unpos(&p, &d["range"]["end"]),
                    sev: match d["severity"].as_u64() {
                        Some(1) => Sev::Error,
                        Some(2) => Sev::Warn,
                        _ => Sev::Info,
                    },
                    msg: d["message"]
                        .as_str()
                        .unwrap_or("")
                        .lines()
                        .next()
                        .unwrap_or("")
                        .to_string(),
                })
                .collect();
            return Some(Event::Diags(p, ds));
        }
        let id = v["id"].as_i64()?;
        let req = self.reqs.remove(&id)?;
        if let Some(e) = v.get("error") {
            if matches!(req, Req::Init) {
                return Some(Event::Note(format!(
                    "language server: {}",
                    e["message"].as_str().unwrap_or("initialize failed")
                )));
            }
            return None;
        }
        let r = &v["result"];
        match req {
            Req::Init => {
                self.ready = true;
                let init = json!({"jsonrpc": "2.0", "method": "initialized", "params": {}});
                let mut q = std::mem::take(&mut self.queue);
                q.insert(0, init);
                for m in q {
                    if let Err(e) = self.write(&m) {
                        return Some(Event::Note(format!("language server: {e}")));
                    }
                }
                None
            }
            Req::Complete(p, at) => {
                let arr = r["items"].as_array().or_else(|| r.as_array())?;
                let items = arr
                    .iter()
                    .take(400)
                    .map(|it| {
                        let label = it["label"].as_str().unwrap_or("").to_string();
                        let text = it["textEdit"]["newText"]
                            .as_str()
                            .or_else(|| it["insertText"].as_str())
                            .unwrap_or(&label)
                            .to_string();
                        Item {
                            filter: it["filterText"].as_str().unwrap_or(&label).to_string(),
                            detail: it["detail"]
                                .as_str()
                                .unwrap_or("")
                                .lines()
                                .next()
                                .unwrap_or("")
                                .to_string(),
                            sort: it["sortText"].as_str().unwrap_or(&label).to_string(),
                            text,
                            label,
                        }
                    })
                    .collect();
                Some(Event::Items(p, at, items))
            }
            Req::Def => {
                let loc = if r.is_array() {
                    r.get(0)
                } else {
                    Some(r).filter(|r| !r.is_null())
                };
                let Some(loc) = loc else {
                    return Some(Event::Note("no definition found".into()));
                };
                let u = loc["targetUri"].as_str().or_else(|| loc["uri"].as_str())?;
                let rng = if loc.get("targetSelectionRange").is_some() {
                    &loc["targetSelectionRange"]
                } else {
                    &loc["range"]
                };
                let p = path(u)?;
                let at = self.unpos(&p, &rng["start"]);
                Some(Event::Def(p, at))
            }
        }
    }
}

impl Drop for Lsp {
    fn drop(&mut self) {
        // lint-allow(drop-call-result): the server is killed right after, so a failed goodbye changes nothing
        let _ = self.write(&json!({"jsonrpc": "2.0", "id": 0, "method": "shutdown"}));
        let _ = self.child.kill();
        crate::live::untrack_pid(i32::try_from(self.child.id()).unwrap_or(0));
    }
}

fn lang_id(p: &Path, lang: &str) -> String {
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
    match (lang, ext) {
        ("c", "cc" | "cpp" | "cxx" | "hpp" | "hh") => "cpp".into(),
        ("typescript", "tsx") => "typescriptreact".into(),
        ("javascript", "jsx") => "javascriptreact".into(),
        _ => lang.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris_round_trip() {
        let p = Path::new("/home/me/my project/a#b.rs");
        let u = uri(p);
        assert_eq!(u, "file:///home/me/my%20project/a%23b.rs");
        assert_eq!(path(&u).unwrap(), p);
    }

    #[test]
    fn utf16_columns() {
        assert_eq!(u16col("a😀b", 2), 3);
        assert_eq!(charcol("a😀b", 3), 2);
        assert_eq!(charcol("ab", 9), 2);
    }

    #[test]
    fn untrusted_folders_get_safe_servers() {
        assert!(!needs_trust("rust-analyzer"));
        assert!(needs_trust("typescript-language-server"));
        assert!(needs_trust("sourcekit-lsp"));
        let o = safe("rust-analyzer");
        assert_eq!(o["procMacro"]["enable"], false);
        assert_eq!(o["cargo"]["buildScripts"]["enable"], false);
        assert_eq!(o["checkOnSave"], false);
    }

    #[test]
    fn frames_messages() {
        let f = frame(&json!({"a": 1}));
        assert_eq!(f, b"Content-Length: 7\r\n\r\n{\"a\":1}");
    }

    #[test]
    fn parses_diagnostics_and_answers_server_requests() {
        let (tx, rx) = channel();
        let mut child = Command::new(if cfg!(windows) { "cmd" } else { "cat" })
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let inp = child.stdin.take().unwrap();
        let mut l = Lsp {
            child,
            inp,
            rx,
            id: 0,
            reqs: HashMap::new(),
            ready: true,
            queue: Vec::new(),
            ver: HashMap::new(),
            lines: HashMap::new(),
            err: Default::default(),
            opts: safe("rust-analyzer"),
        };
        l.lines
            .insert(PathBuf::from("/x.rs"), vec!["a😀bad".into()]);
        tx.send(
            json!({"method": "workspace/configuration", "id": 5, "params": {"items": [{"section": "rust-analyzer"}, {}]}}),
        )
        .unwrap();
        tx.send(json!({"method": "textDocument/publishDiagnostics", "params": {"uri": "file:///x.rs", "diagnostics": [
            {"range": {"start": {"line": 0, "character": 3}, "end": {"line": 0, "character": 6}}, "severity": 1, "message": "bad thing\nmore"}
        ]}}))
        .unwrap();
        let ev = l.poll();
        assert_eq!(ev.len(), 1);
        let Event::Diags(p, d) = &ev[0] else {
            panic!("no diagnostics");
        };
        assert_eq!(p, Path::new("/x.rs"));
        assert_eq!(
            d[0],
            Diag {
                a: (0, 2),
                b: (0, 5),
                sev: Sev::Error,
                msg: "bad thing".into()
            }
        );
    }
}
