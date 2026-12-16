//! 远端同步：Fetch / Pull / Push 与推送预览。
//!
//! 这些命令单独成文件的理由：它们全都走 [`TimeoutClass::Network`]，超时档位与
//! 本地命令不同，失败模式也不同（鉴权挂死、远端不可达、`non-fast-forward` 拒绝）。
//! 放在 `actions.rs` 里会和 commit/branch 那些纯本地操作混在一起，读者很难一眼
//! 看出「哪些命令可能因为网络卡住而占用写队列」。
//!
//! **强推约束（产品硬约束）**：本模块只提供 `--force-with-lease`，不提供裸
//! `--force`。[`PushOptions`] 里根本没有对应字段，因此调用方无法通过本 API
//! 构造出裸强推 —— 这是刻意的：裸 `--force` 会无条件覆盖远端，在协作仓库里
//! 等于静默删除他人的提交。`--force-with-lease` 至少会在远端被别人推进过时拒绝。

use serde::{Deserialize, Serialize};

use crate::error::{GitError, Result};
use crate::git::history::RawCommit;
use crate::git::repo::{GitRepo, TimeoutClass};

/// Pull 分叉时的整合策略（用户设置，默认 Merge）。
///
/// 为什么必须显式传参、不能用裸 `git pull`：本地与上游分叉且用户
/// 没有配 `pull.rebase` 时，裸 `git pull` 直接以 128 退出
/// （`divergent branches` 需指定策略），功能不可用（审计 #19）。
/// 显式 `--no-rebase` / `--rebase` 后行为只取决于本设置，与用户
/// 全局 git 配置无关——GUI 里的 Pull 不该被一份没配过的
/// `~/.gitconfig` 决定成败。
///
/// `Serialize` / `Deserialize`：设置文件（`settings.json`）里按
/// 小写字面量存（`"merge"` / `"rebase"`），与
/// [`PullStrategy::as_str`] / [`PullStrategy::from_str`] 一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PullStrategy {
    /// 合并上游（`git pull --no-rebase`），分叉时产生合并提交。
    #[default]
    Merge,
    /// 把本地提交变基到上游之上（`git pull --rebase`），保持线性历史。
    Rebase,
}

impl PullStrategy {
    /// 配置文件里的字面量（`merge` / `rebase`）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Rebase => "rebase",
        }
    }

    /// 解析配置字面量；无法识别时回落到默认 `Merge`，绝不 panic。
    // 回落语义与 `FromStr` 的 `Result` 契约不同，故不实现该 trait。
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "rebase" => Self::Rebase,
            _ => Self::Merge,
        }
    }

    /// 对应的 `git pull` 参数。两种策略都显式写出，不留裸 `pull`。
    pub const fn args(self) -> &'static [&'static str] {
        match self {
            Self::Merge => &["pull", "--no-rebase"],
            Self::Rebase => &["pull", "--rebase"],
        }
    }
}

/// 推送预览：告诉用户在按下去之前会发生什么。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushPreview {
    /// 将要推往的远端名，例如 `origin`。
    pub remote: String,
    /// 本地分支名；detached HEAD 时为 `(detached)`。
    pub branch: String,
    /// 上游跟踪分支，例如 `origin/main`；未设置时为 `None`。
    pub upstream: Option<String>,
    /// 本地领先上游的提交数。
    pub ahead: usize,
    /// 本地落后上游的提交数。
    pub behind: usize,
    /// 待推送的提交列表（最新在前）。
    pub commits: Vec<RawCommit>,
}

impl PushPreview {
    /// 是否没有需要推送的提交。
    pub fn is_up_to_date(&self) -> bool {
        self.ahead == 0
    }
}

/// 推送参数。
///
/// **没有 `force` 字段**：见模块文档，强推只允许 `--force-with-lease`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushOptions {
    /// 远端名，从 [`GitRepo::list_remotes`] 取得。
    pub remote: String,
    /// 本地分支名。
    pub branch: String,
    /// 是否同时设置上游跟踪（`-u`）。
    pub set_upstream: bool,
    /// 是否使用 `--force-with-lease`。
    pub force_with_lease: bool,
}

