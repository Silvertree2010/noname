//! The file tree of the code view, the project file list for quick open, and git status marks.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Folders that are never listed.
const SKIP: &[&str] = &[".git", ".hg", ".svn", ".DS_Store"];
/// Most files the quick-open list collects when git cannot list them.
const MAXF: usize = 30_000;

/// One visible row of the tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// Absolute path.
    pub path: PathBuf,
    /// Nesting depth below the root.
    pub depth: usize,
    /// Whether it is a folder.
    pub dir: bool,
}

/// Git state of a file, for the marks in the tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Git {
    /// Changed in the working tree or index.
    Mod,
    /// New file not tracked yet.
    New,
}

/// The file tree: which folders are open and the rows that are visible.
pub struct Tree {
    /// Root folder.
    pub root: PathBuf,
    /// Visible rows, top to bottom.
    pub rows: Vec<Row>,
    /// Selected row.
    pub sel: usize,
    /// First row shown.
    pub top: usize,
    open: HashSet<PathBuf>,
}

fn list(d: &Path) -> Vec<(PathBuf, bool)> {
    let Ok(rd) = std::fs::read_dir(d) else {
        return Vec::new();
    };
    let mut v: Vec<(PathBuf, bool)> = rd
        .flatten()
        .filter(|e| !SKIP.contains(&e.file_name().to_string_lossy().as_ref()))
        .map(|e| {
            let p = e.path();
            let dir = p.is_dir();
            (p, dir)
        })
        .collect();
    v.sort_by(|a, b| {
        b.1.cmp(&a.1).then_with(|| {
            let n = |p: &Path| p.file_name().map(|x| x.to_string_lossy().to_lowercase());
            n(&a.0).cmp(&n(&b.0))
        })
    });
    v
}

impl Tree {
    /// A tree rooted at `root` with only the top level shown.
    pub fn new(root: &Path) -> Tree {
        let mut t = Tree {
            root: root.to_path_buf(),
            rows: Vec::new(),
            sel: 0,
            top: 0,
            open: HashSet::new(),
        };
        t.build();
        t
    }

    /// Lists the visible rows again, keeping the selected path selected when it still exists.
    pub fn build(&mut self) {
        let keep = self.rows.get(self.sel).map(|r| r.path.clone());
        self.rows = flat(&self.root, &self.open);
        self.sel = keep
            .and_then(|k| self.rows.iter().position(|r| r.path == k))
            .unwrap_or(self.sel)
            .min(self.rows.len().saturating_sub(1));
    }

    /// Opens or closes the selected folder. Returns the path when the selection is a file.
    pub fn enter(&mut self) -> Option<PathBuf> {
        let r = self.rows.get(self.sel)?.clone();
        if !r.dir {
            return Some(r.path);
        }
        if !self.open.remove(&r.path) {
            self.open.insert(r.path);
        }
        self.build();
        None
    }

    /// Closes the selected folder, or moves to the parent folder when it is closed or a file.
    pub fn left(&mut self) {
        let Some(r) = self.rows.get(self.sel).cloned() else {
            return;
        };
        if r.dir && self.open.remove(&r.path) {
            self.build();
            return;
        }
        if let Some(p) = r.path.parent()
            && let Some(i) = self.rows.iter().position(|x| x.path == p)
        {
            self.sel = i;
        }
    }

    /// Folders that are open, for saving the view.
    pub fn opened(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = self.open.iter().cloned().collect();
        v.sort();
        v
    }

    /// Opens the folders `v` that still exist, as saved with [`Tree::opened`].
    pub fn set_opened(&mut self, v: impl IntoIterator<Item = PathBuf>) {
        self.open = v
            .into_iter()
            .filter(|p| p.is_dir() && p.starts_with(&self.root))
            .collect();
        self.build();
    }

