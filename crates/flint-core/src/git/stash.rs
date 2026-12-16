//! Stash 列表、创建、预览与出栈。
//!
//! 全部操作都是阻塞的写命令，调用方必须放到后台线程并经过 `RepoWriteQueue`。
//!
//! 解析用 `\x1f`（字段）与 `\x1e`（记录）作分隔符，原因与 `history.rs` 相同：
//! stash message 里完全可能出现 `|`、`:`、制表符，用它们当分隔符会在
//! 「`WIP on main: feat | pipe`」这类真实消息上错位。控制字符几乎不可能出现。

use serde::{Deserialize, Serialize};

use crate::error::{GitError, Result};
use crate::git::diff::{parse_unified_diff, FileDiff};
use crate::git::repo::GitRepo;

/// 字段分隔符。
const FIELD_SEP: char = '\x1f';
/// 记录分隔符。
const RECORD_SEP: char = '\x1e';

/// 一条 stash 记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StashEntry {
    /// `stash@{N}` 里的 N。N 会随 drop/pop 变化，**不能当稳定标识用**。
    pub index: usize,
    /// 完整引用名，例如 `stash@{0}`。
    pub reference: String,
    /// 创建时所在分支。老版本 git 的 reflog subject 里可能取不到。
    pub branch: String,
    /// 用户填写的 message（或 git 自动生成的 `WIP on <branch>: <oid> <summary>`）。
    pub message: String,
    /// Unix 时间戳（秒）。
    pub timestamp: i64,
}

/// 解析 `git stash list --format=%gd\x1f%gs\x1f%ct\x1e` 的输出。
///
/// `%gs` 是 reflog subject，形如 `WIP on main: 1a2b3c4 subject` 或
/// `On main: my message`。分支名从这里提取：两种形态都以 `on <branch>:` 开头，
/// 因此按 `on ` 之后、`:` 之前截取即可。
pub fn parse_stash_list(raw: &str) -> Vec<StashEntry> {
    raw.split(RECORD_SEP)
        .map(|line| line.trim_start_matches(['\n', '\r']))
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(FIELD_SEP).collect();
            if fields.len() < 3 {
                return None;
            }
            let reference = fields[0].trim().to_string();
            // `stash@{3}` → 3。解析失败时退回 0：引用名本身仍可用于命令。
            let index = reference
                .rsplit_once("@{")
                .and_then(|(_, rest)| rest.trim_end_matches('}').parse().ok())
                .unwrap_or(0);
            let message = fields[1].to_string();
            Some(StashEntry {
                index,
                branch: branch_from_subject(&message),
                reference,
                message,
                timestamp: fields[2].trim().parse().unwrap_or(0),
            })
        })
        .collect()
}

/// 从 reflog subject 提取分支名。
///
/// 两种真实形态：
/// - `WIP on main: 1a2b3c4 wip`（`git stash push` 自动生成）
/// - `On main: my message`（`git stash push -m 我的消息`）
///
/// 取不到时返回空串而不是猜一个 —— 显示一个错的分支名比显示空白更误导。
fn branch_from_subject(subject: &str) -> String {
    let rest = subject
        .strip_prefix("WIP on ")
        .or_else(|| subject.strip_prefix("On "));
    match rest {
        Some(rest) => match rest.split_once(':') {
            Some((branch, _)) => branch.trim().to_string(),
            None => rest.trim().to_string(),
        },
        None => String::new(),
    }
}

impl GitRepo {
    /// 列出全部 stash，最新的在前（git 的默认顺序）。
    pub fn stash_list(&self) -> Result<Vec<StashEntry>> {
        let format = format!(
            "--format=%gd{sep}%gs{sep}%ct{rec}",
            sep = FIELD_SEP,
            rec = RECORD_SEP
        );
        let out = self.run_logged(&["stash", "list", &format])?;
        if !out.success {
            // 没有 stash 时 `git stash list` 仍成功并输出空串，因此走到这里
            // 一定是真错误（仓库损坏等），必须抛出去。
            return Err(GitError::CommandFailed {
                code: out.exit_code,
                stderr: out.stderr,
            });
        }
        Ok(parse_stash_list(&out.stdout))
    }

