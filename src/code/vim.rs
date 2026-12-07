//! Vim keys for the code view: normal, insert and visual modes with the common motions and operators.

use super::buf::{Buf, Pos};
use crate::{K, Ke, M};

/// Editing mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Keys move and run commands.
    Normal,
    /// Keys type text.
    Insert,
    /// Keys move one end of a character selection.
    Visual,
    /// Keys move one end of a selection of whole lines.
    Line,
}

/// What the view has to do after a vim key.
#[derive(Debug, PartialEq, Eq)]
pub enum Act {
    /// The key was handled.
    Done,
    /// The key is not a vim key here; the view handles it as usual.
    Pass,
    /// Open the find prompt (`/`).
    Find,
    /// Open the command prompt (`:`).
    Cmd,
    /// Find the last search again, forwards or backwards (`n`, `N`).
    Again(bool),
    /// Put this text into the clipboard (yank or delete); it ends with a newline when it is whole lines.
    Yank(String),
    /// Put the clipboard after (`p`) or before (`P`) the cursor.
    Paste(bool),
}

/// Vim state: mode, pending count, operator and prefix.
pub struct Vim {
    /// Current mode.
    pub mode: Mode,
    cnt: usize,
    op: Option<char>,
    pre: Option<char>,
}

impl Default for Vim {
    fn default() -> Vim {
        Vim::new()
    }
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn class(c: char) -> u8 {
    if c.is_whitespace() {
        0
    } else if word_char(c) {
        1
    } else {
        2
    }
}

fn at(b: &Buf, p: Pos) -> Option<char> {
    b.l[p.0].chars().nth(p.1)
}

fn next(b: &Buf, p: Pos) -> Option<Pos> {
    if p.1 < b.len(p.0) {
        Some((p.0, p.1 + 1))
    } else if p.0 + 1 < b.l.len() {
        Some((p.0 + 1, 0))
    } else {
        None
    }
}

fn prev(b: &Buf, p: Pos) -> Option<Pos> {
    if p.1 > 0 {
        Some((p.0, p.1 - 1))
    } else if p.0 > 0 {
        Some((p.0 - 1, b.len(p.0 - 1)))
    } else {
        None
    }
}

fn cls(b: &Buf, p: Pos) -> u8 {
    at(b, p).map_or(0, class)
}

/// Start of the next word (`w`).
fn word_fwd(b: &Buf, mut p: Pos) -> Pos {
    let c = cls(b, p);
    let y = p.0;
    while let Some(n) = next(b, p) {
        p = n;
        if p.0 != y || cls(b, p) != c {
            break;
        }
    }
    while cls(b, p) == 0 && b.len(p.0) > 0 {
        match next(b, p) {
            Some(n) => p = n,
            None => break,
        }
    }
    p
}

/// End of the current or next word (`e`).
fn word_end(b: &Buf, mut p: Pos) -> Pos {
    if let Some(n) = next(b, p) {
        p = n;
    }
    while cls(b, p) == 0 {
        match next(b, p) {
            Some(n) => p = n,
            None => return p,
        }
    }
    let c = cls(b, p);
    while let Some(n) = next(b, p) {
        if n.0 != p.0 || cls(b, n) != c {
            break;
        }
        p = n;
    }
    p
}

/// Start of the current or previous word (`b`).
fn word_back(b: &Buf, mut p: Pos) -> Pos {
    if let Some(n) = prev(b, p) {
        p = n;
    }
    while cls(b, p) == 0 {
        match prev(b, p) {
            Some(n) => p = n,
            None => return p,
        }
    }
    let c = cls(b, p);
    while let Some(n) = prev(b, p) {
        if n.0 != p.0 || cls(b, n) != c {
            break;
        }
        p = n;
    }
    p
}

fn indent(b: &Buf, y: usize) -> usize {
    b.l[y].chars().take_while(|c| c.is_whitespace()).count()
}

/// Text of lines `a..=z` followed by a newline, as a line-wise yank.
fn lines(b: &Buf, a: usize, z: usize) -> String {
    let mut s = b.l[a..=z].join("\n");
    s.push('\n');
    s
}

/// Deletes lines `a..=z` and leaves the cursor on the line that took their place.
fn drop_lines(b: &mut Buf, a: usize, z: usize) {
    if z + 1 < b.l.len() {
        b.splice((a, 0), (z + 1, 0), "");
    } else if a > 0 {
        let n = b.len(a - 1);
        let e = b.len(z);
        b.splice((a - 1, n), (z, e), "");
    } else {
        let e = b.len(z);
        b.splice((0, 0), (z, e), "");
    }
    let y = a.min(b.l.len() - 1);
    b.goto((y, indent(b, y)));
}

impl Vim {
    /// Vim state in normal mode.
    pub fn new() -> Vim {
        Vim {
            mode: Mode::Normal,
            cnt: 0,
            op: None,
            pre: None,
        }
    }

