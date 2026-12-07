//! A small syntax highlighter for the code view: keywords, types, strings, numbers,
//! comments and calls for common languages, with no grammar files and no dependencies.

use std::path::Path;

/// Kind of a highlighted piece of text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tok {
    /// Ordinary text.
    Plain,
    /// A language keyword.
    Kw,
    /// A type or constant name (starts with an upper-case letter).
    Ty,
    /// A string or character literal.
    Str,
    /// A number.
    Num,
    /// A comment.
    Com,
    /// A function or macro being called.
    Call,
}

/// Highlighting rules for one language.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Lang {
    /// Short name shown in the status line.
    pub name: &'static str,
    line: &'static [&'static str],
    block: Option<(&'static str, &'static str)>,
    kw: &'static [&'static str],
    quotes: &'static str,
}

/// State carried from one line to the next: inside a block comment or a multi-line string.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Carry {
    /// Nothing open.
    #[default]
    None,
    /// Inside a block comment.
    Block,
    /// Inside a string opened with this quote character.
    Str(char),
}

#[rustfmt::skip]
const RS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
    "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move",
    "mut", "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true",
    "type", "unsafe", "use", "where", "while",
];
#[rustfmt::skip]
const PY: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif",
    "else", "except", "False", "finally", "for", "from", "global", "if", "import", "in", "is",
    "lambda", "None", "nonlocal", "not", "or", "pass", "raise", "return", "self", "True", "try",
    "while", "with", "yield",
];
#[rustfmt::skip]
const JS: &[&str] = &[
    "as", "async", "await", "break", "case", "catch", "class", "const", "continue", "default",
    "delete", "do", "else", "enum", "export", "extends", "false", "finally", "for", "from",
    "function", "if", "implements", "import", "in", "instanceof", "interface", "let", "new",
    "null", "of", "private", "protected", "public", "readonly", "return", "static", "super",
    "switch", "this", "throw", "true", "try", "type", "typeof", "undefined", "var", "void",
    "while", "yield",
];
#[rustfmt::skip]
const GO: &[&str] = &[
    "break", "case", "chan", "const", "continue", "default", "defer", "else", "fallthrough",
    "false", "for", "func", "go", "goto", "if", "import", "interface", "map", "nil", "package",
    "range", "return", "select", "struct", "switch", "true", "type", "var",
];
#[rustfmt::skip]
const C: &[&str] = &[
    "auto", "bool", "break", "case", "catch", "char", "class", "const", "constexpr", "continue",
    "default", "delete", "do", "double", "else", "enum", "extern", "false", "final", "float",
    "for", "fun", "goto", "if", "import", "inline", "int", "interface", "long", "namespace",
    "new", "null", "nullptr", "override", "package", "private", "protected", "public", "return",
    "short", "signed", "sizeof", "static", "struct", "switch", "template", "this", "throw",
    "true", "try", "typedef", "union", "unsigned", "using", "val", "var", "virtual", "void",
    "volatile", "while",
];
#[rustfmt::skip]
const SH: &[&str] = &[
    "case", "do", "done", "elif", "else", "esac", "exit", "export", "fi", "for", "function",
    "if", "in", "local", "return", "set", "then", "until", "while",
];
#[rustfmt::skip]
const RB: &[&str] = &[
    "begin", "class", "def", "do", "else", "elsif", "end", "ensure", "false", "for", "if", "in",
    "module", "nil", "require", "rescue", "return", "self", "then", "true", "unless", "until",
    "when", "while", "yield",
];
#[rustfmt::skip]
const LUA: &[&str] = &[
    "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "if", "in",
    "local", "nil", "not", "or", "repeat", "return", "then", "true", "until", "while",
];
#[rustfmt::skip]
const SWIFT: &[&str] = &[
    "as", "break", "case", "catch", "class", "continue", "default", "defer", "do", "else",
    "enum", "extension", "false", "for", "func", "guard", "if", "import", "in", "init", "let",
    "nil", "private", "protocol", "public", "return", "self", "static", "struct", "switch",
    "throw", "throws", "true", "try", "var", "where", "while",
];
#[rustfmt::skip]
const DATA: &[&str] = &[
    "true", "false", "null", "yes", "no",
];

