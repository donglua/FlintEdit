//! 多步 Git 操作：Merge / Rebase / Cherry-pick / Revert / Reset 与其中断恢复。
//!
//! 这些命令的共同点是**可能停在中间态**：git 遇到冲突时以非 0 退出，但仓库
//! 进入一个「进行中」的状态（`MERGE_HEAD`、`rebase-merge/` 等哨兵文件），
//! 需要用户解决冲突后再 `--continue`，或者 `--abort` 退回。
//!
//! ## 返回语义（决策 #21）
//!
//! **冲突不是错误。** 这类命令遇到冲突时返回
//! `Ok(CommandOutcome { success: false })`，把 git 的完整 stderr 带上，
//! 由调用方通过 [`crate::git::status::detect_in_progress_op`]（或直接读
//! `RepoStatus.in_progress_op`）判断进入了哪个中间态。
//!
//! 理由：冲突是**正常的、预期内的**交互流程，不是故障。若返回 `Err`，上层
//! 要么把它当异常弹错误框，要么在每个调用点把 `Err` 翻回 `Ok` —— 两种都比
//! 一开始就用 `success: false` 表达更绕。**超时仍是 `Err`**：那才是真故障，
//! 且写队列必须靠 `Err` 退出独占区释放锁。
//!
//! ## 锁定约定
//!
//! **本模块的方法都不自带排他锁**，与 `actions.rs` / `stash.rs` 一致：排他区
//! 由调用方（`state.rs` 的 `spawn_logged_write`）统一用 `run_exclusive` 包裹。
//! `run_exclusive` 明确不可重入，内核方法若自己加锁、调用方又包一层，会对同一
//! 把 `Mutex` 二次加锁而死锁。`repo.rs` 的 `stage_lines_fresh` 是刻意的例外
//! （它是「先读快照再写」的复合原子操作），本模块没有那种需求。
//!
//! ## 编辑器挂死防护
//!
//! 全部命令都经 `git_command()`，也就都带上了 `GIT_EDITOR=true` 与
//! `GIT_SEQUENCE_EDITOR=true`（见 `repo.rs::inject_noninteractive_env`）。
//! 没有这个，`rebase --continue` 会在 GUI 进程里永久等待一个不存在的终端。

use serde::{Deserialize, Serialize};

use crate::error::{GitError, Result};
use crate::git::actions::CommandOutcome;
use crate::git::repo::GitRepo;
use crate::git::status::InProgressOp;

/// `git reset` 的三种模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResetMode {
    /// 只移动 HEAD，保留 Index 与工作区。改动全部回到「已暂存」状态。
    Soft,
    /// 移动 HEAD 并重置 Index，保留工作区。改动回到「未暂存」状态。
    Mixed,
    /// 移动 HEAD、重置 Index **并丢弃工作区改动**。不可恢复，UI 必须二次确认。
    Hard,
}

impl ResetMode {
    /// 对应的 `git reset` 参数。
    pub fn as_arg(self) -> &'static str {
        match self {
            Self::Soft => "--soft",
            Self::Mixed => "--mixed",
            Self::Hard => "--hard",
        }
    }

    /// 是否具有破坏性（会丢弃工作区内容）。
    pub fn is_destructive(self) -> bool {
        matches!(self, Self::Hard)
    }
}

impl GitRepo {
    // ------------------------------------------------------------ Merge

    /// 合并 `target` 到当前分支。
    ///
    /// `--no-edit` 保证合并提交不会拉起编辑器；没有它，非快进合并会在 GUI
    /// 里挂死（`GIT_EDITOR=true` 虽然兜底，但会产生空消息提交）。
    ///
    /// 冲突时返回 `Ok(success: false)`，仓库停在 `MERGE_HEAD` 状态。
    pub fn merge_branch(&self, target: &str) -> Result<CommandOutcome> {
        crate::git::repo::validate_non_flag(target, "merge 目标分支")?;
        self.run_logged(&["merge", "--no-edit", target])
    }

    // ------------------------------------------------------------ Rebase

    /// 把当前分支变基到 `onto` 上。
    ///
    /// 冲突时返回 `Ok(success: false)`，仓库停在 `rebase-merge/` 或
    /// `rebase-apply/` 状态。
    pub fn rebase(&self, onto: &str) -> Result<CommandOutcome> {
        crate::git::repo::validate_non_flag(onto, "rebase 目标分支")?;
        self.run_logged(&["rebase", onto])
    }

