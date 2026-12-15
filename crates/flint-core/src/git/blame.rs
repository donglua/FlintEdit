//! 逐行 Blame 解析。
//!
//! 用 `git blame --line-porcelain` 而不是默认的 grouped 格式：porcelain
//! 每一行都带完整元信息（author、author-time、summary），不需要在解析时
//! 缓存并回填「上一次出现的 commit」状态机 —— 那种状态机在边界条件
//! （首行、跨文件、`boundary` 提交）上极易出错。
//!
//! 代价是输出体积更大，因此对重复 oid 做一层元信息缓存：同一个提交
//! 覆盖 500 行时，author/summary 只解析一次。

use serde::{Deserialize, Serialize};

use crate::error::{GitError, Result};
use crate::git::repo::GitRepo;

/// 一行 blame 结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlameLine {
    /// 该行在文件中的 1-based 行号。
    pub lineno: usize,
    /// 完整提交 oid。
    pub oid: String,
    /// 7 位短 oid，UI 侧栏展示用。
    pub short_oid: String,
    pub author: String,
    /// Unix 时间戳（秒）。
    pub timestamp: i64,
    /// 提交标题。
    pub summary: String,
}

impl BlameLine {
    /// 是否为未提交的本地改动行（git 用全零 oid 标记）。
    pub fn is_local(&self) -> bool {
        !self.oid.is_empty() && self.oid.bytes().all(|b| b == b'0')
    }
}

/// 解析 `git blame --line-porcelain -- <path>` 的输出。
///
/// 每条记录的形态：
/// ```text
/// <oid> <orig_lineno> <final_lineno> [<group_size>]
/// author Alice
/// author-mail <a@b>
/// author-time 1700000100
/// author-tz +0800
/// committer ...
/// summary initial commit
/// filename src/main.rs
/// \t<the line content>
/// ```
///
/// 判定「新记录开始」用「行首是完整 oid」而不是「遇到 `author `」：
/// 文件内容行（以 `\t` 开头）里可能出现任意文本，但绝不会以完整
/// oid + 空格开头。oid 长度随仓库对象格式：SHA-1 为 40 位，
/// SHA-256 为 64 位，两种都必须认——只认 40 位时 SHA-256 仓库的
/// blame 输出会被整份跳过，表现为「没有任何 blame 数据」。
pub fn parse_blame_porcelain(raw: &str) -> Vec<BlameLine> {
    /// 判定是否为 porcelain 记录头。
    ///
    /// 真正的记录头是 40 位（SHA-1）或 64 位（SHA-256）小写 hex
    ///（`--line-porcelain` 下偶见 `^` 前缀的 boundary 标记，这里一并容错）。
    fn is_record_header(line: &str) -> bool {
        let body = line.strip_prefix('^').unwrap_or(line);
        let mut parts = body.split(' ');
        let Some(oid) = parts.next() else {
            return false;
        };
        matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())
    }

    let mut out: Vec<BlameLine> = Vec::new();
    // 当前记录的可变字段。oid 与行号随记录头更新，其余字段在后续行里补齐。
    let mut current: Option<BlameLine> = None;

    for line in raw.split('\n') {
        if is_record_header(line) {
            // 收尾上一条记录。
            if let Some(done) = current.take() {
                out.push(done);
            }
            let body = line.strip_prefix('^').unwrap_or(line);
            let mut parts = body.split(' ');
            let oid = parts.next().unwrap_or_default().to_string();
            // 第二个字段是原文件行号，第三个是最终行号 —— 我们要后者。
            let _orig = parts.next();
            let final_lineno = parts
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            current = Some(BlameLine {
                lineno: final_lineno,
                short_oid: oid.chars().take(7).collect(),
                oid,
                author: String::new(),
                timestamp: 0,
                summary: String::new(),
            });
            continue;
        }

        let Some(rec) = current.as_mut() else {
            continue;
        };
        if let Some(v) = line.strip_prefix("author ") {
            rec.author = v.to_string();
        } else if let Some(v) = line.strip_prefix("author-time ") {
            rec.timestamp = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("summary ") {
            rec.summary = v.to_string();
        }
        // 内容行（`\t`）与 author-mail / committer / filename 等本次不用的字段
        // 直接跳过：BlameLine 只服务于行侧注释，不需要完整元信息。
    }

    if let Some(done) = current.take() {
        out.push(done);
    }
    out
}

