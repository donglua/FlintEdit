use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiffLineKind {
    Context,
    Add,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    /// Hunk 内的 0-based 序号。行级 Stage 直接用它定位，比行号更稳，
    /// 因为同一个文件行号可能在多个 Hunk 中重复出现。
    pub index_in_hunk: usize,
    pub kind: DiffLineKind,
    /// 旧文件中的 1-based 行号；`Add` 行为 `None`。
    pub old_lineno: Option<usize>,
    /// 新文件中的 1-based 行号；`Delete` 行为 `None`。
    pub new_lineno: Option<usize>,
    /// 去掉前缀符后的行内容，不含行尾 `\n`，但**保留**可能的 `\r`，
    /// 以便 CRLF 文件的补丁能原样往返。
    pub content: String,
    /// 该行之后是否紧跟 `\ No newline at end of file`。
    pub no_newline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    pub index: usize,
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
    /// `@@ ... @@` 之后的函数上下文提示。
    pub header_context: String,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiff {
    pub old_path: String,
    pub new_path: String,
    /// 原样保留 `diff --git` / `---` / `+++` 等文件头行，合成补丁时直接复用。
    pub raw_headers: Vec<String>,
    pub is_binary: bool,
    pub hunks: Vec<DiffHunk>,
}

impl FileDiff {
    /// 新增行数与删除行数，用于变更列表的 `+N -M` 摘要。
    pub fn stats(&self) -> (usize, usize) {
        let mut adds = 0;
        let mut dels = 0;
        for hunk in &self.hunks {
            for line in &hunk.lines {
                match line.kind {
                    DiffLineKind::Add => adds += 1,
                    DiffLineKind::Delete => dels += 1,
                    DiffLineKind::Context => {}
                }
            }
        }
        (adds, dels)
    }

    /// 该文件是否真的含可暂存/可回滚的行。
    pub fn has_changes(&self) -> bool {
        self.hunks
            .iter()
            .any(|h| h.lines.iter().any(|l| l.kind != DiffLineKind::Context))
    }
}

/// 解析 `git diff` 的 Unified 输出。
///
/// 关键实现约束：Hunk 边界由 `@@` 头声明的 old/new 剩余行计数决定，
/// 而不是靠「下一行是否以 `diff --git` 开头」判断。否则源码里出现以
/// `diff --git ` 或 `@@ ` 开头的字符串字面量时会把一个 Hunk 错误切断。
pub fn parse_unified_diff(raw: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    let mut current_file: Option<FileDiff> = None;
    let mut current_hunk: Option<DiffHunk> = None;
    let mut old_remaining = 0usize;
    let mut new_remaining = 0usize;
    let mut old_cursor = 0usize;
    let mut new_cursor = 0usize;

    for line in raw.split('\n') {
        // Hunk 体尚未消费完时，一切行都属于 Hunk 体。
        let in_hunk_body = current_hunk.is_some() && (old_remaining > 0 || new_remaining > 0);

        if line.starts_with("\\ No newline at end of file") {
            if let Some(last) = current_hunk.as_mut().and_then(|h| h.lines.last_mut()) {
                last.no_newline = true;
            }
            continue;
        }

        if in_hunk_body {
            let Some(first) = line.as_bytes().first().copied() else {
                // 空行在 Unified Diff 中不是合法 Hunk 体内容；清空剩余计数，
                // 让后续行有机会重新同步，而不是卡死在当前 Hunk。
                old_remaining = 0;
                new_remaining = 0;
                continue;
            };
            let mut malformed = false;
            if let Some(hunk) = current_hunk.as_mut() {
                let index_in_hunk = hunk.lines.len();
                match first {
                    b' ' => {
                        let body = &line[1..];
                        hunk.lines.push(DiffLine {
                            index_in_hunk,
                            kind: DiffLineKind::Context,
                            old_lineno: Some(old_cursor),
                            new_lineno: Some(new_cursor),
                            content: body.to_string(),
                            no_newline: false,
                        });
                        old_cursor += 1;
                        new_cursor += 1;
                        old_remaining = old_remaining.saturating_sub(1);
                        new_remaining = new_remaining.saturating_sub(1);
                    }
                    b'-' => {
                        let body = &line[1..];
                        hunk.lines.push(DiffLine {
                            index_in_hunk,
                            kind: DiffLineKind::Delete,
                            old_lineno: Some(old_cursor),
                            new_lineno: None,
                            content: body.to_string(),
                            no_newline: false,
                        });
                        old_cursor += 1;
                        old_remaining = old_remaining.saturating_sub(1);
                    }
                    b'+' => {
                        let body = &line[1..];
                        hunk.lines.push(DiffLine {
                            index_in_hunk,
                            kind: DiffLineKind::Add,
                            old_lineno: None,
                            new_lineno: Some(new_cursor),
                            content: body.to_string(),
                            no_newline: false,
                        });
                        new_cursor += 1;
                        new_remaining = new_remaining.saturating_sub(1);
                    }
                    // 非法前缀：放弃当前 Hunk，清零计数并允许当前行按文件头/Hunk 头重新同步。
                    _ => {
                        malformed = true;
                    }
                }
            }
            if !malformed {
                continue;
            }
            old_remaining = 0;
            new_remaining = 0;
            if let (Some(file), Some(hunk)) = (current_file.as_mut(), current_hunk.take()) {
                file.hunks.push(hunk);
            }
        }

        if line.starts_with("diff --git ") {
            flush_file(&mut files, &mut current_file, &mut current_hunk);
            let (old_path, new_path) = parse_diff_git_paths(line);
            current_file = Some(FileDiff {
                old_path,
                new_path,
                raw_headers: vec![line.to_string()],
                is_binary: false,
                hunks: Vec::new(),
            });
            continue;
        }

        if let Some((os, oc, ns, nc, ctx)) = parse_hunk_header(line) {
            if let Some(file) = current_file.as_mut() {
                if let Some(done) = current_hunk.take() {
                    file.hunks.push(done);
                }
                old_cursor = os;
                new_cursor = ns;
                old_remaining = oc;
                new_remaining = nc;
                current_hunk = Some(DiffHunk {
                    index: file.hunks.len(),
                    old_start: os,
                    old_count: oc,
                    new_start: ns,
                    new_count: nc,
                    header_context: ctx,
                    lines: Vec::with_capacity(oc.saturating_add(nc).min(1024)),
                });
            }
            continue;
        }

        if let Some(file) = current_file.as_mut() {
            if line.starts_with("Binary files ") || line == "GIT binary patch" {
                file.is_binary = true;
                file.raw_headers.push(line.to_string());
            } else if let Some(p) = line.strip_prefix("--- ") {
                // git 在含空格文件名的 ---/+++ 头尾追加制表符分隔，
                // 不是路径的一部分；并入路径会让高亮与补丁头全错。
                let p = p.strip_suffix('\t').unwrap_or(p);
                let p = unquote_c_path(p);
                // `/dev/null` 表示新增文件，保留 old_path 原值（通常是同名新路径）。
                if p != "/dev/null" {
                    file.old_path = p.strip_prefix("a/").unwrap_or(&p).to_string();
                }
                file.raw_headers.push(line.to_string());
            } else if let Some(p) = line.strip_prefix("+++ ") {
                let p = p.strip_suffix('\t').unwrap_or(p);
                let p = unquote_c_path(p);
                if p != "/dev/null" {
                    file.new_path = p.strip_prefix("b/").unwrap_or(&p).to_string();
                }
                file.raw_headers.push(line.to_string());
            } else if !line.is_empty() && file.hunks.is_empty() {
                // index / old mode / new mode / similarity index 等元信息。
                file.raw_headers.push(line.to_string());
            }
        }
    }

    flush_file(&mut files, &mut current_file, &mut current_hunk);
    files
}

fn flush_file(files: &mut Vec<FileDiff>, file: &mut Option<FileDiff>, hunk: &mut Option<DiffHunk>) {
    if let Some(f) = file.as_mut() {
        if let Some(h) = hunk.take() {
            f.hunks.push(h);
        }
    }
    if let Some(f) = file.take() {
        files.push(f);
    }
}

/// 从 `diff --git a/x b/y` 抽取两个路径。
///
/// 未加引号的路径可能自身含空格，因此优先按 ` b/` 切分；解析不出来时
/// 退化为空串，由后续 `---` / `+++` 行覆盖。
fn parse_diff_git_paths(line: &str) -> (String, String) {
    let rest = line.strip_prefix("diff --git ").unwrap_or("");
    // C-style 引号路径：含 tab/引号/换行的文件名即使
    // core.quotepath=false 也会被引号化，形如 "a/x\ty" "b/x\ty"。
    if rest.starts_with('"') {
        if let Some((a, tail)) = split_c_quoted(rest) {
            let b = unquote_c_path(tail.trim_start());
            let a = unquote_c_path(&a);
            return (
                a.strip_prefix("a/").unwrap_or(&a).to_string(),
                b.strip_prefix("b/").unwrap_or(&b).to_string(),
            );
        }
    }
    if let Some((a, b)) = rest.rsplit_once(" b/") {
        return (a.strip_prefix("a/").unwrap_or(a).to_string(), b.to_string());
    }
    (String::new(), String::new())
}

/// 切出首个 C-style 引号 token，返回 (token 含引号, 剩余)。
fn split_c_quoted(s: &str) -> Option<(String, &str)> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let mut i = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Some((s[..=i].to_string(), &s[i + 1..])),
            _ => i += 1,
        }
    }
    None
}

