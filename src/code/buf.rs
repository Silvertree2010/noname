//! One open file in the code view: its lines, cursor, selection, undo history and the
//! bookkeeping that notices when something else (usually the agent) changes it on disk.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use unicode_width::UnicodeWidthChar;

use super::hl::Lang;

/// Files larger than this are not opened.
pub const MAX: u64 = 8 * 1024 * 1024;
/// Display width of a tab character.
pub const TABW: usize = 4;

/// A position in a buffer: line and character index within the line.
pub type Pos = (usize, usize);

/// One undoable change: at `at`, `del` was replaced by `ins`; `cur` is the cursor before it.
#[derive(Clone, Debug)]
struct Edit {
    at: Pos,
    del: String,
    ins: String,
    cur: Pos,
}

/// An open file.
pub struct Buf {
    /// Absolute path of the file.
    pub path: PathBuf,
    /// The text, one entry per line, without line endings.
    pub l: Vec<String>,
    /// Cursor position.
    pub cur: Pos,
    /// Display column the cursor tries to keep when moving up and down.
    pub want: usize,
    /// Other end of the selection, if one is active.
    pub anc: Option<Pos>,
    /// First line shown.
    pub top: usize,
    /// First display column shown.
    pub left: usize,
    /// Whether there are unsaved changes.
    pub dirty: bool,
    /// Whether the file changed on disk while there were unsaved changes.
    pub stale: bool,
    /// Lines that changed on disk since the view last loaded the file, as a half-open range.
    pub chg: Option<(usize, usize)>,
    /// Language used for highlighting.
    pub lang: Lang,
    /// Whether the file could not be decoded as UTF-8 and is shown read-only.
    pub ro: bool,
    /// Grows with every change to the text, so views can tell when to recompute what they derive from it.
    pub rev: u64,
    /// Whether the selection covers whole lines (vim's `V`).
    pub vline: bool,
    tabs: bool,
    crlf: bool,
    eol: bool,
    mtime: Option<SystemTime>,
    und: Vec<Edit>,
    red: Vec<Edit>,
    join: bool,
    saved: usize,
}

/// Display width of `c` at display column `col`.
pub fn cw(c: char, col: usize) -> usize {
    if c == '\t' {
        TABW - col % TABW
    } else {
        c.width().unwrap_or(0)
    }
}

/// Display column of character index `x` in line `s`.
pub fn col(s: &str, x: usize) -> usize {
    s.chars().take(x).fold(0, |c, ch| c + cw(ch, c))
}

/// Character index in line `s` closest to display column `want`, not past the end.
pub fn idx(s: &str, want: usize) -> usize {
    let mut c = 0;
    for (i, ch) in s.chars().enumerate() {
        let w = cw(ch, c);
        if c + w > want {
            return i;
        }
        c += w;
    }
    s.chars().count()
}