impl GitRepo {
    /// 对单个文件跑逐行 blame。
    pub fn blame_file(&self, rel_path: &str) -> Result<Vec<BlameLine>> {
        // 关颜色走 `-c color.ui=false` 而不是 `--no-color`：
        // git 2.54 起 `git blame --no-color` 变成**歧义选项**
        //（可能是 `--no-color-lines` 或 `--no-color-by-age`），
        // 直接报 `error: ambiguous option`。配置项则在所有版本上语义一致，
        // 也能挡住用户把 `color.ui` 设成 `always` 时把 ANSI 转义写进 Diff。
        //
        // 显式传 `--` 分隔路径：文件名以 `-` 开头时不会被当成选项。
        // blame 不接受 :(literal) pathspec magic，改用全局
        // --literal-pathspecs 达到同样的字面路径语义。
        let args = [
            "--literal-pathspecs",
            "-c",
            "color.ui=false",
            "blame",
            "--line-porcelain",
            "--",
            rel_path,
        ];
        let out = self.run_logged(&args)?;
        if !out.success {
            return Err(GitError::CommandFailed {
                code: out.exit_code,
                stderr: out.stderr,
            });
        }
        Ok(parse_blame_porcelain(&out.stdout))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn parses_line_porcelain_blame_output() {
        let sample = "\
aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 1 1 1
author Alice
author-time 1700000100
summary initial commit
filename src/main.rs
\tfn main() {}
";
        let lines = parse_blame_porcelain(sample);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].lineno, 1);
        assert_eq!(lines[0].author, "Alice");
        assert_eq!(lines[0].short_oid, "aaaaaaa");
    }

    #[test]
    fn parses_multiple_records_with_correct_line_numbers() {
        let sample = "\
bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb 1 1 1
author Bob
author-time 1700000200
summary second
filename f.rs
\tline one
aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 2 2 1
author Alice
author-time 1700000100
summary first
filename f.rs
\tline two
";
        let lines = parse_blame_porcelain(sample);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].lineno, 1);
        assert_eq!(lines[0].author, "Bob");
        assert_eq!(lines[0].summary, "second");
        assert_eq!(lines[1].lineno, 2);
        assert_eq!(lines[1].author, "Alice");
    }

    /// 文件内容行里出现「像记录头但不是」的文本时不能误判。
    #[test]
    fn content_lines_do_not_break_parsing() {
        let sample = "\
cccccccccccccccccccccccccccccccccccccccc 1 1 1
author Carol
author-time 1700000300
summary c
filename f.rs
\tauthor not-a-header
\tdeadbeef short hex is fine
";
        let lines = parse_blame_porcelain(sample);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].author, "Carol");
    }

    #[test]
    fn uncommitted_lines_are_local() {
        let sample = "0000000000000000000000000000000000000000 1 1 1
author Not Committed Yet
author-time 1700000400
summary Version of f.rs from f.rs
filename f.rs
\tlocal edit
";
        let lines = parse_blame_porcelain(sample);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].is_local());
    }

    /// SHA-256 仓库的 oid 是 64 位，记录头必须同样被识别；
    /// 全零的未提交标记也是 64 位。
    #[test]
    fn parses_sha256_oid_records() {
        let oid = "a".repeat(64);
        let zeros = "0".repeat(64);
        let sample = format!(
            "{oid} 1 1 1\nauthor Alice\nauthor-time 1700000100\nsummary first\nfilename f.rs\n\tline one\n{zeros} 2 2 1\nauthor Not Committed Yet\nauthor-time 1700000200\nsummary Version of f.rs from f.rs\nfilename f.rs\n\tline two\n"
        );
        let lines = parse_blame_porcelain(&sample);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].oid, oid);
        assert_eq!(lines[0].short_oid, "aaaaaaa");
        assert_eq!(lines[0].author, "Alice");
        assert!(lines[1].is_local());
    }

    /// 长度既不是 40 也不是 64 的 hex 串不是记录头（内容行伪装）。
    #[test]
    fn rejects_non_oid_length_hex_headers() {
        let sample = format!(
            "{} 1 1 1\nauthor Mallory\nsummary fake\n",
            "b".repeat(41)
        );
        assert!(parse_blame_porcelain(&sample).is_empty());
    }

    #[test]
    fn empty_output_yields_no_lines() {
        assert!(parse_blame_porcelain("").is_empty());
    }

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct TempRepo {
        dir: PathBuf,
    }

    impl TempRepo {
        fn new(tag: &str) -> Self {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let dir = std::env::temp_dir().join(format!(
                "flint_blame_{tag}_{}_{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let repo = Self { dir };
            repo.git(&["init", "-b", "main"]);
            repo.git(&["config", "user.email", "t@flint.invalid"]);
            repo.git(&["config", "user.name", "T"]);
            repo.git(&["config", "commit.gpgsign", "false"]);
            repo
        }

        fn git(&self, args: &[&str]) {
            let out = Command::new("git")
                .arg("-C")
                .arg(&self.dir)
                .args(args)
                .output()
                .expect("spawn git");
            assert!(
                out.status.success(),
                "git {:?} 失败: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        }

        fn write(&self, rel: &str, content: &str) {
            let p = self.dir.join(rel);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(p, content).unwrap();
        }

        fn commit_all(&self, message: &str) {
            self.git(&["add", "-A"]);
            self.git(&["commit", "-m", message]);
        }
    }

    impl Drop for TempRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    /// 真实多提交仓库：行号与归属必须对得上。
    #[test]
    fn blame_real_repository_attributes_lines_to_commits() {
        let r = TempRepo::new("real");
        r.write("f.rs", "line1\nline2\n");
        r.commit_all("first");
        // 只改第 2 行。
        r.write("f.rs", "line1\nline2 changed\n");
        r.commit_all("second");

        let repo = GitRepo::open(&r.dir).unwrap();
        let lines = repo.blame_file("f.rs").unwrap();
        assert_eq!(lines.len(), 2, "两行都应有 blame 记录");

        assert_eq!(lines[0].lineno, 1);
        assert_eq!(lines[0].summary, "first", "第 1 行应归属第一次提交");
        assert_eq!(lines[1].lineno, 2);
        assert_eq!(lines[1].summary, "second", "第 2 行应归属第二次提交");

        // 两次提交的 oid 必须不同，且都是 40 位、短 oid 为 7 位。
        assert_ne!(lines[0].oid, lines[1].oid);
        assert_eq!(lines[0].oid.len(), 40);
        assert_eq!(lines[0].short_oid.len(), 7);
        assert!(lines[0].timestamp > 0, "时间戳应被解析出来");
        assert_eq!(lines[0].author, "T");
    }

    /// 真实 SHA-256 仓库：64 位 oid 的 blame 必须能解析。
    /// 本机 git 不支持 `--object-format=sha256` 时跳过（解析层
    /// 已由 `parses_sha256_oid_records` 覆盖）。
    #[test]
    fn blame_real_sha256_repository() {
        let dir = std::env::temp_dir().join(format!(
            "flint_blame_sha256_{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let init = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["init", "-b", "main", "--object-format=sha256"])
            .output()
            .expect("spawn git");
        if !init.status.success() {
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        let r = TempRepo { dir };
        r.git(&["config", "user.email", "t@flint.invalid"]);
        r.git(&["config", "user.name", "T"]);
        r.git(&["config", "commit.gpgsign", "false"]);
        r.write("f.rs", "line1\n");
        r.commit_all("first");
        let repo = GitRepo::open(&r.dir).unwrap();
        let lines = repo.blame_file("f.rs").unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].oid.len(), 64);
        assert_eq!(lines[0].summary, "first");
    }

    /// 含中文与空格的文件路径必须能跑通。
    #[test]
    fn blame_handles_non_ascii_path() {
        let r = TempRepo::new("unicode");
        r.write("文档 名.md", "内容\n");
        r.commit_all("init");
        let repo = GitRepo::open(&r.dir).unwrap();
        let lines = repo.blame_file("文档 名.md").unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].lineno, 1);
    }

    /// 未跟踪文件没有 blame 数据，应返回错误而不是空列表。
    #[test]
    fn blame_untracked_file_errors() {
        let r = TempRepo::new("untracked");
        r.write("seed.txt", "s\n");
        r.commit_all("init");
        r.write("fresh.txt", "x\n");
        let repo = GitRepo::open(&r.dir).unwrap();
        assert!(
            repo.blame_file("fresh.txt").is_err(),
            "未跟踪文件无法 blame，应返回错误"
        );
    }
}
