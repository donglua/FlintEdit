//! Git 写操作：Commit、Amend、分支与远程同步。
//!
//! 所有方法都是阻塞的，且会修改仓库状态。上层必须：
//! 1. 放到后台线程执行；
//! 2. 对同一仓库串行化（`RepoWriteQueue`），否则并发写会撞 `.git/index.lock`。
//!
//! 失败时保留 git 的完整 stderr，供底部日志面板原样回显 —— pre-commit hook、
//! SSH 认证失败、merge 冲突的信息都在这里，截断会让用户无从排查。

use serde::{Deserialize, Serialize};

use crate::error::{GitError, Result};
use crate::git::repo::{GitRepo, TimeoutClass};

/// 一次命令执行的记录，供 `GitLogStore` 环形缓冲保存。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandOutcome {
    /// 可读的命令描述，例如 `git commit -m "feat: x"`。
    pub command: String,
    pub success: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    /// 耗时毫秒。
    pub duration_ms: u64,
}

/// 分支信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchEntry {
    /// 本地分支名，或远程跟踪分支的 `remote/name` 形式。
    pub name: String,
    /// 是否为当前分支（远程分支恒为 `false`）。
    pub is_head: bool,
    /// 是否为远程跟踪分支（`refs/remotes/*`）。
    #[serde(default)]
    pub is_remote: bool,
    /// 上游跟踪分支。
    pub upstream: Option<String>,
    /// 最近一次提交的短 hash。
    pub short_oid: String,
    /// 最近一次提交的标题。
    pub summary: String,
    /// 最近一次提交的 committer 时间（Unix 秒，`%(committerdate:unix)`）。
    /// 分支列表「最近更新」排序用；旧序列化数据缺失时为 0。
    #[serde(default)]
    pub committer_date: i64,
}

/// 解析 `git log --pretty=%B%x1e` 输出：去首尾空白、去空、去重保序。
pub fn parse_commit_messages(raw: &str, limit: usize) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for record in raw.split('\u{1e}') {
        let message = record.trim();
        if message.is_empty() || !seen.insert(message.to_string()) {
            continue;
        }
        out.push(message.to_string());
        if out.len() >= limit {
            break;
        }
    }
    out
}

impl GitRepo {
    /// 暂存所有改动（含删除），然后提交。
    ///
    /// `all = true` 时走 `git commit -a`，只提交已跟踪文件；
    /// `all = false` 时只提交已暂存内容。
    pub fn commit(&self, message: &str, all: bool) -> Result<CommandOutcome> {
        if message.trim().is_empty() {
            return Err(GitError::CommandFailed {
                code: None,
                stderr: "commit message 不能为空".to_string(),
            });
        }
        let mut args = vec!["commit", "-m", message];
        if all {
            args.push("-a");
        }
        self.run_logged(&args)
    }

    /// 修改最近一次提交的消息与内容。
    ///
    /// `message = None` 时保留原消息（`--no-edit`）。
    pub fn amend(&self, message: Option<&str>) -> Result<CommandOutcome> {
        match message {
            Some(m) if !m.trim().is_empty() => self.run_logged(&["commit", "--amend", "-m", m]),
            _ => self.run_logged(&["commit", "--amend", "--no-edit"]),
        }
    }

    /// 读取最近一条提交消息，用于「复用上次消息」。
    pub fn last_commit_message(&self) -> Result<String> {
        let out = self.run_logged(&["log", "-1", "--pretty=%B"])?;
        if out.success {
            Ok(out.stdout.trim_end().to_string())
        } else {
            Err(GitError::CommandFailed {
                code: out.exit_code,
                stderr: out.stderr,
            })
        }
    }