fn blen(s: &str, x: usize) -> usize {
    s.char_indices().nth(x).map_or(s.len(), |(b, _)| b)
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        // lint-allow(swallowed-error): a file whose time cannot be read is treated as unchanged
        .ok()
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl Buf {
    /// Opens the file at `path`.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read, is larger than [`MAX`] or looks binary.
    pub fn open(path: &Path) -> std::io::Result<Buf> {
        let m = std::fs::metadata(path)?;
        if m.len() > MAX {
            return Err(std::io::Error::other(format!(
                "larger than {} MB",
                MAX / 1024 / 1024
            )));
        }
        let raw = std::fs::read(path)?;
        if raw.iter().take(8000).any(|&b| b == 0) {
            return Err(std::io::Error::other("binary file"));
        }
        let mut b = Buf {
            path: path.to_path_buf(),
            l: vec![String::new()],
            cur: (0, 0),
            want: 0,
            anc: None,
            top: 0,
            left: 0,
            dirty: false,
            stale: false,
            chg: None,
            lang: Lang::of(path),
            ro: false,
            rev: 0,
            vline: false,
            tabs: false,
            crlf: false,
            eol: true,
            mtime: m.modified().ok(),
            und: Vec::new(),
            red: Vec::new(),
            join: false,
            saved: 0,
        };
        b.fill(&raw);
        Ok(b)
    }

    fn fill(&mut self, raw: &[u8]) {
        let (t, ro) = match std::str::from_utf8(raw) {
            Ok(s) => (s.to_string(), false),
            Err(_) => (String::from_utf8_lossy(raw).into_owned(), true),
        };
        self.ro = ro;
        self.crlf = t.contains("\r\n");
        self.eol = t.is_empty() || t.ends_with('\n');
        let body = t.strip_suffix('\n').unwrap_or(&t);
        self.l = body
            .split('\n')
            .map(|x| x.strip_suffix('\r').unwrap_or(x).to_string())
            .collect();
        if self.l.is_empty() {
            self.l.push(String::new());
        }
        let ind: Vec<&String> = self
            .l
            .iter()
            .filter(|x| x.starts_with('\t') || x.starts_with("  "))
            .take(200)
            .collect();
        self.tabs = ind.iter().filter(|x| x.starts_with('\t')).count() * 2 > ind.len();
        self.clamp();
    }

    /// Whole text with the file's own line endings.
    pub fn text(&self) -> String {
        let nl = if self.crlf { "\r\n" } else { "\n" };
        let mut t = self.l.join(nl);
        if self.eol && !(self.l.len() == 1 && self.l[0].is_empty()) {
            t.push_str(nl);
        }
        t
    }

    /// Writes the buffer to its file. Refuses when the file changed on disk unless `force` is set.
    ///
    /// # Errors
    ///
    /// Fails when the file is read-only here, changed on disk, or cannot be written.
    pub fn save(&mut self, force: bool) -> std::io::Result<()> {
        if self.ro {
            return Err(std::io::Error::other("not valid UTF-8, opened read-only"));
        }
        if !force && self.disk_changed() {
            return Err(std::io::Error::other("changed on disk"));
        }
        write_keep(&self.path, self.text().as_bytes())?;
        self.mtime = mtime(&self.path);
        self.dirty = false;
        self.stale = false;
        self.saved = self.und.len();
        self.join = false;
        Ok(())
    }

    /// Whether the file on disk is newer than what the buffer last loaded or saved.
    pub fn disk_changed(&self) -> bool {
        let m = mtime(&self.path);
        m.is_some() && m != self.mtime
    }

    /// Loads the file again from disk, drops unsaved changes and marks the lines that differ.
    /// Returns `false` when the file is gone or unreadable.
    pub fn reload(&mut self) -> bool {
        let Ok(raw) = std::fs::read(&self.path) else {
            return false;
        };
        let old = std::mem::take(&mut self.l);
        self.fill(&raw);
        self.rev += 1;
        self.mtime = mtime(&self.path);
        self.chg = changed(&old, &self.l);
        self.dirty = false;
        self.stale = false;
        self.und.clear();
        self.red.clear();
        self.saved = 0;
        self.join = false;
        self.anc = None;
        true
    }

    /// Keeps cursor and selection inside the text.
    pub fn clamp(&mut self) {
        let y = self.cur.0.min(self.l.len() - 1);
        self.cur = (y, self.cur.1.min(self.len(y)));
        if let Some((ay, ax)) = self.anc {
            let ay = ay.min(self.l.len() - 1);
            self.anc = Some((ay, ax.min(self.len(ay))));
        }
    }

    /// Number of characters in line `y`.
    pub fn len(&self, y: usize) -> usize {
        self.l[y].chars().count()
    }

    /// The selection as an ordered (start, end) pair, if it is not empty.
    pub fn sel(&self) -> Option<(Pos, Pos)> {
        let a = self.anc?;
        if self.vline {
            let (t, b) = (a.0.min(self.cur.0), a.0.max(self.cur.0));
            return Some(if b + 1 < self.l.len() {
                ((t, 0), (b + 1, 0))
            } else if t > 0 {
                ((t - 1, self.len(t - 1)), (b, self.len(b)))
            } else {
                ((0, 0), (b, self.len(b)))
            });
        }
        (a != self.cur).then(|| {
            if a < self.cur {
                (a, self.cur)
            } else {
                (self.cur, a)
            }
        })
    }

    /// Text between `a` and `b` (ordered).
    pub fn get(&self, a: Pos, b: Pos) -> String {
        if a.0 == b.0 {
            let s = &self.l[a.0];
            return s[blen(s, a.1)..blen(s, b.1)].to_string();
        }
        let mut t = self.l[a.0][blen(&self.l[a.0], a.1)..].to_string();
        for l in &self.l[a.0 + 1..b.0] {
            t.push('\n');
            t.push_str(l);
        }
        t.push('\n');
        t.push_str(&self.l[b.0][..blen(&self.l[b.0], b.1)]);
        t
    }

    fn end_of(a: Pos, ins: &str) -> Pos {
        match ins.rfind('\n') {
            Some(i) => (
                a.0 + ins.matches('\n').count(),
                ins[i + 1..].chars().count(),
            ),
            None => (a.0, a.1 + ins.chars().count()),
        }
    }

    fn splice_raw(&mut self, a: Pos, b: Pos, ins: &str) -> Pos {
        let head = self.l[a.0][..blen(&self.l[a.0], a.1)].to_string();
        let tail = self.l[b.0][blen(&self.l[b.0], b.1)..].to_string();
        let mut parts: Vec<String> = ins.split('\n').map(str::to_string).collect();
        let last = parts.len() - 1;
        parts[0] = head + &parts[0];
        parts[last].push_str(&tail);
        self.l.splice(a.0..=b.0, parts);
        self.rev += 1;
        Buf::end_of(a, ins)
    }

    /// Replaces the text between `a` and `b` (ordered) with `ins`, records it for undo and moves the cursor behind the new text.
    pub fn splice(&mut self, a: Pos, b: Pos, ins: &str) {
        if self.ro {
            return;
        }
        let del = self.get(a, b);
        if del.is_empty() && ins.is_empty() {
            return;
        }
        let one = del.is_empty() && ins.chars().count() == 1 && ins != "\n";
        let mut grouped = false;
        if one
            && self.join
            && let Some(e) = self.und.last_mut()
            && e.del.is_empty()
            && Buf::end_of(e.at, &e.ins) == a
            && !ins.starts_with(' ')
        {
            e.ins.push_str(ins);
            grouped = true;
        }
        if !grouped {
            if self.saved > self.und.len() {
                self.saved = usize::MAX;
            }
            self.und.push(Edit {
                at: a,
                del,
                ins: ins.to_string(),
                cur: self.cur,
            });
            if self.und.len() > 1000 {
                self.und.remove(0);
                self.saved = self.saved.wrapping_sub(1);
            }
        }
        self.join = one;
        self.red.clear();
        self.cur = self.splice_raw(a, b, ins);
        self.anc = None;
        self.want = col(&self.l[self.cur.0], self.cur.1);
        self.dirty = true;
        self.chg = None;
    }

    /// Undoes (`re` false) or redoes (`re` true) the last change. Returns `false` when there is nothing to do.
    pub fn undo(&mut self, re: bool) -> bool {
        let e = if re { self.red.pop() } else { self.und.pop() };
        let Some(e) = e else {
            return false;
        };
        if re {
            let end = Buf::end_of(e.at, &e.del);
            self.cur = self.splice_raw(e.at, end, &e.ins);
            self.und.push(e);
        } else {
            let end = Buf::end_of(e.at, &e.ins);
            self.splice_raw(e.at, end, &e.del);
            self.cur = e.cur;
            self.red.push(e);
        }
        self.join = false;
        self.anc = None;
        self.dirty = self.und.len() != self.saved;
        self.clamp();
        self.want = col(&self.l[self.cur.0], self.cur.1);
        true
    }

    /// Types `s` at the cursor, replacing the selection.
    pub fn insert(&mut self, s: &str) {
        let (a, b) = self.sel().unwrap_or((self.cur, self.cur));
        self.splice(a, b, s);
    }

    /// Starts a new line at the cursor and keeps the current line's indentation.
    pub fn newline(&mut self) {
        let ind: String = self.l[self.cur.0]
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .take(self.cur.1)
            .collect();
        self.join = false;
        self.insert(&format!("\n{ind}"));
    }

    /// Inserts one level of indentation (a tab or spaces up to the next tab stop).
    pub fn tab(&mut self) {
        if self.tabs {
            self.insert("\t");
        } else {
            let c = col(&self.l[self.cur.0], self.cur.1);
            self.insert(&" ".repeat(TABW - c % TABW));
        }
    }

    /// Deletes the selection, or the character before (`back`) or after the cursor.
    pub fn del(&mut self, back: bool) {
        if let Some((a, b)) = self.sel() {
            self.splice(a, b, "");
            return;
        }
        let (y, x) = self.cur;
        let (a, b) = if back {
            if x > 0 {
                ((y, x - 1), (y, x))
            } else if y > 0 {
                ((y - 1, self.len(y - 1)), (y, 0))
            } else {
                return;
            }
        } else if x < self.len(y) {
            ((y, x), (y, x + 1))
        } else if y + 1 < self.l.len() {
            ((y, x), (y + 1, 0))
        } else {
            return;
        };
        self.join = false;
        self.splice(a, b, "");
    }

    /// Starts or extends the selection when `shift` is held, drops it otherwise.
    pub fn mark(&mut self, shift: bool) {
        if shift {
            if self.anc.is_none() {
                self.anc = Some(self.cur);
            }
        } else {
            self.anc = None;
        }
        self.join = false;
    }

    /// Moves the cursor one character left or right, wrapping across lines.
    pub fn step(&mut self, right: bool) {
        let (y, x) = self.cur;
        self.cur = if right {
            if x < self.len(y) {
                (y, x + 1)
            } else if y + 1 < self.l.len() {
                (y + 1, 0)
            } else {
                (y, x)
            }
        } else if x > 0 {
            (y, x - 1)
        } else if y > 0 {
            (y - 1, self.len(y - 1))
        } else {
            (y, x)
        };
        self.want = col(&self.l[self.cur.0], self.cur.1);
    }

    /// Moves the cursor to the start of the next or previous word.
    pub fn word(&mut self, right: bool) {
        let (y, x) = self.cur;
        let cs: Vec<char> = self.l[y].chars().collect();
        let n = cs.len();
        let nx = if right {
            if x >= n {
                return self.step(/* right = */ true);
            }
            let mut i = x;
            let w = is_word(cs[i]);
            while i < n && !cs[i].is_whitespace() && is_word(cs[i]) == w {
                i += 1;
            }
            while i < n && cs[i].is_whitespace() {
                i += 1;
            }
            i
        } else {
            if x == 0 {
                return self.step(/* right = */ false);
            }
            let mut i = x;
            while i > 0 && cs[i - 1].is_whitespace() {
                i -= 1;
            }
            if i > 0 {
                let w = is_word(cs[i - 1]);
                while i > 0 && !cs[i - 1].is_whitespace() && is_word(cs[i - 1]) == w {
                    i -= 1;
                }
            }
            i
        };
        self.cur = (y, nx);
        self.want = col(&self.l[y], nx);
    }

    /// Moves the cursor `n` lines up or down, keeping its display column.
    pub fn vert(&mut self, down: bool, n: usize) {
        let y = if down {
            (self.cur.0 + n).min(self.l.len() - 1)
        } else {
            self.cur.0.saturating_sub(n)
        };
        self.cur = (y, idx(&self.l[y], self.want));
    }

    /// Moves the cursor to the first non-blank character of the line, or to column 0 when it is already there.
    pub fn home(&mut self) {
        let y = self.cur.0;
        let ind = self.l[y].chars().take_while(|c| c.is_whitespace()).count();
        self.cur.1 = if self.cur.1 == ind { 0 } else { ind };
        self.want = col(&self.l[y], self.cur.1);
    }

    /// Moves the cursor to the end of the line.
    pub fn end(&mut self) {
        self.cur.1 = self.len(self.cur.0);
        self.want = col(&self.l[self.cur.0], self.cur.1);
    }

    /// Puts the cursor at `p` and drops the selection.
    pub fn goto(&mut self, p: Pos) {
        self.cur = p;
        self.anc = None;
        self.clamp();
        self.want = col(&self.l[self.cur.0], self.cur.1);
    }

    /// Moves the cursor to `p` and keeps the selection anchor, so a selection grows or shrinks.
    pub fn moveto(&mut self, p: Pos) {
        self.cur = p;
        self.clamp();
        self.want = col(&self.l[self.cur.0], self.cur.1);
    }

    /// Selects the whole text.
    pub fn all(&mut self) {
        self.anc = Some((0, 0));
        let y = self.l.len() - 1;
        self.cur = (y, self.len(y));
    }

    /// Finds `q` (case-insensitive) after (`fwd`) or before the cursor, wrapping around, and selects it.
    pub fn find(&mut self, q: &str, fwd: bool) -> bool {
        if q.is_empty() {
            return false;
        }
        let q = q.to_lowercase();
        let qn = q.chars().count();
        let n = self.l.len();
        let start = self.sel().map_or(self.cur, |s| if fwd { s.1 } else { s.0 });
        for k in 0..=n {
            let y = if fwd {
                (start.0 + k) % n
            } else {
                (start.0 + n * 2 - k) % n
            };
            let low = self.l[y].to_lowercase();
            let hits: Vec<usize> = low
                .match_indices(&q)
                .map(|(b, _)| low[..b].chars().count())
                .collect();
            let hit = if fwd {
                hits.into_iter()
                    .find(|&x| k > 0 || x >= start.1)
                    .filter(|&x| !(k == n && x >= start.1))
            } else {
                hits.into_iter().rev().find(|&x| k > 0 || x + qn <= start.1)
            };
            if let Some(x) = hit {
                self.anc = Some((y, x));
                self.cur = (y, x + qn);
                self.want = col(&self.l[y], self.cur.1);
                return true;
            }
        }
        false
    }

    /// Scrolls so the cursor is inside a view `h` lines high and `w` columns wide.
    pub fn follow(&mut self, h: usize, w: usize) {
        let h = h.max(1);
        let w = w.max(1);
        let y = self.cur.0;
        if y < self.top {
            self.top = y;
        } else if y >= self.top + h {
            self.top = y + 1 - h;
        }
        let c = col(&self.l[y], self.cur.1);
        if c < self.left {
            self.left = c;
        } else if c >= self.left + w {
            self.left = c + 1 - w;
        }
    }
}

/// Writes `b` to `p` through a fresh temp file next to it (created exclusively, so it never follows a planted link) and keeps the file's permissions, such as the executable bit.
fn write_keep(p: &Path, b: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let perm = std::fs::metadata(p).map(|m| m.permissions());
    let mut n = p.as_os_str().to_owned();
    n.push(format!(".{}.noname-tmp", std::process::id()));
    let t = PathBuf::from(n);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let r = o
        .open(&t)
        .and_then(|mut f| f.write_all(b).and_then(|()| f.sync_all()))
        .and_then(|()| match perm {
            Ok(pm) => std::fs::set_permissions(&t, pm),
            Err(_) => Ok(()),
        })
        .and_then(|()| std::fs::rename(&t, p));
    if r.is_err() {
        // lint-allow(drop-call-result): the write error in r is returned, a leftover temp file matters less
        let _ = std::fs::remove_file(&t);
    }
    r
}

/// Lines of `new` that differ from `old`, as one half-open range after the common start and end are taken off.
fn changed(old: &[String], new: &[String]) -> Option<(usize, usize)> {
    let pre = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    if pre == old.len() && pre == new.len() {
        return None;
    }
    let suf = old[pre..]
        .iter()
        .rev()
        .zip(new[pre..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let end = new.len() - suf;
    Some((pre, end.max(pre + 1).min(new.len())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(t: &str) -> (crate::scratch::Scratch, Buf) {
        let s = crate::scratch::Scratch::new("code-buf");
        let p = s.join("f.rs");
        std::fs::write(&p, t).unwrap();
        let b = Buf::open(&p).unwrap();
        (s, b)
    }

    #[test]
    fn keeps_line_endings_and_final_newline() {
        assert_eq!(mk("a\r\nb\r\n").1.text(), "a\r\nb\r\n");
        assert_eq!(mk("a\nb").1.text(), "a\nb");
        assert_eq!(mk("").1.text(), "");
    }

    #[test]
    fn typing_groups_into_one_undo_step() {
        let (_s, mut b) = mk("x\n");
        for c in ["a", "b", "c"] {
            b.insert(c);
        }
        assert_eq!(b.l[0], "abcx");
        assert!(b.dirty);
        b.undo(/* re = */ false);
        assert_eq!(b.l[0], "x");
        assert!(!b.dirty);
        b.undo(/* re = */ true);
        assert_eq!(b.l[0], "abcx");
    }

    #[test]
    fn newline_keeps_indent_and_undo_joins_lines() {
        let (_s, mut b) = mk("    let a = 1;\n");
        b.end();
        b.newline();
        assert_eq!(b.l, ["    let a = 1;", "    "]);
        assert_eq!(b.cur, (1, 4));
        b.undo(/* re = */ false);
        assert_eq!(b.l, ["    let a = 1;"]);
    }

    #[test]
    fn deletes_selection_across_lines() {
        let (_s, mut b) = mk("one\ntwo\nthree\n");
        b.goto((0, 1));
        b.mark(/* shift = */ true);
        b.moveto((2, 2));
        assert_eq!(b.get((0, 1), (2, 2)), "ne\ntwo\nth");
        b.del(true);
        assert_eq!(b.l[0], "oree");
        b.undo(/* re = */ false);
        assert_eq!(b.l[..3], ["one", "two", "three"]);
    }

    #[test]
    fn finds_and_wraps_around() {
        let (_s, mut b) = mk("foo bar\nbaz foo\n");
        assert!(b.find("FOO", /* fwd = */ true));
        assert_eq!(b.sel(), Some(((0, 0), (0, 3))));
        assert!(b.find("foo", /* fwd = */ true));
        assert_eq!(b.sel(), Some(((1, 4), (1, 7))));
        assert!(b.find("foo", /* fwd = */ true));
        assert_eq!(b.sel(), Some(((0, 0), (0, 3))));
        assert!(!b.find("nope", /* fwd = */ true));
    }

    #[test]
    fn marks_the_changed_lines() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            changed(&s(&["a", "b", "c"]), &s(&["a", "X", "Y", "c"])),
            Some((1, 3))
        );
        assert_eq!(changed(&s(&["a", "b"]), &s(&["a", "b"])), None);
        assert_eq!(changed(&s(&["a", "b", "c"]), &s(&["a", "c"])), Some((1, 2)));
    }

    #[cfg(unix)]
    #[test]
    fn saving_keeps_the_executable_bit() {
        use std::os::unix::fs::PermissionsExt;
        let (_s, mut b) = mk("#!/bin/sh\n");
        std::fs::set_permissions(&b.path, std::fs::Permissions::from_mode(0o755)).unwrap();
        b.insert("x");
        b.save(/* force = */ true).unwrap();
        let m = std::fs::metadata(&b.path).unwrap().permissions().mode();
        assert_eq!(m & 0o777, 0o755);
    }

    #[test]
    fn columns_count_tabs_and_wide_chars() {
        assert_eq!(col("\tx", 1), 4);
        assert_eq!(col("a\tx", 2), 4);
        assert_eq!(col("日本", 1), 2);
        assert_eq!(idx("日本x", 3), 1);
    }
}
