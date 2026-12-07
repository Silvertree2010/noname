//! Line diff between the committed version of a file and the buffer, for the git marks in the gutter.

/// Git mark of one buffer line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// Line is new.
    Add,
    /// Line replaced a committed line.
    Mod,
    /// Committed lines were removed just above this line.
    Del,
}

/// Most edit steps the diff explores before it falls back to one block of changes.
const MAXD: usize = 3000;

/// Marks for the lines of `new` compared with `old`; `None` where a line is unchanged.
pub fn marks(old: &[String], new: &[String]) -> Vec<Option<Mark>> {
    let mut out = vec![None; new.len()];
    let pre = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let suf = old[pre..]
        .iter()
        .rev()
        .zip(new[pre..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (a, b) = (&old[pre..old.len() - suf], &new[pre..new.len() - suf]);
    let ops = script(a, b).unwrap_or_else(|| {
        let mut v = vec![Op::Del; a.len()];
        v.extend(std::iter::repeat_n(Op::Ins, b.len()));
        v
    });
    let (mut i, mut k) = (0usize, 0usize);
    while k < ops.len() {
        if ops[k] == Op::Eq {
            i += 1;
            k += 1;
            continue;
        }
        let (mut d, mut n) = (0usize, 0usize);
        while k < ops.len() && ops[k] != Op::Eq {
            if ops[k] == Op::Del {
                d += 1;
            } else {
                n += 1;
            }
            k += 1;
        }
        for j in 0..n {
            out[pre + i + j] = Some(if j < d { Mark::Mod } else { Mark::Add });
        }
        if n == 0 && d > 0 {
            let at = (pre + i).min(new.len().saturating_sub(1));
            if let Some(m) = out.get_mut(at) {
                m.get_or_insert(Mark::Del);
            }
        }
        i += n;
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Eq,
    Del,
    Ins,
}

/// Myers' shortest edit script from `a` to `b`, or `None` when it needs more than [`MAXD`] steps.
fn script(a: &[String], b: &[String]) -> Option<Vec<Op>> {
    let (n, m) = (a.len(), b.len());
    let max = n + m;
    if max == 0 {
        return Some(Vec::new());
    }
    let off = max as isize;
    let mut v = vec![0usize; 2 * max + 2];
    let mut trace: Vec<Vec<usize>> = Vec::new();
    let at = |k: isize| usize::try_from(k + off).unwrap_or(0);
    for d in 0..=max.min(MAXD) {
        trace.push(v.clone());
        let d = d as isize;
        let mut k = -d;
        while k <= d {
            let mut x = if k == -d || (k != d && v[at(k - 1)] < v[at(k + 1)]) {
                v[at(k + 1)]
            } else {
                v[at(k - 1)] + 1
            };
            let mut y = usize::try_from(x as isize - k).unwrap_or(0);
            while x < n && y < m && a[x] == b[y] {
                x += 1;
                y += 1;
            }
            v[at(k)] = x;
            if x >= n && y >= m {
                return Some(back(&trace, n, m, off));
            }
            k += 2;
        }
    }
    None
}

fn back(trace: &[Vec<usize>], n: usize, m: usize, off: isize) -> Vec<Op> {
    let at = |k: isize| usize::try_from(k + off).unwrap_or(0);
    let (mut x, mut y) = (n as isize, m as isize);
    let mut ops = Vec::new();
    for (d, v) in trace.iter().enumerate().rev() {
        let d = d as isize;
        let k = x - y;
        let pk = if k == -d || (k != d && v[at(k - 1)] < v[at(k + 1)]) {
            k + 1
        } else {
            k - 1
        };
        let px = v[at(pk)] as isize;
        let py = px - pk;
        while x > px && y > py {
            ops.push(Op::Eq);
            x -= 1;
            y -= 1;
        }
        if d > 0 {
            ops.push(if x == px { Op::Ins } else { Op::Del });
        }
        x = px;
        y = py;
    }
    ops.reverse();
    ops
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Vec<String> {
        s.split(',').map(str::to_string).collect()
    }

    #[test]
    fn marks_added_changed_and_removed_lines() {
        let m = marks(&v("a,b,c,d"), &v("a,B,c,d,e"));
        assert_eq!(m, [None, Some(Mark::Mod), None, None, Some(Mark::Add)]);
        let m = marks(&v("a,b,c"), &v("a,c"));
        assert_eq!(m, [None, Some(Mark::Del)]);
        let m = marks(&v("a,b"), &v("a,b"));
        assert_eq!(m, [None, None]);
        let m = marks(&v("x,a,b"), &v("a,b,y,z"));
        assert_eq!(m, [Some(Mark::Del), None, Some(Mark::Add), Some(Mark::Add)]);
    }

    #[test]
    fn interleaved_changes() {
        let m = marks(&v("1,2,3,4,5,6"), &v("1,X,3,4,Y,Z,6"));
        assert_eq!(
            m,
            [
                None,
                Some(Mark::Mod),
                None,
                None,
                Some(Mark::Mod),
                Some(Mark::Add),
                None
            ]
        );
    }
}
