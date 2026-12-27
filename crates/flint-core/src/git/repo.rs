use crate::error::{GitError, Result};
use crate::git::diff::{parse_unified_diff, FileDiff};
use crate::git::patch::{build_partial_patch, LineSelection, PatchDirection};
use crate::git::status::{
    detect_in_progress_op, in_progress_source, parse_porcelain_v2_z, FileStatusKind, RepoStatus,
};
use crate::write_queue::RepoWriteQueue;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// 只读 / 本地写命令的默认超时。
///
/// 这类命令不碰网络，60 秒已经远超正常耗时（即使是大仓库的 `git status`
/// 或 `git log`）。留这么长是因为首次运行时的索引重建可能确实很慢；
/// 再长就没有意义了 —— 那说明仓库或磁盘已经出了问题。
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(60);

/// 网络命令（`push` / `pull` / `fetch`）的默认超时。
///
/// 比只读命令宽松一倍，因为慢速网络下推送一个大 pack 可能耗时数分钟。
/// 取舍：超时太短会误杀正常的大推送，太长则「鉴权挂死」会白等。
/// 120 秒是可接受的分界点 —— 注入的 `GIT_TERMINAL_PROMPT=0` 已让绝大多数
/// 鉴权失败**立刻**报错返回，超时只是兜底「ssh 卡在半开连接」这类无响应场景。
pub const DEFAULT_NETWORK_TIMEOUT: Duration = Duration::from_secs(120);

/// 从远程跟踪分支列表里挑与本地分支同名的一个：优先
/// `origin/<head>`，否则第一个以 `/<head>` 结尾的（排除
/// `<remote>/HEAD` 符号引用，它不是分支）。纯函数便于单测。
fn pick_remote_ref(refs: &str, head: &str) -> Option<String> {
    let suffix = format!("/{head}");
    let mut fallback = None;
    for line in refs.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if line == format!("origin{suffix}") {
            return Some(line.to_string());
        }
        if fallback.is_none() && line.ends_with(&suffix) && !line.ends_with("/HEAD") {
            fallback = Some(line.to_string());
        }
    }
    fallback
}

/// 仓库相对路径校验：拒绝空、绝对路径与 `..`/根/前缀分量。
/// 所有接收路径的 pub 入口在拼 `root.join(path)` 前必须先过此关，
/// 否则 `../x` 可越界读写仓库外文件。
pub(crate) fn validate_rel_path(rel_path: &str) -> Result<()> {
    let rel = std::path::Path::new(rel_path);
    if rel_path.trim().is_empty()
        || rel.is_absolute()
        || rel.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
    {
        return Err(GitError::CommandFailed {
            code: None,
            stderr: format!("非法路径 `{rel_path}`：必须是仓库相对路径"),
        });
    }
    Ok(())
}

/// 是否「空仓库无 HEAD」类错误（可回退空树基准）。
pub(crate) fn is_no_head_error(err: &GitError) -> bool {
    match err {
        GitError::CommandFailed { stderr, .. } => {
            stderr.contains("ambiguous argument 'HEAD'")
                || stderr.contains("unknown revision")
                || stderr.contains("bad revision 'HEAD'")
        }
        _ => false,
    }
}

/// 把仓库相对路径包装成字面 pathspec。
///
/// `--` 只能挡选项注入，挡不住 glob：仓库同时有 `a*.txt` 与 `ab.txt` 时，
/// `git add -- 'a*.txt'` 会把两者都暂存，`git checkout -- 'a*.txt'`
/// 更会直接抹掉 `ab.txt` 的未提交改动。所有把文件路径传给 git 的
/// 调用点都必须经此函数（`--` 保留，应对前导 `-` 的文件名）。
pub fn literal_pathspec(rel_path: &str) -> String {
    format!(":(literal){rel_path}")
}

/// 轮询子进程退出状态的起始间隔与上限。
///
/// 固定间隔轮询会给每条快速命令都加上接近一个间隔的等待：`rev-parse`
/// 这类命令几毫秒就退出，固定 10ms 轮询等于每次白等数毫秒，启动路径
/// 与每次状态刷新都付这笔钱。自适应退避从 250µs 起步、逐轮翻倍、
/// 上限 5ms：快速命令几乎不等，长命令的轮询频率仍可忽略。
const POLL_INTERVAL_START: Duration = Duration::from_micros(250);
const POLL_INTERVAL_MAX: Duration = Duration::from_millis(5);

/// 第 `round` 轮轮询前的等待时长（纯函数，便于单测锁定退避曲线）。
fn poll_interval(round: u32) -> Duration {
    let scaled = POLL_INTERVAL_START.saturating_mul(1u32.checked_shl(round).unwrap_or(u32::MAX));
    scaled.min(POLL_INTERVAL_MAX)
}

/// 子进程退出后，等待管道读线程把剩余数据搬完的宽限期。
///
/// 正常情况下子进程一退出管道即 EOF，读线程在微秒级完成；
/// 给宽限期是为了防御「git 派生的孙进程仍持有 stdout 管道」这类极端情况 ——
/// 宁可丢掉最后几 KB 输出，也不能让调用方永久阻塞。
const READER_GRACE: Duration = Duration::from_millis(200);

/// 命令的超时类别。只影响「用哪档默认超时」，不改变命令语义。
///
/// 公开是为了让上层能用 [`GitRepo::run_logged_with_timeout`] 执行自定义命令时
/// 自行声明「这条要访问远端」，从而拿到更宽松的超时。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutClass {
    /// 纯本地操作。
    Read,
    /// 访问远端：延迟不可控，且鉴权可能挂死。
    Network,
}

/// 给命令注入「绝不允许交互式输入」的环境变量。
///
/// 为什么必须集中注入：GUI 进程没有控制终端，一旦 git 需要凭据（HTTPS 用户密码、
/// SSH passphrase、GCM 弹窗），它会尝试从 `/dev/tty` 读输入而**永久阻塞**。
/// 用户看到的只是「点了 Push 没反应」，实际是整条 `RepoWriteQueue` 被一个
/// 卡死的子进程锁住，后续所有暂存/提交全部排队。让 git 直接失败并返回
/// `Authentication failed`，比静默挂死好得多。
///
/// 各变量的作用：
/// - `GIT_TERMINAL_PROMPT=0`：禁止 git 在终端上索要凭据。
/// - `GIT_ASKPASS=echo` / `SSH_ASKPASS=echo`：即使 git 走 askpass 通道，
///   也只会拿到空串然后失败，而不是弹出系统对话框等待用户。
/// - `GCM_INTERACTIVE=never`：Git Credential Manager 的交互开关。
/// - `SSH_ASKPASS_REQUIRE=never`：新版 OpenSSH 用显式开关才认 askpass，
///   这里明确关闭，避免某些发行版默认启用。
pub(crate) fn inject_noninteractive_env(cmd: &mut Command) {
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "echo")
        .env("GCM_INTERACTIVE", "never")
        .env("SSH_ASKPASS", "echo")
        .env("SSH_ASKPASS_REQUIRE", "never")
        // 锁定消息语言为英文，避免非英文系统下 git 本地化提示导致
        // `read_index_blob` / `history_page` / `merge` 等错误匹配失效；
        // 不设 `LC_ALL` / `LC_CTYPE` 以保留 UTF-8 文件名处理。
        .env("LC_MESSAGES", "C")
        .env("LANGUAGE", "C")
        // 编辑器一律置为 `true`：它是会立即以 0 退出的空操作。
        //
        // 没有这两行时，以下命令会在 GUI 进程里**永久挂死**——它们都可能在
        // 中途拉起交互式编辑器，而 GUI 进程没有控制终端可供编辑器接管：
        //
        // - `git rebase --continue`（复用提交信息 / 编辑 squash 说明）
        // - `git cherry-pick <oid>`（未带 `--no-edit` 时的兜底路径）
        // - `git tag -a`（不带 `-m` 时进入消息编辑）
        // - `git merge --no-edit` 之外的任何合并收尾
        //
        // 挂死的代价不只是这一条命令超时：调用方通常正持有 `RepoWriteQueue`
        // 的独占锁，于是后续所有 stage/commit 都会排队等这把锁。
        //
        // 用 `true` 而不是 `/bin/true`：`true` 在 PATH 里必定存在，而 GUI 从
        // Finder 启动时 PATH 未必包含 `/bin`；即便都找不到，git 也会因编辑器
        // 启动失败而报错退出，仍然好过挂死。
        //
        // `GIT_SEQUENCE_EDITOR` 单独一份是因为 `rebase -i` 的 todo 列表走的是
        // 它而不是 `GIT_EDITOR`，两者互不回退。
        .env("GIT_EDITOR", "true")
        .env("GIT_SEQUENCE_EDITOR", "true");

    // `GIT_SSH_COMMAND` 会**覆盖**用户在 shell 里配置的自定义 ssh 命令，
    // 因此只在外部未设置时才追加 BatchMode：BatchMode=yes 让 ssh 在需要
    // passphrase / host key 确认时直接失败，而不是停下来等人。
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
}

/// 校验传入 `git` 的引用/远端/提交标识符参数：拒绝空串和以 `-` 开头的标志位，
/// 防止用户输入或上层拼接触发 git 选项注入（如 `--exec=...`、`--upload-pack=...`）。
pub(crate) fn validate_non_flag(arg: &str, label: &str) -> Result<()> {
    let trimmed = arg.trim();
    if trimmed.is_empty() {
        return Err(GitError::CommandFailed {
            code: None,
            stderr: format!("{label}不能为空"),
        });
    }
    if trimmed.starts_with('-') {
        return Err(GitError::CommandFailed {
            code: None,
            stderr: format!("非法的{label} `{arg}`：不能以 `-` 开头"),
        });
    }
    Ok(())
}

/// 暂存区（index vs HEAD）全量 Diff：原始 unified 文本与解析结果同源。
///
/// 原始文本供按文件截断后拼提示等文本消费方使用；`files` 供结构化
/// 消费方使用。两者来自同一次 `git diff --cached`，口径恒一致。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedDiff {
    pub raw: String,
    pub files: Vec<FileDiff>,
}

impl StagedDiff {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

/// 整文件回滚的作用侧，与 Changes 面板的 Staged / Unstaged 分组同口径。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RollbackScope {
    /// 已暂存侧回滚：Index 与工作区一并恢复到 HEAD
    /// （`git restore --staged --worktree`）。该文件若同时有未暂存
    /// 改动，也一并丢弃——恢复到 HEAD 是这一侧的完整语义。
    Staged,
    /// 未暂存侧回滚：只丢弃工作区改动
    /// （`git restore --worktree`），已暂存内容保留；未跟踪文件
    /// （含 intent-to-add 占位）则删除文件本身。
    Unstaged,
}

/// 一个整文件回滚目标。目录批量由调用方展开成逐文件目标，
/// 内核只认文件级目标，分类与复核才不会被目录语义稀释。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RollbackTarget {
    pub path: String,
    pub scope: RollbackScope,
}

impl RollbackTarget {
    pub fn staged(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            scope: RollbackScope::Staged,
        }
    }

    pub fn unstaged(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            scope: RollbackScope::Unstaged,
        }
    }
}

/// 一次批量回滚的实际结果，供上层刷新编辑器 Tab 与提示文案。
///
/// `restored_paths` 是工作区文件仍存在、内容已回退的路径（编辑器
/// 应重载）；`deleted_paths` 是文件已被移除的路径（未跟踪删除、
/// 已暂存新增回滚、重命名的新路径，编辑器应关 Tab）；
/// `skipped_paths` 是执行时已无对应侧改动的目标（确认对话框打开
/// 期间被外部处理干净），不算失败，也不假装回滚过。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RollbackOutcome {
    pub restored_paths: Vec<String>,
    pub deleted_paths: Vec<String>,
    pub skipped_paths: Vec<String>,
}

impl RollbackOutcome {
    /// 实际回滚的文件数（不含跳过）。
    pub fn rolled_back_count(&self) -> usize {
        self.restored_paths.len() + self.deleted_paths.len()
    }
}

/// 系统 git CLI 的门面。
///
/// 选择封装 CLI 而不是内嵌 libgit2，是为了天然继承用户本机的 SSH Agent、
/// GPG 签名、Credential Helper、Git LFS 与各类 hook；代价是每次调用有进程开销，
/// 因此上层必须把调用放到后台线程池，且只读查询要合并批量执行。
#[derive(Debug, Clone)]
pub struct GitRepo {
    root: PathBuf,
    git_program: String,
    /// 可选的仓库级写队列。挂上后，所有会碰 `.git/index` 或工作区的
    /// 写操作都会自动串行化，避免并发触发 `index.lock` 冲突。
    write_queue: Option<Arc<RepoWriteQueue>>,
    /// 本地/只读命令的超时。
    read_timeout: Duration,
    /// 网络命令（push/pull/fetch）的超时。
    network_timeout: Duration,
    /// `<git_dir>` 的惰性缓存，见 [`Self::git_dir`]。
    ///
    /// `Arc<OnceLock>` 而不是 `OnceLock`：`GitRepo` 是 `Clone` 的，且 clone
    /// 出来的实例必须共享同一份探测结果 —— 否则每 clone 一次就多跑一次
    /// `git rev-parse`。`OnceLock` 本身不可 `Clone`，包一层 `Arc` 即可。
    git_dir: Arc<OnceLock<PathBuf>>,
    /// 空树 OID 的惰性缓存，见 [`Self::empty_tree_oid`]。
    empty_tree: Arc<std::sync::Mutex<Option<String>>>,
}