    fn clear(&mut self) {
        self.cnt = 0;
        self.op = None;
        self.pre = None;
    }

    fn leave_visual(&mut self, b: &mut Buf) {
        b.anc = None;
        b.vline = false;
        self.mode = Mode::Normal;
    }

    /// Where motion `c` takes the cursor `n` times, and whether an operator over it covers whole lines
    /// or includes the end character; `None` when `c` is no motion.
    fn motion(b: &Buf, c: char, n: usize, p: Pos) -> Option<(Pos, bool, bool)> {
        let mut q = p;
        let (mut line, mut incl) = (false, false);
        match c {
            'h' => q.1 = q.1.saturating_sub(n),
            'l' => q.1 = (q.1 + n).min(b.len(q.0)),
            'j' => {
                q.0 = (q.0 + n).min(b.l.len() - 1);
                line = true;
            }
            'k' => {
                q.0 = q.0.saturating_sub(n);
                line = true;
            }
            'w' => {
                for _ in 0..n {
                    q = word_fwd(b, q);
                }
            }
            'e' => {
                for _ in 0..n {
                    q = word_end(b, q);
                }
                incl = true;
            }
            'b' => {
                for _ in 0..n {
                    q = word_back(b, q);
                }
            }
            '0' => q.1 = 0,
            '^' => q.1 = indent(b, q.0),
            '$' => q.1 = b.len(q.0),
            'G' => {
                q = (
                    (if n > 1 { n - 1 } else { b.l.len() - 1 }).min(b.l.len() - 1),
                    0,
                );
                q.1 = indent(b, q.0);
                line = true;
            }
            _ => return None,
        }
        Some((q, line, incl))
    }

    fn put(b: &mut Buf, q: Pos, keep_col: bool) {
        if keep_col {
            let want = b.want;
            b.moveto((q.0, super::buf::idx(&b.l[q.0], want)));
            b.want = want;
        } else {
            b.moveto(q);
        }
    }