    /// Opens every folder on the way to `p` and selects it.
    pub fn reveal(&mut self, p: &Path) {
        let mut d = p.parent();
        while let Some(x) = d {
            if !x.starts_with(&self.root) || x == self.root {
                break;
            }
            self.open.insert(x.to_path_buf());
            d = x.parent();
        }
        self.build();
        if let Some(i) = self.rows.iter().position(|r| r.path == p) {
            self.sel = i;
        }
    }
}

fn flat(root: &Path, open: &HashSet<PathBuf>) -> Vec<Row> {
    let mut out = Vec::new();
    let mut stack: Vec<(PathBuf, bool, usize)> = list(root)
        .into_iter()
        .rev()
        .map(|(p, d)| (p, d, 0))
        .collect();
    while let Some((p, dir, depth)) = stack.pop() {
        if dir && open.contains(&p) {
            for (c, cd) in list(&p).into_iter().rev() {
                stack.push((c, cd, depth + 1));
            }
        }
        out.push(Row {
            path: p,
            depth,
            dir,
        });
    }
    out
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let o = crate::sys::guard(
        Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["--no-optional-locks", "-c", "core.fsmonitor=false"])
            .args(args),
    )
    .stdin(Stdio::null())
    .stderr(Stdio::null())
    .output()
    .ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}

/// Files under `root` for quick open, relative to it: git's tracked and untracked files
/// (respecting `.gitignore`), or a walk of the folder when it is not a repository.
pub fn files(root: &Path) -> Vec<String> {
    if let Some(s) = git(
        root,
        &[
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ],
    ) {
        let mut v: Vec<String> = s
            .split('\0')
            .filter(|x| !x.is_empty())
            .map(str::to_string)
            .collect();
        v.sort();
        v.dedup();
        return v;
    }
    let mut v = Vec::new();
    let mut st = vec![root.to_path_buf()];
    while let Some(d) = st.pop() {
        for (p, dir) in list(&d) {
            if p.is_symlink() {
                continue;
            }
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if dir {
                if !matches!(
                    name.as_str(),
                    "target" | "node_modules" | ".venv" | "dist" | "build"
                ) {
                    st.push(p);
                }
            } else if let Ok(r) = p.strip_prefix(root) {
                v.push(r.to_string_lossy().replace('\\', "/"));
                if v.len() >= MAXF {
                    return v;
                }
            }
        }
    }
    v.sort();
    v
}

/// Git marks for changed and new files under `root`, by absolute path; folders get the mark of what they contain.
pub fn status(root: &Path) -> HashMap<PathBuf, Git> {
    let mut m = HashMap::new();
    let Some(top) = git(root, &["rev-parse", "--show-toplevel"]) else {
        return m;
    };
    let top = PathBuf::from(top.trim());
    let Some(s) = git(
        root,
        &["status", "--porcelain", "-z", "--untracked-files=all"],
    ) else {
        return m;
    };
    let mut it = s.split('\0').filter(|x| x.len() > 3);
    while let Some(e) = it.next() {
        let (xy, p) = e.split_at(3);
        let g = if xy.starts_with("??") {
            Git::New
        } else {
            Git::Mod
        };
        if xy.starts_with('R') {
            it.next();
        }
        let mut p = top.join(p);
        m.insert(p.clone(), g);
        while p.pop() && p.starts_with(root) {
            m.entry(p.clone()).or_insert(Git::Mod);
        }
    }
    m
}

/// Lines of `p` as committed in `HEAD`, or `None` when it is not tracked or not in a repository.
pub fn head(p: &Path) -> Option<Vec<String>> {
    let dir = p.parent()?;
    let name = p.file_name()?.to_str()?;
    let s = git(dir, &["show", &format!("HEAD:./{name}")])?;
    Some(s.lines().map(str::to_string).collect())
}

/// Name of the checked out branch, or the short commit when the head is detached.
pub fn branch(root: &Path) -> Option<String> {
    let s = git(root, &["rev-parse", "--abbrev-ref", "HEAD"])?;
    let s = s.trim();
    if s != "HEAD" {
        return Some(s.to_string());
    }
    git(root, &["rev-parse", "--short", "HEAD"]).map(|x| x.trim().to_string())
}

