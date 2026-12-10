//! A small unified text diff (Myers), with no process spawned.

/// Whether `bytes` should be shown as text.
pub fn is_text(bytes: &[u8]) -> bool {
    !bytes[..bytes.len().min(8192)].contains(&0) && std::str::from_utf8(bytes).is_ok()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Equal,
    Delete,
    Insert,
}

/// Above this many differing lines the middle is shown as one block
/// replaced by another, which keeps memory bounded on huge rewrites.
const MAX_D: usize = 1000;

/// Unified diff from `a` to `b` with `context` lines around each change.
/// Empty when the two are equal.
pub fn unified(a_label: &str, a: &str, b_label: &str, b: &str, context: usize) -> String {
    if a == b {
        return String::new();
    }
    let al: Vec<&str> = a.split_inclusive('\n').collect();
    let bl: Vec<&str> = b.split_inclusive('\n').collect();
    let ops = diff_ops(&al, &bl);

    // Each op with the index of its line in a and b.
    let mut rows = Vec::with_capacity(ops.len());
    let (mut i, mut j) = (0, 0);
    for op in &ops {
        rows.push((*op, i, j));
        match op {
            Op::Equal => (i, j) = (i + 1, j + 1),
            Op::Delete => i += 1,
            Op::Insert => j += 1,
        }
    }

    let mut out = format!("--- {a_label}\n+++ {b_label}\n");
    let changed: Vec<usize> = (0..rows.len())
        .filter(|r| rows[*r].0 != Op::Equal)
        .collect();
    let mut at = 0;
    while at < changed.len() {
        // A hunk runs from `context` before its first change to `context`
        // after its last; changes closer than 2×context share a hunk.
        let start = changed[at].saturating_sub(context);
        let mut last = changed[at];
        while at + 1 < changed.len() && changed[at + 1] - last <= 2 * context {
            at += 1;
            last = changed[at];
        }
        at += 1;
        let end = (last + context + 1).min(rows.len());
        let hunk = &rows[start..end];
        let a_len = hunk.iter().filter(|r| r.0 != Op::Insert).count();
        let b_len = hunk.iter().filter(|r| r.0 != Op::Delete).count();
        let (_, a0, b0) = hunk[0];
        // An empty range is addressed by the line before it.
        let a_start = if a_len == 0 { a0 } else { a0 + 1 };
        let b_start = if b_len == 0 { b0 } else { b0 + 1 };
        out.push_str(&format!("@@ -{a_start},{a_len} +{b_start},{b_len} @@\n"));
        for (op, i, j) in hunk {
            let (sign, line) = match op {
                Op::Equal => (' ', al[*i]),
                Op::Delete => ('-', al[*i]),
                Op::Insert => ('+', bl[*j]),
            };
            out.push(sign);
            out.push_str(line);
            if !line.ends_with('\n') {
                out.push_str("\n\\ No newline at end of file\n");
            }
        }
    }
    out
}