    /// 创建一条 stash。
    ///
    /// `include_untracked = true` 时加 `-u`：未跟踪文件也入 stash。
    /// 这是用户最常踩的坑——默认 stash 不含新文件，切分支后新文件仍在，
    /// 于是「明明 stash 了却还有改动」。
    pub fn stash_save(
        &self,
        message: Option<&str>,
        include_untracked: bool,
    ) -> Result<crate::git::actions::CommandOutcome> {
        // intent-to-add 占位会让 stash push 全仓失败，先配对清理；
        // 文件本身回到纯未跟踪，include_untracked 时照常入 stash。
        self.clear_all_intent_to_add()?;
        let mut args: Vec<&str> = vec!["stash", "push"];
        if include_untracked {
            args.push("--include-untracked");
        }
        if let Some(m) = message.filter(|m| !m.trim().is_empty()) {
            args.push("-m");
            args.push(m);
        }
        self.run_logged(&args)
    }

    /// 预览一条 stash 的完整 Diff（多文件）。
    ///
    /// 用 `git stash show -p --include-untracked`：不带该选项时
    /// `-u` 收进的未跟踪文件不会出现在预览里，与实际 stash 内容不符。
    pub fn stash_show_diff(&self, index: usize) -> Result<Vec<FileDiff>> {
        let reference = format!("stash@{{{index}}}");
        let mut out = self.run_logged(&[
            "stash",
            "show",
            "-p",
            "--include-untracked",
            "--no-color",
            &reference,
        ])?;
        if !out.success && out.stderr.contains("unknown option") {
            // Git < 2.32 无 --include-untracked：回退普通预览
            // （未跟踪文件不出现在预览里，但不硬失败）。
            out = self.run_logged(&["stash", "show", "-p", "--no-color", &reference])?;
        }
        if !out.success {
            return Err(GitError::CommandFailed {
                code: out.exit_code,
                stderr: out.stderr,
            });
        }
        Ok(parse_unified_diff(&out.stdout))
    }

    /// 应用一条 stash。`pop = true` 时应用后从栈中删除。
    ///
    /// 冲突时 git 会返回非零退出码且**保留 stash**（`pop` 也不删），
    /// 这是正确行为：用户解决冲突后还能再 pop 一次。
    pub fn stash_apply(
        &self,
        index: usize,
        pop: bool,
    ) -> Result<crate::git::actions::CommandOutcome> {
        let reference = format!("stash@{{{index}}}");
        let sub = if pop { "pop" } else { "apply" };
        self.run_logged(&["stash", sub, &reference])
    }