    /// Handles key `k` for buffer `b`; `h` is the height of the text area for page moves.
    pub fn key(&mut self, b: &mut Buf, k: &Ke, h: usize) -> Act {
        let ct = k.modifiers.contains(M::CONTROL);
        if self.mode == Mode::Insert {
            if k.code == K::Esc {
                self.mode = Mode::Normal;
                if b.cur.1 > 0 {
                    b.goto((b.cur.0, b.cur.1 - 1));
                }
                return Act::Done;
            }
            return Act::Pass;
        }
        let ch = match k.code {
            K::Char('r') if ct && self.mode == Mode::Normal => {
                b.undo(/* re = */ true);
                return Act::Done;
            }
            K::Char('d') if ct => {
                self.scroll(b, h / 2, /* down = */ true);
                return Act::Done;
            }
            K::Char('u') if ct => {
                self.scroll(b, h / 2, /* down = */ false);
                return Act::Done;
            }
            _ if ct || k.modifiers.contains(M::ALT) => return Act::Pass,
            K::Char(c) => c,
            K::Left => 'h',
            K::Right => 'l',
            K::Up => 'k',
            K::Down => 'j',
            K::Home => '0',
            K::End => '$',
            K::Esc => {
                let busy = self.cnt > 0 || self.op.is_some() || self.pre.is_some();
                self.clear();
                if matches!(self.mode, Mode::Visual | Mode::Line) {
                    self.leave_visual(b);
                    return Act::Done;
                }
                return if busy { Act::Done } else { Act::Pass };
            }
            K::Backspace => 'h',
            K::Enter => 'j',
            K::Delete => 'x',
            K::Tab | K::BackTab => return Act::Done,
            _ => return Act::Pass,
        };
        if let Some(p) = self.pre.take() {
            return self.prefixed(b, p, ch);
        }
        if ch.is_ascii_digit() && (ch != '0' || self.cnt > 0) {
            self.cnt = (self.cnt * 10 + ch.to_digit(10).map_or(0, |d| d as usize)).min(100_000);
            return Act::Done;
        }
        let n = self.cnt.max(1);
        let explicit = self.cnt > 0;
        if matches!(self.mode, Mode::Visual | Mode::Line) {
            return self.visual(b, ch, n, explicit);
        }
        if let Some(op) = self.op {
            return self.operate(b, op, ch, n, explicit);
        }
        self.cnt = 0;
        if let Some((q, _, _)) =
            Vim::motion(b, if ch == 'G' && !explicit { 'G' } else { ch }, n, b.cur)
        {
            let q = if ch == 'G' && explicit {
                (
                    (n - 1).min(b.l.len() - 1),
                    indent(b, (n - 1).min(b.l.len() - 1)),
                )
            } else {
                q
            };
            Vim::put(b, q, matches!(ch, 'j' | 'k'));
            return Act::Done;
        }
        match ch {
            'g' | 'r' | 'f' | 'F' | 't' | 'T' => {
                self.pre = Some(ch);
                self.cnt = n;
            }
            'i' => self.mode = Mode::Insert,
            'a' => {
                if b.cur.1 < b.len(b.cur.0) {
                    b.goto((b.cur.0, b.cur.1 + 1));
                }
                self.mode = Mode::Insert;
            }
            'I' => {
                b.goto((b.cur.0, indent(b, b.cur.0)));
                self.mode = Mode::Insert;
            }
            'A' => {
                b.goto((b.cur.0, b.len(b.cur.0)));
                self.mode = Mode::Insert;
            }
            'o' => {
                b.goto((b.cur.0, b.len(b.cur.0)));
                b.newline();
                self.mode = Mode::Insert;
            }
            'O' => {
                let y = b.cur.0;
                let ind: String = b.l[y].chars().take_while(|c| c.is_whitespace()).collect();
                b.splice((y, 0), (y, 0), &format!("{ind}\n"));
                b.goto((y, ind.chars().count()));
                self.mode = Mode::Insert;
            }
            'v' => {
                b.anc = Some(b.cur);
                b.vline = false;
                self.mode = Mode::Visual;
            }
            'V' => {
                b.anc = Some(b.cur);
                b.vline = true;
                self.mode = Mode::Line;
            }
            'x' | 'X' => {
                let (y, x) = b.cur;
                let (a, z) = if ch == 'x' {
                    ((y, x), (y, (x + n).min(b.len(y))))
                } else {
                    ((y, x.saturating_sub(n)), (y, x))
                };
                if a == z {
                    return Act::Done;
                }
                let t = b.get(a, z);
                b.splice(a, z, "");
                b.goto(a);
                return Act::Yank(t);
            }
            'D' | 'C' => {
                let (y, x) = b.cur;
                let t = b.get((y, x), (y, b.len(y)));
                let n = b.len(y);
                b.splice((y, x), (y, n), "");
                b.goto((y, x));
                if ch == 'C' {
                    self.mode = Mode::Insert;
                }
                return Act::Yank(t);
            }
            'J' => {
                for _ in 0..n {
                    let y = b.cur.0;
                    if y + 1 >= b.l.len() {
                        break;
                    }
                    let e = b.len(y);
                    let ind = indent(b, y + 1);
                    b.splice((y, e), (y + 1, ind), " ");
                    b.goto((y, e));
                }
            }
            'd' | 'c' | 'y' | '>' | '<' => {
                self.op = Some(ch);
                self.cnt = if explicit { n } else { 0 };
            }
            'p' | 'P' => return Act::Paste(ch == 'p'),
            'u' => {
                for _ in 0..n {
                    b.undo(/* re = */ false);
                }
            }
            '/' => return Act::Find,
            ':' => return Act::Cmd,
            'n' => return Act::Again(true),
            'N' => return Act::Again(false),
            _ => {}
        }
        Act::Done
    }

    fn scroll(&mut self, b: &mut Buf, n: usize, down: bool) {
        let n = n.max(1);
        b.top = if down {
            (b.top + n).min(b.l.len().saturating_sub(1))
        } else {
            b.top.saturating_sub(n)
        };
        b.vert(down, n);
    }