fn diff_ops(a: &[&str], b: &[&str]) -> Vec<Op> {
    let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let (a_mid, b_mid) = (&a[prefix..], &b[prefix..]);
    let suffix = a_mid
        .iter()
        .rev()
        .zip(b_mid.iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (a_mid, b_mid) = (
        &a_mid[..a_mid.len() - suffix],
        &b_mid[..b_mid.len() - suffix],
    );

    let mut ops = vec![Op::Equal; prefix];
    match myers(a_mid, b_mid) {
        Some(mid) => ops.extend(mid),
        None => {
            ops.extend(std::iter::repeat_n(Op::Delete, a_mid.len()));
            ops.extend(std::iter::repeat_n(Op::Insert, b_mid.len()));
        }
    }
    ops.extend(std::iter::repeat_n(Op::Equal, suffix));
    // Within a run of changes, show removed lines before added ones.
    for run in ops.chunk_by_mut(|x, y| (*x == Op::Equal) == (*y == Op::Equal)) {
        if run[0] != Op::Equal {
            let deletes = run.iter().filter(|op| **op == Op::Delete).count();
            run[..deletes].fill(Op::Delete);
            run[deletes..].fill(Op::Insert);
        }
    }
    ops
}

/// Myers' O(ND) shortest edit script. `None` past `MAX_D` edits.
fn myers(a: &[&str], b: &[&str]) -> Option<Vec<Op>> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let max = ((n + m) as usize).min(MAX_D) as isize;
    let offset = max + 1;
    let idx = |k: isize| (k + offset) as usize;
    let mut v = vec![0isize; (2 * max + 3) as usize];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let mut found = false;
    'outer: for d in 0..=max {
        trace.push(v.clone());
        let mut k = -d;
        while k <= d {
            let mut x = if k == -d || (k != d && v[idx(k - 1)] < v[idx(k + 1)]) {
                v[idx(k + 1)]
            } else {
                v[idx(k - 1)] + 1
            };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[idx(k)] = x;
            if x >= n && y >= m {
                found = true;
                break 'outer;
            }
            k += 2;
        }
    }
    if !found {
        return None;
    }
    let mut ops = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (0..trace.len() as isize).rev() {
        let v = &trace[d as usize];
        let k = x - y;
        let prev_k = if k == -d || (k != d && v[idx(k - 1)] < v[idx(k + 1)]) {
            k + 1
        } else {
            k - 1
        };
        let prev_x = v[idx(prev_k)];
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            ops.push(Op::Equal);
            x -= 1;
            y -= 1;
        }
        if d > 0 {
            ops.push(if x == prev_x { Op::Insert } else { Op::Delete });
        }
        x = prev_x;
        y = prev_y;
    }
    ops.reverse();
    Some(ops)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Apply a unified diff to `a`; proves the diff is correct.
    fn apply(a: &str, diff: &str) -> String {
        let al: Vec<&str> = a.split_inclusive('\n').collect();
        let mut out = String::new();
        let mut at = 0;
        let mut lines = diff.split_inclusive('\n').skip(2).peekable();
        while let Some(line) = lines.next() {
            if let Some(h) = line.strip_prefix("@@ -") {
                let (start, rest) = h.split_once(',').unwrap();
                let len: usize = rest.split_once(' ').unwrap().0.parse().unwrap();
                let start: usize = start.parse().unwrap();
                let first = if len == 0 { start } else { start - 1 };
                out.extend(al[at..first].iter().copied());
                at = first;
                continue;
            }
            let no_newline = lines.peek().is_some_and(|l| l.starts_with('\\'));
            let mut text = line[1..].to_string();
            if no_newline {
                lines.next();
                text.pop();
            }
            match line.as_bytes()[0] {
                b' ' => {
                    assert_eq!(al[at], text);
                    out.push_str(&text);
                    at += 1;
                }
                b'-' => {
                    assert_eq!(al[at], text);
                    at += 1;
                }
                b'+' => out.push_str(&text),
                other => panic!("unexpected line start {other}"),
            }
        }
        out.extend(al[at..].iter().copied());
        out
    }

    #[test]
    fn simple_change() {
        let a = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n";
        let b = "one\ntwo\nthree\nFOUR\nfive\nsix\nseven\neight\nnine\n";
        let d = unified("saved", a, "current", b, 1);
        assert_eq!(
            d,
            "--- saved\n+++ current\n@@ -3,3 +3,3 @@\n three\n-four\n+FOUR\n five\n@@ -8,1 +8,2 @@\n eight\n+nine\n"
        );
        assert_eq!(apply(a, &d), b);
        assert_eq!(unified("a", a, "b", a, 3), "");
    }

    #[test]
    fn edges() {
        for (a, b) in [
            ("", "new\n"),
            ("old\n", ""),
            ("a\nb", "a\nb\n"),
            ("a\nb\n", "a\nc"),
            ("x", "y"),
            ("a\na\na\nb\na\na\n", "a\na\nb\na\na\na\n"),
            (
                "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n",
                "0\n1\n2\n3\n4\n5\n6\n7\n8\n9\n",
            ),
        ] {
            for context in [0, 1, 3] {
                let d = unified("a", a, "b", b, context);
                assert_eq!(apply(a, &d), b, "{a:?} → {b:?} (context {context})\n{d}");
            }
        }
        assert!(unified("a", "a\nb", "b", "a\nb\n", 3).contains("\\ No newline at end of file"));
    }

    #[test]
    fn random_edits_round_trip() {
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        for _ in 0..300 {
            let a: Vec<String> = (0..next(40))
                .map(|_| format!("line {}\n", next(6)))
                .collect();
            let mut b = a.clone();
            for _ in 0..next(8) {
                match next(3) {
                    0 if !b.is_empty() => {
                        b.remove(next(b.len() as u64) as usize);
                    }
                    1 => b.insert(
                        next(b.len() as u64 + 1) as usize,
                        format!("new {}\n", next(6)),
                    ),
                    _ if !b.is_empty() => {
                        let i = next(b.len() as u64) as usize;
                        b[i] = format!("changed {}\n", next(6));
                    }
                    _ => {}
                }
            }
            let (a, b) = (a.concat(), b.concat());
            let d = unified("a", &a, "b", &b, 3);
            assert_eq!(apply(&a, &d), b, "{d}");
        }
    }

    #[test]
    fn huge_rewrite_falls_back_to_one_block() {
        let a: String = (0..1500).map(|i| format!("a{i}\n")).collect();
        let b: String = (0..1500).map(|i| format!("b{i}\n")).collect();
        let d = unified("a", &a, "b", &b, 3);
        assert_eq!(apply(&a, &d), b);
        assert_eq!(d.matches("@@ -").count(), 1);
    }

    #[test]
    fn text_detection() {
        assert!(is_text(b"hello\n"));
        assert!(is_text(b""));
        assert!(!is_text(b"a\0b"));
        assert!(!is_text(&[0xff, 0xfe, 0x41]));
    }
}