/// 解 Git C-style 引号路径；非引号路径原样返回。
/// 处理 `\t \n \" \\` 等转义与 `\ooo` 八进制字节。
fn unquote_c_path(p: &str) -> String {
    if !(p.len() >= 2 && p.starts_with('"') && p.ends_with('"')) {
        return p.to_string();
    }
    let inner = &p[1..p.len() - 1];
    let bytes = inner.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let c = bytes[i + 1];
            let simple = match c {
                b'n' => Some(b'\n'),
                b't' => Some(b'\t'),
                b'r' => Some(b'\r'),
                b'a' => Some(7),
                b'b' => Some(8),
                b'f' => Some(12),
                b'v' => Some(11),
                b'"' => Some(b'"'),
                b'\\' => Some(b'\\'),
                _ => None,
            };
            if let Some(v) = simple {
                out.push(v);
                i += 2;
                continue;
            }
            if (b'0'..=b'7').contains(&c) && i + 3 < bytes.len() + 1 && i + 4 <= bytes.len() {
                let oct = &inner[i + 1..i + 4];
                if oct.bytes().all(|d| (b'0'..=b'7').contains(&d)) {
                    if let Ok(v) = u8::from_str_radix(oct, 8) {
                        out.push(v);
                        i += 4;
                        continue;
                    }
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 解析 `@@ -old_start[,old_count] +new_start[,new_count] @@[ context]`。
fn parse_hunk_header(line: &str) -> Option<(usize, usize, usize, usize, String)> {
    let rest = line.strip_prefix("@@ -")?;
    let (ranges, after) = rest.split_once(" @@")?;
    let (old_part, new_part) = ranges.split_once(" +")?;
    let (old_start, old_count) = parse_range(old_part)?;
    let (new_start, new_count) = parse_range(new_part)?;
    Some((
        old_start,
        old_count,
        new_start,
        new_count,
        after.trim().to_string(),
    ))
}

/// `start,count` 或省略 count 时默认 1。
fn parse_range(part: &str) -> Option<(usize, usize)> {
    match part.split_once(',') {
        Some((s, c)) => Some((s.parse().ok()?, c.parse().ok()?)),
        None => Some((part.parse().ok()?, 1)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_modification() {
        let raw = "\
diff --git a/demo.rs b/demo.rs
index 1111111..2222222 100644
--- a/demo.rs
+++ b/demo.rs
@@ -1,3 +1,3 @@ fn main
 line1
-line2
+line2_modified
 line3
";
        let files = parse_unified_diff(raw);
        assert_eq!(files.len(), 1);
        let f = &files[0];
        assert_eq!(f.old_path, "demo.rs");
        assert_eq!(f.new_path, "demo.rs");
        assert_eq!(f.hunks.len(), 1);
        let h = &f.hunks[0];
        assert_eq!(
            (h.old_start, h.old_count, h.new_start, h.new_count),
            (1, 3, 1, 3)
        );
        assert_eq!(h.header_context, "fn main");
        assert_eq!(h.lines.len(), 4);
        assert_eq!(h.lines[1].kind, DiffLineKind::Delete);
        assert_eq!(h.lines[1].old_lineno, Some(2));
        assert_eq!(h.lines[1].new_lineno, None);
        assert_eq!(h.lines[2].kind, DiffLineKind::Add);
        assert_eq!(h.lines[2].new_lineno, Some(2));
        assert_eq!(f.stats(), (1, 1));
    }

    #[test]
    fn markdown_like_content_starting_with_diff_git_does_not_split_hunk() {
        // 源码正文里出现 "diff --git " 与 "@@ " 字面量时，仍应按计数留在同一 Hunk。
        let raw = "\
diff --git a/notes.md b/notes.md
--- a/notes.md
+++ b/notes.md
@@ -1,2 +1,3 @@
 context
+diff --git a/fake b/fake
+@@ -9,9 +9,9 @@
 keep
";
        let files = parse_unified_diff(raw);
        assert_eq!(files.len(), 1, "must not split on body text");
        assert_eq!(files[0].hunks.len(), 1);
        // 2 个上下文行 + 2 个新增行。
        assert_eq!(files[0].hunks[0].lines.len(), 4);
        assert_eq!(files[0].stats(), (2, 0));
    }

    #[test]
    fn tracks_no_newline_marker() {
        let raw = "\
diff --git a/a.txt b/a.txt
--- a/a.txt
+++ b/a.txt
@@ -1 +1 @@
-old
\\ No newline at end of file
+new
\\ No newline at end of file
";
        let files = parse_unified_diff(raw);
        let h = &files[0].hunks[0];
        assert!(h.lines[0].no_newline);
        assert!(h.lines[1].no_newline);
    }

    #[test]
    fn parses_multiple_hunks_and_files() {
        let raw = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,2 +1,2 @@
-x
+y
 z
@@ -10,2 +10,2 @@
-p
+q
 r
diff --git a/b.rs b/b.rs
--- a/b.rs
+++ b/b.rs
@@ -1 +1 @@
-m
+n
";
        let files = parse_unified_diff(raw);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].hunks.len(), 2);
        assert_eq!(files[0].hunks[0].index, 0);
        assert_eq!(files[0].hunks[1].index, 1);
        assert_eq!(files[0].hunks[1].old_start, 10);
        assert_eq!(files[1].hunks.len(), 1);
        assert_eq!(files[1].new_path, "b.rs");
    }

    #[test]
    fn detects_binary_file() {
        let raw = "\
diff --git a/logo.png b/logo.png
index 1111111..2222222 100644
Binary files a/logo.png and b/logo.png differ
";
        let files = parse_unified_diff(raw);
        assert!(files[0].is_binary);
        assert!(files[0].hunks.is_empty());
        assert!(!files[0].has_changes());
    }

    #[test]
    fn handles_crlf_content_preserved() {
        let raw =
            "diff --git a/w.txt b/w.txt\n--- a/w.txt\n+++ b/w.txt\n@@ -1,1 +1,1 @@\n-a\r\n+b\r\n";
        let files = parse_unified_diff(raw);
        assert_eq!(files[0].hunks[0].lines[0].content, "a\r");
        assert_eq!(files[0].hunks[0].lines[1].content, "b\r");
    }

    #[test]
    fn malformed_hunk_resynchronizes_on_next_file() {
        // 第一个文件的 Hunk 计数声明为 5 行，但提前被下一个 `diff --git` 打断；
        // 解析器必须放弃残缺 Hunk 并在下一个文件重新同步。
        let raw = "\
diff --git a/broken.txt b/broken.txt
--- a/broken.txt
+++ b/broken.txt
@@ -1,5 +1,5 @@
-old
diff --git a/ok.txt b/ok.txt
--- a/ok.txt
+++ b/ok.txt
@@ -1 +1 @@
-x
+y
";
        let files = parse_unified_diff(raw);
        assert_eq!(files.len(), 2);
        assert_eq!(files[1].new_path, "ok.txt");
        assert_eq!(files[1].stats(), (1, 1));
    }

    #[test]
    fn malformed_multibyte_hunk_line_and_huge_counts_do_not_panic_or_oom() {
        let raw = "\
diff --git a/utf8.txt b/utf8.txt
--- a/utf8.txt
+++ b/utf8.txt
@@ -1,999999999 +1,999999999 @@
中文恶意前缀行
diff --git a/next.txt b/next.txt
--- a/next.txt
+++ b/next.txt
@@ -1 +1 @@
-a
+b
";
        let files = parse_unified_diff(raw);
        assert_eq!(files.len(), 2);
        assert_eq!(files[1].new_path, "next.txt");
        assert_eq!(files[1].stats(), (1, 1));
    }

    #[test]
    fn c_quoted_tab_filename_is_unquoted() {
        let raw = "diff --git \"a/x\\ty.txt\" \"b/x\\ty.txt\"\n--- \"a/x\\ty.txt\"\n+++ \"b/x\\ty.txt\"\n@@ -1 +1 @@\n-a\n+b\n";
        let files = parse_unified_diff(raw);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].old_path, "x\ty.txt");
        assert_eq!(files[0].new_path, "x\ty.txt");
    }

    #[test]
    fn space_filename_trailing_tab_not_part_of_path() {
        // git 对含空格文件名在 ---/+++ 头尾追加制表符。
        let raw = "diff --git a/my file.txt b/my file.txt\n--- a/my file.txt\t\n+++ b/my file.txt\t\n@@ -1 +1 @@\n-a\n+b\n";
        let files = parse_unified_diff(raw);
        assert_eq!(files[0].old_path, "my file.txt");
        assert_eq!(files[0].new_path, "my file.txt");
    }
}