    /// 当前分支名；detached HEAD 时报错而不是猜一个基准。
    ///
    /// Checkout and Rebase / Merge 都以「操作前的当前分支」为基准，
    /// detached 时没有分支可作基准（拿 HEAD oid 硬凑会让目标分支
    /// 变基到一个无名提交上，结果不可预期），必须明确拒绝。
    fn current_branch_name(&self) -> Result<String> {
        let out = self.run_logged(&["symbolic-ref", "--short", "HEAD"])?;
        let name = out.stdout.trim().to_string();
        if !out.success || name.is_empty() {
            return Err(GitError::CommandFailed {
                code: out.exit_code,
                stderr: "当前不在任何分支上（detached HEAD），无法执行切换并变基/合并".to_string(),
            });
        }
        Ok(name)
    }

    /// 切换到 `target` 并把 `target` 变基到操作前的当前分支上
    /// （Android Studio 的 Checkout and Rebase）。
    ///
    /// `git rebase <current> <target>` 一条命令即完成「检出 target +
    /// 变基到 current」，且冲突时停在 target 上的 rebase 中间态，
    /// 与分两步执行等价但少一个中间失败面。冲突返回
    /// `Ok(success: false)`，语义同 [`Self::rebase`]。
    pub fn checkout_and_rebase(&self, target: &str) -> Result<CommandOutcome> {
        crate::git::repo::validate_non_flag(target, "目标分支")?;
        let current = self.current_branch_name()?;
        if current == target {
            return Err(GitError::CommandFailed {
                code: None,
                stderr: format!("已经在分支 {target} 上，无需切换并变基"),
            });
        }
        self.run_logged(&["rebase", &current, target])
    }

    /// 切换到 `target` 并把操作前的当前分支合并进 `target`
    /// （Checkout and Merge）。
    ///
    /// 切换失败（工作区改动冲突等）时直接返回切换的结果、不再合并：
    /// 在错误的分支上合并比不合并糟得多。合并冲突返回
    /// `Ok(success: false)`，仓库停在 target 上的 merge 中间态。
    pub fn checkout_and_merge(&self, target: &str) -> Result<CommandOutcome> {
        crate::git::repo::validate_non_flag(target, "目标分支")?;
        let current = self.current_branch_name()?;
        if current == target {
            return Err(GitError::CommandFailed {
                code: None,
                stderr: format!("已经在分支 {target} 上，无需切换并合并"),
            });
        }
        let switched = self.switch_branch(target, false)?;
        if !switched.success {
            return Ok(switched);
        }
        self.merge_branch(&current)
    }

    // ------------------------------------------------------ Cherry-pick

    /// 把某个提交摘到当前分支。
    ///
    /// `--no-edit` 复用原提交信息，不拉起编辑器。
    pub fn cherry_pick(&self, oid: &str) -> Result<CommandOutcome> {
        crate::git::repo::validate_non_flag(oid, "cherry-pick 提交")?;
        self.run_logged(&["cherry-pick", "--no-edit", oid])
    }

    // ------------------------------------------------------------ Revert

    /// 反向应用某个提交。
    ///
    /// **关于 `-m`（实测纠正过的细节）**：`is_merge = true` 时带 `-m 1`。
    ///
    /// 常见说法是「对合并提交 revert 必须给 `-m`」，但这不准确：当合并的两个
    /// 父提交里只有一边带来了实际改动时，git 能自行推断基准父提交，不带 `-m`
    /// 也会成功。真正的硬性要求出现在**两个父提交各有独立差异**时 —— 那时
    /// 不带 `-m` 会报 `commit is a merge but no -m option was given`。
    ///
    /// 因此本方法的职责是「按调用方告知的事实传参」，而不是替调用方猜测：
    /// 调用方从 `RawCommit.parents.len() >= 2` 就能判定 `is_merge`。
    /// 统一传 `-m 1` 也保证了**行为可预期** —— 不依赖 git 的内部推断规则，
    /// 用户拿到的永远是「撤销这个合并带进来的改动」（第一父提交视角）。
    pub fn revert_commit(&self, oid: &str, is_merge: bool) -> Result<CommandOutcome> {
        crate::git::repo::validate_non_flag(oid, "revert 提交")?;
        if is_merge {
            self.run_logged(&["revert", "--no-edit", "-m", "1", oid])
        } else {
            self.run_logged(&["revert", "--no-edit", oid])
        }
    }

    // ------------------------------------------------------------- Reset

    /// 把当前分支重置到 `oid`。
    ///
    /// `ResetMode::Hard` 会**丢弃工作区改动**。内核不替 UI 做确认，但提供了
    /// [`ResetMode::is_destructive`] 让 UI 能据此弹二次确认 —— 把「是否危险」
    /// 这件事留在类型上，比让每个调用点自己判断字符串更可靠。
    pub fn reset_to_commit(&self, oid: &str, mode: ResetMode) -> Result<CommandOutcome> {
        crate::git::repo::validate_non_flag(oid, "reset 提交")?;
        self.run_logged(&["reset", mode.as_arg(), oid])
    }