/// One line found by the project search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    /// Path relative to the root.
    pub rel: String,
    /// Line number, from 0.
    pub line: usize,
    /// The line, trimmed.
    pub text: String,
}

/// Most lines the project search returns.
const MAXH: usize = 300;

/// Lines under `root` that contain `q`, ignoring case, using ripgrep or `git grep`.
pub fn grep(root: &Path, q: &str) -> Vec<Hit> {
    let out = if crate::sys::which("rg").is_some() {
        let mut c = Command::new("rg");
        c.current_dir(root).args([
            "--line-number",
            "--no-heading",
            "--color=never",
            "--fixed-strings",
            "--ignore-case",
            "--max-columns=300",
            "--max-count=20",
            "--",
            q,
        ]);
        crate::sys::guard(&mut c)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    } else {
        git(
            root,
            &["grep", "-n", "-I", "-F", "-i", "--untracked", "-e", q],
        )
    };
    out.map_or_else(Vec::new, |o| hits(&o))
}

/// Parses `path:line:text` lines from ripgrep or `git grep`.
pub fn hits(out: &str) -> Vec<Hit> {
    out.lines()
        .filter_map(|l| {
            let (rel, rest) = l.split_once(':')?;
            let (n, text) = rest.split_once(':')?;
            Some(Hit {
                rel: rel.replace('\\', "/"),
                line: n.parse::<usize>().ok()?.saturating_sub(1),
                text: text.trim().to_string(),
            })
        })
        .take(MAXH)
        .collect()
}

/// Scores how well `q` matches path `p` for quick open: `None` when the letters of `q` do not appear in order, otherwise higher is better.
pub fn score(p: &str, q: &str) -> Option<i64> {
    if q.is_empty() {
        return Some(0);
    }
    let pl: Vec<char> = p.to_lowercase().chars().collect();
    let name = p.rsplit('/').next().unwrap_or(p).to_lowercase();
    let mut s = 0i64;
    let mut i = 0usize;
    let mut last: Option<usize> = None;
    for qc in q.to_lowercase().chars() {
        let k = pl[i..].iter().position(|&c| c == qc)?;
        let at = i + k;
        s += 10;
        if last == Some(at.wrapping_sub(1)) {
            s += 15;
        }
        if at == 0 || matches!(pl[at - 1], '/' | '_' | '-' | '.') {
            s += 10;
        }
        last = Some(at);
        i = at + 1;
    }
    if name.contains(&q.to_lowercase()) {
        s += 50;
    }
    Some(s - i64::try_from(p.len()).unwrap_or(0) / 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_opens_and_closes_folders() {
        let s = crate::scratch::Scratch::new("code-tree");
        std::fs::create_dir_all(s.join("src/inner")).unwrap();
        std::fs::write(s.join("src/main.rs"), "").unwrap();
        std::fs::write(s.join("README.md"), "").unwrap();
        let mut t = Tree::new(s.path());
        let names: Vec<_> = t
            .rows
            .iter()
            .map(|r| r.path.file_name().unwrap().to_owned())
            .collect();
        assert_eq!(names, ["src", "README.md"]);
        assert_eq!(t.enter(), None);
        assert_eq!(t.rows.len(), 4);
        assert_eq!(t.rows[1].depth, 1);
        t.sel = 2;
        assert_eq!(t.enter(), Some(s.join("src/main.rs")));
        t.left();
        assert_eq!(t.sel, 0);
        t.left();
        assert_eq!(t.rows.len(), 2);
        t.reveal(&s.join("src/inner"));
        assert_eq!(t.rows[t.sel].path, s.join("src/inner"));
    }

    #[test]
    fn fuzzy_prefers_file_names() {
        let a = score("src/code/buf.rs", "buf").unwrap();
        let b = score("src/bin/util_ref.rs", "buf").unwrap();
        assert!(a > b);
        assert_eq!(score("src/lib.rs", "xyz"), None);
    }
}