const fn lang(
    name: &'static str,
    line: &'static [&'static str],
    block: Option<(&'static str, &'static str)>,
    kw: &'static [&'static str],
    quotes: &'static str,
) -> Lang {
    Lang {
        name,
        line,
        block,
        kw,
        quotes,
    }
}

const SL: &[&str] = &["//"];
const HASH: &[&str] = &["#"];
const CB: Option<(&str, &str)> = Some(("/*", "*/"));

impl Lang {
    /// Plain text: nothing is highlighted.
    pub const TEXT: Lang = lang("text", &[], None, &[], "");

    /// Rules for the file at `p`, picked by extension or file name.
    pub fn of(p: &Path) -> Lang {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        if matches!(
            name,
            "Makefile" | "Dockerfile" | ".bashrc" | ".zshrc" | ".profile"
        ) {
            return lang("shell", HASH, None, SH, "\"'");
        }
        match ext.as_str() {
            "rs" => lang("rust", SL, CB, RS, "\""),
            "py" | "pyi" => lang("python", HASH, None, PY, "\"'"),
            "js" | "mjs" | "cjs" | "jsx" => lang("javascript", SL, CB, JS, "\"'`"),
            "ts" | "mts" | "tsx" => lang("typescript", SL, CB, JS, "\"'`"),
            "go" => lang("go", SL, CB, GO, "\"`"),
            "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" => lang("c", SL, CB, C, "\"'"),
            "java" | "kt" | "kts" | "cs" | "scala" | "dart" => lang("java", SL, CB, C, "\""),
            "swift" => lang("swift", SL, CB, SWIFT, "\""),
            "sh" | "bash" | "zsh" | "fish" => lang("shell", HASH, None, SH, "\"'"),
            "rb" => lang("ruby", HASH, None, RB, "\"'"),
            "lua" => lang("lua", &["--"], None, LUA, "\"'"),
            "toml" | "ini" | "cfg" | "conf" | "yaml" | "yml" => {
                lang("config", HASH, None, DATA, "\"'")
            }
            "json" | "jsonc" => lang("json", SL, CB, DATA, "\""),
            "css" | "scss" => lang("css", SL, CB, &[], "\"'"),
            "html" | "xml" | "svg" | "vue" => {
                lang("markup", &[], Some(("<!--", "-->")), &[], "\"'")
            }
            "sql" => lang("sql", &["--"], CB, &[], "'"),
            "md" | "markdown" => lang("markdown", &[], None, &[], ""),
            _ => Lang::TEXT,
        }
    }