    fn prefixed(&mut self, b: &mut Buf, p: char, ch: char) -> Act {
        let n = self.cnt.max(1);
        self.cnt = 0;
        match p {
            'g' if ch == 'g' => {
                let y = if n > 1 { (n - 1).min(b.l.len() - 1) } else { 0 };
                let q = (y, indent(b, y));
                if let Some(op) = self.op.take() {
                    return self.apply(
                        b, op, b.cur, q, /* line = */ true, /* incl = */ false,
                    );
                }
                Vim::put(b, q, /* keep_col = */ false);
            }
            'r' => {
                let (y, x) = b.cur;
                if x + n <= b.len(y) {
                    b.splice((y, x), (y, x + n), &ch.to_string().repeat(n));
                    b.goto((y, x + n - 1));
                }
            }
            'f' | 'F' | 't' | 'T' => {
                let (y, x) = b.cur;
                let cs: Vec<char> = b.l[y].chars().collect();
                let mut q = None;
                let mut from = x;
                for _ in 0..n {
                    let hit = if p == 'f' || p == 't' {
                        cs.iter()
                            .enumerate()
                            .skip(from + 1)
                            .find(|(_, c)| **c == ch)
                            .map(|(i, _)| i)
                    } else {
                        cs.iter()
                            .enumerate()
                            .take(from)
                            .rev()
                            .find(|(_, c)| **c == ch)
                            .map(|(i, _)| i)
                    };
                    match hit {
                        Some(i) => {
                            from = i;
                            q = Some(i);
                        }
                        None => break,
                    }
                }
                let Some(i) = q else {
                    self.op = None;
                    return Act::Done;
                };
                let i = match p {
                    't' => i - 1,
                    'T' => i + 1,
                    _ => i,
                };
                if let Some(op) = self.op.take() {
                    let fwd = p == 'f' || p == 't';
                    return self.apply(b, op, b.cur, (y, i), /* line = */ false, fwd);
                }
                if matches!(self.mode, Mode::Visual | Mode::Line) {
                    b.moveto((y, i));
                } else {
                    b.goto((y, i));
                }
            }
            _ => self.op = None,
        }
        Act::Done
    }

    fn operate(&mut self, b: &mut Buf, op: char, ch: char, n: usize, explicit: bool) -> Act {
        self.cnt = 0;
        if ch == op {
            self.op = None;
            let y = b.cur.0;
            let z = (y + n - 1).min(b.l.len() - 1);
            return self.apply(
                b,
                op,
                (y, 0),
                (z, 0),
                /* line = */ true,
                /* incl = */ false,
            );
        }
        if matches!(ch, 'g' | 'f' | 'F' | 't' | 'T') {
            self.pre = Some(ch);
            self.cnt = n;
            return Act::Done;
        }
        self.op = None;
        let m = if op == 'c' && ch == 'w' { 'e' } else { ch };
        let Some((q, line, incl)) = Vim::motion(b, m, n, b.cur) else {
            return Act::Done;
        };
        let q = if ch == 'G' && explicit {
            ((n - 1).min(b.l.len() - 1), 0)
        } else {
            q
        };
        self.apply(b, op, b.cur, q, line, incl)
    }

    fn apply(&mut self, b: &mut Buf, op: char, p: Pos, q: Pos, line: bool, incl: bool) -> Act {
        let (a, z) = if p <= q { (p, q) } else { (q, p) };
        if line || matches!(op, '>' | '<') {
            return self.lines_op(b, op, a.0, z.0);
        }
        let z = if incl {
            next(b, z)
                .filter(|n| n.0 == z.0)
                .unwrap_or((z.0, b.len(z.0)))
        } else {
            z
        };
        if a == z {
            return Act::Done;
        }
        let t = b.get(a, z);
        match op {
            'y' => b.goto(a),
            'd' => {
                b.splice(a, z, "");
                b.goto(a);
            }
            'c' => {
                b.splice(a, z, "");
                b.goto(a);
                self.mode = Mode::Insert;
            }
            _ => return Act::Done,
        }
        Act::Yank(t)
    }