    /// 最近 `limit` 条提交的完整信息（新到旧、去重），供提交信息复用。
    ///
    /// 直接读 `git log` 而不是本地持久化：终端里做的提交、amend、
    /// rebase 后历史立刻一致，不需要维护第二份存储与迁移；代价是
    /// 每次刷新多一次本地 `git log`，与状态刷新同量级。
    pub fn recent_commit_messages(&self, limit: usize) -> Result<Vec<String>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let n = format!("-{limit}");
        // %x1e（记录分隔符）切分完整信息：正文可含任意换行，
        // 但几乎不可能含控制字符，与 history.rs 的分隔符策略一致。
        let out = self.run_logged(&["log", &n, "--pretty=%B%x1e"])?;
        if out.success {
            Ok(parse_commit_messages(&out.stdout, limit))
        } else {
            Err(GitError::CommandFailed {
                code: out.exit_code,
                stderr: out.stderr,
            })
        }
    }

    /// 列出所有本地分支与远程跟踪分支（本地在前）。
    ///
    /// 远程只列 `refs/remotes/*` 的跟踪引用，不访问网络；新鲜度取决于
    /// 上次 Fetch。`origin/HEAD` 这类符号引用跳过：它只是默认分支的
    /// 别名，列出来会与真实分支重复且无法跟踪切换。
    pub fn list_branches(&self) -> Result<Vec<BranchEntry>> {
        // 用 NUL 分隔字段、换行分隔记录，避免分支名含特殊字符时解析错位。
        // 额外带 %(refname) 全名，用来区分本地与远程。
        let out = self.run_logged(&[
            "for-each-ref",
            "--format=%(refname:short)%00%(HEAD)%00%(upstream:short)%00%(objectname:short)%00%(contents:subject)%00%(refname)%00%(committerdate:unix)",
            "refs/heads",
            "refs/remotes",
        ])?;
        if !out.success {
            return Err(GitError::CommandFailed {
                code: out.exit_code,
                stderr: out.stderr,
            });
        }

        let mut branches = Vec::new();
        for line in out.stdout.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let fields: Vec<&str> = line.split('\0').collect();
            if fields.len() < 6 {
                continue;
            }
            let is_remote = fields[5].starts_with("refs/remotes/");
            // 跳过 origin/HEAD 等符号别名（见方法文档）。
            if is_remote && fields[0].ends_with("/HEAD") {
                continue;
            }
            branches.push(BranchEntry {
                name: fields[0].to_string(),
                is_head: fields[1] == "*",
                is_remote,
                upstream: (!fields[2].is_empty()).then(|| fields[2].to_string()),
                short_oid: fields[3].to_string(),
                summary: fields[4].to_string(),
                committer_date: fields
                    .get(6)
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0),
            });
        }
        Ok(branches)
    }

    /// 切换分支。`create = true` 时等价于 `git switch -c`。
    pub fn switch_branch(&self, name: &str, create: bool) -> Result<CommandOutcome> {
        crate::git::repo::validate_non_flag(name, "分支名")?;
        if create {
            self.run_logged(&["switch", "-c", name])
        } else {
            self.run_logged(&["switch", name])
        }
    }

    /// 切换到远程跟踪分支：本地同名分支不存在时以 `--track` 新建并
    /// 设置上游；已存在时直接切换到本地分支（不覆盖其上游配置）。
    ///
    /// `remote_name` 形如 `origin/feature/login`，本地名取第一个
    /// `/` 之后的部分。无 `/` 时视为本地名直接切换。
    pub fn switch_remote_branch(&self, remote_name: &str) -> Result<CommandOutcome> {
        crate::git::repo::validate_non_flag(remote_name, "远程分支名")?;
        let local = match remote_name.split_once('/') {
            Some((_, rest)) if !rest.is_empty() => rest,
            _ => return self.switch_branch(remote_name, false),
        };
        let exists = self
            .list_branches()?
            .iter()
            .any(|b| !b.is_remote && b.name == local);
        if exists {
            self.switch_branch(local, false)
        } else {
            self.run_logged(&["switch", "--track", remote_name])
        }
    }

    /// 以 `base` 为起点新建分支并切换过去（New Branch from …）。
    ///
    /// `base` 可以是本地分支或远程跟踪分支名；新建分支不设置上游
    /// （与从远程跟踪切换的 `--track` 语义不同：这里是新分支，
    /// 上游应由首次 push 决定）。
    pub fn create_branch_from(&self, name: &str, base: &str) -> Result<CommandOutcome> {
        crate::git::repo::validate_non_flag(name, "分支名")?;
        crate::git::repo::validate_non_flag(base, "起始分支")?;
        self.run_logged(&["switch", "-c", name, base])
    }

    /// 重命名分支（`git branch -m`）。重命名当前分支同样允许，
    /// 上游配置由 git 一并迁移。
    pub fn rename_branch(&self, old: &str, new: &str) -> Result<CommandOutcome> {
        crate::git::repo::validate_non_flag(old, "原分支名")?;
        crate::git::repo::validate_non_flag(new, "新分支名")?;
        self.run_logged(&["branch", "-m", old, new])
    }

    /// 删除分支。`force = true` 时用 `-D`（高危，UI 必须二次确认）。
    pub fn delete_branch(&self, name: &str, force: bool) -> Result<CommandOutcome> {
        crate::git::repo::validate_non_flag(name, "分支名")?;
        self.run_logged(&["branch", if force { "-D" } else { "-d" }, name])
    }

    // `pull` / `push` / `fetch` 已迁至 `push.rs`：它们都走 `TimeoutClass::Network`，
    // 失败模式与本地命令完全不同。见 `git::push` 的模块文档。

    /// 执行并记录一次 git 命令。
    ///
    /// 与 [`GitRepo::apply_patch`] 的区别：这里把**普通失败**也当作正常返回值
    /// （`success: false`），便于 UI 展示完整输出，而不是直接抛错中断流程。
    ///
    /// 但**超时是错误**：见 [`Self::run_logged_with_timeout`]。
    pub fn run_logged(&self, args: &[&str]) -> Result<CommandOutcome> {
        self.run_logged_with_timeout(args, TimeoutClass::Read)
    }

    /// 按指定超时类别执行并记录。
    ///
    /// `push`/`pull`/`fetch` 必须传 [`TimeoutClass::Network`] —— 它们的耗时
    /// 取决于远端与网络，用本地的 60s 会误杀正常的大 pack 传输。
    ///
    /// **超时返回 `Err(GitError::Timeout)` 而不是 `Ok(success: false)`。**
    /// 理由：`success: false` 的语义是「git 跑完了并报错」，日志面板照常展示即可；
    /// 而超时的语义是「git 可能还卡在那里」，写队列必须靠 `Err` 退出排他区、
    /// 释放锁，否则一个鉴权挂死的 push 会让后续所有写操作无限排队。
    pub fn run_logged_with_timeout(
        &self,
        args: &[&str],
        class: TimeoutClass,
    ) -> Result<CommandOutcome> {
        let started = std::time::Instant::now();
        // 统一走 `git_command()`：这里集中注入了 GIT_TERMINAL_PROMPT=0 等
        // 非交互环境变量，杜绝 push/pull/fetch 在 GUI 里等用户输密码。
        let mut cmd = self.git_command();
        cmd.args(args);

        let output = self.run_command(cmd, class, args)?;

        Ok(CommandOutcome {
            command: format!("git {}", args.join(" ")),
            success: output.status.success(),
            exit_code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout)
                .trim_end()
                .to_string(),
            stderr: String::from_utf8_lossy(&output.stderr)
                .trim_end()
                .to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct TempRepo {
        dir: PathBuf,
    }

    impl TempRepo {
        fn new(tag: &str) -> Self {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let dir = std::env::temp_dir()
                .join(format!("flint_actions_{tag}_{}_{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let repo = Self { dir };
            repo.git(&["init", "-b", "main"]);
            repo.git(&["config", "user.email", "test@flint.invalid"]);
            repo.git(&["config", "user.name", "FlintEdit Test"]);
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
                "git {:?} failed: {}",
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

        fn open(&self) -> GitRepo {
            GitRepo::open(&self.dir).expect("open repo")
        }
    }

    impl Drop for TempRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn commit_creates_new_revision() {
        let r = TempRepo::new("commit");
        r.write("a.txt", "hello\n");
        r.git(&["add", "-A"]);

        let repo = r.open();
        let out = repo.commit("feat: 初始提交", false).unwrap();
        assert!(out.success, "stderr: {}", out.stderr);
        assert!(out.command.contains("commit"));

        let msg = repo.last_commit_message().unwrap();
        assert_eq!(msg, "feat: 初始提交");
    }

    #[test]
    fn empty_message_is_rejected_locally() {
        let r = TempRepo::new("emptymsg");
        let repo = r.open();
        let res = repo.commit("   ", false);
        assert!(matches!(res, Err(GitError::CommandFailed { .. })));
    }

    #[test]
    fn amend_replaces_last_commit_message() {
        let r = TempRepo::new("amend");
        r.write("a.txt", "one\n");
        r.git(&["add", "-A"]);
        r.git(&["commit", "-m", "first"]);

        let repo = r.open();
        repo.amend(Some("first (amended)")).unwrap();
        assert_eq!(repo.last_commit_message().unwrap(), "first (amended)");
    }

    #[test]
    fn commit_all_includes_tracked_changes() {
        let r = TempRepo::new("commitall");
        r.write("a.txt", "one\n");
        r.git(&["add", "-A"]);
        r.git(&["commit", "-m", "init"]);

        r.write("a.txt", "two\n");
        let repo = r.open();
        // 未显式 add，靠 -a 自动纳入已跟踪文件的改动。
        let out = repo.commit("fix: 更新", true).unwrap();
        assert!(out.success, "stderr: {}", out.stderr);
        assert_eq!(repo.last_commit_message().unwrap(), "fix: 更新");
    }

    #[test]
    fn parse_commit_messages_dedupes_and_keeps_order() {
        let raw = "fix: b\n\nbody\u{1e}feat: a\u{1e}fix: b\n\nbody\u{1e}\u{1e}chore: c\u{1e}";
        assert_eq!(
            parse_commit_messages(raw, 20),
            vec!["fix: b\n\nbody", "feat: a", "chore: c"]
        );
        assert_eq!(parse_commit_messages(raw, 2).len(), 2);
        assert!(parse_commit_messages("", 20).is_empty());
    }

    #[test]
    fn recent_commit_messages_reads_git_log_newest_first() {
        let r = TempRepo::new("msghistory");
        r.write("a.txt", "one\n");
        r.git(&["add", "-A"]);
        r.git(&["commit", "-m", "feat: first"]);
        r.write("a.txt", "two\n");
        r.git(&["add", "-A"]);
        r.git(&["commit", "-m", "fix: second", "-m", "body line"]);

        let repo = r.open();
        let messages = repo.recent_commit_messages(20).unwrap();
        assert_eq!(messages, vec!["fix: second\n\nbody line", "feat: first"]);
        assert!(repo.recent_commit_messages(0).unwrap().is_empty());
    }

    #[test]
    fn lists_branches_with_head_flag() {
        let r = TempRepo::new("branches");
        r.write("a.txt", "one\n");
        r.git(&["add", "-A"]);
        r.git(&["commit", "-m", "init"]);
        r.git(&["branch", "feature/a"]);

        let repo = r.open();
        let branches = repo.list_branches().unwrap();
        assert_eq!(branches.len(), 2);

        let main = branches.iter().find(|b| b.name == "main").unwrap();
        assert!(main.is_head, "main 应为当前分支");
        assert_eq!(main.summary, "init");

        let feat = branches.iter().find(|b| b.name == "feature/a").unwrap();
        assert!(!feat.is_head);
    }

    #[test]
    fn lists_remote_tracking_branches_and_skips_head_alias() {
        let r = TempRepo::new("remotelist");
        r.write("a.txt", "one\n");
        r.git(&["add", "-A"]);
        r.git(&["commit", "-m", "init"]);
        // 直接造远程跟踪引用，不需要真实 remote。
        r.git(&["update-ref", "refs/remotes/origin/feature/x", "HEAD"]);
        r.git(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/feature/x",
        ]);

        let repo = r.open();
        let branches = repo.list_branches().unwrap();
        let remote = branches
            .iter()
            .find(|b| b.name == "origin/feature/x")
            .expect("应列出远程跟踪分支");
        assert!(remote.is_remote);
        assert!(!remote.is_head);
        assert!(
            !branches.iter().any(|b| b.name == "origin/HEAD"),
            "origin/HEAD 别名不应出现"
        );
        // 本地在前。
        assert_eq!(branches[0].name, "main");
        assert!(!branches[0].is_remote);
    }

    #[test]
    fn switch_remote_branch_tracks_then_reuses_local() {
        let r = TempRepo::new("remoteswitch");
        r.write("a.txt", "one\n");
        r.git(&["add", "-A"]);
        r.git(&["commit", "-m", "init"]);
        r.git(&["remote", "add", "origin", "/nonexistent"]);
        r.git(&["update-ref", "refs/remotes/origin/feature/x", "HEAD"]);

        let repo = r.open();
        let out = repo.switch_remote_branch("origin/feature/x").unwrap();
        assert!(out.success, "stderr: {}", out.stderr);
        assert_eq!(repo.status().unwrap().branch.head, "feature/x");
        let branches = repo.list_branches().unwrap();
        let local = branches
            .iter()
            .find(|b| b.name == "feature/x" && !b.is_remote)
            .expect("应新建本地跟踪分支");
        assert_eq!(local.upstream.as_deref(), Some("origin/feature/x"));

        // 切回 main 后再次切换：复用已有本地分支，不重复 --track。
        repo.switch_branch("main", false).unwrap();
        let out = repo.switch_remote_branch("origin/feature/x").unwrap();
        assert!(out.success, "stderr: {}", out.stderr);
        assert_eq!(repo.status().unwrap().branch.head, "feature/x");
    }

    #[test]
    fn switch_and_create_branch() {
        let r = TempRepo::new("switch");
        r.write("a.txt", "one\n");
        r.git(&["add", "-A"]);
        r.git(&["commit", "-m", "init"]);

        let repo = r.open();
        let out = repo.switch_branch("feature/new", true).unwrap();
        assert!(out.success, "stderr: {}", out.stderr);
        assert_eq!(repo.status().unwrap().branch.head, "feature/new");

        let out = repo.switch_branch("main", false).unwrap();
        assert!(out.success, "stderr: {}", out.stderr);
        assert_eq!(repo.status().unwrap().branch.head, "main");
    }

    #[test]
    fn delete_branch_requires_merge_unless_forced() {
        let r = TempRepo::new("delbranch");
        r.write("a.txt", "one\n");
        r.git(&["add", "-A"]);
        r.git(&["commit", "-m", "init"]);

        // 关键：必须在分支上新增提交，才构成「未合并分支」。
        // 只建分支不提交的话，它与 main 指向同一 commit，属于已合并。
        r.git(&["switch", "-c", "unmerged"]);
        r.write("b.txt", "divergent\n");
        r.git(&["add", "-A"]);
        r.git(&["commit", "-m", "diverge"]);
        r.git(&["switch", "main"]);

        let repo = r.open();
        let out = repo.delete_branch("unmerged", false).unwrap();
        assert!(!out.success, "未合并分支用 -d 应失败");

        let out = repo.delete_branch("unmerged", true).unwrap();
        assert!(out.success, "stderr: {}", out.stderr);
    }

    #[test]
    fn delete_merged_branch_succeeds_without_force() {
        let r = TempRepo::new("delmerged");
        r.write("a.txt", "one\n");
        r.git(&["add", "-A"]);
        r.git(&["commit", "-m", "init"]);
        // 不额外提交：与 main 指向同一 commit，属已合并。
        r.git(&["branch", "merged"]);

        let repo = r.open();
        let out = repo.delete_branch("merged", false).unwrap();
        assert!(
            out.success,
            "已合并分支用 -d 应成功，stderr: {}",
            out.stderr
        );
    }

    #[test]
    fn failing_command_reports_stderr() {
        let r = TempRepo::new("failout");
        let repo = r.open();
        // 切换到不存在的分支必然失败。
        let out = repo.switch_branch("no-such-branch", false).unwrap();
        assert!(!out.success);
        assert!(!out.stderr.is_empty(), "必须保留 git 的原始 stderr");
    }

    #[test]
    fn run_logged_records_duration_and_command() {
        let r = TempRepo::new("logged");
        let repo = r.open();
        let out = repo
            .run_logged(&["rev-parse", "--is-inside-work-tree"])
            .unwrap();
        assert!(out.success);
        assert_eq!(out.stdout, "true");
        assert!(out.command.starts_with("git "));
    }

    #[test]
    fn rejects_flag_like_branch_names() {
        let r = TempRepo::new("branch_flag_inject");
        r.write("a.txt", "one\n");
        r.git(&["add", "-A"]);
        r.git(&["commit", "-m", "init"]);
        let repo = r.open();

        assert!(repo.switch_branch("--discard-changes", false).is_err());
        assert!(repo.switch_remote_branch("--track").is_err());
        assert!(repo.delete_branch("-D", false).is_err());
    }
}