    /// 丢弃一条 stash。**不可逆**，UI 必须二次确认。
    pub fn stash_drop(&self, index: usize) -> Result<crate::git::actions::CommandOutcome> {
        let reference = format!("stash@{{{index}}}");
        self.run_logged(&["stash", "drop", &reference])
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
    fn parses_stash_list_with_pipes_in_message() {
        let raw = "stash@{0}\x1fWIP on main: feat | pipe\x1f1700000000\x1e";
        let list = parse_stash_list(raw);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].index, 0);
        assert_eq!(list[0].reference, "stash@{0}");
        assert_eq!(list[0].message, "WIP on main: feat | pipe");
    }

    #[test]
    fn parses_multiple_entries_and_branch_names() {
        let raw = format!(
            "stash@{{0}}{s}WIP on feature/x: 1a2b3c4 wip{s}1700000200{r}\
             stash@{{1}}{s}On main: 我的消息{s}1700000100{r}",
            s = FIELD_SEP,
            r = RECORD_SEP
        );
        let list = parse_stash_list(&raw);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].index, 0);
        assert_eq!(list[0].branch, "feature/x");
        assert_eq!(list[1].index, 1);
        assert_eq!(list[1].branch, "main");
        assert_eq!(list[1].message, "On main: 我的消息");
    }

    #[test]
    fn malformed_stash_lines_are_skipped() {
        let raw = format!("only-one-field{r}", r = RECORD_SEP);
        assert!(parse_stash_list(&raw).is_empty());
    }

    #[test]
    fn empty_output_yields_empty_list() {
        assert!(parse_stash_list("").is_empty());
        assert!(parse_stash_list("\n\n").is_empty());
    }

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct TempRepo {
        dir: PathBuf,
    }

    impl TempRepo {
        fn new(tag: &str) -> Self {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let dir =
                std::env::temp_dir().join(format!("flint_stash_{tag}_{}_{n}", std::process::id()));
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

        fn read(&self, rel: &str) -> String {
            fs::read_to_string(self.dir.join(rel)).unwrap()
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

    /// 真实仓库完整往返：改动 → stash → 工作区干净 → 预览 → pop → 改动回来。
    #[test]
    fn stash_roundtrip_restores_worktree() {
        let r = TempRepo::new("roundtrip");
        r.write("a.txt", "one\n");
        r.commit_all("init");
        r.write("a.txt", "one changed\n");

        let repo = GitRepo::open(&r.dir).unwrap();
        let saved = repo.stash_save(Some("我的改动"), true).unwrap();
        assert!(saved.success, "stash 失败: {}", saved.stderr);

        // 工作区必须干净。
        let st = repo.status().unwrap();
        assert!(
            !st.entries.iter().any(|e| e.path == "a.txt"),
            "stash 后工作区应干净"
        );

        // 列表能读到刚存的这条。
        let list = repo.stash_list().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].index, 0);
        assert!(
            list[0].message.contains("我的改动"),
            "实际: {}",
            list[0].message
        );
        assert_eq!(list[0].branch, "main");

        // 预览能拿到 Diff。
        let diffs = repo.stash_show_diff(0).unwrap();
        assert_eq!(diffs.len(), 1, "应只有一个文件的 Diff");
        let adds: Vec<&str> = diffs[0]
            .hunks
            .iter()
            .flat_map(|h| h.lines.iter())
            .filter(|l| l.kind == crate::git::diff::DiffLineKind::Add)
            .map(|l| l.content.as_str())
            .collect();
        assert_eq!(adds, vec!["one changed"]);

        // pop 后改动回来、栈清空。
        let popped = repo.stash_apply(0, true).unwrap();
        assert!(popped.success, "pop 失败: {}", popped.stderr);
        assert_eq!(r.read("a.txt"), "one changed\n");
        assert!(repo.stash_list().unwrap().is_empty(), "pop 后栈应清空");
    }

    /// `-u` 必须把未跟踪文件一起收进 stash —— 这是用户最常踩的坑。
    #[test]
    fn stash_save_includes_untracked_files_when_requested() {
        let r = TempRepo::new("untracked");
        r.write("tracked.txt", "base\n");
        r.commit_all("init");
        r.write("tracked.txt", "base changed\n");
        r.write("brand_new.txt", "not yet tracked\n");

        let repo = GitRepo::open(&r.dir).unwrap();
        let out = repo.stash_save(None, true).unwrap();
        assert!(out.success, "stash -u 失败: {}", out.stderr);

        assert!(
            !r.dir.join("brand_new.txt").exists(),
            "未跟踪文件应被收进 stash 而不是留在工作区"
        );
        let st = repo.status().unwrap();
        assert!(
            st.entries.is_empty(),
            "含 -u 的 stash 后工作区应完全干净: {:?}",
            st.entries.iter().map(|e| &e.path).collect::<Vec<_>>()
        );
        // 预览必须包含未跟踪文件，与 stash 实际内容一致。
        let diffs = repo.stash_show_diff(0).unwrap();
        let paths: Vec<&str> = diffs.iter().map(|d| d.new_path.as_str()).collect();
        assert!(
            paths.contains(&"brand_new.txt"),
            "预览漏未跟踪文件: {paths:?}"
        );
        assert!(
            paths.contains(&"tracked.txt"),
            "预览漏已跟踪文件: {paths:?}"
        );
    }

    /// `apply` 不删栈，可以反复应用；`drop` 才真正移除。
    #[test]
    fn stash_apply_keeps_entry_and_drop_removes_it() {
        let r = TempRepo::new("apply_drop");
        r.write("a.txt", "one\n");
        r.commit_all("init");
        r.write("a.txt", "two\n");

        let repo = GitRepo::open(&r.dir).unwrap();
        repo.stash_save(Some("保留"), false).unwrap();

        let applied = repo.stash_apply(0, false).unwrap();
        assert!(applied.success, "apply 失败: {}", applied.stderr);
        assert_eq!(r.read("a.txt"), "two\n");
        assert_eq!(
            repo.stash_list().unwrap().len(),
            1,
            "apply 不应删除 stash 记录"
        );

        let dropped = repo.stash_drop(0).unwrap();
        assert!(dropped.success, "drop 失败: {}", dropped.stderr);
        assert!(repo.stash_list().unwrap().is_empty());
    }

    /// 空仓库（无 stash）应返回空列表而不是报错。
    #[test]
    fn stash_list_on_empty_repo_is_empty() {
        let r = TempRepo::new("empty");
        r.write("a.txt", "one\n");
        r.commit_all("init");
        let repo = GitRepo::open(&r.dir).unwrap();
        assert!(repo.stash_list().unwrap().is_empty());
    }
}