impl GitRepo {
    /// 以默认 `git` 打开仓库。
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_git(path, "git")
    }

    /// 打开仓库，git 可执行文件按候选表自动定位。
    ///
    /// 与先 [`resolve_git_program`] 探测（多跑一次 `git --version`
    /// 子进程）再打开相比，这里直接用候选表逐个尝试真正的
    /// `rev-parse`：常见情形（PATH 里有 git）只 spawn 一次；
    /// 只有 spawn 本身失败（`NotFound`，如 GUI 进程 PATH 缺失
    /// Homebrew 路径）才落到下一个候选。命令已执行但失败
    /// （不是仓库等）立即返回，不再换候选重试——换一个 git
    /// 二进制也不会改变结论。
    pub fn open_auto(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_candidates(path.as_ref(), &git_program_candidates())
    }

    fn open_with_candidates(path: &Path, candidates: &[String]) -> Result<Self> {
        let mut last_not_found: Option<GitError> = None;
        for candidate in candidates {
            match Self::open_with_git(path, candidate.clone()) {
                Ok(repo) => return Ok(repo),
                Err(err @ GitError::Io(_)) if matches!(&err, GitError::Io(e) if e.kind() == std::io::ErrorKind::NotFound) =>
                {
                    last_not_found = Some(err);
                }
                Err(err) => return Err(err),
            }
        }
        Err(last_not_found.unwrap_or_else(|| {
            GitError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "no git executable found in candidate paths",
            ))
        }))
    }

    /// 指定 git 可执行文件路径打开仓库。
    ///
    /// 不确定 git 路径时用 [`GitRepo::open_auto`] 按候选表定位，
    /// 不要先探测再打开（多一次子进程）。
    pub fn open_with_git(path: impl AsRef<Path>, git_program: impl Into<String>) -> Result<Self> {
        let git_program = git_program.into();
        let dir = path.as_ref();
        // 探测仓库根同样是子进程调用，也必须带非交互环境与超时：
        // 如果这里挂住，应用连「打开仓库」这一步都过不去。
        let mut cmd = Command::new(&git_program);
        cmd.arg("-C")
            .arg(dir)
            .args(["rev-parse", "--show-toplevel"]);
        inject_noninteractive_env(&mut cmd);
        let describe = format!("git -C {} rev-parse --show-toplevel", dir.display());
        let output = run_command_with_timeout(cmd, None, DEFAULT_READ_TIMEOUT, describe)?;

        if !output.status.success() {
            return Err(GitError::CommandFailed {
                code: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }

        let top = String::from_utf8(output.stdout)?.trim().to_string();
        // **必须校验仓库根非空。** 这条防线来自一次真实事故：某版本里
        // `rev-parse` 的 stdout 因 stdio 未接管而丢失，`top` 变成空串，
        // 而 `git -C ""` 的含义是「用当前目录」—— 于是所有后续命令都悄悄
        // 作用到了**宿主进程自己的仓库**上，测试中的 `commit`/`switch`/`amend`
        // 直接改坏了开发者的工作副本。空根一经发现立即失败，绝不进入后续流程。
        if top.is_empty() {
            return Err(GitError::CommandFailed {
                code: output.status.code(),
                stderr: "rev-parse --show-toplevel 返回了空路径，拒绝以当前目录作为仓库根"
                    .to_string(),
            });
        }
        Ok(Self {
            root: PathBuf::from(top),
            git_program,
            write_queue: None,
            read_timeout: DEFAULT_READ_TIMEOUT,
            network_timeout: DEFAULT_NETWORK_TIMEOUT,
            git_dir: Arc::new(OnceLock::new()),
            empty_tree: Arc::new(std::sync::Mutex::new(None)),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `<git_dir>` 的绝对路径，惰性探测并缓存。
    ///
    /// 为什么不能直接用 `root.join(".git")`：linked worktree 与 submodule 下
    /// `.git` 是一个**文件**（内容形如 `gitdir: /path/to/real/gitdir`），真正的
    /// git 目录在别处；直接拼路径会得到 `NotADirectory`，所有基于哨兵文件的
    /// 探测（`MERGE_HEAD`、`rebase-merge/` 等）都会静默失效，表现为「明明在
    /// rebase 中，界面却显示干净」。
    ///
    /// 用 `--absolute-git-dir` 而非 `--git-dir`：后者在 worktree 下可能返回
    /// 相对路径，相对基准是工作区而非仓库根，转绝对路径时容易算错。
    ///
    /// 探测失败时回退到 `root.join(".git")` 并**照常缓存**：缓存失败结果是为了
    /// 避免每次调用都重跑一次注定失败的子进程；回退值在普通仓库上恰好正确，
    /// 在异常仓库上也只影响哨兵文件探测，不会让上层误判仓库本身可用。
    pub fn git_dir(&self) -> &Path {
        self.git_dir.get_or_init(|| {
            self.run(&["rev-parse", "--absolute-git-dir"])
                .ok()
                .and_then(|out| {
                    let s = String::from_utf8_lossy(&out).trim().to_string();
                    (!s.is_empty()).then(|| PathBuf::from(s))
                })
                .unwrap_or_else(|| self.root.join(".git"))
        })
    }

    /// 实际使用的 git 可执行文件路径，供上层构造自定义命令时复用。
    pub fn git_program(&self) -> &str {
        &self.git_program
    }

    /// 同时设置本地命令与网络命令的超时（builder 风格）。
    ///
    /// 主要用途是测试：单测里把超时压到几百毫秒，才能在秒级时间内
    /// 验证「假 git 睡 5 秒会被杀掉，且写队列不残留锁」。
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.read_timeout = timeout;
        self.network_timeout = timeout;
        self
    }

    /// 分别设置本地与网络命令超时。
    ///
    /// 生产环境一般不需要改；默认 60s / 120s 已覆盖正常场景，
    /// 保留这个入口是为了让上层能按仓库规模（巨型 monorepo）调大。
    pub fn with_timeouts(mut self, read: Duration, network: Duration) -> Self {
        self.read_timeout = read;
        self.network_timeout = network;
        self
    }

    /// 当前生效的本地命令超时。
    pub fn read_timeout(&self) -> Duration {
        self.read_timeout
    }

    /// 当前生效的网络命令超时。
    pub fn network_timeout(&self) -> Duration {
        self.network_timeout
    }

    /// 构造一条已注入非交互环境、已定位到仓库根的 git 命令。
    ///
    /// **所有**对 `git` 的子进程调用都必须经过这里（含 `merge.rs` 的
    /// `read_stage`），否则就可能漏掉 `GIT_TERMINAL_PROMPT=0`，
    /// 在无控制终端的 GUI 进程里触发鉴权挂死。
    pub(crate) fn git_command(&self) -> Command {
        let mut cmd = Command::new(&self.git_program);
        cmd.arg("-C")
            .arg(&self.root)
            .args(["-c", "core.quotepath=false"]);
        inject_noninteractive_env(&mut cmd);
        cmd
    }

    /// 挂上仓库级写队列（builder 风格）。
    ///
    /// UI 层通常会为整个应用共享一个 [`RepoWriteQueue`]，
    /// 这里按仓库根路径自动分区。
    pub fn with_write_queue(mut self, queue: Arc<RepoWriteQueue>) -> Self {
        self.write_queue = Some(queue);
        self
    }

    /// 在仓库排他区内执行 `f`；未挂队列时直接执行。
    ///
    /// **不可重入。** `f` 内部不得再调用会自行加锁的方法
    /// （`stage_lines` / `unstage_lines` / `discard_worktree_lines`），
    /// 否则会对同一把 `Mutex` 再次加锁而死锁。
    ///
    /// 需要「先读快照、再写」的原子序列时，用 [`Self::stage_lines_fresh`]
    /// 这类组合方法，或把读写都放进同一个 `f` 并直接调用 `apply_patch`。
    pub fn run_exclusive<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        match &self.write_queue {
            Some(queue) => {
                let key = self.root.to_string_lossy().into_owned();
                queue.with_write(&key, f)
            }
            None => f(),
        }
    }

    /// 行级暂存的原子版本：在排他区内重新读取工作区 Diff，再把 `pick`
    /// 选出的行暂存。
    ///
    /// 这是 UI 连续勾选多行时的正确调用方式 —— 直接拿旧的 `FileDiff`
    /// 反复调 [`Self::stage_lines`] 会因 Index 已变而报 `patch does not apply`。
    pub fn stage_lines_fresh(
        &self,
        rel_path: &str,
        pick: impl FnOnce(&FileDiff) -> LineSelection,
    ) -> Result<()> {
        self.run_exclusive(|| {
            let diff = self
                .diff_file(rel_path, false, 3)?
                .ok_or(GitError::EmptyPatch)?;
            let selection = pick(&diff);
            let patch = build_partial_patch(&diff, &selection, PatchDirection::Forward)?;
            // 未跟踪文件的预览 diff 是只读的（--no-index），Index 里
            // 还没有条目；只有真正暂存选中行时才建立 intent-to-add
            // 占位供 apply --cached 落点。暂存失败则配对清理占位，
            // 不把污染留给后续 stash。
            let created_intent = self.is_untracked_path(rel_path);
            if created_intent {
                self.add_intent_to_add(rel_path)?;
            }
            let result = self.apply_patch(&patch, true, false);
            if result.is_err() && created_intent {
                let _ = self.clear_intent_to_add(rel_path);
            }
            result
        })
    }

    /// 读取仓库状态。
    ///
    /// 单次调用同时拿到分支、ahead/behind、暂存/工作区双列状态与冲突标记，
    /// 避免为每个文件各跑一次 `git diff`。
    pub fn status(&self) -> Result<RepoStatus> {
        let out = self.run(&[
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--untracked-files=all",
        ])?;
        let mut status = parse_porcelain_v2_z(&out);
        // 分开两步而不是塞进解析函数：porcelain 解析要保持纯函数（可单测、
        // 无 I/O），哨兵文件探测必须碰文件系统。两者混在一起会让
        // `parse_porcelain_v2_z` 的每个测试都要准备一个真实目录。
        status.in_progress_op = detect_in_progress_op(self.git_dir());
        // 来源描述（如被合入的分支名）供主窗口提示条拼文案；与哨兵
        // 探测同一步填，读不到时为 None，不影响状态本身。
        status.in_progress_source =
            status
                .in_progress_op
                .and_then(|op| in_progress_source(self.git_dir(), op));
        self.fill_remote_ahead_behind(&mut status);
        Ok(status)
    }

    /// 无上游配置时，按同名远程跟踪分支补算 ahead/behind。
    ///
    /// porcelain 头行只在配置了跟踪关系时才给 `branch.ab`；只
    /// `fetch` 过、从未设置 upstream 的分支（常见于手动建仓或
    /// 换机克隆后新建分支）界面上会完全看不到可 Pull / Push
    /// 的数量。这里回退到同名远程跟踪分支（优先 `origin`）
    /// 做只读比对，填 `remote_ref` 与计数；不写 git config，
    /// 不伪装成已配置跟踪。任何一步失败都静默放弃：状态读取
    /// 本身不能因此失败，计数缺失只是回到旧行为。
    fn fill_remote_ahead_behind(&self, status: &mut RepoStatus) {
        let branch = &mut status.branch;
        if branch.upstream.is_some()
            || branch.head.is_empty()
            || branch.head == "(detached)"
            || branch.oid.is_none()
        {
            return;
        }
        let Ok(refs) =
            self.run_string(&["for-each-ref", "--format=%(refname:short)", "refs/remotes"])
        else {
            return;
        };
        let Some(remote_ref) = pick_remote_ref(&refs, &branch.head) else {
            return;
        };
        let range = format!("HEAD...{remote_ref}");
        let Ok(out) = self.run_string(&["rev-list", "--left-right", "--count", &range]) else {
            return;
        };
        let mut it = out.split_whitespace();
        let (Some(ahead), Some(behind)) = (
            it.next().and_then(|s| s.parse::<usize>().ok()),
            it.next().and_then(|s| s.parse::<usize>().ok()),
        ) else {
            return;
        };
        branch.remote_ref = Some(remote_ref);
        branch.ahead = ahead;
        branch.behind = behind;
    }

    /// 读取单文件 Diff。
    ///
    /// `staged = true` 取 Index 与 HEAD 的差异（Unstage 的输入），
    /// `staged = false` 取工作区与 Index 的差异（Stage 与 Discard 的输入）。
    pub fn diff_file(
        &self,
        rel_path: &str,
        staged: bool,
        context_lines: usize,
    ) -> Result<Option<FileDiff>> {
        let unified = format!("--unified={context_lines}");
        let spec = literal_pathspec(rel_path);
        let mut args = vec!["diff", "--no-color", "--no-ext-diff", unified.as_str()];
        if staged {
            args.push("--cached");
        }
        args.push("--");
        args.push(&spec);

        let raw = self.run_string(&args)?;
        let diff = parse_unified_diff(&raw).into_iter().next();
        if diff.is_none() && !staged {
            // 未跟踪文件不在 Index 里，普通 diff 恒为空。预览必须只读：
            // 用 --no-index 对比 /dev/null，绝不能为看一眼就 git add -N
            // 写 Index——占位条目会让 git stash 全仓失败。
            return self.diff_untracked_file(rel_path, context_lines);
        }
        Ok(diff)
    }

    /// 该路径是否未进入 Index（纯未跟踪；intent-to-add 占位已在
    /// Index 中，返回 `false`）。
    pub fn is_untracked_path(&self, rel_path: &str) -> bool {
        if validate_rel_path(rel_path).is_err() {
            return false;
        }
        let spec = literal_pathspec(rel_path);
        // 仅「不在 Index」（exit 1）算未跟踪；超时/仓库损坏/
        // 越界 pathspec（exit 128 等）保守返回 false，避免把
        // 真错误误判为未跟踪后走 --no-index 预览。
        match self.run_logged(&["ls-files", "--error-unmatch", "--", &spec]) {
            Ok(out) => !out.success && out.exit_code == Some(1),
            Err(_) => false,
        }
    }

    /// 未跟踪文件的只读预览 Diff：`git diff --no-index /dev/null <path>`。
    ///
    /// 已跟踪文件返回 `None`（其 diff 由 [`Self::diff_file`] 负责），
    /// 避免把干净的已跟踪文件误报为全新增。不写 Index、不写工作区。
    pub fn diff_untracked_file(
        &self,
        rel_path: &str,
        context_lines: usize,
    ) -> Result<Option<FileDiff>> {
        validate_rel_path(rel_path)?;
        if !self.is_untracked_path(rel_path) {
            return Ok(None);
        }
        let full = self.root.join(rel_path);
        if !full.is_file() {
            return Ok(None);
        }
        let unified = format!("--unified={context_lines}");
        let mut cmd = self.git_command();
        cmd.args([
            "diff",
            "--no-index",
            "--no-color",
            "--no-ext-diff",
            unified.as_str(),
            "--",
            "/dev/null",
        ])
        .arg(&full);
        let output = self.run_command(cmd, TimeoutClass::Read, &["diff", "--no-index"])?;
        // --no-index 有差异时退出码为 1，无差异为 0，>1 才是真错误。
        if !output.status.success() && output.status.code() != Some(1) {
            return Err(GitError::CommandFailed {
                code: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        let raw = String::from_utf8(output.stdout)?;
        let mut parsed = parse_unified_diff(&raw);
        if let Some(mut diff) = parsed.pop() {
            // --no-index 给出的新侧路径是绝对路径，必须连同 raw_headers
            // 一起改回仓库相对路径，否则行级暂存合成的补丁头会指向
            // 工作区外的绝对路径。旧侧保持 /dev/null 语义。
            diff.old_path = rel_path.to_string();
            diff.new_path = rel_path.to_string();
            for hdr in &mut diff.raw_headers {
                if hdr.starts_with("diff --git ") {
                    *hdr = format!("diff --git a/{rel_path} b/{rel_path}");
                } else if hdr.starts_with("+++ ") && hdr != "+++ /dev/null" {
                    *hdr = format!("+++ b/{rel_path}");
                }
            }
            return Ok(Some(diff));
        }
        Ok(None)
    }

    /// 清理指定路径的 intent-to-add 占位（若有），恢复为纯未跟踪。
    ///
    /// 只在状态确认为占位时才 `restore --staged`：已部分暂存真实
    /// 内容的文件绝不能被这里误清。所有退出路径（丢弃、stash、
    /// 行级暂存失败）统一经此配对清理。
    pub fn clear_intent_to_add(&self, rel_path: &str) -> Result<()> {
        let status = self.status()?;
        let is_intent = status
            .entries
            .iter()
            .any(|e| e.path == rel_path && e.is_intent_to_add());
        if is_intent {
            let spec = literal_pathspec(rel_path);
            self.run(&["restore", "--staged", "--", &spec])?;
        }
        Ok(())
    }

    /// 清理全仓所有 intent-to-add 占位。stash 前必须调用：占位条目
    /// 会让 `git stash push` 以 Entry not uptodate 全仓失败。
    pub fn clear_all_intent_to_add(&self) -> Result<()> {
        let status = self.status()?;
        for e in status.entries.iter().filter(|e| e.is_intent_to_add()) {
            let spec = literal_pathspec(&e.path);
            self.run(&["restore", "--staged", "--", &spec])?;
        }
        Ok(())
    }

    /// 本仓库对象格式下的空树 OID，惰性解析并缓存。
    ///
    /// 不能硬编码 SHA-1 空树：SHA-256 仓库里它是非法 revision。
    /// `git hash-object -t tree --stdin` 喂空输入，git 按仓库的
    /// 对象格式算出对应空树（不写对象库，hash-object 默认不落盘）。
    pub fn empty_tree_oid(&self) -> Result<String> {
        // 只缓存成功：瞬时失败（超时/spawn 失败）不写入，
        // 下次调用重试，避免一次故障让整个会话不可用。
        if let Some(oid) = self
            .empty_tree
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Ok(oid);
        }
        let mut cmd = self.git_command();
        cmd.args(["hash-object", "-t", "tree", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let output = run_command_with_timeout(
            cmd,
            Some(Vec::new()),
            self.read_timeout,
            "git hash-object -t tree --stdin".to_string(),
        )?;
        if !output.status.success() {
            return Err(GitError::CommandFailed {
                code: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        let oid = String::from_utf8(output.stdout)?.trim().to_string();
        if oid.is_empty() {
            return Err(GitError::CommandFailed {
                code: None,
                stderr: "无法解析空树 OID".to_string(),
            });
        }
        *self.empty_tree.lock().unwrap_or_else(|e| e.into_inner()) = Some(oid.clone());
        Ok(oid)
    }

    /// 读取单文件未提交 Diff：工作区与 HEAD 的差异（暂存与未暂存合并）。
    ///
    /// 空仓库无 HEAD 时以空树为基准，语义与「全部内容均为新增」一致。
    pub fn diff_file_uncommitted(
        &self,
        rel_path: &str,
        context_lines: usize,
    ) -> Result<Option<FileDiff>> {
        let unified = format!("--unified={context_lines}");
        let spec = literal_pathspec(rel_path);
        let raw = match self.run_string(&[
            "diff",
            "--no-color",
            "--no-ext-diff",
            unified.as_str(),
            "HEAD",
            "--",
            &spec,
        ]) {
            Ok(raw) => raw,
            Err(err) if is_no_head_error(&err) => {
                // 空仓库无 HEAD：以本仓库对象格式的空树为基准。
                // 其他错误上抛，不用空树回退掩盖真实失败。
                let empty_tree = self.empty_tree_oid()?;
                self.run_string(&[
                    "diff",
                    "--no-color",
                    "--no-ext-diff",
                    unified.as_str(),
                    &empty_tree,
                    "--",
                    &spec,
                ])?
            }
            Err(err) => return Err(err),
        };
        let diff = parse_unified_diff(&raw).into_iter().next();
        if diff.is_none() {
            // 未跟踪文件不出现在 HEAD diff 里，预览走只读 --no-index。
            return self.diff_untracked_file(rel_path, context_lines);
        }
        Ok(diff)
    }

    /// 读取暂存区全量 Diff（`git diff --cached`，index vs HEAD）。
    ///
    /// 这是「将要提交的内容」的唯一口径：未暂存改动与未跟踪文件
    /// 不入选，调用方不得以工作区 diff 冒充。`--find-renames`
    /// 使重命名以 rename 头呈现而非删除+新增；空仓库无 HEAD 时
    /// git 以空树为基准，暂存的新文件全部呈现为新增。
    pub fn staged_diff(&self) -> Result<StagedDiff> {
        let raw = self.run_string(&[
            "diff",
            "--cached",
            "--no-color",
            "--no-ext-diff",
            "--find-renames",
            "--unified=3",
        ])?;
        let files = parse_unified_diff(&raw);
        Ok(StagedDiff { raw, files })
    }

    /// 读取工作区相对 Index 的未暂存 unified diff（只读）。
    ///
    /// 用于 AI 代码审查在无已暂存改动时的回退输入；不读取未跟踪文件，
    /// 不修改工作区或 Index。
    pub fn unstaged_diff(&self) -> Result<StagedDiff> {
        let raw = self.run_string(&[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--find-renames",
            "--unified=3",
        ])?;
        let files = parse_unified_diff(&raw);
        Ok(StagedDiff { raw, files })
    }

    /// 读取 Index（`:0:<path>`）中的原始内容。未进入 Index 时返回 `Ok(None)`。
    ///
    /// 与 [`crate::git::merge::GitRepo::merge_file`] 的 `read_stage` 是同一类
    /// 语义：`git show :0:path` 失败时要区分「该路径本来就不在 Index 里」
    /// 与「git 真出错了」。前者是正常状态（未跟踪文件、新文件），后者必须
    /// 抛错，否则用户会看到一份内容莫名为空的文件却查不出原因。
    pub fn read_index_blob(&self, rel_path: &str) -> Result<Option<Vec<u8>>> {
        let spec = format!(":0:{rel_path}");
        let mut cmd = self.git_command();
        cmd.args(["show", &spec]);
        let output = self.run_command(cmd, TimeoutClass::Read, &["show", &spec])?;
        if output.status.success() {
            return Ok(Some(output.stdout));
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("does not exist")
            || stderr.contains("not in the index")
            || stderr.contains("exists on disk, but not in")
        {
            return Ok(None);
        }
        Err(GitError::CommandFailed {
            code: output.status.code(),
            stderr: stderr.trim().to_string(),
        })
    }

    /// 读取 HEAD（`HEAD:<path>`）中的原始内容。路径不在 HEAD 时
    /// 返回 `Ok(None)`（新增文件）；空仓库同理。
    pub fn read_head_blob(&self, rel_path: &str) -> Result<Option<Vec<u8>>> {
        let spec = format!("HEAD:{rel_path}");
        let mut cmd = self.git_command();
        cmd.args(["show", &spec]);
        let output = self.run_command(cmd, TimeoutClass::Read, &["show", &spec])?;
        if output.status.success() {
            return Ok(Some(output.stdout));
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("does not exist")
            || stderr.contains("exists on disk, but not in")
            || stderr.contains("invalid object name")
            || stderr.contains("unknown revision")
        {
            return Ok(None);
        }
        Err(GitError::CommandFailed {
            code: output.status.code(),
            stderr: stderr.trim().to_string(),
        })
    }

    /// 将内存中的编辑文本与 Index 基准（`:0:<path>`）直接对比生成 `FileDiff`，
    /// 用于 Diff 右侧原地编辑时 200ms 防抖实时重算，不污染用户工作区。
    ///
    /// 实现走 `git diff --no-index` 比对两个临时文件，而不是在进程内跑
    /// Myers 差分：内核已有一整套经过 CRLF / 无末尾换行 / 中文路径考验的
    /// `parse_unified_diff`，复用它产出与 `git diff` 完全同构的 `FileDiff`，
    /// 比再写一份容易在边界条件上分叉的本地差分器更可靠。
    ///
    /// 临时目录名带进程号与纳秒时间戳：连续防抖重算可能并发，固定路径会
    /// 互相覆盖并读到半截内容。
    pub fn diff_index_against_text(
        &self,
        rel_path: &str,
        edited_text: &str,
    ) -> Result<Option<FileDiff>> {
        static MEMDIFF_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        struct TempDirGuard(PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let base_bytes = self.read_index_blob(rel_path)?.unwrap_or_default();
        let seq = MEMDIFF_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp_dir =
            std::env::temp_dir().join(format!("flint_memdiff_{}_{}", std::process::id(), seq));
        std::fs::create_dir_all(&tmp_dir)?;
        let _guard = TempDirGuard(tmp_dir.clone());
        let old_path = tmp_dir.join("old");
        let new_path = tmp_dir.join("new");
        std::fs::write(&old_path, &base_bytes)?;
        std::fs::write(&new_path, edited_text.as_bytes())?;

        let mut cmd = self.git_command();
        cmd.args([
            "diff",
            "--no-index",
            "--no-color",
            "--no-ext-diff",
            "--unified=3",
        ])
        .arg(&old_path)
        .arg(&new_path);
        let output = self.run_command(cmd, TimeoutClass::Read, &["diff", "--no-index"])?;
        drop(_guard);

        // `git diff --no-index` 有差异时退出码为 1，无差异为 0，>1 才是真错误。
        if !output.status.success() && output.status.code() != Some(1) {
            return Err(GitError::CommandFailed {
                code: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        let raw = String::from_utf8(output.stdout)?;
        let mut parsed = parse_unified_diff(&raw);
        if let Some(mut diff) = parsed.pop() {
            // `--no-index` 给出的路径是临时文件名，必须连同 `raw_headers` 一起改回
            // 仓库相对路径，否则行级暂存合成的补丁头仍会指向 `/var/folders/.../new`。
            diff.old_path = rel_path.to_string();
            diff.new_path = rel_path.to_string();
            for hdr in &mut diff.raw_headers {
                if hdr.starts_with("diff --git ") {
                    *hdr = format!("diff --git a/{rel_path} b/{rel_path}");
                } else if hdr.starts_with("--- ") && hdr != "--- /dev/null" {
                    *hdr = format!("--- a/{rel_path}");
                } else if hdr.starts_with("+++ ") && hdr != "+++ /dev/null" {
                    *hdr = format!("+++ b/{rel_path}");
                }
            }
            return Ok(Some(diff));
        }
        Ok(None)
    }

    /// 整文件暂存。
    pub fn stage_file(&self, rel_path: &str) -> Result<()> {
        let spec = literal_pathspec(rel_path);
        self.run(&["add", "--", &spec])?;
        Ok(())
    }

    /// 为未跟踪文件建立 intent-to-add 占位。
    ///
    /// 只允许在真正暂存该文件部分行时调用（见 `stage_lines_fresh`）：
    /// 占位会写 Index 并让 `git stash` 全仓失败，预览 Diff 绝不能
    /// 调用本方法。
    pub fn add_intent_to_add(&self, rel_path: &str) -> Result<()> {
        let spec = literal_pathspec(rel_path);
        self.run(&["add", "-N", "--", &spec])?;
        Ok(())
    }

    /// 整文件取消暂存。intent-to-add 占位经此同样被清除。
    pub fn unstage_file(&self, rel_path: &str) -> Result<()> {
        let spec = literal_pathspec(rel_path);
        self.run(&["restore", "--staged", "--", &spec])
            .or_else(|_| self.run(&["reset", "HEAD", "--", &spec]))?;
        Ok(())
    }

    /// 整文件回滚（单文件与目录批量共用）：按目标所在侧丢弃改动。
    ///
    /// 语义与 Changes 面板分组一致：
    /// - [`RollbackScope::Staged`]：Index 与工作区一并恢复到 HEAD；
    ///   已暂存的新增文件随之删除，已暂存的删除随之恢复，
    ///   重命名同时带上原路径（只恢复新路径会留下「原文件已删」
    ///   的半截状态）。尚无 HEAD 的初始仓库里 `git restore`
    ///   无法解析 HEAD，改走 `git rm -f`（此时暂存侧只有新增）。
    /// - [`RollbackScope::Unstaged`]：只恢复工作区到 Index，
    ///   已暂存内容保留；未跟踪 / intent-to-add 文件删除文件本身。
    ///
    /// 调用方传入的是渲染快照，执行前在排他区内以最新 `status`
    /// 逐目标复核：已无对应侧改动的目标跳过并记入
    /// [`RollbackOutcome::skipped_paths`]，不让一个过期 pathspec
    /// 使整批 `git restore` 原子失败。冲突文件整批拒绝（先走
    /// 合并解决器），且拒绝发生在任何改动之前。
    ///
    /// **调用方须持有排他区**（[`Self::run_exclusive`]），与
    /// `stage_file` / `unstage_file` 同一约定；本方法不自行加锁。
    pub fn rollback_paths(&self, targets: &[RollbackTarget]) -> Result<RollbackOutcome> {
        // 去重并归一：同一路径两侧都给了时，已暂存侧的「恢复到
        // HEAD」完整覆盖未暂存侧，只执行前者，避免后者对已干净
        // 路径再跑一次 restore 报错。
        let mut normalized: Vec<RollbackTarget> = Vec::new();
        for target in targets {
            validate_rel_path(&target.path)?;
            if normalized.iter().any(|t| t.path == target.path) {
                if target.scope == RollbackScope::Staged {
                    if let Some(existing) = normalized.iter_mut().find(|t| t.path == target.path) {
                        existing.scope = RollbackScope::Staged;
                    }
                }
                continue;
            }
            normalized.push(target.clone());
        }

        let status = self.status()?;
        let has_head = status.branch.oid.is_some();
        let mut outcome = RollbackOutcome::default();
        // 三组命令分别攒 pathspec 后各跑一次：restore 的 pathspec
        // 校验是整批原子的，逐文件跑则中途失败会留半批已回滚。
        let mut staged_specs: Vec<String> = Vec::new();
        let mut worktree_specs: Vec<String> = Vec::new();
        let mut intent_specs: Vec<String> = Vec::new();
        let mut delete_paths: Vec<String> = Vec::new();

        for target in &normalized {
            let Some(entry) = status.entries.iter().find(|e| e.path == target.path) else {
                outcome.skipped_paths.push(target.path.clone());
                continue;
            };
            if entry.is_conflicted {
                return Err(GitError::Unsupported {
                    what: format!(
                        "rollback of conflicted file {} requires the merge resolver",
                        target.path
                    ),
                });
            }
            match target.scope {
                RollbackScope::Staged => {
                    if !entry.has_staged_changes() {
                        outcome.skipped_paths.push(target.path.clone());
                        continue;
                    }
                    if has_head {
                        staged_specs.push(literal_pathspec(&target.path));
                        // 重命名必须连原路径一起恢复；复制的原文件
                        // 本身未被这次操作改动，带上它会误回滚原
                        // 文件自己的暂存 / 工作区改动。
                        if entry.staged == FileStatusKind::Renamed {
                            if let Some(orig) = &entry.orig_path {
                                validate_rel_path(orig)?;
                                staged_specs.push(literal_pathspec(orig));
                                outcome.restored_paths.push(orig.clone());
                            }
                        }
                    }
                    match entry.staged {
                        FileStatusKind::Added | FileStatusKind::Copied => {
                            outcome.deleted_paths.push(target.path.clone());
                        }
                        FileStatusKind::Renamed => {
                            outcome.deleted_paths.push(target.path.clone());
                        }
                        _ => outcome.restored_paths.push(target.path.clone()),
                    }
                }
                RollbackScope::Unstaged => {
                    if !entry.has_unstaged_changes() {
                        outcome.skipped_paths.push(target.path.clone());
                        continue;
                    }
                    if entry.is_untracked_like() {
                        if entry.is_intent_to_add() {
                            intent_specs.push(literal_pathspec(&target.path));
                        }
                        delete_paths.push(target.path.clone());
                        outcome.deleted_paths.push(target.path.clone());
                    } else {
                        worktree_specs.push(literal_pathspec(&target.path));
                        outcome.restored_paths.push(target.path.clone());
                    }
                }
            }
        }

        if !has_head {
            // 初始仓库暂存侧只有新增：git rm -f 同时清 Index 与
            // 工作区（工作区已删的 AD 态同样适用）。
            let added: Vec<String> = normalized
                .iter()
                .filter(|t| t.scope == RollbackScope::Staged)
                .filter(|t| outcome.deleted_paths.contains(&t.path))
                .map(|t| literal_pathspec(&t.path))
                .collect();
            if !added.is_empty() {
                let mut args: Vec<&str> = vec!["rm", "-f", "--"];
                args.extend(added.iter().map(String::as_str));
                self.run(&args)?;
            }
        } else if !staged_specs.is_empty() {
            let mut args: Vec<&str> = vec!["restore", "--staged", "--worktree", "--"];
            args.extend(staged_specs.iter().map(String::as_str));
            self.run(&args)?;
        }
        if !worktree_specs.is_empty() {
            let mut args: Vec<&str> = vec!["restore", "--worktree", "--"];
            args.extend(worktree_specs.iter().map(String::as_str));
            self.run(&args)?;
        }
        if !intent_specs.is_empty() {
            let mut args: Vec<&str> = vec!["restore", "--staged", "--"];
            args.extend(intent_specs.iter().map(String::as_str));
            self.run(&args)?;
        }
        // 未跟踪删除放在 git 命令之后：前面的 restore 失败时文件
        // 还在，不会出现「报错但文件已删」的半截结果。
        for path in &delete_paths {
            let full = self.root.join(path);
            // symlink_metadata 而非 is_dir：指向目录的符号链接只删
            // 链接本身，绝不跟随进去删目标目录的内容。
            match std::fs::symlink_metadata(&full) {
                Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(&full)?,
                Ok(_) => std::fs::remove_file(&full)?,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
        Ok(outcome)
    }

    /// 按选中行精准暂存（`git apply --cached`）。
    ///
    /// **会自行获取仓库写锁**，因此不要在 [`Self::run_exclusive`] 内部调用。
    /// 需要在锁内基于最新快照暂存时，用 [`Self::stage_lines_fresh`]。
    pub fn stage_lines(&self, diff: &FileDiff, selection: &LineSelection) -> Result<()> {
        let patch = build_partial_patch(diff, selection, PatchDirection::Forward)?;
        self.run_exclusive(|| self.apply_patch(&patch, true, false))
    }

    /// 按选中行精准取消暂存（`git apply --cached --reverse`）。
    ///
    /// 传入的必须是 [`Self::diff_file`] 的 `staged = true` 结果。
    /// 与 [`Self::stage_lines`] 一样会自行取锁，不可在 `run_exclusive` 内调用。
    pub fn unstage_lines(&self, staged_diff: &FileDiff, selection: &LineSelection) -> Result<()> {
        let patch = build_partial_patch(staged_diff, selection, PatchDirection::Reverse)?;
        self.run_exclusive(|| self.apply_patch(&patch, true, true))
    }

    /// 按选中行回滚工作区改动（`git apply --reverse`）。
    ///
    /// 会自行获取仓库写锁，不可在 [`Self::run_exclusive`] 内调用。
    pub fn discard_worktree_lines(
        &self,
        worktree_diff: &FileDiff,
        selection: &LineSelection,
    ) -> Result<()> {
        let patch = build_partial_patch(worktree_diff, selection, PatchDirection::Reverse)?;
        self.run_exclusive(|| self.apply_patch(&patch, false, true))
    }

    /// 暂存单个完整 Hunk 的便捷封装。
    pub fn stage_hunk(&self, diff: &FileDiff, hunk_index: usize) -> Result<()> {
        let hunk = diff
            .hunks
            .iter()
            .find(|h| h.index == hunk_index)
            .ok_or(GitError::EmptyPatch)?;
        let selection = crate::git::patch::select_entire_hunk(hunk);
        self.stage_lines(diff, &selection)
    }

    /// 通过 stdin 把补丁喂给 `git apply`，不在工作区落临时文件。
    ///
    /// `--unidiff-zero` 让 0 行的空区段写法合法；`--whitespace=nowarn`
    /// 避免行尾空白告警导致部分补丁被拒。
    ///
    /// 补丁正文由独立的写线程喂入，避免「父进程写 stdin 时管道缓冲满、
    /// 同时子进程在写 stderr」造成的双向阻塞死锁。
    pub fn apply_patch(&self, patch: &str, cached: bool, reverse: bool) -> Result<()> {
        let mut cmd = self.git_command();
        cmd.args(["apply", "--unidiff-zero", "--whitespace=nowarn"]);
        if cached {
            cmd.arg("--cached");
        }
        if reverse {
            cmd.arg("--reverse");
        }
        cmd.arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut args = vec!["apply".to_string()];
        if cached {
            args.push("--cached".into());
        }
        if reverse {
            args.push("--reverse".into());
        }
        let describe = format!("git {}", args.join(" "));

        let output = run_command_with_timeout(
            cmd,
            Some(patch.as_bytes().to_vec()),
            self.read_timeout,
            describe,
        )?;
        if !output.status.success() {
            return Err(GitError::CommandFailed {
                code: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok(())
    }

    fn run(&self, args: &[&str]) -> Result<Vec<u8>> {
        let mut cmd = self.git_command();
        cmd.args(args);
        // stdin 一律置空：只读命令若意外读到父进程终端，同样会卡住。
        cmd.stdin(Stdio::null());
        let output = self.run_command(cmd, TimeoutClass::Read, args)?;

        if !output.status.success() {
            return Err(GitError::CommandFailed {
                code: output.status.code(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok(output.stdout)
    }

    fn run_string(&self, args: &[&str]) -> Result<String> {
        Ok(String::from_utf8(self.run(args)?)?)
    }

    /// 用仓库配置的超时执行一条命令，命令描述按 `git <args>` 拼接。
    pub(crate) fn run_command(
        &self,
        mut cmd: Command,
        class: TimeoutClass,
        args: &[&str],
    ) -> Result<Output> {
        // stdin 置空是安全默认值：真正需要喂数据的 `apply_patch` 自己会设成 piped。
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let timeout = match class {
            TimeoutClass::Read => self.read_timeout,
            TimeoutClass::Network => self.network_timeout,
        };
        let describe = format!("git {}", args.join(" "));
        run_command_with_timeout(cmd, None, timeout, describe)
    }
}

/// 执行子进程并在超时后强制终止，全程只用 `std`。
///
/// 为什么不能用 `Command::output()`：它会一直阻塞到子进程退出。`push`/`fetch`
/// 遇到需要凭据的远端（或 ssh 卡在半开连接）时，子进程永不退出，调用方就永远
/// 拿不到返回 —— 而调用方通常是 `RepoWriteQueue` 的持锁线程，于是整条写队列
/// 被一个卡死的 git 进程锁住，用户后续的每一次暂存、提交都排队等待。
///
/// 实现选择「轮询 `try_wait`」而不是「另开线程 `wait_with_output`」：
/// - `wait_with_output` 需要拿到 `Child` 的所有权，父线程就没法再 `kill`，
///   只能靠 `Arc<Mutex<Child>>` 共享，反而引入锁竞争与 `kill` 时机的不确定性。
/// - 轮询版由同一线程持有 `Child`，超时后 `kill` + `wait` 的因果完全确定。
///
/// 轮询间隔自适应退避（见 `poll_interval`）：快速命令几乎不等，
/// 长命令的空转开销相对进程启动成本可忽略。
///
/// `stdin_data` 为 `Some` 时在写线程里喂入并立即关闭管道：既满足 `git apply`
/// 通过 stdin 收补丁的需要，也避免父进程写大补丁时与子进程的输出互相阻塞。
fn run_command_with_timeout(
    mut cmd: Command,
    stdin_data: Option<Vec<u8>>,
    timeout: Duration,
    describe: String,
) -> Result<Output> {
    // 统一在底层兜底：即使某个调用点忘了走 `git_command()`，也不会拿到可交互终端。
    inject_noninteractive_env(&mut cmd);
    // `spawn()` 的 stdio 默认是 inherit（与 `output()` 不同！）。必须在这里显式接管，
    // 否则 stdout 会直接打到宿主进程终端，`Output.stdout` 拿到空串 —— 表现为
    // `rev-parse --show-toplevel` 成功但仓库根为空。
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(GitError::Io)?;

    // stdout / stderr 各由一个线程搬空，父线程只负责计时与杀进程。
    // 不这么做的话，子进程写满管道缓冲（约 64KB）后会被阻塞，永远等不到退出。
    let stderr_sink: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let stdout_thread = spawn_stdout_reader(child.stdout.take());
    let stderr_thread = spawn_stderr_reader(child.stderr.take(), stderr_sink.clone());
    let stdin_thread = match (stdin_data, child.stdin.take()) {
        (Some(data), Some(mut pipe)) => Some(std::thread::spawn(move || {
            // 写完即 drop，关闭管道 —— git 读到 EOF 才开始处理补丁。
            let _ = pipe.write_all(&data);
        })),
        _ => None,
    };

    let started = Instant::now();
    let mut timed_out = false;
    let mut poll_round: u32 = 0;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(e) => {
                // 等待本身失败时先收拾干净，避免留下孤儿进程。
                let _ = child.kill();
                let _ = child.wait();
                return Err(GitError::Io(e));
            }
        }
        if started.elapsed() >= timeout {
            timed_out = true;
            break;
        }
        std::thread::sleep(poll_interval(poll_round));
        poll_round = poll_round.saturating_add(1);
    }

    // 从 try_wait 拿到了退出状态后仍要 wait 一次，回收僵尸进程。
    // 超时路径则先 kill 再 wait：只 kill 不 wait 会留僵尸，只 wait 不 kill 会永久阻塞。
    let status = if timed_out {
        let _ = child.kill();
        let _ = child.wait();
        None
    } else {
        // 这里不会阻塞：进程已退出，wait 只是回收资源。
        child.wait().ok()
    };

    if timed_out {
        // 关键：把「已经到达的部分 stderr」带进错误里再返回。远端可能已经吐了
        // `Permission denied (publickey)`，直接丢掉会让用户面对一句干巴巴的超时。
        let captured = collect_partial_stderr(stderr_thread, &stderr_sink);
        let _ = collect_stdout(stdout_thread);
        return Err(GitError::Timeout {
            command: describe,
            timeout_ms: timeout.as_millis() as u64,
            stderr: String::from_utf8_lossy(&captured).trim_end().to_string(),
        });
    }

    // 子进程已退出，stdin 写线程即使卡在 write_all 上也已失去意义：不等它。
    drop(stdin_thread);

    let stderr = collect_partial_stderr(stderr_thread, &stderr_sink);
    Ok(Output {
        status: status
            .ok_or_else(|| GitError::Io(std::io::Error::other("git exited without a status")))?,
        stdout: collect_stdout(stdout_thread),
        stderr,
    })
}

/// 把 stdout 读到 EOF 的后台线程。
fn spawn_stdout_reader(
    pipe: Option<impl Read + Send + 'static>,
) -> Option<std::thread::JoinHandle<Vec<u8>>> {
    pipe.map(|mut p| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = p.read_to_end(&mut buf);
            buf
        })
    })
}

/// 把 stderr 读到 EOF、同时抄进共享缓冲的后台线程。
///
/// 与 stdout 分开是因为超时路径必须能读到「已经到达的部分 stderr」，
/// 而那一刻 `JoinHandle` 可能永远不会返回（被 kill 的 git 若派生了 ssh，
/// 孙进程仍攥着管道写端）。
fn spawn_stderr_reader(
    pipe: Option<impl Read + Send + 'static>,
    sink: Arc<Mutex<Vec<u8>>>,
) -> Option<std::thread::JoinHandle<()>> {
    pipe.map(|mut p| {
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            loop {
                match p.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if let Ok(mut guard) = sink.lock() {
                            guard.extend_from_slice(&buf[..n]);
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        })
    })
}

/// 等 stdout 线程收尾；超过 `READER_GRACE` 就放弃，宁可丢尾部输出也不永久阻塞。
fn collect_stdout(handle: Option<std::thread::JoinHandle<Vec<u8>>>) -> Vec<u8> {
    let Some(handle) = handle else {
        return Vec::new();
    };
    let deadline = Instant::now() + READER_GRACE;
    while !handle.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    if handle.is_finished() {
        handle.join().unwrap_or_default()
    } else {
        Vec::new()
    }
}

/// 取回 stderr：线程已结束就用它的完整结果，否则用共享缓冲里的部分内容。
fn collect_partial_stderr(
    handle: Option<std::thread::JoinHandle<()>>,
    sink: &Arc<Mutex<Vec<u8>>>,
) -> Vec<u8> {
    if let Some(handle) = handle {
        let deadline = Instant::now() + READER_GRACE;
        while !handle.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        if handle.is_finished() {
            let _ = handle.join();
        }
        // 线程已结束则 sink 里就是全量；未结束则是超时前收到的部分。
        // 两种情况都从 sink 取，避免两套数据源不一致。
    }
    sink.lock().map(|guard| guard.clone()).unwrap_or_default()
}

/// git 可执行文件候选表：PATH > 各平台常见安装位置。
///
/// macOS 从 Finder 启动的 GUI 进程不继承用户 shell 的 PATH，
/// 常常找不到 Homebrew 的 git，因此常见位置必须在表里兜底。
fn git_program_candidates() -> Vec<String> {
    [
        "git",
        "/opt/homebrew/bin/git",
        "/usr/local/bin/git",
        "/usr/bin/git",
        r"C:\Program Files\Git\cmd\git.exe",
        r"C:\Program Files (x86)\Git\cmd\git.exe",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

/// 探测可用的 git 可执行文件。
///
/// 依次尝试：显式配置 > [`git_program_candidates`]。
/// 找到的第一个能成功执行 `git --version` 的路径即返回。
///
/// 打开仓库的路径优先用 [`GitRepo::open_auto`]：它把探测与
/// `rev-parse` 合并成一次 spawn。本函数保留给「只需要 git
/// 路径、不打开仓库」的调用方（如 `git init`）。
pub fn resolve_git_program(configured: Option<&str>) -> Option<String> {
    let mut candidates: Vec<String> = Vec::new();
    if let Some(p) = configured {
        if !p.trim().is_empty() {
            candidates.push(p.trim().to_string());
        }
    }
    candidates.extend(git_program_candidates());

    candidates.into_iter().find(|candidate| {
        Command::new(candidate)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::diff::DiffLineKind;
    use crate::git::patch::{select_by_file_lines, select_entire_file};
    use crate::git::status::FileStatusKind;
    use std::collections::HashSet;
    use std::fs;

    #[test]
    fn pick_remote_ref_prefers_origin_and_skips_head() {
        let refs = "upstream/main\norigin/HEAD\norigin/main\norigin/feature/x\n";
        assert_eq!(
            pick_remote_ref(refs, "main").as_deref(),
            Some("origin/main")
        );
        assert_eq!(
            pick_remote_ref("upstream/main\n", "main").as_deref(),
            Some("upstream/main")
        );
        assert_eq!(pick_remote_ref("origin/HEAD\n", "main"), None);
        assert_eq!(pick_remote_ref("", "main"), None);
        // 分支名含斜杠时按完整后缀匹配，不误配同尾分支。
        assert_eq!(
            pick_remote_ref("origin/x\norigin/feature/x\n", "feature/x").as_deref(),
            Some("origin/feature/x")
        );
    }

    #[test]
    fn status_falls_back_to_same_name_remote_ref_without_upstream() {
        let r = TempRepo::new("ab_fallback");
        r.write("a.txt", "1\n");
        r.commit_all("base");
        // 模拟已 fetch 的远程跟踪分支，但不配置 upstream：
        // origin/main 停在 base，本地再提交两个。
        r.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        r.write("b.txt", "2\n");
        r.commit_all("local 1");
        r.write("c.txt", "3\n");
        r.commit_all("local 2");
        let st = GitRepo::open(r.path()).unwrap().status().unwrap();
        assert_eq!(st.branch.upstream, None);
        assert_eq!(st.branch.remote_ref.as_deref(), Some("origin/main"));
        assert_eq!((st.branch.ahead, st.branch.behind), (2, 0));

        // 远程多一个本地没有的提交：behind 应为 1。
        r.git(&["reset", "--hard", "HEAD~2"]);
        r.git(&["checkout", "-b", "tmp-remote"]);
        r.write("d.txt", "4\n");
        r.commit_all("remote 1");
        r.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
        r.git(&["checkout", "main"]);
        r.git(&["branch", "-D", "tmp-remote"]);
        let st = GitRepo::open(r.path()).unwrap().status().unwrap();
        assert_eq!((st.branch.ahead, st.branch.behind), (0, 1));
    }

    /// 每个测试用独立临时目录，避免并行测试互相干扰。
    struct TempRepo {
        dir: PathBuf,
    }

    impl TempRepo {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "flint_core_{tag}_{}_{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp repo dir");
            let repo = Self { dir };
            repo.git(&["init", "-b", "main"]);
            repo.git(&["config", "user.email", "test@flint.invalid"]);
            repo.git(&["config", "user.name", "FlintEdit Test"]);
            // 关掉可能影响输出稳定性的用户级配置。
            repo.git(&["config", "commit.gpgsign", "false"]);
            repo
        }

        fn new_sha256(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "flint_core_{tag}_{}_{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp repo dir");
            let repo = Self { dir };
            repo.git(&["init", "-b", "main", "--object-format=sha256"]);
            repo.git(&["config", "user.email", "test@flint.invalid"]);
            repo.git(&["config", "user.name", "FlintEdit Test"]);
            repo.git(&["config", "commit.gpgsign", "false"]);
            repo
        }

        fn path(&self) -> &Path {
            &self.dir
        }

        fn git_output(&self, args: &[&str]) -> String {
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
            String::from_utf8_lossy(&out.stdout).into_owned()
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
                fs::create_dir_all(parent).expect("create parent");
            }
            fs::write(p, content).expect("write file");
        }

        fn read(&self, rel: &str) -> String {
            fs::read_to_string(self.dir.join(rel)).expect("read file")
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

    #[test]
    fn reads_status_and_branch() {
        let repo = TempRepo::new("status");
        repo.write("a.txt", "one\n");
        repo.commit_all("init");
        repo.write("a.txt", "one\ntwo\n");
        repo.write("new.txt", "fresh\n");

        let gr = GitRepo::open(repo.path()).expect("open repo");
        let st = gr.status().expect("status");

        assert_eq!(st.branch.head, "main");
        assert!(st.branch.oid.is_some());
        assert_eq!(st.entries.len(), 2);

        let a = st.entries.iter().find(|e| e.path == "a.txt").unwrap();
        assert_eq!(a.unstaged, FileStatusKind::Modified);
        assert!(!a.has_staged_changes());

        let n = st.entries.iter().find(|e| e.path == "new.txt").unwrap();
        assert_eq!(n.unstaged, FileStatusKind::Untracked);
    }

    #[test]
    fn uncommitted_diff_merges_staged_and_unstaged() {
        let repo = TempRepo::new("uncommitted");
        repo.write("a.txt", "one\ntwo\nthree\n");
        repo.commit_all("init");
        repo.write("a.txt", "one\nTWO\nthree\n");
        let gr = GitRepo::open(repo.path()).unwrap();
        gr.stage_file("a.txt").unwrap();
        repo.write("a.txt", "one\nTWO\nthree\nfour\n");
        let all = gr
            .diff_file_uncommitted("a.txt", 3)
            .unwrap()
            .expect("uncommitted");
        assert_eq!(all.stats(), (2, 1), "暂存与未暂存合并统计");
        assert_eq!(
            gr.diff_file("a.txt", true, 3).unwrap().unwrap().stats(),
            (1, 1)
        );
        assert_eq!(
            gr.diff_file("a.txt", false, 3).unwrap().unwrap().stats(),
            (1, 0)
        );
    }

    #[test]
    fn staged_diff_only_includes_staged_changes() {
        let repo = TempRepo::new("staged-only");
        repo.write("a.txt", "one\n");
        repo.write("b.txt", "bee\n");
        repo.commit_all("init");
        // a 暂存后又改工作区；b 只改工作区；c 未跟踪。
        repo.write("a.txt", "one staged\n");
        let gr = GitRepo::open(repo.path()).unwrap();
        gr.stage_file("a.txt").unwrap();
        repo.write("a.txt", "one staged plus unstaged\n");
        repo.write("b.txt", "bee unstaged\n");
        repo.write("c.txt", "untracked\n");

        let staged = gr.staged_diff().unwrap();
        assert_eq!(staged.files.len(), 1, "只有 a.txt 的暂存版本入选");
        assert_eq!(staged.files[0].new_path, "a.txt");
        assert!(staged.raw.contains("+one staged\n"));
        assert!(!staged.raw.contains("plus unstaged"), "未暂存部分不得混入");
        assert!(!staged.raw.contains("b.txt"));
        assert!(!staged.raw.contains("c.txt"), "未跟踪文件不入选");
    }

    #[test]
    fn staged_diff_reports_rename_and_binary() {
        let repo = TempRepo::new("staged-rename-binary");
        repo.write("old_name.txt", "line1\nline2\nline3\nline4\n");
        repo.write("logo.bin", "placeholder\n");
        repo.commit_all("init");
        repo.git(&["mv", "old_name.txt", "new_name.txt"]);
        // 二进制内容（含 NUL）暂存后应以 Binary files 头呈现。
        fs::write(repo.path().join("logo.bin"), [0u8, 1, 2, 0, 3, 4]).unwrap();
        let gr = GitRepo::open(repo.path()).unwrap();
        gr.stage_file("logo.bin").unwrap();

        let staged = gr.staged_diff().unwrap();
        let renamed = staged
            .files
            .iter()
            .find(|f| f.new_path == "new_name.txt")
            .expect("重命名应以新路径入选");
        assert_eq!(renamed.old_path, "old_name.txt");
        assert!(staged.raw.contains("rename from old_name.txt"));
        assert!(staged.raw.contains("rename to new_name.txt"));
        let binary = staged
            .files
            .iter()
            .find(|f| f.new_path == "logo.bin")
            .expect("二进制文件应入选");
        assert!(binary.is_binary);
    }

    #[test]
    fn staged_diff_empty_without_staged_changes() {
        let repo = TempRepo::new("staged-empty");
        repo.write("a.txt", "one\n");
        repo.commit_all("init");
        repo.write("a.txt", "one unstaged\n");
        repo.write("new.txt", "untracked\n");
        let gr = GitRepo::open(repo.path()).unwrap();
        let staged = gr.staged_diff().unwrap();
        assert!(staged.is_empty());
        assert!(staged.raw.trim().is_empty());
    }

    /// 核心能力验收：跨 Hunk 只暂存一行，再精准撤出该行。
    #[test]
    fn line_level_stage_then_unstage_roundtrip() {
        let repo = TempRepo::new("linestage");
        repo.write(
            "demo.rs",
            "line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8\nline9\nline10\n",
        );
        repo.commit_all("initial");

        // 两处彼此分离的改动：第 2 行替换、第 9 行后插入。
        repo.write(
            "demo.rs",
            "line1\nline2_modified\nline3\nline4\nline5\nline6\nline7\nline8\nline9\nline9_extra\nline10\n",
        );

        let gr = GitRepo::open(repo.path()).unwrap();
        let wt = gr
            .diff_file("demo.rs", false, 3)
            .unwrap()
            .expect("worktree diff");
        assert_eq!(wt.hunks.len(), 2, "expected two separate hunks");

        // 只选中第二个 Hunk 中的新增行 "line9_extra"。
        let target_new_line = wt
            .hunks
            .iter()
            .flat_map(|h| h.lines.iter())
            .find(|l| l.kind == DiffLineKind::Add && l.content == "line9_extra")
            .and_then(|l| l.new_lineno)
            .expect("locate inserted line");

        let selection =
            select_by_file_lines(&wt, &HashSet::new(), &HashSet::from([target_new_line]));
        gr.stage_lines(&wt, &selection).expect("stage single line");

        // Index 里应只有这一行新增。
        let staged = gr
            .diff_file("demo.rs", true, 3)
            .unwrap()
            .expect("staged diff");
        let staged_adds: Vec<&str> = staged
            .hunks
            .iter()
            .flat_map(|h| h.lines.iter())
            .filter(|l| l.kind == DiffLineKind::Add)
            .map(|l| l.content.as_str())
            .collect();
        assert_eq!(staged_adds, vec!["line9_extra"]);

        // 工作区里仍保留未暂存的那处修改。
        let remaining = gr
            .diff_file("demo.rs", false, 3)
            .unwrap()
            .expect("remaining worktree diff");
        let remaining_adds: Vec<&str> = remaining
            .hunks
            .iter()
            .flat_map(|h| h.lines.iter())
            .filter(|l| l.kind == DiffLineKind::Add)
            .map(|l| l.content.as_str())
            .collect();
        assert_eq!(remaining_adds, vec!["line2_modified"]);

        // 撤出刚暂存的那一行后，Index 应回到空。
        gr.unstage_lines(&staged, &select_entire_file(&staged))
            .expect("unstage line");
        assert!(gr.diff_file("demo.rs", true, 3).unwrap().is_none());
    }

    #[test]
    fn discard_single_line_restores_worktree() {
        let repo = TempRepo::new("discard");
        repo.write("f.txt", "alpha\nbeta\ngamma\n");
        repo.commit_all("init");
        repo.write("f.txt", "alpha\nBETA\ngamma\n");

        let gr = GitRepo::open(repo.path()).unwrap();
        let wt = gr.diff_file("f.txt", false, 3).unwrap().unwrap();
        gr.discard_worktree_lines(&wt, &select_entire_file(&wt))
            .unwrap();

        assert_eq!(repo.read("f.txt"), "alpha\nbeta\ngamma\n");
        assert!(gr.diff_file("f.txt", false, 3).unwrap().is_none());
    }

    /// 无末尾换行符的文件必须能精确往返，这是补丁合成的经典陷阱。
    #[test]
    fn handles_file_without_trailing_newline() {
        let repo = TempRepo::new("nonewline");
        repo.write("n.txt", "first\nsecond");
        repo.commit_all("init");
        repo.write("n.txt", "first\nsecond_changed");

        let gr = GitRepo::open(repo.path()).unwrap();
        let wt = gr.diff_file("n.txt", false, 3).unwrap().unwrap();
        let has_marker = wt
            .hunks
            .iter()
            .flat_map(|h| h.lines.iter())
            .any(|l| l.no_newline);
        assert!(has_marker, "diff should flag missing trailing newline");

        gr.stage_lines(&wt, &select_entire_file(&wt)).unwrap();
        let staged = gr.diff_file("n.txt", true, 3).unwrap().unwrap();
        assert!(staged.has_changes());
    }

    /// 中文与空格路径必须原样往返。
    #[test]
    fn handles_non_ascii_path_with_spaces() {
        let repo = TempRepo::new("unicode");
        repo.write("docs/旧 文档 名.md", "旧内容\n");
        repo.commit_all("init");
        repo.write("docs/旧 文档 名.md", "新内容\n");

        let gr = GitRepo::open(repo.path()).unwrap();
        let st = gr.status().unwrap();
        assert!(st.entries.iter().any(|e| e.path == "docs/旧 文档 名.md"));

        let wt = gr
            .diff_file("docs/旧 文档 名.md", false, 3)
            .unwrap()
            .expect("diff for non-ascii path");
        gr.stage_lines(&wt, &select_entire_file(&wt)).unwrap();
        assert!(gr
            .diff_file("docs/旧 文档 名.md", true, 3)
            .unwrap()
            .is_some());
    }

    /// 未跟踪文件预览 Diff 只读：不写 Index，预览后 stash 仍可用；
    /// 真正行级暂存时才建立占位并落真实内容。
    #[test]
    fn untracked_preview_is_readonly_and_line_staging_still_works() {
        let repo = TempRepo::new("untracked");
        repo.write("seed.txt", "seed\n");
        repo.commit_all("init");
        repo.write("brand_new.txt", "keep\npartially\n");

        let gr = GitRepo::open(repo.path()).unwrap();
        let wt = gr
            .diff_file("brand_new.txt", false, 3)
            .unwrap()
            .expect("untracked preview diff");
        assert!(wt.has_changes());
        // 预览不得写 Index：无条目、状态仍是纯未跟踪。
        assert!(gr.is_untracked_path("brand_new.txt"));
        let st = gr.status().unwrap();
        let e = st
            .entries
            .iter()
            .find(|e| e.path == "brand_new.txt")
            .unwrap();
        assert!(e.is_untracked_like());
        assert!(!e.is_intent_to_add());
        assert!(!e.has_staged_changes());
        // 预览后 stash（含未跟踪）必须可用，不能被占位条目堵死。
        let out = gr.stash_save(Some("preview"), true).unwrap();
        assert!(out.success, "stash after preview failed: {}", out.stderr);
        gr.stash_apply(0, true).unwrap();
        assert_eq!(repo.read("brand_new.txt"), "keep\npartially\n");

        // 真正暂存选中行：占位只在此刻建立，暂存后是真实内容。
        let only_keep = wt
            .hunks
            .iter()
            .flat_map(|h| h.lines.iter())
            .find(|l| l.kind == DiffLineKind::Add && l.content == "keep")
            .and_then(|l| l.new_lineno)
            .unwrap();
        gr.stage_lines_fresh("brand_new.txt", |_| {
            select_by_file_lines(&wt, &HashSet::new(), &HashSet::from([only_keep]))
        })
        .unwrap();
        let staged = gr.diff_file("brand_new.txt", true, 3).unwrap().unwrap();
        let adds: Vec<&str> = staged
            .hunks
            .iter()
            .flat_map(|h| h.lines.iter())
            .filter(|l| l.kind == DiffLineKind::Add)
            .map(|l| l.content.as_str())
            .collect();
        assert_eq!(adds, vec!["keep"]);
        let st = gr.status().unwrap();
        let e = st
            .entries
            .iter()
            .find(|e| e.path == "brand_new.txt")
            .unwrap();
        assert!(!e.is_intent_to_add(), "部分暂存后占位应被真实内容替换");
        assert!(e.has_staged_changes());
    }

    /// intent-to-add 占位：不算暂存内容，清理后恢复纯未跟踪且内容完好；
    /// stash 前自动清理占位，不再全仓失败。
    #[test]
    fn intent_to_add_is_not_staged_and_is_cleaned_before_stash() {
        let repo = TempRepo::new("intent");
        repo.write("seed.txt", "seed\n");
        repo.commit_all("init");
        repo.write("new.txt", "IMPORTANT WORK\n");
        let gr = GitRepo::open(repo.path()).unwrap();
        gr.add_intent_to_add("new.txt").unwrap();

        let st = gr.status().unwrap();
        let e = st.entries.iter().find(|e| e.path == "new.txt").unwrap();
        assert!(e.is_intent_to_add());
        assert!(e.is_untracked_like());
        assert!(!e.has_staged_changes(), "占位不能让 Commit 按钮错亮");

        let out = gr.stash_save(Some("t"), true).unwrap();
        assert!(
            out.success,
            "stash with intent entry failed: {}",
            out.stderr
        );
        gr.stash_apply(0, true).unwrap();
        assert_eq!(repo.read("new.txt"), "IMPORTANT WORK\n");
        assert!(gr.is_untracked_path("new.txt"));
    }

    /// 无末尾换行旧文件只勾新增行：Index 必须是 `x\ny\n`，
    /// 不能被补丁粘成 `xy\n`。
    #[test]
    fn stage_added_line_after_no_newline_file_keeps_lines_separate() {
        let repo = TempRepo::new("nonewline");
        repo.write("f.txt", "x");
        repo.commit_all("init");
        repo.write("f.txt", "x\ny\n");
        let gr = GitRepo::open(repo.path()).unwrap();
        gr.stage_lines_fresh("f.txt", |diff| {
            select_by_file_lines(diff, &HashSet::new(), &HashSet::from([2usize]))
        })
        .unwrap();
        assert_eq!(repo.git_output(&["show", ":f.txt"]), "x\ny\n");
    }

    /// 路径含 glob 字符时只作用于字面文件，不波及同模式的其他文件。
    #[test]
    fn glob_characters_in_path_are_literal() {
        let repo = TempRepo::new("glob");
        repo.write("seed.txt", "seed\n");
        repo.commit_all("init");
        repo.write("a*.txt", "star\n");
        repo.write("ab.txt", "bee\n");
        let gr = GitRepo::open(repo.path()).unwrap();

        gr.stage_file("a*.txt").unwrap();
        let staged = repo.git_output(&["diff", "--cached", "--name-only"]);
        assert_eq!(staged.trim(), "a*.txt", "ab.txt 不得被 glob 波及暂存");
        assert!(gr.is_untracked_path("ab.txt"));

        // 预览 diff 同样只看字面文件。
        let d = gr.diff_file("ab.txt", false, 3).unwrap().unwrap();
        assert_eq!(d.new_path, "ab.txt");

        gr.unstage_file("a*.txt").unwrap();
        assert!(gr.is_untracked_path("a*.txt"));
        assert_eq!(repo.read("ab.txt"), "bee\n");
    }

    /// 空仓库未提交 Diff：SHA-1 与 SHA-256 对象格式都显示全部新增。
    #[test]
    fn empty_repo_uncommitted_diff_works_for_sha1_and_sha256() {
        for repo in [TempRepo::new("empty1"), TempRepo::new_sha256("empty256")] {
            repo.write("new.txt", "line1\nline2\n");
            let gr = GitRepo::open(repo.path()).unwrap();
            let d = gr
                .diff_file_uncommitted("new.txt", 3)
                .unwrap()
                .expect("uncommitted diff in empty repo");
            let adds: Vec<&str> = d
                .hunks
                .iter()
                .flat_map(|h| h.lines.iter())
                .filter(|l| l.kind == DiffLineKind::Add)
                .map(|l| l.content.as_str())
                .collect();
            assert_eq!(adds, vec!["line1", "line2"]);
            // 已暂存文件在空仓库同样走空树基准，不报错。
            gr.stage_file("new.txt").unwrap();
            let d = gr
                .diff_file_uncommitted("new.txt", 3)
                .unwrap()
                .expect("staged uncommitted diff in empty repo");
            assert!(d.has_changes());
        }
    }

    /// 事故回归：`rev-parse` 返回空路径时必须直接失败，绝不能回退到当前目录。
    ///
    /// 背景（真实发生过的破坏）：某版本里 `Command::spawn()` 的 stdio 未被接管，
    /// stdout 直接继承宿主进程终端，`rev-parse --show-toplevel` 的 stdout 于是
    /// 读成空串。而 `git -C ""` 的语义是「使用当前工作目录」，这让测试里所有
    /// `commit` / `switch` / `amend` 都作用到了开发者本人的仓库上，凭空造出
    /// 若干垃圾提交并移动了分支指针。
    ///
    /// 空根是**绝不该出现**的状态，因此用「立即报错」把它变成响亮的失败。
    #[test]
    fn empty_toplevel_is_rejected_instead_of_falling_back_to_cwd() {
        let dir = std::env::temp_dir().join(format!(
            "flint_core_emptyroot_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // 假 git：rev-parse 成功但**什么都不输出**（模拟 stdout 丢失）。
        let fake = dir.join("empty-git.sh");
        fs::write(&fake, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&fake).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&fake, perms).unwrap();
        }

        let res = GitRepo::open_with_git(&dir, fake.to_string_lossy().into_owned());
        assert!(
            matches!(res, Err(GitError::CommandFailed { .. })),
            "空仓库根必须被拒绝，实际: {res:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_non_repository_path() {
        let dir = std::env::temp_dir().join(format!("flint_core_notrepo_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let res = GitRepo::open(&dir);
        assert!(matches!(res, Err(GitError::CommandFailed { .. })));
        let _ = fs::remove_dir_all(&dir);
    }

    /// 写队列验证：并发写整文件时不会撞 `.git/index.lock`。
    ///
    /// 用 `stage_file` 而不是 `stage_lines`，因为行级暂存还涉及
    /// 「快照过期」这一层语义问题，见下一个测试。
    #[test]
    fn concurrent_writes_are_serialized_by_queue() {
        use crate::write_queue::RepoWriteQueue;
        use std::sync::Arc;

        let repo_dir = TempRepo::new("concurrent_files");
        repo_dir.write("seed.txt", "seed\n");
        repo_dir.commit_all("init");

        // 12 个互不相关的文件，各自独立暂存。
        for i in 0..12 {
            repo_dir.write(&format!("f{i}.txt"), &format!("content {i}\n"));
        }

        let queue = Arc::new(RepoWriteQueue::new());
        let base = GitRepo::open(repo_dir.path())
            .expect("open repo")
            .with_write_queue(queue.clone());

        let handles: Vec<_> = (0..12)
            .map(|i| {
                let repo = base.clone();
                std::thread::spawn(move || {
                    let path = format!("f{i}.txt");
                    repo.run_exclusive(|| {
                        repo.stage_file(&path)?;
                        Ok(())
                    })
                })
            })
            .collect();

        for h in handles {
            let res = h.join().expect("thread panicked");
            assert!(res.is_ok(), "并发写失败: {:?}", res.err());
        }

        let status = base.status().unwrap();
        let staged_count = status
            .entries
            .iter()
            .filter(|e| e.has_staged_changes())
            .count();
        assert_eq!(staged_count, 12, "12 个文件都应进入暂存区");
    }

    /// 这一条记录的是一个真实约束，不是缺陷：
    ///
    /// **行级暂存的补丁基于调用者手里的 Diff 快照。** 一旦 Index 被改动
    /// （哪怕只暂存了另一行），旧快照算出的补丁就可能对不上，git 报
    /// `patch does not apply`。写队列只能保证不撞 `index.lock`，
    /// 不能替调用方刷新快照。
    ///
    /// 因此 UI 侧的正确模式是：**在写锁内重新读取 Diff，再合成补丁**。
    /// 下面的测试同时验证「过期快照会被拒绝」与「重读后可以成功」。
    #[test]
    fn stale_diff_snapshot_is_rejected_and_refetch_succeeds() {
        use crate::write_queue::RepoWriteQueue;
        use std::sync::Arc;

        let repo_dir = TempRepo::new("stale");
        repo_dir.write("a.txt", "one\ntwo\nthree\n");
        repo_dir.commit_all("init");
        repo_dir.write("a.txt", "ONE\ntwo\nTHREE\n");

        let queue = Arc::new(RepoWriteQueue::new());
        let repo = GitRepo::open(repo_dir.path())
            .unwrap()
            .with_write_queue(queue);

        let stale = repo.diff_file("a.txt", false, 0).unwrap().unwrap();

        // 先暂存第一处改动。
        let mut first = crate::git::patch::LineSelection::new();
        first.insert(0, std::collections::HashSet::from([0usize]));
        repo.stage_lines(&stale, &first).unwrap();

        // 用同一份过期快照去暂存第二处改动：应当失败。
        let mut second = crate::git::patch::LineSelection::new();
        second.insert(0, std::collections::HashSet::from([2usize]));
        let stale_result = repo.stage_lines(&stale, &second);
        assert!(stale_result.is_err(), "过期快照应被 git 拒绝，实际却成功了");

        // 正确做法：用 stage_lines_fresh，在排他区内重读快照再合成补丁。
        let ok = repo.stage_lines_fresh("a.txt", |fresh| {
            let target = fresh
                .hunks
                .iter()
                .flat_map(|h| h.lines.iter())
                .find(|l| l.kind == crate::git::diff::DiffLineKind::Add && l.content == "THREE")
                .and_then(|l| l.new_lineno)
                .expect("locate THREE");
            crate::git::patch::select_by_file_lines(
                fresh,
                &std::collections::HashSet::new(),
                &std::collections::HashSet::from([target]),
            )
        });
        assert!(ok.is_ok(), "重读后应成功: {:?}", ok.err());
    }

    #[test]
    fn poll_interval_backs_off_and_caps() {
        assert_eq!(poll_interval(0), Duration::from_micros(250));
        assert_eq!(poll_interval(1), Duration::from_micros(500));
        assert_eq!(poll_interval(4), Duration::from_millis(4));
        assert_eq!(poll_interval(5), POLL_INTERVAL_MAX);
        assert_eq!(poll_interval(100), POLL_INTERVAL_MAX);
    }

    #[test]
    fn open_with_candidates_skips_missing_binaries() {
        let repo = TempRepo::new("open_candidates");
        let candidates = vec![
            "/nonexistent/flintedit-test-git".to_string(),
            "git".to_string(),
        ];
        let opened = GitRepo::open_with_candidates(&repo.dir, &candidates)
            .expect("missing first candidate must fall through to git");
        assert_eq!(opened.git_program(), "git");
    }

    #[test]
    fn open_with_candidates_does_not_retry_after_command_failure() {
        // 不是仓库时 git 已成功执行并返回失败：换候选重试只会把
        // CommandFailed 换成 NotFound，掩盖真实原因，必须立即返回。
        let dir = std::env::temp_dir().join(format!(
            "flint_core_not_repo_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create non-repo dir");
        let candidates = vec![
            "git".to_string(),
            "/nonexistent/flintedit-test-git".to_string(),
        ];
        let err = GitRepo::open_with_candidates(&dir, &candidates)
            .expect_err("non-repo directory must fail");
        assert!(
            matches!(err, GitError::CommandFailed { .. }),
            "expected CommandFailed, got {err:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_git_program_finds_a_working_binary() {
        let found = resolve_git_program(None);
        assert!(found.is_some(), "expected to locate a git binary");
    }

    /// CRLF 换行符文件的跨 Hunk 行级 Stage / Unstage 真实仓库往返。
    #[test]
    fn crlf_cross_hunk_line_stage_then_unstage_roundtrip() {
        let repo = TempRepo::new("crlf_roundtrip");
        // 固定关掉宿主机的 core.autocrlf（例如 input），保证仓库真实存储并输出 CRLF。
        repo.git(&["config", "core.autocrlf", "false"]);
        let base = (1..=10).map(|i| format!("line{i}\r\n")).collect::<String>();
        repo.write("win.txt", &base);
        repo.commit_all("init crlf");

        let modified = "line1\r\nline2_mod\r\nline3\r\nline4\r\nline5\r\nline6\r\nline7\r\nline8\r\nline9\r\nline9_extra\r\nline10\r\n";
        repo.write("win.txt", modified);

        let gr = GitRepo::open(repo.path()).unwrap();
        let wt = gr.diff_file("win.txt", false, 3).unwrap().unwrap();
        assert_eq!(wt.hunks.len(), 2);

        let target = wt
            .hunks
            .iter()
            .flat_map(|h| h.lines.iter())
            .find(|l| l.kind == DiffLineKind::Add && l.content == "line9_extra\r")
            .and_then(|l| l.new_lineno)
            .expect("locate CRLF added line");

        let sel = select_by_file_lines(&wt, &HashSet::new(), &HashSet::from([target]));
        gr.stage_lines(&wt, &sel).expect("stage CRLF single line");

        let staged = gr.diff_file("win.txt", true, 3).unwrap().unwrap();
        let staged_adds: Vec<&str> = staged
            .hunks
            .iter()
            .flat_map(|h| h.lines.iter())
            .filter(|l| l.kind == DiffLineKind::Add)
            .map(|l| l.content.as_str())
            .collect();
        assert_eq!(staged_adds, vec!["line9_extra\r"]);

        gr.unstage_lines(&staged, &select_entire_file(&staged))
            .expect("unstage CRLF line");
        assert!(gr.diff_file("win.txt", true, 3).unwrap().is_none());
    }

    /// 写一个「能通过 rev-parse、其它子命令都睡 `sleep_secs` 秒」的假 git。
    ///
    /// 为什么不直接 `sh -c 'sleep 5'`：`GitRepo::open_with_git` 会先跑
    /// `rev-parse --show-toplevel` 定位仓库根，假 git 必须让这一步成功返回，
    /// 之外的命令才进入「模拟挂死」分支。
    fn write_fake_git(dir: &Path, sleep_secs: u32) -> PathBuf {
        let path = dir.join("fake-git.sh");
        let script = format!(
            "#!/bin/sh\n\
             case \"$*\" in\n\
             *rev-parse*--show-toplevel*)\n\
             \tprintf '%s\\n' \"$FAKE_GIT_ROOT\"\n\
             \texit 0\n\
             \t;;\n\
             esac\n\
             sleep {sleep_secs}\n\
             exit 0\n",
        );
        fs::write(&path, script).expect("write fake git");
        // 必须可执行，否则 spawn 直接报 Permission denied，测不到超时路径。
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&path).expect("stat").permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&path, perms).expect("chmod");
        }
        path
    }

    /// 核心回归：网络/鉴权挂死时，命令必须在超时后返回 `Err(Timeout)`，
    /// 而不是一直等下去。这是「就不该让 push 把写队列锁死」的第一道防线。
    #[test]
    fn hanging_command_returns_timeout_error() {
        let repo_dir = TempRepo::new("timeout_hang");
        let fake = write_fake_git(repo_dir.path(), 5);

        // 把假 git 的 rev-parse 指向真实仓库根，让它能成功「打开」。
        std::env::set_var("FAKE_GIT_ROOT", repo_dir.path());
        let repo = GitRepo::open_with_git(repo_dir.path(), fake.to_string_lossy().into_owned())
            .expect("fake git should satisfy rev-parse")
            .with_timeout(Duration::from_millis(200));

        let started = std::time::Instant::now();
        let res = repo.run_logged(&["push"]);
        let elapsed = started.elapsed();

        match res {
            Err(GitError::Timeout {
                command,
                timeout_ms,
                stderr,
            }) => {
                assert!(command.contains("push"), "命令描述应包含子命令: {command}");
                assert_eq!(timeout_ms, 200, "应回显实际生效的超时");
                let _ = stderr; // 假 git 不产出 stderr，这里只要求字段存在。
            }
            other => panic!("应返回 Timeout 错误，实际: {other:?}"),
        }

        // 5 秒的 sleep 必须在 200ms 量级被砍断；给足调度余量但远小于 5 秒。
        assert!(
            elapsed < Duration::from_secs(2),
            "超时未生效，耗时 {elapsed:?}"
        );
    }

    /// 超时后写队列必须能立刻再用（不残留锁）。
    ///
    /// 这条对应一个真实风险：一个挂死的 `push` 若在
    /// `run_exclusive` 里返回 `Ok(success:false)`，锁会被释放但语义上仍算「正常」，
    /// 调用方可能继续排队等待；返回 `Err` 并让排他区退出才是正确解锁路径。
    #[test]
    fn timeout_releases_write_queue_for_immediate_reuse() {
        let repo_dir = TempRepo::new("timeout_unlock");
        let fake = write_fake_git(repo_dir.path(), 5);
        std::env::set_var("FAKE_GIT_ROOT", repo_dir.path());

        let queue = Arc::new(RepoWriteQueue::new());
        let repo = GitRepo::open_with_git(repo_dir.path(), fake.to_string_lossy().into_owned())
            .expect("open with fake git")
            .with_timeout(Duration::from_millis(150))
            .with_write_queue(queue.clone());

        // 在排他区内执行会挂死的命令，预期超时返回 Err。
        let res = repo.run_exclusive(|| repo.run_logged(&["fetch"]).map(|_| ()));
        assert!(
            matches!(res, Err(GitError::Timeout { .. })),
            "排他区内超时应返回 Timeout，实际: {res:?}"
        );

        // 立即再次获取同一仓库的写锁：若上一把锁没释放，这里会永久阻塞，
        // 测试整体超时失败（这也是最直观的「不残留锁」证据）。
        let started = std::time::Instant::now();
        let got = queue.with_write(&repo.root().to_string_lossy(), || Ok(7));
        assert_eq!(got.unwrap(), 7, "超时后应立即重新取得写锁");
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "重新获取写锁耗时过长，疑似未释放: {:?}",
            started.elapsed()
        );
    }

    /// 非交互环境变量必须真的注入到每个 git 子进程里。
    ///
    /// 直接断言 `Command::get_envs()`，比「跑一个回显脚本」更精确：
    /// 能验证到「构造出的命令」这一层，不依赖具体某个子命令的参数拼接。
    #[test]
    fn git_command_injects_noninteractive_env() {
        let repo_dir = TempRepo::new("env_inject");
        let repo = GitRepo::open(repo_dir.path()).expect("open repo");
        let cmd = repo.git_command();

        let envs: std::collections::HashMap<String, Option<String>> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();

        assert_eq!(
            envs.get("GIT_TERMINAL_PROMPT"),
            Some(&Some("0".to_string())),
            "必须禁止 git 在终端索要凭据"
        );
        assert_eq!(envs.get("GIT_ASKPASS"), Some(&Some("echo".to_string())));
        assert_eq!(
            envs.get("GCM_INTERACTIVE"),
            Some(&Some("never".to_string()))
        );
        assert_eq!(envs.get("SSH_ASKPASS"), Some(&Some("echo".to_string())));
    }

    /// 端到端验证：假 git 把 `$GIT_TERMINAL_PROMPT` 回显到 stdout，
    /// 证明环境变量真的传到了子进程，而不只是躺在 `Command` 结构里。
    #[test]
    fn env_vars_reach_the_child_process() {
        let repo_dir = TempRepo::new("env_child");
        let path = repo_dir.path().join("echo-git.sh");
        // 回显环境变量后成功退出，等价于「一条什么都不做的 git 命令」。
        fs::write(
            &path,
            "#!/bin/sh\n\
             case \"$*\" in\n\
             *rev-parse*--show-toplevel*) printf '%s\\n' \"$FAKE_GIT_ROOT\"; exit 0 ;;\n\
             esac\n\
             printf 'PROMPT=%s_ASKPASS=%s_GCM=%s' \"$GIT_TERMINAL_PROMPT\" \"$GIT_ASKPASS\" \"$GCM_INTERACTIVE\"\n\
             exit 0\n",
        )
        .expect("write echo git");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&path, perms).unwrap();
        }

        std::env::set_var("FAKE_GIT_ROOT", repo_dir.path());
        let repo = GitRepo::open_with_git(repo_dir.path(), path.to_string_lossy().into_owned())
            .expect("open with echo git");

        let out = repo.run_logged(&["status"]).expect("run echo git");
        assert!(out.success);
        assert_eq!(out.stdout, "PROMPT=0_ASKPASS=echo_GCM=never");
    }

    /// CRLF 跨 Hunk **多行**选择：同时选中 Hunk0 与 Hunk1 各一行。
    ///
    /// 现有 `crlf_cross_hunk_line_stage_then_unstage_roundtrip` 只覆盖
    /// 「单行暂存 + 整文件 unstage」，无法暴露「两个 Hunk 的累积偏移同时参与
    /// 计算」时的 CR 丢失与行号漂移。这里一次选中两个 Hunk 的行，确保
    /// `cumulative_delta` 在两处都生效后仍然字节精确。
    #[test]
    fn crlf_multi_hunk_multi_line_stage_keeps_exact_lines() {
        let repo = TempRepo::new("crlf_multi");
        repo.git(&["config", "core.autocrlf", "false"]);
        let base = (1..=12).map(|i| format!("line{i}\r\n")).collect::<String>();
        repo.write("win.txt", &base);
        repo.commit_all("init crlf");

        // 两处彼此分离的改动，中间隔够多行以确保拆成两个 Hunk：
        // Hunk0 在第 2 行后插入，Hunk1 在第 11 行后插入。
        let modified = "line1\r\nline2\r\nADD_A\r\nline3\r\nline4\r\nline5\r\nline6\r\nline7\r\nline8\r\nline9\r\nline10\r\nline11\r\nADD_B\r\nline12\r\n";
        repo.write("win.txt", modified);

        let gr = GitRepo::open(repo.path()).unwrap();
        let wt = gr
            .diff_file("win.txt", false, 3)
            .unwrap()
            .expect("worktree diff");
        assert_eq!(wt.hunks.len(), 2, "应拆成两个 Hunk");

        // 分别取 Hunk0 与 Hunk1 的目标新增行（新文件行号）。
        let pick = |content: &str| {
            wt.hunks
                .iter()
                .flat_map(|h| h.lines.iter())
                .find(|l| l.kind == DiffLineKind::Add && l.content == content)
                .and_then(|l| l.new_lineno)
                .unwrap_or_else(|| panic!("找不到新增行 {content:?}"))
        };
        let line_a = pick("ADD_A\r");
        let line_b = pick("ADD_B\r");

        // 断言两行确实落在不同 Hunk，否则这个测试就退化成了单 Hunk 用例。
        let hunk_of = |lineno: usize| {
            wt.hunks
                .iter()
                .find(|h| {
                    h.lines
                        .iter()
                        .any(|l| l.new_lineno == Some(lineno) && l.kind == DiffLineKind::Add)
                })
                .map(|h| h.index)
                .expect("定位 Hunk")
        };
        assert_ne!(hunk_of(line_a), hunk_of(line_b), "两行应分属不同 Hunk");

        let sel = select_by_file_lines(&wt, &HashSet::new(), &HashSet::from([line_a, line_b]));
        gr.stage_lines_fresh("win.txt", |_| sel.clone())
            .expect("跨 Hunk 暂存两行");

        // `git diff --cached` 必须恰好包含这两行，且都带 `\r`。
        let staged = gr
            .diff_file("win.txt", true, 3)
            .unwrap()
            .expect("staged diff");
        let staged_adds: Vec<&str> = staged
            .hunks
            .iter()
            .flat_map(|h| h.lines.iter())
            .filter(|l| l.kind == DiffLineKind::Add)
            .map(|l| l.content.as_str())
            .collect();
        assert_eq!(
            staged_adds,
            vec!["ADD_A\r", "ADD_B\r"],
            "暂存区应恰好是这两行且保留 CR"
        );
        // 未暂存部分应只剩下原文件内容，没有任何新增行。
        let remaining = gr.diff_file("win.txt", false, 3).unwrap();
        if let Some(rem) = remaining {
            let rem_adds = rem
                .hunks
                .iter()
                .flat_map(|h| h.lines.iter())
                .filter(|l| l.kind == DiffLineKind::Add)
                .count();
            assert_eq!(rem_adds, 0, "工作区不应还有未暂存的新增行");
        }

        // Unstage 后 index 回到 HEAD 状态。
        gr.unstage_lines(&staged, &select_entire_file(&staged))
            .expect("unstage 全部");
        assert!(gr.diff_file("win.txt", true, 3).unwrap().is_none());
    }

    /// Unstage 后工作区文件必须**字节级**还原，CRLF 一个字节都不能少。
    ///
    /// 用 `fs::read` 直接比对字节而不是读成 String 再比：后者会把
    /// `\r\n` 与 `\n` 的差异藏进 `to_string` 的宽松比较里，
    /// 而「CRLF 被静默改写成 LF」正是这类测试要抓的核心缺陷。
    #[test]
    fn crlf_unstage_restores_worktree_bytes_exactly() {
        let repo = TempRepo::new("crlf_bytes");
        repo.git(&["config", "core.autocrlf", "false"]);
        let base = (1..=10).map(|i| format!("line{i}\r\n")).collect::<String>();
        repo.write("win.txt", &base);
        repo.commit_all("init crlf");

        let modified = "line1\r\nline2_mod\r\nline3\r\nline4\r\nline5\r\nline6\r\nline7\r\nline8\r\nline9\r\nline9_extra\r\nline10\r\n";
        repo.write("win.txt", modified);
        // 工作区在修改后的真实字节，作为对照基准。
        let worktree_bytes = fs::read(repo.path().join("win.txt")).unwrap();
        assert_eq!(worktree_bytes, modified.as_bytes());

        let gr = GitRepo::open(repo.path()).unwrap();
        let wt = gr.diff_file("win.txt", false, 3).unwrap().unwrap();

        // 暂存 Hunk1 的那一行，再整体 unstage。
        let target = wt
            .hunks
            .iter()
            .flat_map(|h| h.lines.iter())
            .find(|l| l.kind == DiffLineKind::Add && l.content == "line9_extra\r")
            .and_then(|l| l.new_lineno)
            .expect("定位 CRLF 新增行");
        let sel = select_by_file_lines(&wt, &HashSet::new(), &HashSet::from([target]));
        gr.stage_lines(&wt, &sel).expect("暂存单行");

        let staged = gr
            .diff_file("win.txt", true, 3)
            .unwrap()
            .expect("staged diff");
        gr.unstage_lines(&staged, &select_entire_file(&staged))
            .expect("unstage");

        // 关键断言：工作区字节必须与暂存前完全一致（含每一个 \r\n）。
        let after = fs::read(repo.path().join("win.txt")).unwrap();
        assert_eq!(
            after, worktree_bytes,
            "unstage 不得改动工作区字节（期望 CRLF 原样保留）"
        );
        // 再显式检查一次：每个 LF 都必须紧跟在 CR 之后，即没有哪一行被降级成裸 LF。
        // 这是「CRLF 被静默改写」最直接的判据 —— 只比对总字节数会漏掉
        // 「CR 数量对但错位」这种更隐蔽的损坏。
        let cr_count = after.iter().filter(|b| **b == b'\r').count();
        let lf_count = after.iter().filter(|b| **b == b'\n').count();
        assert_eq!(
            cr_count, lf_count,
            "每个 LF 前都应有 CR，实际 CR={cr_count} LF={lf_count}"
        );
        let bare_lf = after
            .windows(2)
            .filter(|w| w[1] == b'\n' && w[0] != b'\r')
            .count();
        assert_eq!(bare_lf, 0, "不应存在裸 LF（CRLF 被降级的证据）");
    }

    /// CRLF **且**无末尾换行符的组合：补丁合成的两个经典陷阱叠加。
    ///
    /// 无末尾换行会让 `\ No newline at end of file` 标记与 `\r` 同时出现在
    /// Hunk 体里，行号与标记任一处理不当都会产出对不上的补丁。
    #[test]
    fn crlf_without_trailing_newline_roundtrips() {
        let repo = TempRepo::new("crlf_nonewline");
        repo.git(&["config", "core.autocrlf", "false"]);
        // 注意：最后一行没有 `\r\n`，前两行有。
        repo.write("w.txt", "alpha\r\nbeta\r\ngamma\r\ndelta");
        repo.commit_all("init crlf no trailing newline");

        repo.write("w.txt", "alpha\r\nBETA\r\ngamma\r\ndelta");
        let modified_bytes = fs::read(repo.path().join("w.txt")).unwrap();

        let gr = GitRepo::open(repo.path()).unwrap();
        let wt = gr
            .diff_file("w.txt", false, 3)
            .unwrap()
            .expect("worktree diff");

        // 无末尾换行应在 diff 里被标记出来。
        assert!(
            wt.hunks
                .iter()
                .flat_map(|h| h.lines.iter())
                .any(|l| l.no_newline),
            "diff 应标记缺失的末尾换行"
        );

        // 只暂存 `beta -> BETA` 这个替换对（删除行 + 新增行）。
        let sel = select_by_file_lines(
            &wt,
            &HashSet::from([2usize]), // 旧文件第 2 行 = "-beta\r"
            &HashSet::new(),
        );
        let add_lineno = wt
            .hunks
            .iter()
            .flat_map(|h| h.lines.iter())
            .find(|l| l.kind == DiffLineKind::Add && l.content == "BETA\r")
            .and_then(|l| l.new_lineno)
            .expect("定位新增行");
        let mut sel = sel;
        for (hunk, lines) in
            select_by_file_lines(&wt, &HashSet::new(), &HashSet::from([add_lineno]))
        {
            sel.entry(hunk).or_default().extend(lines);
        }

        gr.stage_lines(&wt, &sel)
            .expect("暂存 CRLF 无尾换行的替换对");

        let staged = gr
            .diff_file("w.txt", true, 3)
            .unwrap()
            .expect("staged diff");
        let deletes: Vec<&str> = staged
            .hunks
            .iter()
            .flat_map(|h| h.lines.iter())
            .filter(|l| l.kind == DiffLineKind::Delete)
            .map(|l| l.content.as_str())
            .collect();
        let adds: Vec<&str> = staged
            .hunks
            .iter()
            .flat_map(|h| h.lines.iter())
            .filter(|l| l.kind == DiffLineKind::Add)
            .map(|l| l.content.as_str())
            .collect();
        assert_eq!(deletes, vec!["beta\r"], "删除行应保留 CR");
        assert_eq!(adds, vec!["BETA\r"], "新增行应保留 CR");

        // unstage 后工作区字节完全还原。
        gr.unstage_lines(&staged, &select_entire_file(&staged))
            .expect("unstage");
        let after = fs::read(repo.path().join("w.txt")).unwrap();
        assert_eq!(after, modified_bytes, "工作区字节应原样保留");
        assert!(!after.ends_with(b"\n"), "末尾换行符缺失这一性质必须保持");
    }

    #[test]
    fn partial_stage_deleted_file_succeeds() {
        let repo = TempRepo::new("partial_del");
        repo.write("gone.txt", "one\ntwo\nthree\n");
        repo.commit_all("init");
        fs::remove_file(repo.path().join("gone.txt")).unwrap();

        let gr = GitRepo::open(repo.path()).unwrap();
        let wt = gr.diff_file("gone.txt", false, 3).unwrap().unwrap();
        let sel = select_by_file_lines(&wt, &HashSet::from([1usize, 2usize]), &HashSet::new());
        gr.stage_lines(&wt, &sel).expect("partial stage deletion");

        let staged = gr.diff_file("gone.txt", true, 3).unwrap().unwrap();
        assert_eq!(staged.stats(), (0, 2));
        let remaining = gr.diff_file("gone.txt", false, 3).unwrap().unwrap();
        assert_eq!(remaining.stats(), (0, 1));
    }

    /// 内存文本与 Index 基准的实时 Diff。
    ///
    /// 这条是 Diff 右侧「原地编辑」的地基：用户在文本框里敲字，界面要立刻
    /// 看到「以 Index 为基准」的变化，而**绝不能**先把内容写进工作区再看
    /// `git diff` —— 那是「边打字边改用户的文件」，一次误触就是数据损坏。
    #[test]
    fn diff_index_against_text_computes_diff_without_touching_worktree() {
        let repo = TempRepo::new("diff_mem");
        repo.write("demo.txt", "line1\nline2\nline3\n");
        repo.commit_all("init");

        let gr = GitRepo::open(repo.path()).unwrap();
        let diff = gr
            .diff_index_against_text("demo.txt", "line1\nline2_edited\nline3\n")
            .unwrap()
            .expect("should produce a FileDiff");

        assert_eq!(diff.hunks.len(), 1);
        let deletes: Vec<&str> = diff.hunks[0]
            .lines
            .iter()
            .filter(|l| l.kind == DiffLineKind::Delete)
            .map(|l| l.content.as_str())
            .collect();
        let adds: Vec<&str> = diff.hunks[0]
            .lines
            .iter()
            .filter(|l| l.kind == DiffLineKind::Add)
            .map(|l| l.content.as_str())
            .collect();
        assert_eq!(deletes, vec!["line2"]);
        assert_eq!(adds, vec!["line2_edited"]);
        assert_eq!(
            fs::read_to_string(repo.path().join("demo.txt")).unwrap(),
            "line1\nline2\nline3\n",
            "worktree file on disk must remain untouched"
        );
    }

    /// `read_index_blob` 在文件未进入 Index 时应返回 `Ok(None)`，
    /// 而不是把 git 的「不存在」当成真实故障抛错。
    #[test]
    fn read_index_blob_returns_none_for_untracked_file() {
        let repo = TempRepo::new("index_blob");
        repo.write("tracked.txt", "hello\n");
        repo.commit_all("init");
        repo.write("untracked.txt", "nope\n");

        let gr = GitRepo::open(repo.path()).unwrap();
        assert_eq!(
            gr.read_index_blob("tracked.txt").unwrap().as_deref(),
            Some(b"hello\n".as_ref()),
            "已跟踪文件应读到 Index 内容"
        );
        assert!(
            gr.read_index_blob("untracked.txt").unwrap().is_none(),
            "未入 Index 的文件应返回 None"
        );
    }

    /// 内存文本与 Index 完全一致时必须返回 `None`（没有差异），
    /// 否则编辑框里「什么都没改」也会画出一份空 Diff。
    #[test]
    fn diff_index_against_text_returns_none_when_identical() {
        let repo = TempRepo::new("diff_mem_same");
        repo.write("same.txt", "alpha\nbeta\n");
        repo.commit_all("init");

        let gr = GitRepo::open(repo.path()).unwrap();
        assert!(
            gr.diff_index_against_text("same.txt", "alpha\nbeta\n")
                .unwrap()
                .is_none(),
            "内容未变时不应产生 Diff"
        );
    }

    /// 未被跟踪的文件没有 Index 基准，其编辑内容应表现为「整文件新增」。
    #[test]
    fn diff_index_against_text_treats_missing_base_as_empty() {
        let repo = TempRepo::new("diff_mem_new");
        repo.write("seed.txt", "seed\n");
        repo.commit_all("init");

        let gr = GitRepo::open(repo.path()).unwrap();
        let diff = gr
            .diff_index_against_text("fresh.txt", "brand new\n")
            .unwrap()
            .expect("未跟踪文件的编辑内容应产生 Diff");
        assert_eq!(diff.stats(), (1, 0), "应只有 1 行新增、0 行删除");
        assert!(
            !repo.path().join("fresh.txt").exists(),
            "内存 Diff 不得在工作区落文件"
        );
        assert!(
            diff.raw_headers
                .iter()
                .any(|h| h == "diff --git a/fresh.txt b/fresh.txt"),
            "raw_headers 必须重写为仓库相对路径: {:?}",
            diff.raw_headers
        );
        assert!(
            diff.raw_headers
                .iter()
                .all(|h| !h.contains("flint_memdiff_")),
            "raw_headers 不得残留临时文件路径: {:?}",
            diff.raw_headers
        );
    }
}