    /// Splits `s` into highlighted runs (character count, kind), starting in state `c`, and returns the state at the end of the line.
    pub fn line(&self, s: &str, mut c: Carry) -> (Vec<(usize, Tok)>, Carry) {
        let cs: Vec<char> = s.chars().collect();
        let n = cs.len();
        let mut out: Vec<(usize, Tok)> = Vec::new();
        let push = |out: &mut Vec<(usize, Tok)>, len: usize, t: Tok| {
            if len == 0 {
                return;
            }
            match out.last_mut() {
                Some(l) if l.1 == t => l.0 += len,
                _ => out.push((len, t)),
            }
        };
        let at = |i: usize, p: &str| {
            p.chars()
                .enumerate()
                .all(|(k, ch)| cs.get(i + k) == Some(&ch))
        };
        let mut i = 0;
        while i < n {
            match c {
                Carry::Block => {
                    let Some((_, close)) = self.block else {
                        c = Carry::None;
                        continue;
                    };
                    let st = i;
                    while i < n && !at(i, close) {
                        i += 1;
                    }
                    if i < n {
                        i += close.chars().count();
                        c = Carry::None;
                    }
                    push(&mut out, i - st, Tok::Com);
                    continue;
                }
                Carry::Str(q) => {
                    let st = i;
                    while i < n && cs[i] != q {
                        i += if cs[i] == '\\' { 2 } else { 1 };
                    }
                    i = (i + 1).min(n);
                    if cs.get(i.wrapping_sub(1)) == Some(&q) && i > st {
                        c = Carry::None;
                    }
                    push(&mut out, i - st, Tok::Str);
                    continue;
                }
                Carry::None => {}
            }
            let ch = cs[i];
            if self.line.iter().any(|p| at(i, p)) {
                push(&mut out, n - i, Tok::Com);
                break;
            }
            if let Some((open, _)) = self.block
                && at(i, open)
            {
                let k = open.chars().count();
                push(&mut out, k, Tok::Com);
                i += k;
                c = Carry::Block;
                continue;
            }
            if self.quotes.contains(ch) && !(ch == '\'' && self.name == "rust" && life(&cs, i)) {
                push(&mut out, 1, Tok::Str);
                i += 1;
                c = Carry::Str(ch);
                continue;
            }
            if ch.is_ascii_digit() {
                let st = i;
                while i < n && (cs[i].is_ascii_alphanumeric() || cs[i] == '_' || cs[i] == '.') {
                    i += 1;
                }
                push(&mut out, i - st, Tok::Num);
                continue;
            }
            if ch.is_alphabetic() || ch == '_' {
                let st = i;
                while i < n && (cs[i].is_alphanumeric() || cs[i] == '_') {
                    i += 1;
                }
                let w: String = cs[st..i].iter().collect();
                let t = if self.kw.contains(&w.as_str()) {
                    Tok::Kw
                } else if matches!(cs.get(i), Some('(' | '!')) && !self.kw.is_empty() {
                    Tok::Call
                } else if w.starts_with(char::is_uppercase) && !self.kw.is_empty() {
                    Tok::Ty
                } else {
                    Tok::Plain
                };
                push(&mut out, i - st, t);
                continue;
            }
            push(&mut out, 1, Tok::Plain);
            i += 1;
        }
        if let Carry::Str(q) = c
            && !matches!(q, '`')
            && !(self.name == "python" || self.name == "rust")
        {
            c = Carry::None;
        }
        (out, c)
    }
}

fn life(cs: &[char], i: usize) -> bool {
    let id = cs[i + 1..]
        .iter()
        .take_while(|c| c.is_alphanumeric() || **c == '_')
        .count();
    id > 0 && cs.get(i + 1 + id) != Some(&'\'')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(l: Lang, s: &str) -> Vec<(String, Tok)> {
        let cs: Vec<char> = s.chars().collect();
        let mut i = 0;
        l.line(s, Carry::None)
            .0
            .into_iter()
            .map(|(n, t)| {
                let w: String = cs[i..i + n].iter().collect();
                i += n;
                (w, t)
            })
            .filter(|(w, _)| !w.trim().is_empty())
            .collect()
    }

    #[test]
    fn rust_line() {
        let r = Lang::of(Path::new("a.rs"));
        let k = kinds(r, r#"let x: Vec<u8> = run("a", 42); // done"#);
        assert!(k.contains(&("let".into(), Tok::Kw)));
        assert!(k.contains(&("Vec".into(), Tok::Ty)));
        assert!(k.contains(&("run".into(), Tok::Call)));
        assert!(k.contains(&("\"a\"".into(), Tok::Str)));
        assert!(k.contains(&("42".into(), Tok::Num)));
        assert!(k.contains(&("// done".into(), Tok::Com)));
    }

    #[test]
    fn block_comments_carry_over() {
        let r = Lang::of(Path::new("a.c"));
        let (_, c) = r.line("int a; /* start", Carry::None);
        assert_eq!(c, Carry::Block);
        let (t, c) = r.line("end */ int b;", c);
        assert_eq!(c, Carry::None);
        assert_eq!(t[0], (6, Tok::Com));
    }

    #[test]
    fn rust_lifetimes_are_not_strings() {
        let r = Lang::of(Path::new("a.rs"));
        let (_, c) = r.line("fn f<'a>(x: &'a str) -> char { 'x' }", Carry::None);
        assert_eq!(c, Carry::None);
    }

    #[test]
    fn unknown_files_are_plain() {
        let t = Lang::of(Path::new("notes.xyz"));
        assert_eq!(t.line("fn x() // y", Carry::None).0, vec![(11, Tok::Plain)]);
    }
}