    // ---------------------------------------------- Continue / Abort

    /// 继续一个停在冲突态的多步操作。
    ///
    /// 各操作对应的命令不同，这里统一成一个入口（决策 #24）：
    ///
    /// | 操作 | 命令 |
    /// | :--- | :--- |
    /// | `Rebase` | `git rebase --continue` |
    /// | `CherryPick` | `git cherry-pick --continue` |
    /// | `Revert` | `git revert --continue` |
    /// | `Merge` | `git commit --no-edit`（merge 没有 `--continue`） |
    ///
    /// `Merge` 的映射需要单独说明：git 没有 `merge --continue`，解决冲突后
    /// 就是做一次普通提交。用 `--no-edit` 复用 git 预先写好的合并信息，
    /// 否则会拉起编辑器。
    pub fn continue_operation(&self, op: InProgressOp) -> Result<CommandOutcome> {
        match op {
            InProgressOp::Rebase => self.run_logged(&["rebase", "--continue"]),
            InProgressOp::CherryPick => self.run_logged(&["cherry-pick", "--continue"]),
            InProgressOp::Revert => self.run_logged(&["revert", "--continue"]),
            InProgressOp::Merge => self.run_logged(&["commit", "--no-edit"]),
        }
    }

    /// 中断一个停在冲突态的多步操作，仓库退回操作前状态。
    pub fn abort_operation(&self, op: InProgressOp) -> Result<CommandOutcome> {
        match op {
            InProgressOp::Rebase => self.run_logged(&["rebase", "--abort"]),
            InProgressOp::CherryPick => self.run_logged(&["cherry-pick", "--abort"]),
            InProgressOp::Revert => self.run_logged(&["revert", "--abort"]),
            InProgressOp::Merge => self.run_logged(&["merge", "--abort"]),
        }
    }

    // ------------------------------------------------------ init / ignore

    /// 在 `dir` 里初始化一个新仓库并返回门面。
    ///
    /// 用 `git init -b main`：git 2.28+ 支持 `-b` 直接指定初始分支名，
    /// 避免依赖用户的 `init.defaultBranch` 配置（那是全局状态，用户机器上
    /// 可能是 `master`，会让「新建仓库」的结果不可预测）。
    ///
    /// 这不是 `&self` 方法：调用时还没有仓库可打开。
    pub fn init_repo(dir: impl AsRef<std::path::Path>) -> Result<Self> {
        let dir = dir.as_ref();
        if !dir.exists() {
            std::fs::create_dir_all(dir)?;
        }
        let git_program =
            crate::git::repo::resolve_git_program(None).unwrap_or_else(|| "git".to_string());
        let mut cmd = std::process::Command::new(&git_program);
        cmd.arg("-C").arg(dir).args(["init", "-b", "main"]);
        crate::git::repo::inject_noninteractive_env(&mut cmd);
        let out = cmd.output()?;
        if !out.status.success() {
            return Err(GitError::CommandFailed {
                code: out.status.code(),
                stderr: String::from_utf8_lossy(&out.stderr).trim_end().to_string(),
            });
        }
        Self::open_with_git(dir, git_program)
    }

    /// 往 `.gitignore` 追加一条规则（已存在则不重复追加）。
    ///
    /// 三处细节：
    ///
    /// 1. **去重**：逐行比对已去掉行尾空白的现有规则，命中则直接返回成功，
    ///    不写文件 —— 重复追加会让 `.gitignore` 无限膨胀。
    /// 2. **保留原文件 EOL**：先探测文件用的是 `\r\n` 还是 `\n`，追加时沿用。
    ///    混用换行在 git 看来是「整个文件都改了」，会产生巨大的假 diff。
    /// 3. **末尾无换行时先补一个**：否则新规则会拼接到上一行末尾，把两条
    ///    规则粘成一条非法模式。
    pub fn add_to_gitignore(&self, pattern: &str) -> Result<bool> {
        let trimmed = pattern.trim();
        if trimmed.is_empty() {
            return Err(GitError::CommandFailed {
                code: None,
                stderr: "gitignore 规则不能为空".to_string(),
            });
        }
        let path = self.root().join(".gitignore");
        let existing = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.into()),
        };

        // 去重：逐行比较，忽略行尾空白。
        if existing.lines().any(|line| line.trim_end() == trimmed) {
            return Ok(false);
        }

        // 探测 EOL：文件里出现过 `\r\n` 就沿用 CRLF。
        let eol = if existing.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };

        let mut next = existing;
        if !next.is_empty() && !next.ends_with('\n') {
            next.push_str(eol);
        }
        next.push_str(trimmed);
        next.push_str(eol);

        std::fs::write(&path, next)?;
        Ok(true)
    }
}