impl PushOptions {
    /// 以常见默认值构造：`origin` + 当前分支 + 设置上游 + 不强推。
    pub fn new(remote: impl Into<String>, branch: impl Into<String>) -> Self {
        Self {
            remote: remote.into(),
            branch: branch.into(),
            set_upstream: true,
            force_with_lease: false,
        }
    }
}

/// 一个远端及其 URL。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteInfo {
    pub name: String,
    /// fetch URL；无配置时为空串。
    pub url: String,
}

impl GitRepo {
    // ---------------------------------------------------------------- 只读

    /// 列出远端。
    ///
    /// 用 `git remote -v` 而不是 `git config --get-regexp remote.*.url`：
    /// 前者已按 git 自己的解析规则汇总（含 `insteadOf` 重写），且不会把
    /// `remote.<name>.pushurl` 之类配置行误当成独立远端。
    pub fn list_remotes(&self) -> Result<Vec<RemoteInfo>> {
        let out = self.run_logged(&["remote", "-v"])?;
        if !out.success {
            return Err(GitError::CommandFailed {
                code: out.exit_code,
                stderr: out.stderr,
            });
        }

        // 每个远端有两行（fetch / push），只要 fetch 行即可。
        let mut remotes: Vec<RemoteInfo> = Vec::new();
        for line in out.stdout.lines() {
            let mut parts = line.split_whitespace();
            let (Some(name), Some(url), Some(kind)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if kind != "(fetch)" {
                continue;
            }
            // 同一远端可能出现多行 fetch URL（多 URL 配置），保留第一条。
            if remotes.iter().any(|r| r.name == name) {
                continue;
            }
            remotes.push(RemoteInfo {
                name: name.to_string(),
                url: url.to_string(),
            });
        }
        Ok(remotes)
    }

    /// 解析「默认远端」：优先 `origin`，否则取第一个配置的远端。
    ///
    /// 为什么要有这个回退：既有实现写死 `origin`，在 remote 另有其名的仓库
    /// （常见于从上游 fork 后改名、或单一远端直接叫 `upstream`）里必然失败。
    pub fn default_remote(&self) -> Result<Option<String>> {
        let remotes = self.list_remotes()?;
        if let Some(origin) = remotes.iter().find(|r| r.name == "origin") {
            return Ok(Some(origin.name.clone()));
        }
        Ok(remotes.first().map(|r| r.name.clone()))
    }

    /// 生成推送预览。
    ///
    /// **纯本地计算，绝不联网。**本方法不调用 `fetch`：
    ///
    /// - `fetch` 走 [`TimeoutClass::Network`]（默认 120s），离线、弱网或 SSH
    ///   需要交互时会把弹窗永久挂住；而预览恰恰是用户在动手前需要立刻看到的东西。
    /// - `--force-with-lease` 的判定依赖用户看到的是否可靠。阻塞式自动 fetch
    ///   会让「弹窗打开」这个动作的语义变得不可预期。
    ///
    /// 想拿到联网后的真实数字，由 UI 提供「刷新」按钮显式触发：
    /// `fetch_remote(remote)` → 再次调用本方法。
    ///
    /// **ahead/behind 来源按目标 ref 分流**（见决策 #29）：
    ///
    /// - 目标 remote 等于当前分支的默认 upstream 时，直接复用
    ///   `git status --porcelain=v2 --branch` 给出的 `BranchInfo.ahead/behind`
    ///   —— 状态栏显示的就是这两个数字，复用可以杜绝「状态栏说领先 2、弹窗说
    ///   领先 3」的自相矛盾。
    /// - 否则（用户切到了**别的 remote**，或当前是**尚无 upstream 的新分支**）
    ///   `BranchInfo` 根本拿不到目标计数，必须对目标 ref 跑
    ///   `rev-list --left-right --count`。
    ///
    /// `remote` 传 `None` 时用 [`Self::default_remote`] 的结果。
    pub fn push_preview(&self, remote: Option<&str>) -> Result<PushPreview> {
        let status = self.status()?;
        let branch = status.branch.head.clone();
        let remote = match remote {
            Some(r) => r.to_string(),
            None => self.default_remote()?.unwrap_or_default(),
        };

        // 目标 ref：`<remote>/<branch>`。用它来判断能否复用 BranchInfo。
        let target_ref = if remote.is_empty() {
            None
        } else {
            Some(format!("{remote}/{branch}"))
        };

        // 判断「目标是否就是默认 upstream」：BranchInfo.upstream 形如 `origin/main`。
        let matches_default_upstream = match (&status.branch.upstream, &target_ref) {
            (Some(up), Some(t)) => up == t,
            _ => false,
        };

        let (ahead, behind) = if matches_default_upstream {
            (status.branch.ahead, status.branch.behind)
        } else {
            match &target_ref {
                Some(t) => self.count_ahead_behind(&remote, t)?,
                // 没有远端：无法比较，按 0/0 处理，由 UI 提示去配置远端。
                None => (0, 0),
            }
        };

        // 待推提交：目标 ref 存在时取 `<target>..HEAD`，否则（首次推送）取
        // 尚不在该远端上的新提交。
        let commits = if ahead == 0 {
            // 没有待推提交，不必跑 log。
            Vec::new()
        } else {
            match &target_ref {
                Some(t) if self.ref_exists(t) => {
                    self.commits_in_range(&format!("{t}..HEAD"), None)?
                }
                _ => {
                    self.commits_in_range("HEAD", (!remote.is_empty()).then_some(remote.as_str()))?
                }
            }
        };

        Ok(PushPreview {
            remote,
            branch,
            upstream: status.branch.upstream.clone(),
            ahead,
            behind,
            commits,
        })
    }

    /// 对任意目标 ref 统计 ahead/behind。
    ///
    /// `git rev-list --left-right --count <target>...HEAD` 输出两列：
    /// 左列 = 只在 target 上的提交数（即 behind），右列 = 只在 HEAD 上的
    /// （即 ahead）。**顺序容易记反**，因此这里用命名元组返回。
    ///
    /// target 不存在（例如新分支首次推送）时，统计 `HEAD` 上尚不在
    /// `remote` 任何已知分支上的提交数，避免返回 `ahead = 0` 导致弹窗
    /// 误判「没有待推送提交」而禁用推送按钮。
    fn count_ahead_behind(&self, remote: &str, target: &str) -> Result<(usize, usize)> {
        if !self.ref_exists(target) {
            let exclude = format!("--remotes={remote}");
            let out = self.run_logged(&["rev-list", "--count", "HEAD", "--not", &exclude])?;
            if !out.success {
                // 失败不能伪装成已同步 (0,0)：错误必须上抛显示。
                return Err(crate::error::GitError::CommandFailed {
                    code: out.exit_code,
                    stderr: out.stderr,
                });
            }
            let ahead: usize =
                out.stdout
                    .trim()
                    .parse()
                    .map_err(|_| crate::error::GitError::CommandFailed {
                        code: out.exit_code,
                        stderr: format!("无法解析 rev-list 输出: {}", out.stdout.trim()),
                    })?;
            return Ok((ahead, 0));
        }
        let out = self.run_logged(&[
            "rev-list",
            "--left-right",
            "--count",
            &format!("{target}...HEAD"),
        ])?;
        if !out.success {
            return Err(crate::error::GitError::CommandFailed {
                code: out.exit_code,
                stderr: out.stderr,
            });
        }
        let mut it = out.stdout.split_whitespace();
        let parse_count = |v: Option<&str>| -> Result<usize> {
            v.and_then(|s| s.parse().ok())
                .ok_or_else(|| crate::error::GitError::CommandFailed {
                    code: out.exit_code,
                    stderr: format!("无法解析 rev-list 输出: {}", out.stdout.trim()),
                })
        };
        let behind: usize = parse_count(it.next())?;
        let ahead: usize = parse_count(it.next())?;
        Ok((ahead, behind))
    }

    /// 某个 ref 是否存在于本地。
    fn ref_exists(&self, name: &str) -> bool {
        self.run_logged(&[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{name}^{{commit}}"),
        ])
        .map(|o| o.success)
        .unwrap_or(false)
    }

    /// 取 `range` 内的提交，最新在前。
    ///
    /// 复用 `history.rs` 的解析器，保证与 Git 图谱里的行格式完全一致
    /// （同一个 `FIELD_SEP` / `RECORD_SEP` 协定，不会出现两套解析漂移）。
    ///
    /// 格式串里的 `\x1f`（字段分隔）与 `\x1e`（记录分隔）必须与
    /// `history.rs` 的常量一致 —— 用控制字符而不是 `|` / `\t`，是因为提交标题
    /// 与作者名里完全可能出现后者。末尾的 `%x1e` 是关键：`--pretty=format:`
    /// 不会自动追加记录分隔符，缺了它整段输出会被当成一条记录解析。
    fn commits_in_range(
        &self,
        range: &str,
        exclude_remote: Option<&str>,
    ) -> Result<Vec<RawCommit>> {
        let exclude_flag = exclude_remote.map(|r| format!("--remotes={r}"));
        let mut args: Vec<&str> = vec![
            "log",
            "-n",
            "200",
            "--pretty=format:%H\x1f%P\x1f%D\x1f%s\x1f%an\x1f%at%x1e",
            range,
        ];
        if let Some(ref flag) = exclude_flag {
            args.push("--not");
            args.push(flag);
        }
        let out = self.run_logged(&args)?;
        if !out.success {
            // 仅空仓库无 HEAD 时容忍（没有提交可列）；其他失败
            // 上抛，避免预览出现「计数 >0、列表为空」的矛盾。
            let stderr = &out.stderr;
            if stderr.contains("ambiguous argument 'HEAD'")
                || stderr.contains("unknown revision")
                || stderr.contains("bad revision")
                || stderr.contains("does not have any commits")
            {
                return Ok(Vec::new());
            }
            return Err(crate::error::GitError::CommandFailed {
                code: out.exit_code,
                stderr: out.stderr,
            });
        }
        Ok(crate::git::history::parse_log_output(&out.stdout))
    }

    // ---------------------------------------------------------------- 写操作

    /// 抓取远端引用，不改工作区。
    pub fn fetch(&self) -> Result<crate::git::actions::CommandOutcome> {
        self.run_logged_with_timeout(&["fetch", "--all", "--prune"], TimeoutClass::Network)
    }

    /// 抓取指定远端。
    pub fn fetch_remote(&self, remote: &str) -> Result<crate::git::actions::CommandOutcome> {
        crate::git::repo::validate_non_flag(remote, "远端名")?;
        self.run_logged_with_timeout(&["fetch", "--prune", remote], TimeoutClass::Network)
    }

    /// 拉取当前分支的上游变更，按 `strategy` 整合分叉。
    ///
    /// 策略必须显式：裸 `git pull` 在分叉且未配 `pull.rebase` 时
    /// 直接失败（见 [`PullStrategy`]）。合并提交信息走 git 默认值，
    /// 编辑器已被非交互环境置为 `true`，不会在 GUI 里挂死。
    pub fn pull(&self, strategy: PullStrategy) -> Result<crate::git::actions::CommandOutcome> {
        self.run_logged_with_timeout(strategy.args(), TimeoutClass::Network)
    }

    /// 推送当前分支（兼容入口）。
    ///
    /// 与旧实现的差别：**不再写死 `origin`**，改为解析默认远端；仓库没有任何
    /// 远端时明确报错，而不是让 git 抛一句难懂的
    /// `fatal: 'origin' does not appear to be a git repository`。
    pub fn push(&self, set_upstream: bool) -> Result<crate::git::actions::CommandOutcome> {
        let Some(remote) = self.default_remote()? else {
            return Err(GitError::CommandFailed {
                code: None,
                stderr: "仓库没有配置任何远端，无法推送。请先 `git remote add <name> <url>`"
                    .to_string(),
            });
        };
        let branch = self.current_branch_or_head()?;
        let mut args: Vec<&str> = vec!["push"];
        if set_upstream {
            args.push("-u");
        }
        args.push(&remote);
        args.push(&branch);
        self.run_logged_with_timeout(&args, TimeoutClass::Network)
    }

    /// 按显式选项推送。
    ///
    /// **本方法不自带排他锁**，与 `pull` / `commit` / `switch_branch` 一致：
    /// 由调用方（`state.rs` 的 `spawn_logged_write`）统一在 `run_exclusive`
    /// 里包裹。`run_exclusive` 明确不可重入，内核方法若自己加锁、调用方又包
    /// 一层，会对同一把 Mutex 二次加锁而死锁。
    ///
    /// 超时（`GitError::Timeout`）会正常退出排他区释放锁 —— 这正是鉴权挂死
    /// 不能拖垮整条写队列的关键。
    pub fn push_with_options(
        &self,
        opts: &PushOptions,
    ) -> Result<crate::git::actions::CommandOutcome> {
        crate::git::repo::validate_non_flag(&opts.remote, "push 远端")?;
        crate::git::repo::validate_non_flag(&opts.branch, "push 分支")?;

        let mut args: Vec<&str> = vec!["push"];
        if opts.set_upstream {
            args.push("-u");
        }
        if opts.force_with_lease {
            args.push("--force-with-lease");
        }
        args.push(&opts.remote);
        // 用 `refs/heads/<branch>` 全名而非裸分支名：裸名在远端存在同名
        // 标签时会触发 git 的歧义警告甚至推错引用。
        let branch_ref = format!("refs/heads/{}", opts.branch);
        args.push(&branch_ref);
        self.run_logged_with_timeout(&args, TimeoutClass::Network)
    }

    /// 推送单个标签。
    ///
    /// 用 `refs/tags/<name>` 全名而不是裸标签名：`git push <remote> <name>` 在
    /// 本地同时存在同名分支与标签时会按 git 的解析顺序（分支优先）推**分支**，
    /// 这是静默推错引用的经典陷阱。全名没有歧义。
    ///
    /// `remote` 传 `None` 时用默认远端。
    pub fn push_tag(
        &self,
        name: &str,
        remote: Option<&str>,
    ) -> Result<crate::git::actions::CommandOutcome> {
        crate::git::repo::validate_non_flag(name, "标签名")?;
        let remote = match remote {
            Some(r) => r.to_string(),
            None => self.default_remote()?.unwrap_or_default(),
        };
        if remote.is_empty() {
            return Err(GitError::CommandFailed {
                code: None,
                stderr: "仓库没有配置任何远端，无法推送标签".to_string(),
            });
        }
        crate::git::repo::validate_non_flag(&remote, "远端名")?;
        let tag_ref = format!("refs/tags/{name}");
        self.run_logged_with_timeout(&["push", &remote, &tag_ref], TimeoutClass::Network)
    }

    // ---------------------------------------------------------------- 内部

    /// 当前分支名；detached HEAD 时回退到 `HEAD`。
    fn current_branch_or_head(&self) -> Result<String> {
        let out = self.run_logged(&["rev-parse", "--abbrev-ref", "HEAD"])?;
        if !out.success {
            return Err(GitError::CommandFailed {
                code: out.exit_code,
                stderr: out.stderr,
            });
        }
        let name = out.stdout.trim();
        // detached HEAD 时 `--abbrev-ref` 返回字面量 `HEAD`，此时直接推 HEAD
        // 是合法的（推的是当前提交），语义上也确实是用户想做的。
        Ok(if name.is_empty() { "HEAD" } else { name }.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempRepo;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static BARE_COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct BareRemote {
        dir: PathBuf,
    }

    impl BareRemote {
        fn new(tag: &str) -> Self {
            let n = BARE_COUNTER.fetch_add(1, Ordering::SeqCst);
            let dir =
                std::env::temp_dir().join(format!("flint_bare_{tag}_{}_{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(["init", "--bare", "-b", "main"])
                .output()
                .expect("git init --bare");
            assert!(out.status.success());
            Self { dir }
        }

        fn url(&self) -> String {
            self.dir.to_string_lossy().into_owned()
        }
    }

    impl Drop for BareRemote {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn list_remotes_and_default_remote_prefer_origin() {
        let r = TempRepo::new("push_remotes");
        r.commit_file("a.txt", "1\n", "init");
        let repo = r.open();
        assert!(repo.list_remotes().unwrap().is_empty());
        assert_eq!(repo.default_remote().unwrap(), None);

        r.git(&["remote", "add", "upstream", "https://example.com/up.git"]);
        assert_eq!(
            repo.default_remote().unwrap().as_deref(),
            Some("upstream"),
            "没有 origin 时回退第一个远端"
        );

        r.git(&["remote", "add", "origin", "https://example.com/me.git"]);
        assert_eq!(
            repo.default_remote().unwrap().as_deref(),
            Some("origin"),
            "存在 origin 时必须优先"
        );
        assert_eq!(repo.list_remotes().unwrap().len(), 2);
    }

    #[test]
    fn push_preview_and_push_with_options_roundtrip_with_bare_remote() {
        let remote = BareRemote::new("roundtrip");
        let r = TempRepo::new("push_roundtrip");
        r.commit_file("a.txt", "1\n", "first");
        r.git(&["remote", "add", "origin", &remote.url()]);

        let repo = r.open();
        // 尚未设置 upstream 且远端为空：预览应给出 ahead=1
        let initial_preview = repo.push_preview(None).unwrap();
        assert_eq!(initial_preview.ahead, 1, "首次推送前应显示 1 个待推提交");
        assert_eq!(initial_preview.commits.len(), 1);
        let init_out = repo
            .push_with_options(&PushOptions::new("origin", "main"))
            .unwrap();
        assert!(init_out.success, "首次推送应成功: {}", init_out.stderr);

        // 再提交两次，验证默认 upstream 预览
        r.commit_file("a.txt", "2\n", "second");
        r.commit_file("a.txt", "3\n", "third");

        let preview = repo.push_preview(None).unwrap();
        assert_eq!(preview.remote, "origin");
        assert_eq!(preview.branch, "main");
        assert_eq!(preview.upstream.as_deref(), Some("origin/main"));
        assert_eq!(preview.ahead, 2);
        assert_eq!(preview.behind, 0);
        assert_eq!(preview.commits.len(), 2);
        assert_eq!(preview.commits[0].summary, "third");

        // 推送后 ahead 归零
        let out = repo
            .push_with_options(&PushOptions {
                remote: "origin".into(),
                branch: "main".into(),
                set_upstream: false,
                force_with_lease: false,
            })
            .unwrap();
        assert!(out.success, "{}", out.stderr);

        let after = repo.push_preview(None).unwrap();
        assert_eq!(after.ahead, 0);
        assert!(after.commits.is_empty());
        assert!(after.is_up_to_date());
    }

    #[test]
    fn push_preview_counts_cross_remote_ahead_behind() {
        let origin = BareRemote::new("origin_cross");
        let mirror = BareRemote::new("mirror_cross");
        let r = TempRepo::new("push_cross");
        r.commit_file("a.txt", "1\n", "c1");
        r.git(&["remote", "add", "origin", &origin.url()]);
        r.git(&["remote", "add", "mirror", &mirror.url()]);
        r.git(&["push", "-u", "origin", "main"]);
        r.git(&["push", "mirror", "main"]);

        // 再加一个本地提交，仅推到 origin，不推 mirror
        r.commit_file("a.txt", "2\n", "c2");
        r.git(&["push", "origin", "main"]);

        let repo = r.open();
        let on_origin = repo.push_preview(Some("origin")).unwrap();
        assert_eq!(on_origin.ahead, 0);

        let on_mirror = repo.push_preview(Some("mirror")).unwrap();
        assert_eq!(on_mirror.remote, "mirror");
        assert_eq!(on_mirror.ahead, 1, "相对 mirror 应领先 1 个提交");
        assert_eq!(on_mirror.commits.len(), 1);
    }

    #[test]
    fn force_with_lease_allows_rewritten_history_when_remote_unchanged() {
        let remote = BareRemote::new("lease");
        let r = TempRepo::new("push_lease");
        r.commit_file("a.txt", "1\n", "c1");
        r.git(&["remote", "add", "origin", &remote.url()]);
        r.git(&["push", "-u", "origin", "main"]);

        r.commit_file("a.txt", "2\n", "c2");
        r.git(&["push", "origin", "main"]);

        // 本地 amend 改写历史
        r.write("a.txt", "2-amended\n");
        r.git(&["add", "-A"]);
        r.git(&["commit", "--amend", "-m", "c2 amended"]);

        let repo = r.open();
        // 普通推送应被远端拒绝（non-fast-forward）
        let plain = repo
            .push_with_options(&PushOptions {
                remote: "origin".into(),
                branch: "main".into(),
                set_upstream: false,
                force_with_lease: false,
            })
            .unwrap();
        assert!(!plain.success, "非 fast-forward 普通推送应失败");

        // `--force-with-lease` 在远端未被他人推进时允许推送
        let lease = repo
            .push_with_options(&PushOptions {
                remote: "origin".into(),
                branch: "main".into(),
                set_upstream: false,
                force_with_lease: true,
            })
            .unwrap();
        assert!(lease.success, "--force-with-lease 应成功: {}", lease.stderr);
    }

    #[test]
    fn push_tag_uses_full_ref_even_with_same_named_branch() {
        let remote = BareRemote::new("tag_ref");
        let r = TempRepo::new("push_tag_ref");
        r.commit_file("a.txt", "1\n", "c1");
        r.git(&["remote", "add", "origin", &remote.url()]);
        r.git(&["push", "-u", "origin", "main"]);

        // 故意创建一个与标签同名的分支 `v1.0`
        r.git(&["branch", "v1.0"]);
        let repo = r.open();
        repo.create_tag("v1.0", None, Some("release")).unwrap();

        let out = repo.push_tag("v1.0", Some("origin")).unwrap();
        assert!(
            out.success,
            "存在同名分支时推标签也应明确成功: {}",
            out.stderr
        );

        // 验证远端收到的是 refs/tags/v1.0，而不是分支
        let ls = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(&remote.dir)
            .args(["show-ref"])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&ls.stdout);
        assert!(
            text.contains("refs/tags/v1.0"),
            "远端必须收到 refs/tags/v1.0: {text}"
        );
        assert!(
            !text.contains("refs/heads/v1.0"),
            "不应把同名分支误推上去: {text}"
        );
    }

    #[test]
    fn push_preview_on_new_branch_counts_only_unpushed_branch_commits() {
        let remote = BareRemote::new("new_branch");
        let r = TempRepo::new("push_new_branch");
        r.commit_file("a.txt", "1\n", "base-1");
        r.commit_file("a.txt", "2\n", "base-2");
        r.git(&["remote", "add", "origin", &remote.url()]);
        r.git(&["push", "-u", "origin", "main"]);

        r.git(&["checkout", "-b", "feature/x"]);
        r.commit_file("b.txt", "1\n", "feat-1");

        let repo = r.open();
        let preview = repo.push_preview(None).unwrap();
        assert_eq!(preview.branch, "feature/x");
        assert_eq!(preview.upstream, None);
        assert_eq!(preview.ahead, 1, "只应计入 feature/x 上不在 origin 的提交");
        assert_eq!(preview.commits.len(), 1);
        assert_eq!(preview.commits[0].summary, "feat-1");
    }

    #[test]
    fn push_validates_empty_inputs_and_missing_remotes() {
        let r = TempRepo::new("push_validate");
        r.commit_file("a.txt", "1\n", "c1");
        let repo = r.open();

        assert!(repo.push(false).is_err(), "无远端时 push 应报错");
        assert!(
            repo.push_tag("v1", None).is_err(),
            "无远端时 push_tag 应报错"
        );
        assert!(repo
            .push_with_options(&PushOptions::new("", "main"))
            .is_err());
        assert!(repo
            .push_with_options(&PushOptions::new("origin", ""))
            .is_err());
    }

    #[test]
    fn rejects_flag_like_remote_branch_and_tag_args() {
        let r = TempRepo::new("push_flag_inject");
        r.commit_file("a.txt", "1\n", "c1");
        let repo = r.open();

        assert!(repo.fetch_remote("--upload-pack=id").is_err());
        assert!(repo
            .push_with_options(&PushOptions::new("--receive-pack=id", "main"))
            .is_err());
        assert!(repo
            .push_with_options(&PushOptions::new("origin", "--force"))
            .is_err());
        assert!(repo.push_tag("-d", Some("origin")).is_err());
        assert!(repo.push_tag("v1", Some("--receive-pack=id")).is_err());
    }

    #[test]
    fn pull_strategy_defaults_to_merge_and_args_are_explicit() {
        assert_eq!(PullStrategy::default(), PullStrategy::Merge);
        assert_eq!(PullStrategy::Merge.args(), &["pull", "--no-rebase"]);
        assert_eq!(PullStrategy::Rebase.args(), &["pull", "--rebase"]);
        assert_eq!(PullStrategy::from_str("rebase"), PullStrategy::Rebase);
        assert_eq!(PullStrategy::from_str("REBASE"), PullStrategy::Rebase);
        assert_eq!(PullStrategy::from_str("merge"), PullStrategy::Merge);
        assert_eq!(PullStrategy::from_str("garbage"), PullStrategy::Merge);
        assert_eq!(PullStrategy::Merge.as_str(), "merge");
        assert_eq!(PullStrategy::Rebase.as_str(), "rebase");
    }

    /// 造一个本地与上游分叉的仓库：共同基线推送后，另一克隆推进
    /// 远端、本地再提交一笔。刻意不配 `pull.rebase`——裸
    /// `git pull` 在此状态直接报 `divergent branches`（审计 #19）。
    fn divergent_repo(tag: &str) -> (BareRemote, TempRepo) {
        let remote = BareRemote::new(tag);
        let r = TempRepo::new(tag);
        r.commit_file("base.txt", "base\n", "base");
        r.git(&["remote", "add", "origin", &remote.url()]);
        r.git(&["push", "-u", "origin", "main"]);

        let other = TempRepo::new(&format!("{tag}_other"));
        other.git(&["remote", "add", "origin", &remote.url()]);
        other.git(&["fetch", "origin"]);
        other.git(&["checkout", "-B", "main", "origin/main"]);
        other.commit_file("remote.txt", "remote\n", "remote advance");
        other.git(&["push", "origin", "main"]);

        r.commit_file("local.txt", "local\n", "local advance");
        (remote, r)
    }

    #[test]
    fn pull_merge_reconciles_divergent_branches_without_pull_rebase_config() {
        let (_remote, r) = divergent_repo("pull_merge");
        let out = r.open().pull(PullStrategy::Merge).unwrap();
        assert!(out.success, "Merge 策略 Pull 应成功: {}", out.stderr);
        let parents = r
            .try_git(&["rev-list", "--parents", "-n", "1", "HEAD"])
            .unwrap();
        assert_eq!(
            parents.split_whitespace().count(),
            3,
            "HEAD 应为合并提交（自身 + 双亲）: {parents}"
        );
        assert_eq!(r.read("local.txt").as_deref(), Some("local\n"));
        assert_eq!(r.read("remote.txt").as_deref(), Some("remote\n"));
    }

    #[test]
    fn pull_rebase_reconciles_divergent_branches_keeping_history_linear() {
        let (_remote, r) = divergent_repo("pull_rebase");
        let out = r.open().pull(PullStrategy::Rebase).unwrap();
        assert!(out.success, "Rebase 策略 Pull 应成功: {}", out.stderr);
        let parents = r
            .try_git(&["rev-list", "--parents", "-n", "1", "HEAD"])
            .unwrap();
        assert_eq!(
            parents.split_whitespace().count(),
            2,
            "HEAD 应为单亲提交（线性历史）: {parents}"
        );
        assert_eq!(r.head_summary(), "local advance");
        assert_eq!(r.read("local.txt").as_deref(), Some("local\n"));
        assert_eq!(r.read("remote.txt").as_deref(), Some("remote\n"));
    }

    /// rev-list 失败（空仓库无 HEAD）必须上抛，不能伪装已同步 (0,0)。
    #[test]
    fn push_preview_surfaces_rev_list_failure() {
        let r = TempRepo::new("push_empty");
        let repo = r.open();
        assert!(repo.push_preview(Some("origin")).is_err());
    }
}