    fn lines_op(&mut self, b: &mut Buf, op: char, a: usize, z: usize) -> Act {
        let t = lines(b, a, z);
        match op {
            'y' => {
                b.goto((a, b.cur.1.min(b.len(a))));
            }
            'd' => drop_lines(b, a, z),
            'c' => {
                let ind: String = b.l[a].chars().take_while(|c| c.is_whitespace()).collect();
                let e = b.len(z);
                b.splice((a, 0), (z, e), &ind);
                b.goto((a, ind.chars().count()));
                self.mode = Mode::Insert;
            }
            '>' | '<' => {
                for y in a..=z {
                    if op == '>' {
                        if !b.l[y].is_empty() {
                            b.splice((y, 0), (y, 0), "    ");
                        }
                    } else {
                        let n = b.l[y].chars().take(4).take_while(|c| *c == ' ').count();
                        let n = if b.l[y].starts_with('\t') { 1 } else { n };
                        b.splice((y, 0), (y, n), "");
                    }
                }
                b.goto((a, indent(b, a)));
                return Act::Done;
            }
            _ => return Act::Done,
        }
        Act::Yank(t)
    }

    fn visual(&mut self, b: &mut Buf, ch: char, n: usize, explicit: bool) -> Act {
        self.cnt = 0;
        if let Some((q, _, _)) = Vim::motion(b, ch, n, b.cur) {
            let q = if ch == 'G' && explicit {
                ((n - 1).min(b.l.len() - 1), 0)
            } else {
                q
            };
            Vim::put(b, q, matches!(ch, 'j' | 'k'));
            return Act::Done;
        }
        let Some(anc) = b.anc else {
            self.leave_visual(b);
            return Act::Done;
        };
        match ch {
            'g' | 'f' | 'F' | 't' | 'T' => {
                self.pre = Some(ch);
                self.cnt = n;
                Act::Done
            }
            'v' | 'V' => {
                let to = if ch == 'v' { Mode::Visual } else { Mode::Line };
                if self.mode == to {
                    self.leave_visual(b);
                } else {
                    self.mode = to;
                    b.vline = to == Mode::Line;
                }
                Act::Done
            }
            'o' => {
                let c = b.cur;
                b.cur = anc;
                b.anc = Some(c);
                Act::Done
            }
            'd' | 'x' | 'y' | 'c' | '>' | '<' => {
                let op = if ch == 'x' { 'd' } else { ch };
                let line = self.mode == Mode::Line;
                self.leave_visual(b);
                if line {
                    return self.lines_op(b, op, anc.0.min(b.cur.0), anc.0.max(b.cur.0));
                }
                self.apply(
                    b, op, anc, b.cur, /* line = */ false, /* incl = */ true,
                )
            }
            'p' | 'P' => {
                let (a, z) = if anc <= b.cur {
                    (anc, b.cur)
                } else {
                    (b.cur, anc)
                };
                let z = next(b, z)
                    .filter(|x| x.0 == z.0)
                    .unwrap_or((z.0, b.len(z.0)));
                let line = self.mode == Mode::Line;
                self.leave_visual(b);
                if line {
                    drop_lines(b, a.0, z.0);
                    return Act::Paste(false);
                }
                b.splice(a, z, "");
                b.goto(a);
                Act::Paste(false)
            }
            ':' => Act::Cmd,
            _ => Act::Done,
        }
    }
}

/// Puts `t` into `b` after (`after`) or before the cursor; text ending in a newline goes in as whole lines.
pub fn paste(b: &mut Buf, t: &str, after: bool) {
    if t.is_empty() {
        return;
    }
    let y = b.cur.0;
    if let Some(body) = t.strip_suffix('\n') {
        if after {
            let e = b.len(y);
            b.splice((y, e), (y, e), &format!("\n{body}"));
            b.goto((y + 1, indent(b, y + 1)));
        } else {
            b.splice((y, 0), (y, 0), t);
            b.goto((y, indent(b, y)));
        }
        return;
    }
    let x = if after {
        (b.cur.1 + 1).min(b.len(y))
    } else {
        b.cur.1
    };
    b.splice((y, x), (y, x), t);
    let e = b.cur;
    b.goto(prev(b, e).unwrap_or(e));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buf(t: &str) -> (crate::scratch::Scratch, Buf) {
        let s = crate::scratch::Scratch::new("vim");
        let p = s.join("v.txt");
        std::fs::write(&p, t).unwrap();
        let b = Buf::open(&p).unwrap();
        (s, b)
    }

    fn keys(v: &mut Vim, b: &mut Buf, ks: &str) -> Vec<Act> {
        ks.chars()
            .map(|c| {
                let k = if c == '\x1b' {
                    Ke::new(K::Esc, M::NONE)
                } else {
                    Ke::new(K::Char(c), M::NONE)
                };
                let a = v.key(b, &k, 20);
                if a == Act::Pass && v.mode == Mode::Insert {
                    b.insert(&c.to_string());
                }
                a
            })
            .collect()
    }

    #[test]
    fn motions_and_counts() {
        let (_s, mut b) = buf("fn main() {\n    let x = 1;\n}\n");
        let mut v = Vim::new();
        keys(&mut v, &mut b, "w");
        assert_eq!(b.cur, (0, 3));
        keys(&mut v, &mut b, "2w");
        assert_eq!(b.cur, (0, 10));
        keys(&mut v, &mut b, "j^");
        assert_eq!(b.cur, (1, 4));
        keys(&mut v, &mut b, "e");
        assert_eq!(b.cur, (1, 6));
        keys(&mut v, &mut b, "$");
        assert_eq!(b.cur, (1, 14));
        keys(&mut v, &mut b, "gg");
        assert_eq!(b.cur, (0, 0));
        keys(&mut v, &mut b, "G");
        assert_eq!(b.cur.0, 2);
        keys(&mut v, &mut b, "2G");
        assert_eq!(b.cur.0, 1);
        keys(&mut v, &mut b, "0f=");
        assert_eq!(b.cur, (1, 10));
    }

    #[test]
    fn operators_yank_and_paste() {
        let (_s, mut b) = buf("one two three\nsecond\nthird\n");
        let mut v = Vim::new();
        let a = keys(&mut v, &mut b, "dw");
        assert_eq!(a[1], Act::Yank("one ".into()));
        assert_eq!(b.l[0], "two three");
        keys(&mut v, &mut b, "cwTWO\x1b");
        assert_eq!(b.l[0], "TWO three");
        assert_eq!(v.mode, Mode::Normal);
        let a = keys(&mut v, &mut b, "jdd");
        assert_eq!(a[2], Act::Yank("second\n".into()));
        assert_eq!(b.l, ["TWO three", "third"]);
        paste(&mut b, "second\n", /* after = */ true);
        assert_eq!(b.l, ["TWO three", "third", "second"]);
        keys(&mut v, &mut b, "u");
        assert_eq!(b.l, ["TWO three", "third"]);
        keys(&mut v, &mut b, "ggx");
        assert_eq!(b.l[0], "WO three");
        keys(&mut v, &mut b, "A!\x1b");
        assert_eq!(b.l[0], "WO three!");
        keys(&mut v, &mut b, "ra");
        assert_eq!(b.l[0], "WO threea");
        keys(&mut v, &mut b, "oxy\x1b");
        assert_eq!(b.l, ["WO threea", "xy", "third"]);
        keys(&mut v, &mut b, "kJ");
        assert_eq!(b.l, ["WO threea xy", "third"]);
    }

    #[test]
    fn visual_modes() {
        let (_s, mut b) = buf("abc def\nline two\nline three\n");
        let mut v = Vim::new();
        let a = keys(&mut v, &mut b, "vey");
        assert_eq!(a[2], Act::Yank("abc".into()));
        assert_eq!(v.mode, Mode::Normal);
        let a = keys(&mut v, &mut b, "jVjd");
        assert_eq!(a[3], Act::Yank("line two\nline three\n".into()));
        assert_eq!(b.l, ["abc def"]);
        keys(&mut v, &mut b, "V>");
        assert_eq!(b.l, ["    abc def"]);
        keys(&mut v, &mut b, "<<");
        assert_eq!(b.l, ["abc def"]);
    }

    #[test]
    fn last_line_delete_keeps_the_rest() {
        let (_s, mut b) = buf("a\nb\n");
        let mut v = Vim::new();
        keys(&mut v, &mut b, "jdd");
        assert_eq!(b.l, ["a"]);
        keys(&mut v, &mut b, "dd");
        assert_eq!(b.l, [""]);
    }
}
