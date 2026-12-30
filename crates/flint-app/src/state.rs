//! 仓库状态存储、后台调度与写队列封装。
//!
//! 这一层是「并发模型与数据流」的落点。三条不可协商的约束：
//!
//! 1. **I/O 与 git CLI 绝不上主线程**。所有读操作走
//!    `cx.background_executor().spawn(..)`，写操作走 `RepoWriteQueue`。
//! 2. **单调 `request_id` 丢弃过期结果**。用户快速切换文件时，先发出的
//!    `diff_file` 可能后返回；没有序号就会把旧内容盖在新内容上。
//!    三类查询（状态 / Diff / 文件读取）各有一个独立计数器，互不排队。
//! 3. **写后自动刷新**。`RepoWriteQueue` 每完成一个写任务就触发一次
//!    合并后的 `refresh_status_and_active_diff()`，不依赖 watcher 的延迟回调。
//!    外部 `git checkout` 由 watcher 兜底，两条路径共用同一套刷新逻辑。

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use flint_core::binary::{BinaryCompare, BinarySide};
use flint_core::git::actions::{BranchEntry, CommandOutcome};
use flint_core::git::align::{align_file_diff, AlignedDiffRow};
use flint_core::git::blame::BlameLine;
use flint_core::git::diff::FileDiff;
use flint_core::git::history::{CommitDetail, HistoryPage};
use flint_core::git::merge::MergeFile;
use flint_core::git::patch::{
    build_partial_patch, select_by_file_lines, select_entire_file, select_entire_hunk,
    PatchDirection,
};
use flint_core::git::push::PullStrategy;
use flint_core::git::repo::{RollbackOutcome, RollbackScope, RollbackTarget};
use flint_core::literal_pathspec;

/// 原子写用户文件：同目录唯一临时文件写满并 sync 后 rename 覆盖。
///
/// 直接 `fs::write` 在崩溃/磁盘满/断电时会留下空文件或半截文件；
/// rename 是原子替换，失败时原文件保持完整。保留原文件权限
/// （如可执行脚本的 +x）；目标是符号链接时退回原地写入，
/// 避免把链接替换成普通文件。
pub(crate) fn write_file_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return std::fs::write(path, bytes);
        }
    }
    let permissions = std::fs::metadata(path).ok().map(|m| m.permissions());
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => std::path::PathBuf::from("."),
    };
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
    let write_tmp = || -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(bytes)?;
        if let Some(perms) = permissions {
            file.set_permissions(perms)?;
        }
        file.sync_all()
    };
    if let Err(e) = write_tmp() {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// 单文件 Diff 的三种视图口径。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiffScope {
    /// 工作区与 HEAD（暂存 + 未暂存合并），只读核对用。
    Uncommitted,
    /// 工作区与 Index（可 Stage / Discard）。
    #[default]
    Unstaged,
    /// Index 与 HEAD（可 Unstage）。
    Staged,
}

impl DiffScope {
    pub fn label(self) -> &'static str {
        match self {
            DiffScope::Uncommitted => crate::i18n::tr("Uncommitted", "未提交"),
            DiffScope::Unstaged => crate::i18n::tr("Unstaged", "未暂存"),
            DiffScope::Staged => crate::i18n::tr("Staged", "已暂存"),
        }
    }
    pub fn empty_text(self) -> &'static str {
        match self {
            DiffScope::Uncommitted => crate::i18n::tr(
                "No uncommitted changes in this file",
                "该文件暂无未提交差异",
            ),
            DiffScope::Unstaged => crate::i18n::tr(
                "No unstaged changes in this file",
                "该文件工作区暂无未暂存差异",
            ),
            DiffScope::Staged => {
                crate::i18n::tr("No staged changes in this file", "该文件暂无已暂存差异")
            }
        }
    }
    pub const ALL: [DiffScope; 3] = [
        DiffScope::Uncommitted,
        DiffScope::Unstaged,
        DiffScope::Staged,
    ];
}
use flint_core::git::stash::StashEntry;
use flint_core::git::status::{FileStatusEntry, RepoStatus};
use flint_core::text::encoding::{DecodedText, EncodingChoice, LargeFileGuard, LineEnding};
use flint_core::Result as CoreResult;
use flint_core::{GitError, GitRepo, RepoWriteQueue};

use crate::ui_kit::*;

/// 三类异步查询各自的序号发生器。
///
/// 分开计数而不是共用一个：用户切换文件（Diff 查询）和切分支（状态查询）
/// 是两条独立流水线，共用一个计数器会让后发的状态刷新无谓地作废先发的 Diff。
#[derive(Debug, Default)]
pub struct RequestIds {
    status: AtomicU64,
    diff: AtomicU64,
    file: AtomicU64,
    commit_diffs: AtomicU64,
}

impl RequestIds {
    pub fn next_status(&self) -> u64 {
        self.status.fetch_add(1, Ordering::SeqCst) + 1
    }
    pub fn next_diff(&self) -> u64 {
        self.diff.fetch_add(1, Ordering::SeqCst) + 1
    }
    pub fn next_file(&self) -> u64 {
        self.file.fetch_add(1, Ordering::SeqCst) + 1
    }
    pub fn next_commit_diffs(&self) -> u64 {
        self.commit_diffs.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// 该序号是否仍是当前最新的。
    ///
    /// 序号单调递增，当前值即最新；任何更小的值均已过期。
    pub fn is_current_status(&self, id: u64) -> bool {
        self.status.load(Ordering::SeqCst) == id
    }
    pub fn is_current_diff(&self, id: u64) -> bool {
        self.diff.load(Ordering::SeqCst) == id
    }
    pub fn is_current_file(&self, id: u64) -> bool {
        self.file.load(Ordering::SeqCst) == id
    }
    pub fn is_current_commit_diffs(&self, id: u64) -> bool {
        self.commit_diffs.load(Ordering::SeqCst) == id
    }
}

/// `RepoStore` 向工作台广播的非状态数据事件（命令日志、操作反馈 Toast）。
#[derive(Debug, Clone)]
pub enum RepoEvent {
    CommandFinished(CommandOutcome),
    /// 操作反馈提示：文案 + 语义类别（状态栏据此上色）。
    Toast(String, crate::workbench::status_bar::ToastKind),
    MergeFailed(String),
    /// 同步操作（Pull）停在冲突态：工作台弹冲突文件列表，
    /// 点「解决…」进三方合并。`source` 是动作名（Pull）。
    ConflictsDetected {
        source: String,
        paths: Vec<String>,
    },
    /// 整文件回滚已落地：工作台据此重载已打开文件 / 关闭已删
    /// 文件的 Tab 并清 Diff 草稿，避免旧 buffer 保存时把回滚
    /// 结果覆盖回去。`restored` 重载，`deleted` 关 Tab。
    FilesRolledBack {
        restored: Vec<String>,
        deleted: Vec<String>,
    },
}

impl RepoEvent {
    /// 成功完成类提示（绿色语义）。
    pub fn toast_success(msg: impl Into<String>) -> Self {
        Self::Toast(msg.into(), crate::workbench::status_bar::ToastKind::Success)
    }

    /// 失败类提示（红色语义）。
    pub fn toast_error(msg: impl Into<String>) -> Self {
        Self::Toast(msg.into(), crate::workbench::status_bar::ToastKind::Error)
    }

    /// 可恢复阻断类提示（黄色语义）。
    pub fn toast_warning(msg: impl Into<String>) -> Self {
        Self::Toast(msg.into(), crate::workbench::status_bar::ToastKind::Warning)
    }

    /// 中性信息类提示。
    pub fn toast_info(msg: impl Into<String>) -> Self {
        Self::Toast(msg.into(), crate::workbench::status_bar::ToastKind::Info)
    }
}

/// 远程同步动作种类。同一时刻只允许一个在飞（见
/// `RepoStore::try_begin_sync`）：Fetch/Pull/Push 都是联网长操作，
/// 重复触发只会排队重复执行同一命令，还让用户以为第一次没生效。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncKind {
    Fetch,
    Pull,
    Push,
}

impl SyncKind {
    /// 动作名（按钮文案与重复触发提示共用）。
    pub fn label(self) -> &'static str {
        match self {
            SyncKind::Fetch => "Fetch",
            SyncKind::Pull => "Pull",
            SyncKind::Push => "Push",
        }
    }
}

impl EventEmitter<RepoEvent> for RepoStore {}

/// 一个已打开的仓库及其派生视图状态。
///
/// `repo` 是 `Option` 而不是裸 `GitRepo`：应用启动时还没有仓库可开
/// （用户尚未选目录），但三栏布局必须先画出来。让 `RepoStore` 支持
/// 「空的仓库槽」比让每个面板都持有 `Option<Entity<RepoStore>>` 简单得多——
/// 后者会让每一处 `update` 都多一层 `if let`。
pub struct RepoStore {
    /// 内核门面。已挂上共享写队列；未打开仓库时为 `None`。
    repo: Option<GitRepo>,
    /// 仓库根路径（canonicalize 后），作为写队列分区键与会话目录键。
    root_key: String,

    ids: Arc<RequestIds>,

    /// 最新一次成功读取的状态。
    pub status: Option<Arc<RepoStatus>>,
    /// 状态更新代数（每次 status 刷新递增），供订阅方判断变更。
    pub status_generation: u64,
    /// 最近一次状态读取的错误（仓库被外部删除、git 不可用等）。
    pub status_error: Option<String>,
    /// 当前在 Diff 视图里展示的文件（仓库相对路径）。
    pub active_path: Option<String>,
    /// 当前 Diff 视图口径（Uncommitted / Unstaged / Staged）。
    pub diff_scope: DiffScope,
    /// `active_path` 的工作区 Diff（未暂存侧）。
    pub worktree_diff: Option<Arc<Vec<AlignedDiffRow>>>,
    /// `active_path` 的暂存区 Diff（已暂存侧）。
    pub staged_diff: Option<Arc<Vec<AlignedDiffRow>>>,
    /// `active_path` 的原始 `FileDiff`，行级勾选与补丁合成都需要它。
    pub active_file_diff: Option<Arc<FileDiff>>,
    pub diff_error: Option<String>,
    /// 该文件的 Index 侧 Diff（已暂存），供 Unstage 使用。
    pub staged_file_diff: Option<Arc<FileDiff>>,
    /// 二进制 Diff 对比（工作区侧：旧为 Index、新为工作区文件）。
    pub worktree_binary_compare: Option<Arc<BinaryCompare>>,
    /// 二进制 Diff 对比（暂存侧：旧为 HEAD、新为 Index）。
    pub staged_binary_compare: Option<Arc<BinaryCompare>>,
    /// `active_path` 的未提交 Diff（工作区 vs HEAD）。
    pub uncommitted_diff: Option<Arc<Vec<AlignedDiffRow>>>,
    pub uncommitted_file_diff: Option<Arc<FileDiff>>,
    /// 二进制 Diff 对比（未提交侧：旧为 HEAD、新为工作区文件）。
    pub uncommitted_binary_compare: Option<Arc<BinaryCompare>>,
    /// Diff 更新代数（每次 diff 刷新递增）。
    pub diff_generation: u64,

    /// 分支列表（已按最近切换 → 最近更新排序），分支弹窗与
    /// Commit 面板的分支下拉用。
    pub branches: Vec<BranchEntry>,
    /// 本仓库最近切换过的分支名（最新在前），分支列表排序第一键。
    /// `None` 表示尚未从盘上加载；首次 `refresh_branches` 回填。
    branch_history: Option<Vec<String>>,
    /// 标签列表，TagDialog 用。首次打开弹窗时才拉取。
    pub tags: Vec<flint_core::TagInfo>,
    /// 远端列表，PushDialog 的远端选择用。
    pub remotes: Vec<flint_core::RemoteInfo>,
    /// Push 预览结果。`None` 表示尚未计算或已失效。
    pub push_preview: Option<Arc<flint_core::PushPreview>>,
    /// 当前 `push_preview` 是否来自显式联网 `fetch` 刷新。
    pub push_preview_refreshed: bool,
    /// Commit 消息草稿。
    pub commit_draft: String,
    /// 是否 Amend 模式。
    pub amend_mode: bool,
    /// 最近一条提交的完整信息（Amend 回填用）。
    ///
    /// 后台异步加载并缓存：勾选 Amend 时面板要同步回填输入框，
    /// 不能在点击回调里同步跑 `git log`（主线程禁 I/O）。
    /// 无提交（空仓库）或尚未加载时为 `None`。
    pub last_commit_message: Option<String>,
    /// 最近提交信息（新到旧、去重），提交信息历史复用列表用。
    /// 与 `last_commit_message` 同一次 `git log` 加载。
    pub commit_message_history: Vec<String>,
    /// 是否 `commit -a`。
    pub commit_all: bool,

    /// 状态栏：当前文件编码与换行符。
    pub active_encoding: Option<String>,
    pub active_line_ending: Option<&'static str>,
    /// 是否处于大文件降级模式。
    pub large_file_mode: bool,

    /// 回滚安全网：最近 20 次行级/文件级回滚的反向恢复补丁。
    pub undo_ring: UndoRing,

    /// Commit 拓扑图的历史数据（全量，未过滤）。
    pub history_page: HistoryPage,
    /// 历史更新代数（每次全量/单文件历史加载或追加递增）。
    pub history_generation: u64,
    /// 历史是否已加载过（避免重复拉取）。
    pub history_loaded: bool,
    /// 当前选中提交的变更文件列表。
    pub commit_diffs: Arc<Vec<FileDiff>>,
    /// 当前选中提交的完整详情（作者/日期/完整信息），与变更列表同批加载。
    pub commit_detail: Option<CommitDetail>,
    /// 提交变更列表更新代数。
    pub commit_diffs_generation: u64,
    /// Stash 列表。
    pub stashes: Vec<StashEntry>,
    /// Stash 预览 Diff 列表及更新代数。
    pub stash_diffs: Arc<Vec<FileDiff>>,
    pub stash_diff_generation: u64,
    /// 当前打开解决冲突的文件。
    pub merge_file: Option<MergeFile>,
    /// 冲突文件更新代数。
    pub merge_generation: u64,
    /// 当前 Tab 的逐行 blame 数据（`ToggleBlame` 后填充）。
    pub blame_lines: Arc<Vec<BlameLine>>,
    /// 当前 `blame_lines` 对应的文件相对路径。
    pub blame_path: Option<String>,
    /// Blame 更新代数。
    pub blame_generation: u64,

    /// 是否正在加载状态（用于状态栏进度提示）。
    pub loading_status: bool,
    /// 写队列里还有多少个待执行任务。>0 时禁止并发写提示。
    pub pending_writes: usize,
    /// 正在执行的远程同步动作；`None` 表示空闲。顶栏同步按钮
    /// 据此禁用并显示进行中状态，重复点击在入口被拦截。
    pub sync_in_flight: Option<SyncKind>,
}

/// 提交被拒绝的原因。
///
/// 用枚举而不是 `String`：调用方（UI）需要按原因决定展示方式 —— 有的要引导
/// 用户去 Continue/Abort，有的只是提示「先解决冲突」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitBlocked {
    /// 正在 rebase：普通提交会产生游离 HEAD 提交，破坏变基的线性历史。
    DuringRebase,
    /// 有正在进行中的操作（merge/cherry-pick/revert），且 amend 会改写
    /// 一条与当前操作无关的历史提交。
    AmendDuringOperation,
    /// 存在未解决的冲突文件，git 本身也会拒绝提交。
    UnmergedConflicts,
}

impl CommitBlocked {
    /// 给用户看的说明。
    pub fn message(self) -> &'static str {
        match self {
            Self::DuringRebase => crate::i18n::tr(
                "A rebase is in progress; resolve conflicts and continue or abort it before committing.",
                "正在 Rebase 中，不能直接提交。请先解决冲突并选择「继续 Rebase」或「中止 Rebase」。",
            ),
            Self::AmendDuringOperation => crate::i18n::tr(
                "An operation is in progress; finish or abort it before amending.",
                "有进行中的操作，不能修改上一条提交。请先完成或中止当前操作。",
            ),
            Self::UnmergedConflicts => crate::i18n::tr(
                "Unresolved conflict files remain; resolve and stage them before committing.",
                "还有未解决的冲突文件，解决并暂存后才能提交。",
            ),
        }
    }
}

impl RepoStore {
    /// 提交/amend 的统一守卫（决策 #25 / #25b）。
    ///
    /// **为什么必须集中一处**：只拦 `commit()` 会漏掉两条同样有害的路径 ——
    /// `amend()` 与局部提交入口。而这三者的判定条件并不相同：
    ///
    /// | 场景 | commit | amend |
    /// | :--- | :--- | :--- |
    /// | Rebase 进行中 | 禁止（会产出游离 HEAD 提交） | 禁止 |
    /// | Merge/CherryPick/Revert 进行中 | 允许（正是 Continue 的落地方式） | **禁止**（会改写无关历史） |
    /// | 存在未解决冲突 | 禁止 | 禁止 |
    ///
    /// Rebase 期间之所以连普通提交都禁：rebase 逐条重放提交的过程中，用户的
    /// 普通 `git commit` 会创建一个不属于任何分支的游离提交，rebase 继续后它
    /// 就被丢弃，用户以为提交成功实则丢失内容。
    ///
    /// Merge/CherryPick/Revert 期间则相反：解决完冲突后就是要做一次提交，
    /// 禁止提交会让流程无路可走。但 `amend` 在任何进行中状态下都必须禁止 ——
    /// 它改写的是**当前操作之前**的那条提交，与正在进行的操作毫无关系。
    pub fn ensure_commit_allowed(&self, amend: bool) -> Result<(), CommitBlocked> {
        let Some(status) = self.status.as_ref() else {
            // 状态还没读到：不拦。让 git 自己去拒绝，好过基于残缺信息误拦。
            return Ok(());
        };
        let has_conflicts = status.conflicted_count() > 0;

        // 判定顺序即优先级，每个原因只出现一次。
        //
        // Rebase **必须排第一**：rebase 卡在冲突时「有冲突」与「在 rebase」两个
        // 条件同时成立，若先判冲突，用户看到的是「先解决冲突再提交」——
        // 而正确指引是「解决后继续 Rebase」。指引错了用户就会去按提交按钮，
        // 然后撞上第二条拦截，白白绕一圈。
        match status.in_progress_op {
            // Rebase 期间连普通提交也要禁：会产生游离 HEAD 提交，rebase 继续
            // 后该提交被丢弃，用户以为提交成功实则丢失内容。
            Some(flint_core::InProgressOp::Rebase) => Err(CommitBlocked::DuringRebase),

            // 冲突未解决：git 本身也会拒绝提交，提前给出可读原因。
            _ if has_conflicts => Err(CommitBlocked::UnmergedConflicts),

            // 其他进行中操作（Merge/CherryPick/Revert）：
            // - commit 允许 —— 解决完冲突后正是靠它结案；
            // - amend 禁止 —— 它改写的是当前操作**之前**那条提交，与正在进行的
            //   操作无关，会静默改写历史。
            Some(_) if amend => Err(CommitBlocked::AmendDuringOperation),

            _ => Ok(()),
        }
    }
}

impl RepoStore {
    /// 打开仓库并挂上共享写队列。
    pub fn open(path: impl AsRef<Path>, write_queue: Arc<RepoWriteQueue>) -> CoreResult<Self> {
        // open_auto 把 git 定位与 rev-parse 合并为一次子进程调用；
        // 先探测 git --version 再打开会在启动路径上多 spawn 一次。
        let repo = GitRepo::open_auto(path.as_ref())?.with_write_queue(write_queue);
        let root_key = repo.root().to_string_lossy().into_owned();
        Ok(Self {
            repo: Some(repo),
            root_key,
            ids: Arc::new(RequestIds::default()),
            status: None,
            status_generation: 0,
            status_error: None,
            active_path: None,
            diff_scope: DiffScope::Unstaged,
            worktree_diff: None,
            staged_diff: None,
            active_file_diff: None,
            diff_error: None,
            staged_file_diff: None,
            worktree_binary_compare: None,
            staged_binary_compare: None,
            uncommitted_diff: None,
            uncommitted_file_diff: None,
            uncommitted_binary_compare: None,
            diff_generation: 0,
            branches: Vec::new(),
            branch_history: None,
            tags: Vec::new(),
            remotes: Vec::new(),
            push_preview: None,
            push_preview_refreshed: false,
            commit_draft: String::new(),
            amend_mode: false,
            last_commit_message: None,
            commit_message_history: Vec::new(),
            commit_all: false,
            active_encoding: None,
            active_line_ending: None,
            large_file_mode: false,
            history_page: HistoryPage::default(),
            history_generation: 0,
            history_loaded: false,
            commit_diffs: Arc::new(Vec::new()),
            commit_detail: None,
            commit_diffs_generation: 0,
            stashes: Vec::new(),
            stash_diffs: Arc::new(Vec::new()),
            stash_diff_generation: 0,
            merge_file: None,
            merge_generation: 0,
            blame_lines: Arc::new(Vec::new()),
            blame_path: None,
            blame_generation: 0,
            undo_ring: UndoRing::new(),
            loading_status: false,
            pending_writes: 0,
            sync_in_flight: None,
        })
    }

    /// 未打开仓库的占位槽。启动时用它先画出三栏布局。
    pub fn placeholder() -> Self {
        Self {
            repo: None,
            root_key: String::new(),
            ids: Arc::new(RequestIds::default()),
            status: None,
            status_generation: 0,
            status_error: None,
            active_path: None,
            diff_scope: DiffScope::Unstaged,
            worktree_diff: None,
            staged_diff: None,
            active_file_diff: None,
            diff_error: None,
            staged_file_diff: None,
            worktree_binary_compare: None,
            staged_binary_compare: None,
            uncommitted_diff: None,
            uncommitted_file_diff: None,
            uncommitted_binary_compare: None,
            diff_generation: 0,
            branches: Vec::new(),
            branch_history: None,
            tags: Vec::new(),
            remotes: Vec::new(),
            push_preview: None,
            push_preview_refreshed: false,
            commit_draft: String::new(),
            amend_mode: false,
            last_commit_message: None,
            commit_message_history: Vec::new(),
            commit_all: false,
            active_encoding: None,
            active_line_ending: None,
            large_file_mode: false,
            history_page: HistoryPage::default(),
            history_generation: 0,
            history_loaded: false,
            commit_diffs: Arc::new(Vec::new()),
            commit_detail: None,
            commit_diffs_generation: 0,
            stashes: Vec::new(),
            stash_diffs: Arc::new(Vec::new()),
            stash_diff_generation: 0,
            merge_file: None,
            merge_generation: 0,
            blame_lines: Arc::new(Vec::new()),
            blame_path: None,
            blame_generation: 0,
            undo_ring: UndoRing::new(),
            loading_status: false,
            pending_writes: 0,
            sync_in_flight: None,
        }
    }

    /// 是否已经打开了真实仓库。
    pub fn has_repo(&self) -> bool {
        self.repo.is_some()
    }

    /// 向状态栏推送一条提示。
    ///
    /// 只是 [`RepoEvent::Toast`] 的薄封装：事件的消费方（`dock.rs` → `StatusBar`）
    /// 早已就位，这里补的是「`RepoStore` 内部能直接发提示」的入口，省掉每个
    /// 调用点都手写 `cx.emit(RepoEvent::toast_success(..))` 一类构造器。
    ///
    /// 典型用途：目录选择器因缺少 `xdg-desktop-portal` 而失败时给出可读反馈，
    /// 而不是让 Linux 用户按 `Ctrl+O` 后毫无反应。
    pub fn toast(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        cx.emit(RepoEvent::toast_info(msg));
    }

    /// 带语义类别的提示（失败/警告场景用，状态栏据此上色）。
    pub fn toast_with(
        &mut self,
        msg: impl Into<String>,
        kind: crate::workbench::status_bar::ToastKind,
        cx: &mut Context<Self>,
    ) {
        cx.emit(RepoEvent::Toast(msg.into(), kind));
    }

    /// 尝试开始一个远程同步动作。已有同步在飞时返回 `false`，
    /// 调用方应提示用户并放弃本次触发（不进写队列、不计数）。
    pub fn try_begin_sync(&mut self, kind: SyncKind) -> bool {
        if self.sync_in_flight.is_some() {
            return false;
        }
        self.sync_in_flight = Some(kind);
        true
    }

    /// 同步动作结束（成功或失败都调用）：清在飞标记。
    /// 只清与自己同种的标记，避免迟到回调误清后来者的状态。
    pub fn end_sync(&mut self, kind: SyncKind) {
        if self.sync_in_flight == Some(kind) {
            self.sync_in_flight = None;
        }
    }

    /// 用真实仓库替换占位内容。所有派生状态一并重置。
    pub fn replace_with(&mut self, other: RepoStore) {
        *self = other;
    }

    /// 更新切换历史（内存为准、后台落盘），并按新历史重排当前列表。
    ///
    /// 内存先行保证紧随其后的 `refresh_branches` 立刻用上新顺序，
    /// 不等盘上写完；落盘走后台执行器，主线程不做 I/O。
    fn update_branch_history(
        &mut self,
        cx: &mut Context<Self>,
        update: impl FnOnce(&mut Vec<String>),
    ) {
        let history = self.branch_history.get_or_insert_with(Vec::new);
        update(history);
        let snapshot = history.clone();
        sort_branches(&mut self.branches, &snapshot);
        let root_key = self.root_key.clone();
        if root_key.is_empty() {
            return;
        }
        cx.background_executor()
            .spawn(async move {
                save_branch_history(&root_key, &snapshot);
            })
            .detach();
    }

    /// 记录一次成功切换（新建并切换、跟踪远程切换同样算）。
    fn record_branch_switch(&mut self, name: &str, cx: &mut Context<Self>) {
        let name = name.to_string();
        self.update_branch_history(cx, move |history| push_branch_history(history, &name));
    }

    /// 仓库根路径；未打开仓库时为 `None`。
    pub fn root(&self) -> Option<&Path> {
        self.repo.as_ref().map(|r| r.root())
    }

    pub fn root_key(&self) -> &str {
        &self.root_key
    }

    /// 非 Git 工作区绑定会话目录键（`Workbench::attach_plain_directory` 用）。
    ///
    /// 只写 `root_key`：`repo` 保持 `None`（`has_repo()` 仍为 false），
    /// 不触发任何 Git 刷新。没有它，`flush_session` 会因 `root_key` 为空
    /// 直接返回，草稿与 Tab 在关窗时丢掉。
    pub fn bind_plain_directory(&mut self, root: &Path) {
        self.root_key = root.to_string_lossy().into_owned();
    }

    pub fn ids(&self) -> Arc<RequestIds> {
        self.ids.clone()
    }

    /// 内核门面的只读引用，供需要自定义命令的调用方使用。
    pub fn repo(&self) -> Option<&GitRepo> {
        self.repo.as_ref()
    }

    /// 当前分支名；未打开仓库时为空（窗口标题据此省略分支段）。
    ///
    /// 有仓库但状态尚未加载时给 `(未知)` 占位——那是「仓库已开、分支未读到」
    /// 与「根本没有仓库」的区别，后者在非 Git 模式下不能显示成一个分支。
    pub fn branch_name(&self) -> &str {
        if self.repo.is_none() {
            return "";
        }
        self.status
            .as_ref()
            .map(|s| s.branch.head.as_str())
            .unwrap_or("(未知)")
    }

    /// 变更文件列表；仓库干净时为空。
    pub fn entries(&self) -> &[FileStatusEntry] {
        self.status
            .as_ref()
            .map(|s| s.entries.as_slice())
            .unwrap_or(&[])
    }

    /// 指定路径当前是否处于未解决冲突态（以 `RepoStatus` 的最新快照为准）。
    ///
    /// 供点按时判定入口用：面板行状态是上次渲染时的快照，外部
    /// `git merge` 后 watcher 只刷新 store、不保证面板立即重渲染，
    /// 点按时以这里为准，入口才不会在字形滞后窗口里失效。
    pub fn is_path_conflicted(&self, path: &str) -> bool {
        self.entries()
            .iter()
            .any(|e| e.path == path && e.is_conflicted)
    }

    /// 按 `Staged` / `Unstaged` 分组，供 Local Changes 双栏列表使用。
    ///
    /// 一个文件可能同时出现在两组里（既暂存了一部分又有未暂存改动），
    /// 这是 git 的正常状态，UI 必须允许同一文件同时出现在两侧。
    /// 变更角标计数：与 `grouped` 同口径，未跟踪系统垃圾不计，
    /// 否则角标数字与 Changes 列表行数对不上。
    pub fn visible_change_count(&self) -> usize {
        self.entries()
            .iter()
            .filter(|e| !(e.is_untracked_like() && flint_core::is_os_junk_path(&e.path)))
            .count()
    }

    pub fn grouped(&self) -> (Vec<&FileStatusEntry>, Vec<&FileStatusEntry>) {
        let mut staged = Vec::new();
        let mut unstaged = Vec::new();
        for e in self.entries() {
            // 未跟踪的系统垃圾（.DS_Store 等）不进变更列表，防误暂存；
            // 已跟踪 / 已暂存的同名文件是真实改动，必须照常显示。
            if e.is_untracked_like() && flint_core::is_os_junk_path(&e.path) {
                continue;
            }
            if e.has_staged_changes() {
                staged.push(e);
            }
            if e.has_unstaged_changes() {
                unstaged.push(e);
            }
        }
        (staged, unstaged)
    }
}

/// 分支切换历史上限：只影响排序，留 50 条足够覆盖日常来回切换的分支。
const BRANCH_HISTORY_LIMIT: usize = 50;

fn branch_history_path() -> std::path::PathBuf {
    crate::ui_kit::app_data_dir().join("branch-switch-history.json")
}

/// 读某仓库的切换历史（最新在前）。文件按仓库根路径分键存一张表，
/// 不同仓库的同名分支互不串扰；文件缺失/损坏一律返回空（排序退化为
/// 按最近更新，不报错打扰用户）。
fn load_branch_history(root_key: &str) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(branch_history_path()) else {
        return Vec::new();
    };
    let map: std::collections::HashMap<String, Vec<String>> =
        serde_json::from_str(&text).unwrap_or_default();
    normalize_branch_history(map.get(root_key).cloned().unwrap_or_default())
}

/// 把某仓库的切换历史写回分键表（原子写）。多窗口并发时后写覆盖
/// 同一仓库条目——只是排序依据，丢失一条记录的代价可接受。
fn save_branch_history(root_key: &str, history: &[String]) {
    let path = branch_history_path();
    let mut map: std::collections::HashMap<String, Vec<String>> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    map.insert(root_key.to_string(), history.to_vec());
    let Ok(text) = serde_json::to_string(&map) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = write_file_atomic(&path, text.as_bytes());
}

/// 历史规范化：去空白、去空、去重（保最新序）、截上限。
fn normalize_branch_history(raw: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for entry in raw {
        let entry = entry.trim().to_string();
        if entry.is_empty() || out.contains(&entry) {
            continue;
        }
        out.push(entry);
        if out.len() >= BRANCH_HISTORY_LIMIT {
            break;
        }
    }
    out
}

/// 记录一次切换：移到最前、去重、截上限。
fn push_branch_history(history: &mut Vec<String>, name: &str) {
    let name = name.trim();
    if name.is_empty() {
        return;
    }
    history.retain(|h| h != name);
    history.insert(0, name.to_string());
    history.truncate(BRANCH_HISTORY_LIMIT);
}

/// 分支列表排序：本地在前、远程在后（弹窗分组头要求同组连续）；
/// 组内先按最近切换（历史里越靠前越先），没切换过的按最近更新
/// （committer 时间降序），再同则按名字升序保证稳定可预期。
fn sort_branches(branches: &mut [BranchEntry], history: &[String]) {
    let rank = |name: &str| history.iter().position(|h| h == name).unwrap_or(usize::MAX);
    branches.sort_by(|a, b| {
        a.is_remote
            .cmp(&b.is_remote)
            .then_with(|| rank(&a.name).cmp(&rank(&b.name)))
            .then_with(|| b.committer_date.cmp(&a.committer_date))
            .then_with(|| a.name.cmp(&b.name))
    });
}

/// 后台任务的统一去向：把结果与「是否仍然有效」一起交回主线程。
pub struct StoreHandle {
    ids: Arc<RequestIds>,
    /// 自己持有一份 `GitRepo` 句柄。
    ///
    /// 这是刻意设计，不是冗余：`GitRepo` 内部只是「仓库根路径 + git 程序路径
    /// 与共享写队列 Arc」，克隆成本可忽略；而拥有它之后，本类型的所有读取
    /// 都**不再需要碰 `RepoStore` 实体**，从构造上消灭了 GPUI 的重入风险。
    ///
    /// 起因是一个真实崩溃：`refresh_status` 原本在
    /// `repo_store.update(..)` 内部被调用（`attach_repo` 刷首轮），
    /// 它又去 `read` 同一个实体，触发
    /// `cannot read X while it is already being updated` 而直接 abort。
    repo: Option<GitRepo>,
}

impl StoreHandle {
    /// 用「序号发生器 + 仓库句柄」构造。
    ///
    /// 刻意不持有 `WeakEntity<RepoStore>`：本类型要能在
    /// `repo_store.update(..)` 内部被安全调用，任何对实体的 `read`/`update`
    /// 都会触发 GPUI 的重入断言（实测 abort）。持有自己的 `GitRepo` 之后，
    /// 读取完全不需要实体；写入走 `cx.spawn` 回到主线程时再更新。
    pub fn new(ids: Arc<RequestIds>, repo: Option<GitRepo>) -> Self {
        Self { ids, repo }
    }

    /// 从已有 `RepoStore` 提取轻量句柄（不触碰实体锁）。
    pub fn from_store(store: &RepoStore) -> Self {
        Self {
            ids: store.ids(),
            repo: store.repo().cloned(),
        }
    }

    /// 统一的异步加载投递：后台执行 `work`，回主线程先做
    /// 仓库世代守卫（`ids` Arc 身份）再应用结果。切换仓库
    /// 后 `replace_with` 换入新的 `ids`，旧仓库的迟到结果
    /// 在此被丢弃，不会写进新仓库 UI。所有只读加载都应走
    /// 这里，不靠每个函数自觉加守卫。
    fn spawn_load<T, W, A>(&self, cx: &mut Context<RepoStore>, work: W, apply: A)
    where
        T: Send + 'static,
        W: FnOnce(&GitRepo) -> T + Send + 'static,
        A: FnOnce(T, &mut RepoStore, &mut Context<RepoStore>) + 'static,
    {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let ids = self.ids.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { work(&repo) })
                .await;
            this.update(cx, |store, cx| {
                if !Arc::ptr_eq(&store.ids, &ids) {
                    return;
                }
                apply(result, store, cx);
            })
            .ok();
        })
        .detach();
    }

    /// 发起一次状态刷新。
    ///
    /// 状态查询会在后台线程跑 `git status --porcelain=v2`，
    /// 回到主线程时若序号已过期（用户又触发了一次刷新）就丢弃。
    pub fn refresh_status(&self, cx: &mut Context<RepoStore>) {
        let Some(repo) = self.repo.clone() else {
            // 还没打开仓库：没有任何东西可刷新。
            return;
        };
        let id = self.ids.next_status();

        // **不要在这里 `update` 实体。** 本方法常被外层
        // `repo_store.update(..)` 包着调用，任何嵌套 `update` 都会 abort：
        // `cannot update X while it is already being updated`（实测）。
        // `loading_status` 的置位交给调用方在自己的闭包里完成；
        // 这里只负责在后台跑命令、回来写结果。

        let ids = self.ids.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { repo.status() })
                .await;

            this.update(cx, |store, cx| {
                // 过期结果或已切换仓库后直接丢弃。
                if !Arc::ptr_eq(&store.ids, &ids) || !store.ids.is_current_status(id) {
                    return;
                }
                store.loading_status = false;
                match result {
                    Ok(status) => {
                        store.status = Some(Arc::new(status));
                        store.status_error = None;
                        store.status_generation = store.status_generation.wrapping_add(1);
                        // `initial_status_ready`：业务数据首屏就绪时刻。
                        // 只在首轮成功回填时打一次（闩锁在 trace 内部），
                        // 否则每次写后刷新都会重复打点。
                        crate::startup_trace::trace().mark_initial_status_once();
                    }
                    Err(err) => {
                        // 保留上一次成功状态，只记录错误。
                        // 直接清空会让界面在仓库短暂不可读时「闪空」，
                        // 而错误信息已足够解释原因。
                        store.status_error = Some(err.to_string());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 刷新指定文件的工作区 Diff 与暂存 Diff。
    ///
    /// 两个 diff 一起取：Side-by-Side 视图切换 Stage/Unstage 时需要同时知道
    /// 两侧内容，分两次请求会多一个往返且更容易出现中间态。
    pub fn refresh_diff(&self, path: String, cx: &mut Context<RepoStore>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let id = self.ids.next_diff();
        let ids = self.ids.clone();
        let path_for_bg = path.clone();

        cx.spawn(async move |this, cx| {
            let (
                worktree,
                staged,
                uncommitted,
                worktree_compare,
                staged_compare,
                uncommitted_compare,
            ) = cx
                .background_executor()
                .spawn(async move {
                    // 超大文件不整算 Diff：git diff 输出与对齐结构
                    // 都会膨胀到文件数倍。降级为信息卡（只读文件头），
                    // 内容查看走只读分块视图。
                    let abs = repo.root().join(&path_for_bg);
                    if let Ok(meta) = std::fs::metadata(&abs) {
                        if flint_core::text::large_file::is_huge_file(meta.len()) {
                            use std::io::Read;
                            let mut head = Vec::new();
                            if let Ok(file) = std::fs::File::open(&abs) {
                                let _ = file.take(8192).read_to_end(&mut head);
                            }
                            let fd = FileDiff {
                                old_path: path_for_bg.clone(),
                                new_path: path_for_bg.clone(),
                                raw_headers: Vec::new(),
                                is_binary: true,
                                hunks: Vec::new(),
                            };
                            let compare = BinaryCompare {
                                old: None,
                                new: Some(BinarySide::from_head(
                                    &head,
                                    meta.len(),
                                    flint_core::binary::BinaryFormat::LargeText,
                                )),
                            };
                            return (
                                Ok(Some(fd.clone())),
                                Ok(Some(fd.clone())),
                                Ok(Some(fd)),
                                Some(compare.clone()),
                                Some(compare.clone()),
                                Some(compare),
                            );
                        }
                    }
                    let worktree = repo.diff_file(&path_for_bg, false, 3);
                    let staged = repo.diff_file(&path_for_bg, true, 3);
                    let uncommitted = repo.diff_file_uncommitted(&path_for_bg, 3);
                    // 二进制对比只在对应侧确为二进制时取字节：
                    // 工作区侧旧为 Index、新为工作区文件；
                    // 暂存侧旧为 HEAD、新为 Index。
                    let is_binary =
                        |d: &Result<Option<FileDiff>, _>| matches!(d, Ok(Some(fd)) if fd.is_binary);
                    let worktree_compare = if is_binary(&worktree) {
                        Some(BinaryCompare {
                            old: repo
                                .read_index_blob(&path_for_bg)
                                .ok()
                                .flatten()
                                .map(BinarySide::from_bytes),
                            new: std::fs::read(repo.root().join(&path_for_bg))
                                .ok()
                                .map(BinarySide::from_bytes),
                        })
                    } else {
                        None
                    };
                    let staged_compare = if is_binary(&staged) {
                        Some(BinaryCompare {
                            old: repo
                                .read_head_blob(&path_for_bg)
                                .ok()
                                .flatten()
                                .map(BinarySide::from_bytes),
                            new: repo
                                .read_index_blob(&path_for_bg)
                                .ok()
                                .flatten()
                                .map(BinarySide::from_bytes),
                        })
                    } else {
                        None
                    };
                    let uncommitted_compare = if is_binary(&uncommitted) {
                        Some(BinaryCompare {
                            old: repo
                                .read_head_blob(&path_for_bg)
                                .ok()
                                .flatten()
                                .map(BinarySide::from_bytes),
                            new: std::fs::read(repo.root().join(&path_for_bg))
                                .ok()
                                .map(BinarySide::from_bytes),
                        })
                    } else {
                        None
                    };
                    (
                        worktree,
                        staged,
                        uncommitted,
                        worktree_compare,
                        staged_compare,
                        uncommitted_compare,
                    )
                })
                .await;

            this.update(cx, |store, cx| {
                if !Arc::ptr_eq(&store.ids, &ids) || !store.ids.is_current_diff(id) {
                    return;
                }
                store.active_path = Some(path);
                match worktree {
                    Ok(diff) => match diff {
                        Some(file_diff) => {
                            store.worktree_diff = Some(Arc::new(align_file_diff(&file_diff)));
                            store.active_file_diff = Some(Arc::new(file_diff));
                            store.diff_error = None;
                        }
                        None => {
                            // 文件在该侧没有变更（例如只剩暂存改动）。
                            store.worktree_diff = None;
                            store.active_file_diff = None;
                            store.diff_error = None;
                        }
                    },
                    Err(err) => {
                        store.diff_error = Some(err.to_string());
                        store.worktree_diff = None;
                        store.active_file_diff = None;
                    }
                }
                match staged.ok().flatten() {
                    Some(file_diff) => {
                        store.staged_diff = Some(Arc::new(align_file_diff(&file_diff)));
                        store.staged_file_diff = Some(Arc::new(file_diff));
                    }
                    None => {
                        store.staged_diff = None;
                        store.staged_file_diff = None;
                    }
                }
                match uncommitted.ok().flatten() {
                    Some(file_diff) => {
                        store.uncommitted_diff = Some(Arc::new(align_file_diff(&file_diff)));
                        store.uncommitted_file_diff = Some(Arc::new(file_diff));
                    }
                    None => {
                        store.uncommitted_diff = None;
                        store.uncommitted_file_diff = None;
                    }
                }
                store.worktree_binary_compare = worktree_compare.map(Arc::new);
                store.staged_binary_compare = staged_compare.map(Arc::new);
                store.uncommitted_binary_compare = uncommitted_compare.map(Arc::new);
                store.diff_generation = store.diff_generation.wrapping_add(1);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 整文件暂存。
    pub fn stage_files(&self, paths: Vec<String>, cx: &mut Context<RepoStore>) {
        if paths.is_empty() {
            return;
        }
        let desc = if paths.len() == 1 {
            format!("git add -- {}", paths[0])
        } else {
            format!("git add -- ({} files)", paths.len())
        };
        self.spawn_write(
            desc,
            cx,
            move |repo| {
                repo.run_exclusive(|| {
                    for p in &paths {
                        repo.stage_file(p)?;
                    }
                    Ok(())
                })
            },
            |_, _| {},
        );
    }

    /// 整文件取消暂存。
    pub fn unstage_files(&self, paths: Vec<String>, cx: &mut Context<RepoStore>) {
        if paths.is_empty() {
            return;
        }
        let desc = if paths.len() == 1 {
            format!("git restore --staged -- {}", paths[0])
        } else {
            format!("git restore --staged -- ({} files)", paths.len())
        };
        self.spawn_write(
            desc,
            cx,
            move |repo| {
                repo.run_exclusive(|| {
                    for p in &paths {
                        repo.unstage_file(p)?;
                    }
                    Ok(())
                })
            },
            |_, _| {},
        );
    }

    /// 整文件回滚（Changes 面板右键 / 行内按钮，目录批量已展开）。
    ///
    /// 执行语义在内核 [`GitRepo::rollback_paths`]：已暂存侧恢复
    /// 到 HEAD、未暂存侧只丢工作区、未跟踪删除文件，目标在排他
    /// 区内以最新状态复核。本层只补两件事：未暂存已跟踪文件的
    /// 前向补丁存入 `UndoRing`（撤销回滚的安全网；已暂存侧恢复
    /// 到 HEAD 后补丁只能还原工作区、还原不了 Index，不存假撤销），
    /// 以及成功后广播 [`RepoEvent::FilesRolledBack`] 让工作台重载
    /// 已打开 Tab。状态与 Diff 刷新由 `after_write` 统一完成。
    pub fn rollback_files(&self, targets: Vec<RollbackTarget>, cx: &mut Context<RepoStore>) {
        if targets.is_empty() {
            return;
        }
        let desc = if targets.len() == 1 {
            let target = &targets[0];
            match target.scope {
                RollbackScope::Staged => {
                    format!("git restore --staged --worktree -- {}", target.path)
                }
                RollbackScope::Unstaged => {
                    format!("git restore --worktree -- {}", target.path)
                }
            }
        } else {
            format!("git restore (rollback {} files)", targets.len())
        };
        let single_path = (targets.len() == 1).then(|| targets[0].path.clone());
        self.spawn_write_with_result(
            desc,
            cx,
            move |repo| -> flint_core::Result<(RollbackOutcome, Vec<UndoEntry>)> {
                repo.run_exclusive(|| {
                    // 回滚前捕获未暂存侧前向补丁。未跟踪 / 二进制 /
                    // 空 diff 没有文本补丁，跳过即可，不阻断回滚。
                    let mut undo_entries = Vec::new();
                    for target in targets
                        .iter()
                        .filter(|t| t.scope == RollbackScope::Unstaged)
                    {
                        if let Ok(Some(diff)) = repo.diff_file(&target.path, false, 3) {
                            let sel = select_entire_file(&diff);
                            if let Ok(patch) =
                                build_partial_patch(&diff, &sel, PatchDirection::Forward)
                            {
                                undo_entries.push(UndoEntry {
                                    path: target.path.clone(),
                                    patch,
                                    label: format!("回滚 {} 全部未暂存改动", target.path),
                                });
                            }
                        }
                    }
                    let outcome = repo.rollback_paths(&targets)?;
                    // 只保留真正回滚掉的补丁：被跳过（已干净）的
                    // 目标没有可撤销之物，存进去只会误恢复。
                    undo_entries.retain(|entry| outcome.restored_paths.contains(&entry.path));
                    Ok((outcome, undo_entries))
                })
            },
            move |(outcome, undo_entries), store, cx| {
                let rolled = outcome.rolled_back_count();
                if rolled == 0 {
                    cx.emit(RepoEvent::toast_warning(
                        crate::i18n::tr(
                            "Nothing to roll back (already clean)",
                            "没有可回滚的改动（已是干净状态）",
                        )
                        .to_string(),
                    ));
                    return;
                }
                let has_undo = !undo_entries.is_empty();
                for entry in undo_entries {
                    store.undo_ring.push(entry);
                }
                cx.emit(RepoEvent::FilesRolledBack {
                    restored: outcome.restored_paths.clone(),
                    deleted: outcome.deleted_paths.clone(),
                });
                let mut msg = match &single_path {
                    Some(path) if outcome.deleted_paths.contains(path) => {
                        if crate::i18n::is_zh() {
                            format!("已回滚 {path}（文件已删除）")
                        } else {
                            format!("Rolled back {path} (file deleted)")
                        }
                    }
                    Some(path) => {
                        if crate::i18n::is_zh() {
                            format!("已回滚 {path}")
                        } else {
                            format!("Rolled back {path}")
                        }
                    }
                    None => {
                        if crate::i18n::is_zh() {
                            format!("已回滚 {rolled} 个文件")
                        } else {
                            format!("Rolled back {rolled} files")
                        }
                    }
                };
                if !outcome.skipped_paths.is_empty() {
                    if crate::i18n::is_zh() {
                        msg.push_str(&format!(
                            "，跳过 {} 个已干净文件",
                            outcome.skipped_paths.len()
                        ));
                    } else {
                        msg.push_str(&format!(
                            ", skipped {} already clean",
                            outcome.skipped_paths.len()
                        ));
                    }
                }
                if has_undo {
                    if crate::i18n::is_zh() {
                        msg.push_str(&format!(
                            "（{} 可撤销）",
                            crate::platform::undo_discard_shortcut_hint()
                        ));
                    } else {
                        msg.push_str(&format!(
                            " ({} to undo)",
                            crate::platform::undo_discard_shortcut_hint()
                        ));
                    }
                }
                cx.emit(RepoEvent::toast_success(msg));
            },
        );
    }

    /// 行级暂存（基于排他区内最新快照，防止连续勾选时 patch 过期）。
    pub fn stage_lines(
        &self,
        path: String,
        old_lines: HashSet<usize>,
        new_lines: HashSet<usize>,
        cx: &mut Context<RepoStore>,
    ) {
        self.spawn_write(
            format!("git apply --cached ({path})"),
            cx,
            move |repo| {
                repo.stage_lines_fresh(&path, |diff| {
                    select_by_file_lines(diff, &old_lines, &new_lines)
                })
            },
            |_, _| {},
        );
    }

    /// 行级取消暂存。
    pub fn unstage_lines(
        &self,
        path: String,
        old_lines: HashSet<usize>,
        new_lines: HashSet<usize>,
        cx: &mut Context<RepoStore>,
    ) {
        self.spawn_write(
            format!("git apply --cached --reverse ({path})"),
            cx,
            move |repo| {
                repo.run_exclusive(|| {
                    let diff = repo
                        .diff_file(&path, true, 3)?
                        .ok_or(GitError::EmptyPatch)?;
                    let sel = select_by_file_lines(&diff, &old_lines, &new_lines);
                    let patch = build_partial_patch(&diff, &sel, PatchDirection::Reverse)?;
                    repo.apply_patch(&patch, true, true)
                })
            },
            |_, _| {},
        );
    }

    /// 行级回滚工作区改动（回滚前存入 `UndoRing`）。
    pub fn discard_lines(
        &self,
        path: String,
        old_lines: HashSet<usize>,
        new_lines: HashSet<usize>,
        label: String,
        cx: &mut Context<RepoStore>,
    ) {
        let path_for_undo = path.clone();
        let label_for_undo = label.clone();
        self.spawn_write_with_result(
            format!("git apply --reverse ({path})"),
            cx,
            move |repo| -> flint_core::Result<UndoEntry> {
                repo.run_exclusive(|| {
                    let diff = repo
                        .diff_file(&path, false, 3)?
                        .ok_or(GitError::EmptyPatch)?;
                    let sel = select_by_file_lines(&diff, &old_lines, &new_lines);
                    let forward_patch = build_partial_patch(&diff, &sel, PatchDirection::Forward)?;
                    let reverse_patch = build_partial_patch(&diff, &sel, PatchDirection::Reverse)?;
                    repo.apply_patch(&reverse_patch, false, true)?;
                    Ok(UndoEntry {
                        path: path_for_undo,
                        patch: forward_patch,
                        label: label_for_undo,
                    })
                })
            },
            |entry, store, cx| {
                let msg = format!(
                    "已{}（{} 可撤销）",
                    entry.label,
                    crate::platform::undo_discard_shortcut_hint()
                );
                store.undo_ring.push(entry);
                cx.emit(RepoEvent::toast_success(msg));
            },
        );
    }

    /// Hunk 级暂存。
    pub fn stage_hunk(&self, path: String, hunk_index: usize, cx: &mut Context<RepoStore>) {
        self.spawn_write(
            format!("git apply --cached ({path} hunk #{hunk_index})"),
            cx,
            move |repo| {
                repo.stage_lines_fresh(&path, |diff| {
                    diff.hunks
                        .iter()
                        .find(|h| h.index == hunk_index)
                        .map(select_entire_hunk)
                        .unwrap_or_default()
                })
            },
            |_, _| {},
        );
    }

    /// Hunk 级取消暂存。
    pub fn unstage_hunk(&self, path: String, hunk_index: usize, cx: &mut Context<RepoStore>) {
        self.spawn_write(
            format!("git apply --cached --reverse ({path} hunk #{hunk_index})"),
            cx,
            move |repo| {
                repo.run_exclusive(|| {
                    let diff = repo
                        .diff_file(&path, true, 3)?
                        .ok_or(GitError::EmptyPatch)?;
                    let hunk = diff
                        .hunks
                        .iter()
                        .find(|h| h.index == hunk_index)
                        .ok_or(GitError::EmptyPatch)?;
                    let sel = select_entire_hunk(hunk);
                    let patch = build_partial_patch(&diff, &sel, PatchDirection::Reverse)?;
                    repo.apply_patch(&patch, true, true)
                })
            },
            |_, _| {},
        );
    }

    /// Hunk 级回滚工作区改动（回滚前存入 `UndoRing`）。
    pub fn discard_hunk(&self, path: String, hunk_index: usize, cx: &mut Context<RepoStore>) {
        let label = format!("回滚 {path} Hunk #{}", hunk_index + 1);
        let path_for_undo = path.clone();
        self.spawn_write_with_result(
            format!("git apply --reverse ({path} hunk #{hunk_index})"),
            cx,
            move |repo| -> flint_core::Result<UndoEntry> {
                repo.run_exclusive(|| {
                    let diff = repo
                        .diff_file(&path, false, 3)?
                        .ok_or(GitError::EmptyPatch)?;
                    let hunk = diff
                        .hunks
                        .iter()
                        .find(|h| h.index == hunk_index)
                        .ok_or(GitError::EmptyPatch)?;
                    let sel = select_entire_hunk(hunk);
                    let forward_patch = build_partial_patch(&diff, &sel, PatchDirection::Forward)?;
                    let reverse_patch = build_partial_patch(&diff, &sel, PatchDirection::Reverse)?;
                    repo.apply_patch(&reverse_patch, false, true)?;
                    Ok(UndoEntry {
                        path: path_for_undo,
                        patch: forward_patch,
                        label,
                    })
                })
            },
            |entry, store, cx| {
                let msg = format!(
                    "已{}（{} 可撤销）",
                    entry.label,
                    crate::platform::undo_discard_shortcut_hint()
                );
                store.undo_ring.push(entry);
                cx.emit(RepoEvent::toast_success(msg));
            },
        );
    }

    /// 撤销上一次行级/文件级回滚。
    pub fn undo_discard(&self, entry: UndoEntry, cx: &mut Context<RepoStore>) {
        let label = entry.label.clone();
        let path = entry.path.clone();
        self.spawn_write(
            format!("git apply (undo: {path})"),
            cx,
            move |repo| repo.run_exclusive(|| repo.apply_patch(&entry.patch, false, false)),
            move |_, cx| {
                cx.emit(RepoEvent::toast_success(format!("已恢复：{label}")));
            },
        );
    }

    /// 提交 / Amend。
    pub fn commit(&self, message: String, amend: bool, all: bool, cx: &mut Context<RepoStore>) {
        // 守卫在 `dock.rs` 的调用点完成（那里能在 `update` 闭包外读到实体状态）。
        // 此处不再重复判断：`StoreHandle` 刻意不持有 `RepoStore`（否则触发 GPUI
        // 重入 abort），拿不到 `status`。
        self.spawn_logged_write(
            cx,
            move |repo| {
                repo.run_exclusive(|| {
                    if amend {
                        let msg = (!message.trim().is_empty()).then_some(message.as_str());
                        repo.amend(msg)
                    } else {
                        repo.commit(&message, all)
                    }
                })
            },
            |outcome, store, cx| {
                if outcome.success {
                    store.commit_draft.clear();
                    store.amend_mode = false;
                    cx.emit(RepoEvent::toast_success(
                        crate::i18n::tr("Committed", "提交成功").to_string(),
                    ));
                }
            },
        );
    }

    /// 提交成功后自动 Push（Commit and Push 入口）。
    ///
    /// 两步在同一个写队列任务、同一把排他锁内串行执行：提交失败
    /// 不 Push；Push 失败时提交保留在本地，合并后的 outcome 首行
    /// 明确说明这一点（`spawn_logged_write` 会把首行做成 Toast，
    /// 完整 stderr 进 Git 日志）。Push 走与变更面板 Push 按钮相同
    /// 的 `repo.push(false)`（默认远端）；带预览的 PushDialog 仍是
    /// 独立入口，本按钮的点击本身即推送确认，不再弹预览。
    pub fn commit_and_push(&self, message: String, all: bool, cx: &mut Context<RepoStore>) {
        self.spawn_logged_write(
            cx,
            move |repo| {
                repo.run_exclusive(|| {
                    let commit = repo.commit(&message, all)?;
                    if !commit.success {
                        return Ok(commit);
                    }
                    let push = match repo.push(false) {
                        Ok(outcome) => outcome,
                        // 无远端等 Push 前置错误也要走合并 outcome：
                        // 直接上抛会丢掉「提交已保留」的说明。
                        Err(err) => CommandOutcome {
                            command: "git push".to_string(),
                            success: false,
                            exit_code: match &err {
                                GitError::CommandFailed { code, .. } => *code,
                                _ => None,
                            },
                            stdout: String::new(),
                            stderr: err.to_string(),
                            duration_ms: 0,
                        },
                    };
                    Ok(compose_commit_and_push_outcome(commit, push))
                })
            },
            |outcome, store, cx| {
                if outcome.success {
                    store.commit_draft.clear();
                    store.amend_mode = false;
                    cx.emit(RepoEvent::toast_success(
                        crate::i18n::tr("Committed and pushed", "提交并 Push 完成").to_string(),
                    ));
                } else if outcome.stderr.starts_with(COMMIT_KEPT_PUSH_FAILED) {
                    // 提交已落地：草稿同样清掉，避免重复提交同一信息。
                    store.commit_draft.clear();
                    store.amend_mode = false;
                }
            },
        );
    }

    pub fn push(&self, set_upstream: bool, cx: &mut Context<RepoStore>) {
        self.spawn_logged_write_sync(
            SyncKind::Push,
            cx,
            move |repo| repo.run_exclusive(|| repo.push(set_upstream)),
            |outcome, _, cx| {
                if outcome.success {
                    cx.emit(RepoEvent::toast_success(
                        crate::i18n::tr("Pushed", "Push 完成").to_string(),
                    ));
                }
            },
        );
    }

    pub fn pull(&self, strategy: PullStrategy, cx: &mut Context<RepoStore>) {
        // Pull 停在冲突态时弹冲突文件列表（AS 式 Conflicts 对话框），
        // 不只给一条失败 Toast 让用户自己找冲突文件。
        self.spawn_logged_write_sync_conflicts(
            SyncKind::Pull,
            cx,
            move |repo| repo.run_exclusive(|| repo.pull(strategy)),
            |outcome, _, cx| {
                if outcome.success {
                    cx.emit(RepoEvent::toast_success(
                        crate::i18n::tr("Pulled", "Pull 完成").to_string(),
                    ));
                }
            },
        );
    }

    pub fn fetch(&self, cx: &mut Context<RepoStore>) {
        self.spawn_logged_write_sync(
            SyncKind::Fetch,
            cx,
            move |repo| repo.run_exclusive(|| repo.fetch()),
            |outcome, _, cx| {
                if outcome.success {
                    cx.emit(RepoEvent::toast_success(
                        crate::i18n::tr("Fetched", "Fetch 完成").to_string(),
                    ));
                }
            },
        );
    }

    pub fn switch_branch(&self, name: String, create: bool, cx: &mut Context<RepoStore>) {
        let name_for_toast = name.clone();
        self.spawn_logged_write(
            cx,
            move |repo| repo.run_exclusive(|| repo.switch_branch(&name, create)),
            move |outcome, store, cx| {
                if outcome.success {
                    store.record_branch_switch(&name_for_toast, cx);
                    let handle = StoreHandle::from_store(store);
                    handle.refresh_branches(cx);
                    cx.emit(RepoEvent::toast_success(format!(
                        "已切换至分支 {name_for_toast}"
                    )));
                }
            },
        );
    }

    /// 切换到远程跟踪分支（本地同名不存在时新建并设置上游）。
    pub fn switch_remote_branch(&self, name: String, cx: &mut Context<RepoStore>) {
        let name_for_toast = name.clone();
        self.spawn_logged_write(
            cx,
            move |repo| repo.run_exclusive(|| repo.switch_remote_branch(&name)),
            move |outcome, store, cx| {
                if outcome.success {
                    // 历史里记本地名：列表里本地行才是切换目标，
                    // 远程行同名时靠 committer 时间排序即可。
                    let local = name_for_toast
                        .split_once('/')
                        .map(|(_, rest)| rest)
                        .unwrap_or(&name_for_toast)
                        .to_string();
                    store.record_branch_switch(&local, cx);
                    let handle = StoreHandle::from_store(store);
                    handle.refresh_branches(cx);
                    cx.emit(RepoEvent::toast_success(format!(
                        "已切换至分支 {name_for_toast}"
                    )));
                }
            },
        );
    }

    /// 删除分支（非强制）。
    ///
    /// 只提供 `git branch -d` 的非强制删除：未合并的分支会被 git 拒绝，
    /// 而这正是我们想要的保护。强删需要用户明确去终端操作 —— 一次误点就
    /// 丢掉未合并分支的风险不值得为省一次切终端而承担。
    pub fn delete_branch(&self, name: String, cx: &mut Context<RepoStore>) {
        let name_for_history = name.clone();
        self.spawn_logged_write(
            cx,
            move |repo| repo.run_exclusive(|| repo.delete_branch(&name, false)),
            move |outcome, store, cx| {
                if outcome.success {
                    store.update_branch_history(cx, |history| {
                        history.retain(|h| h != &name_for_history);
                    });
                    StoreHandle::from_store(store).refresh_branches(cx);
                }
            },
        );
    }

    // ---------------------------------------------------------------- P1 进阶操作
    //
    // 以下方法全部沿用 `spawn_logged_write` 的既有形态：
    // - 内核方法**不自带**排他锁（见 core 各模块的「锁定约定」），
    //   这里统一用 `run_exclusive` 包裹；
    // - 完成后由 `after_write` 刷新 status 与 diff（铁律 2：不在 `update`
    //   闭包内嵌套二次 read/update 同一实体）。
    //
    // **冲突不是错误**：merge/rebase/cherry-pick/revert 遇到冲突时返回
    // `Ok(success: false)`，`spawn_logged_write` 会把 stderr 送进 BottomBar，
    // 而界面的「继续/中止」横幅由 `status.in_progress_op` 驱动 —— 不需要在这里
    // 额外判断冲突。

    /// 合并分支。
    pub fn merge_branch(&self, target: String, cx: &mut Context<RepoStore>) {
        let target_for_toast = target.clone();
        self.spawn_logged_write(
            cx,
            move |repo| repo.run_exclusive(|| repo.merge_branch(&target)),
            move |outcome, store, cx| {
                let handle = StoreHandle::from_store(store);
                handle.refresh_branches(cx);
                if outcome.success {
                    cx.emit(RepoEvent::toast_success(format!(
                        "已合并 {target_for_toast}"
                    )));
                }
                // 冲突时 intentionally 不弹「失败」语气的提示：底部状态栏会显示
                // in_progress_op 横幅，那才是用户需要的下一步指引。
            },
        );
    }

    /// 变基到目标分支。
    pub fn rebase_onto(&self, onto: String, cx: &mut Context<RepoStore>) {
        let onto_for_toast = onto.clone();
        self.spawn_logged_write(
            cx,
            move |repo| repo.run_exclusive(|| repo.rebase(&onto)),
            move |outcome, store, cx| {
                let handle = StoreHandle::from_store(store);
                handle.refresh_branches(cx);
                if outcome.success {
                    cx.emit(RepoEvent::toast_success(format!(
                        "已变基到 {onto_for_toast}"
                    )));
                }
            },
        );
    }

    /// 切换到目标分支并把目标分支变基到操作前的当前分支
    /// （Checkout and Rebase）。二次确认由 UI 负责。
    pub fn checkout_and_rebase(&self, target: String, cx: &mut Context<RepoStore>) {
        let target_for_toast = target.clone();
        self.spawn_logged_write(
            cx,
            move |repo| repo.run_exclusive(|| repo.checkout_and_rebase(&target)),
            move |outcome, store, cx| {
                if outcome.success {
                    store.record_branch_switch(&target_for_toast, cx);
                }
                let handle = StoreHandle::from_store(store);
                handle.refresh_branches(cx);
                if outcome.success {
                    cx.emit(RepoEvent::toast_success(format!(
                        "已切换至 {target_for_toast} 并完成变基"
                    )));
                }
            },
        );
    }

    /// 切换到目标分支并把操作前的当前分支合并进去
    /// （Checkout and Merge）。二次确认由 UI 负责。
    pub fn checkout_and_merge(&self, target: String, cx: &mut Context<RepoStore>) {
        let target_for_toast = target.clone();
        self.spawn_logged_write(
            cx,
            move |repo| repo.run_exclusive(|| repo.checkout_and_merge(&target)),
            move |outcome, store, cx| {
                if outcome.success {
                    store.record_branch_switch(&target_for_toast, cx);
                }
                let handle = StoreHandle::from_store(store);
                handle.refresh_branches(cx);
                if outcome.success {
                    cx.emit(RepoEvent::toast_success(format!(
                        "已切换至 {target_for_toast} 并完成合并"
                    )));
                }
            },
        );
    }

    /// 以 `base` 为起点新建分支并切换（New Branch from …）。
    pub fn create_branch_from(&self, name: String, base: String, cx: &mut Context<RepoStore>) {
        let name_for_toast = name.clone();
        self.spawn_logged_write(
            cx,
            move |repo| repo.run_exclusive(|| repo.create_branch_from(&name, &base)),
            move |outcome, store, cx| {
                if outcome.success {
                    store.record_branch_switch(&name_for_toast, cx);
                    let handle = StoreHandle::from_store(store);
                    handle.refresh_branches(cx);
                    cx.emit(RepoEvent::toast_success(format!(
                        "已新建并切换至分支 {name_for_toast}"
                    )));
                }
            },
        );
    }

    /// 重命名分支。
    pub fn rename_branch(&self, old: String, new: String, cx: &mut Context<RepoStore>) {
        let new_for_toast = new.clone();
        let old_for_history = old.clone();
        let new_for_history = new.clone();
        self.spawn_logged_write(
            cx,
            move |repo| repo.run_exclusive(|| repo.rename_branch(&old, &new)),
            move |outcome, store, cx| {
                if outcome.success {
                    store.update_branch_history(cx, |history| {
                        for entry in history.iter_mut() {
                            if *entry == old_for_history {
                                *entry = new_for_history.clone();
                            }
                        }
                    });
                    let handle = StoreHandle::from_store(store);
                    handle.refresh_branches(cx);
                    cx.emit(RepoEvent::toast_success(format!(
                        "已重命名为 {new_for_toast}"
                    )));
                }
            },
        );
    }

    /// 摘取提交。
    pub fn cherry_pick(&self, oid: String, cx: &mut Context<RepoStore>) {
        self.spawn_logged_write(
            cx,
            move |repo| repo.run_exclusive(|| repo.cherry_pick(&oid)),
            |_, store, cx| {
                StoreHandle::from_store(store).refresh_branches(cx);
            },
        );
    }

    /// 反向应用提交。`is_merge` 决定是否带 `-m 1`。
    pub fn revert_commit(&self, oid: String, is_merge: bool, cx: &mut Context<RepoStore>) {
        self.spawn_logged_write(
            cx,
            move |repo| repo.run_exclusive(|| repo.revert_commit(&oid, is_merge)),
            |_, store, cx| {
                StoreHandle::from_store(store).refresh_branches(cx);
            },
        );
    }

    /// 重置到指定提交。`ResetMode::Hard` 的二次确认由 UI 负责。
    pub fn reset_to_commit(
        &self,
        oid: String,
        mode: flint_core::ResetMode,
        cx: &mut Context<RepoStore>,
    ) {
        self.spawn_logged_write(
            cx,
            move |repo| repo.run_exclusive(|| repo.reset_to_commit(&oid, mode)),
            move |outcome, store, cx| {
                StoreHandle::from_store(store).refresh_branches(cx);
                if outcome.success {
                    cx.emit(RepoEvent::toast_success(match mode {
                        flint_core::ResetMode::Hard => "已重置（工作区改动已丢弃）".to_string(),
                        _ => "已重置".to_string(),
                    }));
                }
            },
        );
    }

    /// 继续当前进行中的操作（Continue Rebase / Cherry-pick / Revert / Merge）。
    pub fn continue_operation(&self, cx: &mut Context<RepoStore>) {
        self.spawn_logged_write(
            cx,
            move |repo| {
                repo.run_exclusive(|| {
                    let op = repo.status()?.in_progress_op;
                    match op {
                        Some(op) => repo.continue_operation(op),
                        // 没有进行中的操作：明确告知，而不是让 git 报一句
                        // `No rebase in progress?` 这种要靠猜的错误。
                        None => Err(flint_core::GitError::CommandFailed {
                            code: None,
                            stderr: "当前没有进行中的操作".to_string(),
                        }),
                    }
                })
            },
            |outcome, store, cx| {
                if outcome.success {
                    cx.emit(RepoEvent::toast_success(
                        crate::i18n::tr("Operation completed", "操作已完成").to_string(),
                    ));
                }
                StoreHandle::from_store(store).refresh_branches(cx);
            },
        );
    }

    /// 中止当前进行中的操作。
    pub fn abort_operation(&self, cx: &mut Context<RepoStore>) {
        self.spawn_logged_write(
            cx,
            move |repo| {
                repo.run_exclusive(|| {
                    let op = repo.status()?.in_progress_op;
                    match op {
                        Some(op) => repo.abort_operation(op),
                        None => Err(flint_core::GitError::CommandFailed {
                            code: None,
                            stderr: "当前没有进行中的操作".to_string(),
                        }),
                    }
                })
            },
            |outcome, store, cx| {
                if outcome.success {
                    cx.emit(RepoEvent::toast_success(
                        crate::i18n::tr("Operation aborted", "已中止当前操作").to_string(),
                    ));
                }
                StoreHandle::from_store(store).refresh_branches(cx);
            },
        );
    }

    /// 新建标签。`message` 为空串表示轻量标签。
    pub fn create_tag(&self, name: String, message: String, cx: &mut Context<RepoStore>) {
        self.create_tag_at(name, message, None, cx);
    }

    /// 在指定提交上创建标签。`target = None` 表示指向 `HEAD`。
    ///
    /// 单独一个方法而不是给 `create_tag` 加参数：绝大多数创建场景（工具栏、
    /// 快捷键）都指向 HEAD，让它们各自传 `None` 只是噪音；而 GitGraph 右键
    /// 「在此提交打标签」必须把目标显式带下去，否则标签会落到 HEAD 上，
    /// 用户以为标了旧版本、实际标了最新提交。
    pub fn create_tag_at(
        &self,
        name: String,
        message: String,
        target: Option<String>,
        cx: &mut Context<RepoStore>,
    ) {
        let name_for_toast = name.clone();
        self.spawn_logged_write(
            cx,
            move |repo| {
                repo.run_exclusive(|| {
                    let msg = (!message.trim().is_empty()).then_some(message.as_str());
                    repo.create_tag(&name, target.as_deref(), msg)
                })
            },
            move |outcome, store, cx| {
                if outcome.success {
                    let handle = StoreHandle::from_store(store);
                    handle.refresh_tags(cx);
                    cx.emit(RepoEvent::toast_success(format!(
                        "已创建标签 {name_for_toast}"
                    )));
                }
            },
        );
    }

    /// 删除标签。
    pub fn delete_tag(&self, name: String, cx: &mut Context<RepoStore>) {
        self.spawn_logged_write(
            cx,
            move |repo| repo.run_exclusive(|| repo.delete_tag(&name)),
            |outcome, store, cx| {
                if outcome.success {
                    StoreHandle::from_store(store).refresh_tags(cx);
                }
            },
        );
    }

    /// 推送标签。
    pub fn push_tag(&self, name: String, remote: Option<String>, cx: &mut Context<RepoStore>) {
        self.spawn_logged_write(
            cx,
            move |repo| repo.run_exclusive(|| repo.push_tag(&name, remote.as_deref())),
            |outcome, _, cx| {
                if outcome.success {
                    cx.emit(RepoEvent::toast_success(
                        crate::i18n::tr("Tag pushed", "标签已推送").to_string(),
                    ));
                }
            },
        );
    }

    /// 按显式选项推送。
    ///
    /// 与旧的 `push(set_upstream)` 分开：那个是「一键推当前分支」的快捷路径，
    /// 这个是 PushDialog 的完整路径（可选 remote、可勾 force-with-lease）。
    pub fn push_with_options(&self, opts: flint_core::PushOptions, cx: &mut Context<RepoStore>) {
        let lease = opts.force_with_lease;
        self.spawn_logged_write_sync(
            SyncKind::Push,
            cx,
            move |repo| repo.run_exclusive(|| repo.push_with_options(&opts)),
            move |outcome, store, cx| {
                if outcome.success {
                    // 推送成功后预览立即失效：ahead/behind 已变。
                    store.push_preview = None;
                    store.push_preview_refreshed = false;
                    let handle = StoreHandle::from_store(store);
                    handle.refresh_branches(cx);
                    cx.emit(RepoEvent::toast_success(if lease {
                        "已强制推送（--force-with-lease）".to_string()
                    } else {
                        "推送完成".to_string()
                    }));
                }
            },
        );
    }

    /// 重新计算推送预览。
    ///
    /// **纯本地计算，不联网**（见 core 的 `push_preview` 文档）。想拿联网后的
    /// 真实数字，用户应在弹窗里点「Fetch」按钮，那会显式触发 `fetch_and_preview`。
    pub fn load_push_preview(&self, remote: Option<String>, cx: &mut Context<RepoStore>) {
        self.spawn_load(
            cx,
            move |repo| repo.push_preview(remote.as_deref()),
            |res, store, cx| {
                match res {
                    Ok(preview) => {
                        store.push_preview = Some(Arc::new(preview));
                        store.push_preview_refreshed = false;
                    }
                    Err(err) => {
                        store.push_preview = None;
                        store.push_preview_refreshed = false;
                        cx.emit(RepoEvent::toast_error(humanize_error(&err)));
                    }
                }
                cx.notify();
            },
        );
    }

    pub fn fetch_and_preview(&self, remote: Option<String>, cx: &mut Context<RepoStore>) {
        let cmd = match remote.as_deref() {
            Some(name) => format!("git fetch --prune {name}"),
            None => "git fetch --all --prune".to_string(),
        };
        self.spawn_write_with_result_sync(
            Some(SyncKind::Fetch),
            cmd,
            cx,
            move |repo| {
                let outcome = repo.run_exclusive(|| match remote.as_deref() {
                    Some(name) => repo.fetch_remote(name),
                    None => repo.fetch(),
                })?;
                if !outcome.success {
                    return Err(GitError::CommandFailed {
                        code: outcome.exit_code,
                        stderr: outcome.stderr,
                    });
                }
                repo.push_preview(remote.as_deref())
            },
            |preview, store, _| {
                store.push_preview = Some(Arc::new(preview));
                store.push_preview_refreshed = true;
            },
        );
    }

    /// 刷新标签列表。
    pub fn refresh_tags(&self, cx: &mut Context<RepoStore>) {
        self.spawn_load(
            cx,
            |repo| repo.list_tags(),
            |tags, store, cx| {
                if let Ok(tags) = tags {
                    store.tags = tags;
                    cx.notify();
                }
            },
        );
    }

    /// 刷新远端列表。
    pub fn refresh_remotes(&self, cx: &mut Context<RepoStore>) {
        self.spawn_load(
            cx,
            |repo| repo.list_remotes(),
            |remotes, store, cx| {
                if let Ok(remotes) = remotes {
                    store.remotes = remotes;
                    cx.notify();
                }
            },
        );
    }

    pub fn add_to_gitignore(&self, pattern: String, cx: &mut Context<RepoStore>) {
        self.spawn_write(
            format!("add to .gitignore: {pattern}"),
            cx,
            move |repo| {
                repo.run_exclusive(|| repo.add_to_gitignore(&pattern))?;
                Ok(())
            },
            |store, cx| {
                let handle = StoreHandle::from_store(store);
                handle.refresh_status(cx);
            },
        );
    }

    fn spawn_write<F, C>(&self, command: String, cx: &mut Context<RepoStore>, work: F, on_ok: C)
    where
        F: FnOnce(&GitRepo) -> flint_core::Result<()> + Send + 'static,
        C: FnOnce(&mut RepoStore, &mut Context<RepoStore>) + 'static,
    {
        self.spawn_write_with_result(command, cx, work, |(), store, cx| on_ok(store, cx));
    }

    fn spawn_write_with_result<T, F, C>(
        &self,
        command: String,
        cx: &mut Context<RepoStore>,
        work: F,
        on_ok: C,
    ) where
        T: Send + 'static,
        F: FnOnce(&GitRepo) -> flint_core::Result<T> + Send + 'static,
        C: FnOnce(T, &mut RepoStore, &mut Context<RepoStore>) + 'static,
    {
        self.spawn_write_with_result_sync(None, command, cx, work, on_ok);
    }

    /// 同 `spawn_write_with_result`，但完成时（成功或失败）清
    /// `sync_in_flight`。开始标记由调用方在进入实体更新时用
    /// `try_begin_sync` 置位——`StoreHandle` 拿不到实体状态，
    /// 无法在这里做防重复判定。
    fn spawn_write_with_result_sync<T, F, C>(
        &self,
        sync: Option<SyncKind>,
        command: String,
        cx: &mut Context<RepoStore>,
        work: F,
        on_ok: C,
    ) where
        T: Send + 'static,
        F: FnOnce(&GitRepo) -> flint_core::Result<T> + Send + 'static,
        C: FnOnce(T, &mut RepoStore, &mut Context<RepoStore>) + 'static,
    {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let ids = self.ids.clone();
        let repo_for_after = repo.clone();
        cx.spawn(async move |this, cx| {
            let started = std::time::Instant::now();
            let res = cx
                .background_executor()
                .spawn(async move { work(&repo) })
                .await;
            let duration_ms = started.elapsed().as_millis() as u64;

            this.update(cx, |store, cx| {
                if !Arc::ptr_eq(&store.ids, &ids) {
                    return;
                }
                store.pending_writes = store.pending_writes.saturating_sub(1);
                if let Some(kind) = sync {
                    store.end_sync(kind);
                }
                match res {
                    Ok(val) => {
                        cx.emit(RepoEvent::CommandFinished(CommandOutcome {
                            command,
                            success: true,
                            exit_code: Some(0),
                            stdout: String::new(),
                            stderr: String::new(),
                            duration_ms,
                        }));
                        on_ok(val, store, cx);
                    }
                    Err(err) => {
                        let stderr = err.to_string();
                        let exit_code = match &err {
                            GitError::CommandFailed { code, .. } => *code,
                            _ => None,
                        };
                        cx.emit(RepoEvent::CommandFinished(CommandOutcome {
                            command,
                            success: false,
                            exit_code,
                            stdout: String::new(),
                            stderr,
                            duration_ms,
                        }));
                        cx.emit(RepoEvent::toast_error(humanize_error(&err)));
                    }
                }
                let handle = StoreHandle::new(ids, Some(repo_for_after));
                after_write(&handle, store, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn spawn_logged_write<F, C>(&self, cx: &mut Context<RepoStore>, work: F, on_done: C)
    where
        F: FnOnce(&GitRepo) -> flint_core::Result<CommandOutcome> + Send + 'static,
        C: FnOnce(&CommandOutcome, &mut RepoStore, &mut Context<RepoStore>) + 'static,
    {
        self.spawn_logged_write_sync_inner(None, false, cx, work, on_done);
    }

    /// 同步动作专用：完成时清 `sync_in_flight`（见
    /// `spawn_write_with_result_sync` 的分工说明）。
    fn spawn_logged_write_sync<F, C>(
        &self,
        kind: SyncKind,
        cx: &mut Context<RepoStore>,
        work: F,
        on_done: C,
    ) where
        F: FnOnce(&GitRepo) -> flint_core::Result<CommandOutcome> + Send + 'static,
        C: FnOnce(&CommandOutcome, &mut RepoStore, &mut Context<RepoStore>) + 'static,
    {
        self.spawn_logged_write_sync_inner(Some(kind), false, cx, work, on_done);
    }

    /// 同 [`Self::spawn_logged_write_sync`]，但命令结束后在同一后台
    /// 任务里查冲突文件：非空时发 `ConflictsDetected` 弹列表，并
    /// 抑制通用失败 Toast（弹窗本身就是提示，两处都报是噪音）。
    /// 冲突列表必须在后台查：完成回调在主线程，不能同步跑 git。
    fn spawn_logged_write_sync_conflicts<F, C>(
        &self,
        kind: SyncKind,
        cx: &mut Context<RepoStore>,
        work: F,
        on_done: C,
    ) where
        F: FnOnce(&GitRepo) -> flint_core::Result<CommandOutcome> + Send + 'static,
        C: FnOnce(&CommandOutcome, &mut RepoStore, &mut Context<RepoStore>) + 'static,
    {
        self.spawn_logged_write_sync_inner(Some(kind), true, cx, work, on_done);
    }

    fn spawn_logged_write_sync_inner<F, C>(
        &self,
        sync: Option<SyncKind>,
        check_conflicts: bool,
        cx: &mut Context<RepoStore>,
        work: F,
        on_done: C,
    ) where
        F: FnOnce(&GitRepo) -> flint_core::Result<CommandOutcome> + Send + 'static,
        C: FnOnce(&CommandOutcome, &mut RepoStore, &mut Context<RepoStore>) + 'static,
    {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let ids = self.ids.clone();
        let repo_for_after = repo.clone();
        cx.spawn(async move |this, cx| {
            let (res, conflict_paths) = cx
                .background_executor()
                .spawn(async move {
                    let res = work(&repo);
                    // 只在命令失败时查冲突：成功路径多跑一次 status
                    // 是浪费；失败但无冲突（网络/认证）也不弹列表。
                    let paths =
                        if check_conflicts && matches!(&res, Ok(outcome) if !outcome.success) {
                            repo.status()
                                .map(|st| st.conflicted_paths())
                                .unwrap_or_default()
                        } else {
                            Vec::new()
                        };
                    (res, paths)
                })
                .await;

            this.update(cx, |store, cx| {
                if !Arc::ptr_eq(&store.ids, &ids) {
                    return;
                }
                store.pending_writes = store.pending_writes.saturating_sub(1);
                if let Some(kind) = sync {
                    store.end_sync(kind);
                }
                match res {
                    Ok(outcome) => {
                        on_done(&outcome, store, cx);
                        if !conflict_paths.is_empty() {
                            cx.emit(RepoEvent::ConflictsDetected {
                                source: sync.map(|k| k.label().to_string()).unwrap_or_default(),
                                paths: conflict_paths,
                            });
                        } else if !outcome.success {
                            let summary = outcome
                                .stderr
                                .lines()
                                .next()
                                .unwrap_or("命令执行失败")
                                .trim()
                                .to_string();
                            cx.emit(RepoEvent::toast_error(summary));
                        }
                        cx.emit(RepoEvent::CommandFinished(outcome));
                    }
                    Err(err) => {
                        let outcome = CommandOutcome {
                            command: "git".to_string(),
                            success: false,
                            exit_code: match &err {
                                GitError::CommandFailed { code, .. } => *code,
                                _ => None,
                            },
                            stdout: String::new(),
                            stderr: err.to_string(),
                            duration_ms: 0,
                        };
                        cx.emit(RepoEvent::CommandFinished(outcome));
                        cx.emit(RepoEvent::toast_error(humanize_error(&err)));
                    }
                }
                let handle = StoreHandle::new(ids, Some(repo_for_after));
                after_write(&handle, store, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 读取文件文本并更新编码/EOL 状态。
    pub fn read_text_file(&self, path: String, cx: &mut Context<RepoStore>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let id = self.ids.next_file();
        let ids = self.ids.clone();
        let repo_root = repo.root().to_path_buf();
        let path_for_bg = path;

        // 读盘安排在后台，避免 >5MB 文件把首帧卡住。
        let buf = Arc::new(std::sync::Mutex::new(None::<DecodedText>));
        let buf_bg = buf.clone();
        cx.spawn(async move |this, cx| {
            let decoded =
                cx.background_executor()
                    .spawn(async move {
                        let full = repo_root.join(&path_for_bg);
                        // 超大文件只探测文件头，不整读解码（状态栏元信息足够）。
                        if let Ok(meta) = std::fs::metadata(&full) {
                            if flint_core::text::large_file::is_huge_file(meta.len()) {
                                let (encoding, has_bom, _) =
                                    flint_core::text::large_file::probe_encoding(&full)
                                        .unwrap_or((EncodingChoice::Utf8, false, 0));
                                return Some(DecodedText {
                                    text: String::new(),
                                    encoding,
                                    line_ending: LineEnding::Lf,
                                    has_bom,
                                    guard: LargeFileGuard {
                                        large_file_mode: true,
                                        has_overlong_line: false,
                                        byte_len: meta.len() as usize,
                                        longest_line_bytes: 0,
                                    },
                                    had_errors: false,
                                });
                            }
                        }
                        let bytes = std::fs::read(&full).ok()?;
                        Some(flint_core::text::encoding::detect_encoding(&bytes, None))
                    })
                    .await;

            if let Some(decoded) = decoded {
                *buf_bg.lock().unwrap_or_else(|e| e.into_inner()) = Some(decoded);
            }

            this.update(cx, |store, cx| {
                if !Arc::ptr_eq(&store.ids, &ids) || !store.ids.is_current_file(id) {
                    return;
                }
                let guard = buf.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(decoded) = guard.as_ref() {
                    store.active_encoding = Some(decoded.encoding.label());
                    store.active_line_ending = Some(decoded.line_ending.label());
                    store.large_file_mode = decoded.guard.should_disable_rich_features();
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 用内存文本与 Index 基准重算 Diff（Diff 右侧原地编辑的 200ms 防抖入口）。
    ///
    /// 这是**纯读**操作：不写工作区、不碰 Index，因此不进 `RepoWriteQueue`。
    /// 用户每敲一次键都会触发，若走写队列会和真正的写操作互相排队，
    /// 表现成「打字时暂存按钮卡住」。
    ///
    /// 结果写回 `worktree_diff` + `diff_generation`，与 `refresh_diff` 同一
    /// 数据通路 —— 因此防抖重算与普通刷新对 UI 完全同构，`dock.rs` 不需要
    /// 为「实时预览」单独开一条渲染分支。
    pub fn recompute_live_diff(&self, path: String, content: String, cx: &mut Context<RepoStore>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        // 与 `refresh_diff` 共用同一个序号发生器：编辑期的重算必须能作废
        // 更早的普通刷新，否则「点开文件 → 立刻打字」会看到旧 Diff 覆盖新预览。
        let id = self.ids.next_diff();
        let ids = self.ids.clone();
        let path_for_bg = path.clone();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { repo.diff_index_against_text(&path_for_bg, &content) })
                .await;

            this.update(cx, |store, cx| {
                if !Arc::ptr_eq(&store.ids, &ids) || !store.ids.is_current_diff(id) {
                    return;
                }
                store.active_path = Some(path);
                match result {
                    Ok(Some(diff)) => {
                        store.worktree_diff = Some(Arc::new(align_file_diff(&diff)));
                        store.active_file_diff = Some(Arc::new(diff));
                        store.diff_error = None;
                    }
                    Ok(None) => {
                        // 编辑内容与 Index 一致：没有差异，清空预览。
                        store.worktree_diff = None;
                        store.active_file_diff = None;
                        store.diff_error = None;
                    }
                    Err(err) => {
                        store.diff_error = Some(err.to_string());
                    }
                }
                store.diff_generation = store.diff_generation.wrapping_add(1);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 把 Diff 右侧编辑的内容按原编码/EOL/BOM 无损写回工作区。
    ///
    /// 写盘 + `after_write` 全部走写队列与后台线程：直接在主线程
    /// `fs::write` 一个大文件会卡住渲染帧，而绕过 `run_exclusive`
    /// 会和正在进行的暂存撞车。
    pub fn save_worktree_text(
        &self,
        path: String,
        content: String,
        encoding: EncodingChoice,
        line_ending: LineEnding,
        has_bom: bool,
        cx: &mut Context<RepoStore>,
    ) {
        let path_for_write = path.clone();
        let bytes = DecodedText {
            text: content,
            encoding,
            line_ending,
            has_bom,
            guard: LargeFileGuard {
                large_file_mode: false,
                has_overlong_line: false,
                byte_len: 0,
                longest_line_bytes: 0,
            },
            had_errors: false,
        }
        .encode();

        self.spawn_write(
            format!("write {path}"),
            cx,
            move |repo| {
                repo.run_exclusive(|| {
                    let full = repo.root().join(&path_for_write);
                    if let Some(parent) = full.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    write_file_atomic(&full, &bytes)?;
                    Ok(())
                })
            },
            move |store, cx| {
                cx.emit(RepoEvent::toast_success(format!("已写回 {path}")));
                let _ = store;
            },
        );
    }

    /// 拉取一页提交历史（供 Commit 拓扑图）。
    ///
    /// `append = true` 时追加到现有 `history_page`，用于「加载更多」。
    pub fn load_history_page(
        &self,
        rev: Option<String>,
        skip: usize,
        limit: usize,
        append: bool,
        cx: &mut Context<RepoStore>,
    ) {
        self.spawn_load(
            cx,
            move |repo| repo.history_page_for(rev.as_deref(), skip, limit),
            move |result, store, cx| match result {
                Ok(page) => {
                    if append {
                        store.history_page.rows.extend(page.rows);
                        store.history_page.has_more = page.has_more;
                        store.history_page.lane_count =
                            store.history_page.lane_count.max(page.lane_count);
                    } else {
                        store.history_page = page;
                    }
                    store.history_loaded = true;
                    store.history_generation = store.history_generation.wrapping_add(1);
                    cx.notify();
                }
                Err(err) => {
                    cx.emit(RepoEvent::toast_error(humanize_error(&err)));
                }
            },
        );
    }

    /// 按路径加载单文件历史（供 File History 视图）。
    pub fn load_file_history(
        &self,
        path: String,
        skip: usize,
        limit: usize,
        append: bool,
        cx: &mut Context<RepoStore>,
    ) {
        self.spawn_load(
            cx,
            move |repo| repo.file_history(&path, skip, limit),
            move |result, store, cx| match result {
                Ok(page) => {
                    if append {
                        store.history_page.rows.extend(page.rows);
                        store.history_page.has_more = page.has_more;
                        store.history_page.lane_count =
                            store.history_page.lane_count.max(page.lane_count);
                    } else {
                        store.history_page = page;
                    }
                    store.history_loaded = true;
                    store.history_generation = store.history_generation.wrapping_add(1);
                    cx.notify();
                }
                Err(err) => {
                    cx.emit(RepoEvent::toast_error(humanize_error(&err)));
                }
            },
        );
    }

    pub fn load_commit_diffs(&self, oid: String, cx: &mut Context<RepoStore>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        // 序号守卫：快速连点不同提交时，先发后到的旧结果不能覆盖
        // 当前选中提交的详情（审计「提交详情曾显示上一提交的变更」）。
        // 与 status/diff/file 三条流水线同一套机制。
        let id = self.ids.next_commit_diffs();
        let ids = self.ids.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let diffs = repo.commit_diffs(&oid);
                    let detail = repo.commit_detail(&oid).ok();
                    (diffs, detail)
                })
                .await;
            this.update(cx, |store, cx| {
                if !Arc::ptr_eq(&store.ids, &ids) || !store.ids.is_current_commit_diffs(id) {
                    return;
                }
                let (result, detail) = result;
                match result {
                    Ok(diffs) => {
                        store.commit_diffs = Arc::new(diffs);
                        store.commit_detail = detail;
                        store.commit_diffs_generation =
                            store.commit_diffs_generation.wrapping_add(1);
                        cx.notify();
                    }
                    Err(err) => {
                        store.commit_diffs = Arc::new(Vec::new());
                        store.commit_detail = None;
                        store.commit_diffs_generation =
                            store.commit_diffs_generation.wrapping_add(1);
                        cx.emit(RepoEvent::toast_error(humanize_error(&err)));
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// 加载冲突文件的三方内容。
    pub fn load_merge_file(&self, path: String, cx: &mut Context<RepoStore>) {
        self.spawn_load(
            cx,
            move |repo| repo.merge_file(&path),
            |result, store, cx| match result {
                Ok(file) => {
                    store.merge_file = Some(file);
                    store.merge_generation = store.merge_generation.wrapping_add(1);
                    cx.notify();
                }
                Err(err) => {
                    cx.emit(RepoEvent::toast_error(humanize_error(&err)));
                }
            },
        );
    }

    pub fn resolve_merge_file(&self, path: String, content: String, cx: &mut Context<RepoStore>) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let ids = self.ids.clone();
        let repo_for_after = repo.clone();
        let path_for_write = path.clone();
        cx.spawn(async move |this, cx| {
            let started = std::time::Instant::now();
            let res = cx
                .background_executor()
                .spawn(async move { repo.resolve_merge(&path_for_write, &content) })
                .await;
            let duration_ms = started.elapsed().as_millis() as u64;

            this.update(cx, |store, cx| {
                if !Arc::ptr_eq(&store.ids, &ids) {
                    return;
                }
                store.pending_writes = store.pending_writes.saturating_sub(1);
                match res {
                    Ok(()) => {
                        store.merge_file = None;
                        store.merge_generation = store.merge_generation.wrapping_add(1);
                        cx.emit(RepoEvent::CommandFinished(CommandOutcome {
                            command: format!("git add -- {path}"),
                            success: true,
                            exit_code: Some(0),
                            stdout: String::new(),
                            stderr: String::new(),
                            duration_ms,
                        }));
                        cx.emit(RepoEvent::toast_success(format!("已解决并暂存 {path}")));
                    }
                    Err(err) => {
                        let msg = humanize_error(&err);
                        cx.emit(RepoEvent::CommandFinished(CommandOutcome {
                            command: format!("git add -- {path}"),
                            success: false,
                            exit_code: None,
                            stdout: String::new(),
                            stderr: err.to_string(),
                            duration_ms,
                        }));
                        cx.emit(RepoEvent::MergeFailed(msg.clone()));
                        cx.emit(RepoEvent::toast_error(msg));
                    }
                }
                let handle = StoreHandle::new(ids, Some(repo_for_after));
                after_write(&handle, store, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 二进制冲突二选一：`git checkout --ours/--theirs` + `git add`。
    ///
    /// 两步必须在**同一个** `run_exclusive` 内完成：中间被人插入一次
    /// `git add` 就会把未选定的版本写进 Index。
    pub fn resolve_binary_merge(
        &self,
        path: String,
        accept_ours: bool,
        cx: &mut Context<RepoStore>,
    ) {
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let ids = self.ids.clone();
        let repo_for_after = repo.clone();
        let path_for_write = path.clone();
        let flag = if accept_ours { "--ours" } else { "--theirs" };
        cx.spawn(async move |this, cx| {
            let started = std::time::Instant::now();
            let res = cx
                .background_executor()
                .spawn(async move {
                    repo.run_exclusive(|| {
                        let spec = literal_pathspec(&path_for_write);
                        let out = repo.run_logged(&["checkout", flag, "--", &spec])?;
                        if !out.success {
                            return Err(GitError::CommandFailed {
                                code: out.exit_code,
                                stderr: out.stderr,
                            });
                        }
                        let added = repo.run_logged(&["add", "--", &spec])?;
                        if !added.success {
                            return Err(GitError::CommandFailed {
                                code: added.exit_code,
                                stderr: added.stderr,
                            });
                        }
                        Ok(())
                    })
                })
                .await;
            let duration_ms = started.elapsed().as_millis() as u64;

            this.update(cx, |store, cx| {
                if !Arc::ptr_eq(&store.ids, &ids) {
                    return;
                }
                store.pending_writes = store.pending_writes.saturating_sub(1);
                match res {
                    Ok(()) => {
                        store.merge_file = None;
                        store.merge_generation = store.merge_generation.wrapping_add(1);
                        cx.emit(RepoEvent::CommandFinished(CommandOutcome {
                            command: format!("git checkout {flag} -- {path}"),
                            success: true,
                            exit_code: Some(0),
                            stdout: String::new(),
                            stderr: String::new(),
                            duration_ms,
                        }));
                        cx.emit(RepoEvent::toast_success(format!(
                            "已解决 {path}（二进制二选一）"
                        )));
                    }
                    Err(err) => {
                        let msg = humanize_error(&err);
                        cx.emit(RepoEvent::MergeFailed(msg.clone()));
                        cx.emit(RepoEvent::toast_error(msg));
                    }
                }
                let handle = StoreHandle::new(ids, Some(repo_for_after));
                after_write(&handle, store, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 刷新 Stash 列表。
    pub fn refresh_stashes(&self, cx: &mut Context<RepoStore>) {
        self.spawn_load(
            cx,
            |repo| repo.stash_list(),
            |result, store, cx| {
                if let Ok(list) = result {
                    store.stashes = list;
                    cx.notify();
                }
            },
        );
    }

    pub fn create_stash(
        &self,
        message: Option<String>,
        include_untracked: bool,
        cx: &mut Context<RepoStore>,
    ) {
        let msg = message.clone();
        self.spawn_write(
            "git stash push".to_string(),
            cx,
            move |repo| {
                repo.run_exclusive(|| {
                    let out = repo.stash_save(msg.as_deref(), include_untracked)?;
                    if !out.success {
                        return Err(GitError::CommandFailed {
                            code: out.exit_code,
                            stderr: out.stderr,
                        });
                    }
                    Ok(())
                })
            },
            |store, cx| {
                StoreHandle::from_store(store).refresh_stashes(cx);
                cx.emit(RepoEvent::toast_success(
                    crate::i18n::tr("Stash created", "已创建 Stash").to_string(),
                ));
            },
        );
    }

    /// Apply / Pop 一条 stash。
    pub fn apply_stash(&self, index: usize, pop: bool, cx: &mut Context<RepoStore>) {
        self.spawn_write(
            format!(
                "git stash {} stash@{{{index}}}",
                if pop { "pop" } else { "apply" }
            ),
            cx,
            move |repo| {
                repo.run_exclusive(|| {
                    let out = repo.stash_apply(index, pop)?;
                    if !out.success {
                        return Err(GitError::CommandFailed {
                            code: out.exit_code,
                            stderr: out.stderr,
                        });
                    }
                    Ok(())
                })
            },
            move |store, cx| {
                if pop {
                    StoreHandle::from_store(store).refresh_stashes(cx);
                }
                cx.emit(RepoEvent::toast_success(format!(
                    "已{} stash@{{{index}}}",
                    if pop { "弹出" } else { "应用" }
                )));
            },
        );
    }

    /// 丢弃一条 stash（不可逆，调用方负责二次确认）。
    pub fn drop_stash(&self, index: usize, cx: &mut Context<RepoStore>) {
        self.spawn_write(
            format!("git stash drop stash@{{{index}}}"),
            cx,
            move |repo| {
                repo.run_exclusive(|| {
                    let out = repo.stash_drop(index)?;
                    if !out.success {
                        return Err(GitError::CommandFailed {
                            code: out.exit_code,
                            stderr: out.stderr,
                        });
                    }
                    Ok(())
                })
            },
            move |store, cx| {
                StoreHandle::from_store(store).refresh_stashes(cx);
                cx.emit(RepoEvent::toast_success(format!(
                    "已删除 stash@{{{index}}}"
                )));
            },
        );
    }

    /// 预览一条 stash 的 Diff。
    pub fn load_stash_diff(&self, index: usize, cx: &mut Context<RepoStore>) {
        self.spawn_load(
            cx,
            move |repo| repo.stash_show_diff(index),
            |result, store, cx| match result {
                Ok(diffs) => {
                    store.stash_diffs = Arc::new(diffs);
                    store.stash_diff_generation = store.stash_diff_generation.wrapping_add(1);
                    cx.notify();
                }
                Err(err) => cx.emit(RepoEvent::toast_error(humanize_error(&err))),
            },
        );
    }

    /// 拉取单文件 blame。
    pub fn load_blame(&self, path: String, cx: &mut Context<RepoStore>) {
        let path_for_store = path.clone();
        self.spawn_load(
            cx,
            move |repo| repo.blame_file(&path),
            move |result, store, cx| match result {
                Ok(lines) => {
                    store.blame_path = Some(path_for_store);
                    store.blame_lines = Arc::new(lines);
                    store.blame_generation = store.blame_generation.wrapping_add(1);
                    cx.notify();
                }
                Err(_err) => {
                    // 未跟踪文件无法 blame：清空即可。行内注释默认
                    // 开启、打开文件即拉取，这里弹错会让每个未跟踪
                    // 文件都报一次错；无数据时注释与行侧栏自然不显示。
                    store.blame_path = Some(path_for_store);
                    store.blame_lines = Arc::new(Vec::new());
                    store.blame_generation = store.blame_generation.wrapping_add(1);
                    cx.notify();
                }
            },
        );
    }

    /// 后台加载最近提交信息，缓存到 `RepoStore`（Amend 回填 + 历史复用）。
    ///
    /// 加载时机：接入仓库、写操作完成、watcher 发现外部 Git 变化。
    /// 读取失败（空仓库无提交）时保留旧值不清零，避免一次瞬时
    /// 失败让回填与历史列表同时失效。
    pub fn load_commit_messages(&self, cx: &mut Context<RepoStore>) {
        self.spawn_load(
            cx,
            |repo| repo.recent_commit_messages(20),
            |messages, store, cx| {
                if let Ok(messages) = messages {
                    if !messages.is_empty() {
                        store.last_commit_message = messages.first().cloned();
                        store.commit_message_history = messages;
                        cx.notify();
                    }
                }
            },
        );
    }

    /// 刷新分支列表，并按「最近切换 → 最近更新」排序。
    ///
    /// 切换历史与分支列表同一次后台加载读回；内存里已有更新记录时
    /// 以内存为准、盘上条目补在后面（落盘是异步的，盘上可能还差
    /// 最近一次切换）。
    pub fn refresh_branches(&self, cx: &mut Context<RepoStore>) {
        self.spawn_load(
            cx,
            |repo| {
                let history = load_branch_history(&repo.root().to_string_lossy());
                (repo.list_branches(), history)
            },
            |(branches, disk_history), store, cx| {
                if let Ok(mut branches) = branches {
                    let mut history = store.branch_history.take().unwrap_or_default();
                    for entry in disk_history {
                        if !history.contains(&entry) {
                            history.push(entry);
                        }
                    }
                    history.truncate(BRANCH_HISTORY_LIMIT);
                    sort_branches(&mut branches, &history);
                    store.branch_history = Some(history);
                    store.branches = branches;
                    cx.notify();
                }
            },
        );
    }
}

/// Git 命令日志的环形缓冲。
///
/// 只保留最近 [`CAPACITY`] 条。写命令失败（pre-commit hook 拦截、SSH 鉴权失败）
/// 的完整 stderr 必须原样留着——这是用户排查的唯一线索，截断等于把线索丢了。
pub struct GitLogStore {
    entries: Vec<CommandOutcome>,
    /// 是否有未查看的失败。底栏据此高亮入口。
    pub has_unseen_failure: bool,
}

impl GitLogStore {
    pub const CAPACITY: usize = 500;

    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            has_unseen_failure: false,
        }
    }

    pub fn push(&mut self, outcome: CommandOutcome) {
        if !outcome.success {
            self.has_unseen_failure = true;
        }
        self.entries.push(outcome);
        // 用 drain 而不是 remove(0)：超容量时一次丢掉溢出的头部，
        // 避免每写一条都整体搬移内存。
        if self.entries.len() > Self::CAPACITY {
            let overflow = self.entries.len() - Self::CAPACITY;
            self.entries.drain(..overflow);
        }
    }

    pub fn entries(&self) -> &[CommandOutcome] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 用户展开底栏后调用，清掉未读标记。
    pub fn mark_seen(&mut self) {
        self.has_unseen_failure = false;
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.has_unseen_failure = false;
    }

    /// 最近一条失败记录，供状态栏直接显示一行摘要。
    pub fn last_failure(&self) -> Option<&CommandOutcome> {
        self.entries.iter().rev().find(|e| !e.success)
    }
}

impl Default for GitLogStore {
    fn default() -> Self {
        Self::new()
    }
}

/// 丢弃回滚的撤销环形栈。
///
/// 执行 `discard_worktree_lines` 前把即将丢弃的补丁存进来，用户点「撤销回滚」
/// 时正向 `apply_patch` 就能原样恢复。容量 20 条的取舍：
/// 再大就会占掉可观内存（一个 5MB 文件的补丁可能上 MB）。
pub struct UndoRing {
    entries: std::collections::VecDeque<UndoEntry>,
    capacity: usize,
}

/// 一次可撤销的回滚。
#[derive(Debug, Clone)]
pub struct UndoEntry {
    /// 仓库相对路径。
    pub path: String,
    /// 被丢弃的补丁（正向形式，重放即可恢复内容）。
    pub patch: String,
    /// 给人看的一行描述，例如「回滚 src/main.rs 第 12-18 行」。
    pub label: String,
}

impl UndoRing {
    pub const DEFAULT_CAPACITY: usize = 20;

    pub fn new() -> Self {
        Self::with_capacity(Self::DEFAULT_CAPACITY)
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: std::collections::VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    pub fn push(&mut self, entry: UndoEntry) {
        if self.entries.len() == self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
    }

    /// 取出最近一条（撤销回滚后即失效，不能重复应用）。
    pub fn pop(&mut self) -> Option<UndoEntry> {
        self.entries.pop_back()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl Default for UndoRing {
    fn default() -> Self {
        Self::new()
    }
}

/// 文本指纹：字节长度 + 两个独立 64 位哈希。
///
/// 用途是替代「保存一份已保存全文」做脏判定。双哈希加长度使误判
/// （改动后指纹恰好相同）的概率可忽略；指纹本身不参与持久化，
/// 跨进程稳定性不作要求，但算法是确定的，测试可复现。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextFingerprint {
    pub byte_len: usize,
    hash_a: u64,
    hash_b: u64,
}

impl TextFingerprint {
    pub fn of(text: &str) -> Self {
        // FNV-1a 与一个多项式滚动哈希，参数不同、雪崩特性互补。
        let mut a: u64 = 0xcbf2_9ce4_8422_2325;
        let mut b: u64 = 0x9e37_79b9_7f4a_7c15;
        for &byte in text.as_bytes() {
            a ^= u64::from(byte);
            a = a.wrapping_mul(0x0000_0100_0000_01b3);
            b = b.wrapping_mul(0x100_0000_01b3) ^ u64::from(byte).wrapping_add(0x9e37_79b9);
            b ^= b >> 29;
        }
        Self {
            byte_len: text.len(),
            hash_a: a,
            hash_b: b,
        }
    }

    pub fn empty() -> Self {
        Self::of("")
    }

    pub fn matches(&self, text: &str) -> bool {
        self.byte_len == text.len() && *self == Self::of(text)
    }
}

/// 一个打开的文件 Tab。
///
/// `editor` 是 `Option`：会话恢复时**只有 `active_index` 指向的那一个 Tab**
/// 会立刻建 `EditorState` 并加载 Tree-sitter 语法，其余 Tab 只留
/// [`LazyTabMeta`] 占位（「Tab 会话恢复惰性化」）。
///
/// 为什么惰性化值得把 `editor` 变成 `Option`：一个 `EditorState` 会持有一份
/// `ropey::Rope`、一套高亮器与折叠状态。恢复 10 个 Tab 就是 10 份，其中 9 份
/// 在用户点进去之前完全不可见——它们直接顶在首帧路径上。
pub struct Tab {
    /// 仓库相对路径；未保存的临时缓冲区用 `scratch:<n>` 形式。
    pub path: String,
    /// 显示名（文件名，不含目录）。
    pub display: String,
    /// 编辑器实体；惰性 Tab 在首次激活前为 `None`。
    ///
    /// 所有读取它的地方都必须先过 [`Tab::editor_entity`]，不要直接 `unwrap`：
    /// 未激活的 Tab 在退出时仍要被原样写回快照。
    pub editor: Option<Entity<EditorState>>,
    /// 已保存文本的指纹（长度 + 双哈希），用于判断 `is_dirty`。
    /// 不保存全文：编辑器已持有一份 rope，再存一份完整文本等于每个
    /// Tab 的常驻内存翻倍，大文件尤其明显。
    pub saved_fingerprint: TextFingerprint,
    /// 脏标记缓存。只在编辑变更、保存、重读时按指纹重算，
    /// 渲染路径直接读它，不再逐帧拷贝并比较全文。
    pub dirty: bool,
    /// 是否大文件降级模式（关高亮与折叠）。
    pub large_file: bool,
    /// 编码与换行符，用于无损写回。
    pub encoding: String,
    pub line_ending: &'static str,
    pub encoding_choice: EncodingChoice,
    pub line_ending_kind: LineEnding,
    pub has_bom: bool,
    pub guard: LargeFileGuard,
    /// 惰性占位元数据；`Some` 表示编辑器尚未建好。
    pub lazy: Option<LazyTabMeta>,
}

/// 惰性 Tab 的占位数据。
///
/// 保存**原始会话快照**而不是「重新推导」的等价物，是为了让退出时能原样写回：
/// 用户上次在这个 Tab 里的光标行、列与滚动位置，在它从未被点开过的前提下
/// 必须逐字节保持不变。这是惰性恢复必须验证的位置保真点。
#[derive(Debug, Clone, PartialEq)]
pub struct LazyTabMeta {
    /// 会话恢复时的原始快照。退出时若仍未激活，整份写回。
    pub snapshot: flint_core::session::TabSnapshot,
    /// 是否 `scratch:` 草稿缓冲（激活时从 SessionStore 取内容而不是读盘）。
    pub scratch: bool,
}

impl Tab {
    /// 取编辑器实体。惰性 Tab 返回 `None`。
    pub fn editor_entity(&self) -> Option<&Entity<EditorState>> {
        self.editor.as_ref()
    }

    /// 当前是否有未保存修改。
    ///
    /// 惰性 Tab 没有编辑器可读，只能采信会话快照里的 `is_dirty`：
    /// 那份标记是上次退出时算出来的，且对应草稿仍完整躺在 SessionStore 里，
    /// 所以它不仅是个近似值，而是唯一的真相来源。
    pub fn is_dirty(&self, _cx: &App) -> bool {
        match &self.editor {
            Some(_) => self.dirty,
            None => self.lazy.as_ref().is_some_and(|m| m.snapshot.is_dirty),
        }
    }

    /// 记录一份刚保存（或刚从磁盘读入）的文本为干净基线。
    pub fn mark_saved(&mut self, text: &str) {
        self.saved_fingerprint = TextFingerprint::of(text);
        self.dirty = false;
    }

    /// 按当前编辑器文本重算脏标记。编辑变更事件里调用，
    /// 撤销回保存点时指纹重新相等，脏标记随之清除。
    pub fn refresh_dirty(&mut self, current_text: &str) {
        self.dirty = !self.saved_fingerprint.matches(current_text);
    }

    /// 显示名，供 Tab 条渲染。
    ///
    /// Phase 4：脏标记不再拼进标题字符串——`●` 是 Unicode 替身。
    /// Tab 条渲染时按 [`Self::is_dirty`] 在标题前画一个 8px 实心
    /// 圆点（`workbench/tabs.rs` 的 Tab 条渲染，沿用 Phase 3 分支
    /// 标记的 `rounded_full` 写法），标题本身只是文件名。
    pub fn title(&self) -> SharedString {
        SharedString::from(self.display.clone())
    }
}

/// 多 Tab 编辑器状态。
pub struct TabStore {
    pub tabs: Vec<Tab>,
    pub active: usize,
}

impl TabStore {
    pub fn new() -> Self {
        Self {
            tabs: Vec::new(),
            active: 0,
        }
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    /// 已打开的文件路径（不含 scratch）。
    pub fn open_paths(&self) -> Vec<String> {
        self.tabs
            .iter()
            .filter(|t| !t.path.starts_with("scratch:"))
            .map(|t| t.path.clone())
            .collect()
    }

    pub fn find(&self, path: &str) -> Option<usize> {
        self.tabs.iter().position(|t| t.path == path)
    }

    /// 关闭 Tab 并修正激活下标。
    ///
    /// 关掉最后一个 Tab 时 `active` 归零但 `tabs` 为空，
    /// 因此所有读取都必须过 [`Self::active_tab`] 的 `Option`。
    pub fn close(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        self.tabs.remove(index);
        if index < self.active {
            self.active -= 1;
        } else if self.active >= self.tabs.len() && !self.tabs.is_empty() {
            self.active = self.tabs.len() - 1;
        }
    }

    /// 把 `from` 处的 Tab 移到下标 `to`（移除后口径，与 gpui-kit 1.1
    /// `TabBar::on_reorder` 回调一致：`to` 是移动完成后该 Tab 占据的
    /// 下标）。激活下标跟随被移 Tab；其它 Tab 相对顺序不变。
    /// 越界或原地移动返回 `false`，不改状态。
    pub fn reorder(&mut self, from: usize, to: usize) -> bool {
        if from >= self.tabs.len() || to >= self.tabs.len() || from == to {
            return false;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = if self.active == from {
            to
        } else if from < self.active && self.active <= to {
            self.active - 1
        } else if to <= self.active && self.active < from {
            self.active + 1
        } else {
            self.active
        };
        true
    }
}

impl Default for TabStore {
    fn default() -> Self {
        Self::new()
    }
}

/// 按目录聚合的变更树节点（Local Changes 的树视图）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirNode {
    /// 目录相对路径，根为空串。
    pub path: String,
    pub files: Vec<String>,
    pub children: Vec<String>,
}

/// 把扁平的变更文件列表聚合成目录树。
///
/// 返回 `(目录列表, 根的直接文件)`。目录按路径字典序，文件同样排序，
/// 保证每次刷新的顺序稳定——否则用户勾选时列表会跳动。
pub fn build_change_tree(paths: &[String]) -> (Vec<DirNode>, Vec<String>) {
    use std::collections::BTreeMap;

    let mut dirs: BTreeMap<String, DirNode> = BTreeMap::new();
    dirs.insert(
        String::new(),
        DirNode {
            path: String::new(),
            files: Vec::new(),
            children: Vec::new(),
        },
    );

    for path in paths {
        let parts: Vec<&str> = path.split('/').collect();
        let (file_name, dir_parts) = match parts.split_last() {
            Some((file, dirs_part)) => (file.to_string(), dirs_part),
            None => continue,
        };

        // 逐级建目录节点。
        let mut accumulated: Vec<&str> = Vec::new();
        for seg in dir_parts {
            let parent_key = accumulated.join("/");
            accumulated.push(seg);
            let key = accumulated.join("/");
            if !dirs.contains_key(&key) {
                dirs.insert(
                    key.clone(),
                    DirNode {
                        path: key.clone(),
                        files: Vec::new(),
                        children: Vec::new(),
                    },
                );
                if let Some(parent) = dirs.get_mut(&parent_key) {
                    if !parent.children.contains(&key) {
                        parent.children.push(key);
                    }
                }
            }
        }

        let key = accumulated.join("/");
        if let Some(node) = dirs.get_mut(&key) {
            node.files.push(file_name);
        }
    }

    let root = dirs.remove("").unwrap_or(DirNode {
        path: String::new(),
        files: Vec::new(),
        children: Vec::new(),
    });

    let mut list: Vec<DirNode> = dirs.into_values().collect();
    for node in &mut list {
        node.files.sort();
        node.children.sort();
    }
    list.sort_by(|a, b| a.path.cmp(&b.path));

    let mut root_files = root.files;
    root_files.sort();
    (list, root_files)
}

/// 模糊匹配（Cmd+P Quick Open 用）。
///
/// 打分规则刻意简单：连续命中加分、词首命中加分、越短越优先。
/// 不引 `fuzzy-matcher` crate 是为了不让第三方匹配算法进包体，
/// 且这里的路径匹配需求远没有通用模糊搜索复杂。
pub fn fuzzy_score(needle: &str, haystack: &str) -> Option<i32> {
    if needle.is_empty() {
        return Some(0);
    }
    let hay_lower: Vec<char> = haystack.to_lowercase().chars().collect();
    let needle_lower: Vec<char> = needle.to_lowercase().chars().collect();

    let mut score = 0i32;
    let mut hi = 0usize;
    let mut prev_matched = false;

    for nc in &needle_lower {
        let mut found = false;
        while hi < hay_lower.len() {
            if hay_lower[hi] == *nc {
                found = true;
                // 连续命中：比打散的命中更可能是用户想要的。
                if prev_matched {
                    score += 5;
                }
                // 词首命中（路径分隔符、下划线、连字符之后）加分。
                if hi == 0 || matches!(hay_lower[hi - 1], '/' | '_' | '-' | '.') {
                    score += 8;
                }
                score += 1;
                hi += 1;
                prev_matched = true;
                break;
            }
            // 跳过一个字符即视为「打散」，连续性中断。
            prev_matched = false;
            hi += 1;
            score -= 1;
        }
        if !found {
            return None;
        }
    }

    // 短路径优先：匹配消耗的跳跃越少越好。
    score -= (hay_lower.len() as i32) / 8;
    Some(score)
}

/// 路径任一分量以 '.' 开头（点目录或点文件，如 `.agent/x.md`、`.gitignore`、
/// `src/.hidden/f.rs`）记为隐藏 tier。
///
/// 隐藏文件仍可被搜到，只是在排序时降权，避免空查询时 '.' 的字典序
/// 让点目录文件顶到普通文件前面。
fn hidden_tier(path: &str) -> u8 {
    if path.split('/').any(|part| part.starts_with('.')) {
        1
    } else {
        0
    }
}

/// Quick Open 的候选排序。
pub fn rank_paths<'a>(needle: &str, paths: &'a [String], limit: usize) -> Vec<(&'a String, i32)> {
    let mut scored: Vec<(&String, i32)> = paths
        .iter()
        .filter_map(|p| fuzzy_score(needle, p).map(|s| (p, s)))
        .collect();
    // 先按隐藏 tier 升序，再按分数降序，同分时按路径字典序，保证结果稳定。
    scored.sort_by(|a, b| {
        hidden_tier(a.0)
            .cmp(&hidden_tier(b.0))
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.0.cmp(b.0))
    });
    scored.truncate(limit);
    scored
}

/// 文件树 / Quick Open 扫描时跳过的噪声目录（文件与目录扫描共用同一份，
/// 否则两边口径漂移会出现「树上有、搜不到」或反之）。
const SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    "dist",
    "build",
    ".next",
    ".venv",
    "vendor",
    "__pycache__",
    ".dsh-corepack",
    ".pnpm-store",
    ".gradle",
    ".cxx",
    ".externalNativeBuild",
];

/// 递归列出仓库内所有可被 Quick Open 找到的文件。
///
/// 刻意**不**复用 `git ls-files`：未跟踪文件也应当能被 Cmd+P 找到。
/// 但必须跳过 `.git`、`target`、`node_modules` 等噪声目录，
/// 否则在一个 Rust 项目里会扫出几万个构建产物。
pub fn list_tracked_files(root: &Path, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        if out.len() >= limit {
            break;
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            // 系统垃圾（.DS_Store / Thumbs.db 等）与噪声目录同口径跳过，
            // 文件树与 Quick Open 共用此扫描，不会出现一边有一边无。
            if SKIP_DIRS.contains(&name.as_str()) || flint_core::is_os_junk_name(&name) {
                continue;
            }
            let path = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                stack.push(path);
            } else if ft.is_file() {
                if let Ok(rel) = path.strip_prefix(root) {
                    out.push(rel.to_string_lossy().replace('\\', "/"));
                }
                if out.len() >= limit {
                    break;
                }
            }
        }
    }

    out.sort();
    out
}

/// 递归列出仓库内所有目录（含空目录），供文件树展示。
///
/// 与 [`list_tracked_files`] 分开扫：Quick Open 只要文件，
/// 而文件树若只靠文件推导目录，新建的空文件夹永远不出现。
/// 跳过口径与文件扫描共用 [`SKIP_DIRS`]。
pub fn list_repo_dirs(root: &Path, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        if out.len() >= limit {
            break;
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            // 系统垃圾（.DS_Store / Thumbs.db 等）与噪声目录同口径跳过，
            // 文件树与 Quick Open 共用此扫描，不会出现一边有一边无。
            if SKIP_DIRS.contains(&name.as_str()) || flint_core::is_os_junk_name(&name) {
                continue;
            }
            let path = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                if let Ok(rel) = path.strip_prefix(root) {
                    out.push(rel.to_string_lossy().replace('\\', "/"));
                }
                stack.push(path);
                if out.len() >= limit {
                    break;
                }
            }
        }
    }

    out.sort();
    out
}

/// 分支 → 上游的同步状态摘要。
pub fn sync_summary(status: &RepoStatus) -> String {
    let b = &status.branch;
    match (b.ahead, b.behind) {
        (0, 0) => String::new(),
        (a, 0) => format!("↑{a}"),
        (0, behind) => format!("↓{behind}"),
        (a, behind) => format!("↑{a} ↓{behind}"),
    }
}

/// Commit and Push 中 Push 失败时 outcome 的首行说明。
pub const COMMIT_KEPT_PUSH_FAILED: &str = "提交成功，Push 失败（提交已保留在本地）";

/// 把 Commit 与 Push 两步结果合并成一条日志 outcome（纯逻辑）。
///
/// Push 失败时 stderr 首行固定为 [`COMMIT_KEPT_PUSH_FAILED`]，
/// 后接 Push 的原始 stderr；成功时两步 stdout 拼接保留。
pub fn compose_commit_and_push_outcome(
    commit: CommandOutcome,
    push: CommandOutcome,
) -> CommandOutcome {
    let success = commit.success && push.success;
    let stderr = if push.success {
        push.stderr.clone()
    } else {
        format!("{COMMIT_KEPT_PUSH_FAILED}：\n{}", push.stderr)
    };
    CommandOutcome {
        command: format!("{} && {}", commit.command, push.command),
        success,
        exit_code: push.exit_code,
        stdout: format!("{}{}", commit.stdout, push.stdout),
        stderr,
        duration_ms: commit.duration_ms + push.duration_ms,
    }
}

/// 写任务完成后的合并刷新。
///
/// 连续勾选多行会短时间内完成多次写，每次都全量刷新状态 + Diff 会浪费。
/// 这里不做显式防抖（GPUI 的 `cx.notify()` 本身合并到下一帧），
/// 但把「状态 + 当前 Diff」合成一个入口，避免调用方漏掉其中一半。
pub fn after_write(handle: &StoreHandle, store: &RepoStore, cx: &mut Context<RepoStore>) {
    handle.refresh_status(cx);
    // 提交 / Amend 后最近一条提交信息已变，Amend 回填缓存必须跟着刷新。
    handle.load_commit_messages(cx);
    if let Some(path) = store.active_path.clone() {
        handle.refresh_diff(path, cx);
    }
}

/// 把内核错误转成给用户看的一行中文说明。
///
/// 内核错误本身保留 git 原始 stderr（底栏日志面板要原文回显），
/// 但状态栏与 Toast 只需要一句人话。
pub fn humanize_error(err: &flint_core::GitError) -> String {
    use flint_core::GitError as E;
    match err {
        E::EmptyPatch => "选中的行没有可合成变更".to_string(),
        // 超时是「状态未知」，措辞必须与「执行完但失败」区隔开：
        // 用户看到这条要知道命令可能还在跑，不要立刻重试同一个写操作。
        E::Timeout {
            command,
            timeout_ms,
            stderr,
        } => {
            let secs = *timeout_ms as f64 / 1000.0;
            if stderr.trim().is_empty() {
                format!("{command} 超时（{secs:.0}s 未返回），可能仍在后台执行")
            } else {
                let first = stderr.lines().next().unwrap_or("").trim();
                format!("{command} 超时（{secs:.0}s）：{first}")
            }
        }
        // 明确区分「不支持」与「执行失败」：后者用户重试有用，前者重试永远无用。
        E::Unsupported { what } => format!("不支持的操作：{what}"),
        E::InvalidSearchPattern { message } => format!("搜索表达式无效：{message}"),
        E::Io(e) => format!("I/O 失败：{e}"),
        E::InvalidUtf8(e) => format!("输出不是合法 UTF-8：{e}"),
        E::CommandFailed { code, stderr } => {
            let first_line = stderr.lines().next().unwrap_or("").trim();
            match code {
                Some(c) => format!("git 退出码 {c}：{first_line}"),
                None => format!("git 执行失败：{first_line}"),
            }
        }
    }
}

/// 延迟执行一次的防抖器（草稿落盘用）。
///
/// 内容变更后按 1 秒防抖异步写入。用时间戳比对而不是
/// 定时器线程：GPUI 每帧都会调用渲染，渲染里顺带检查「距上次变更是否超过
/// 1 秒」，比额外养一条定时器线程更省。
#[derive(Debug, Clone, Copy)]
pub struct Debounce {
    last_change: Option<std::time::Instant>,
    window: std::time::Duration,
}

impl Debounce {
    pub fn new(window: std::time::Duration) -> Self {
        Self {
            last_change: None,
            window,
        }
    }

    /// 记录一次变更，重新开始计时。
    pub fn touch(&mut self) {
        self.last_change = Some(std::time::Instant::now());
    }

    /// 是否已静默足够久，可以落盘了。
    pub fn is_due(&self) -> bool {
        match self.last_change {
            Some(t) => t.elapsed() >= self.window,
            None => false,
        }
    }

    /// 取走「已到期」状态：返回 true 并清空计时，避免重复落盘。
    pub fn take_due(&mut self) -> bool {
        if self.is_due() {
            self.last_change = None;
            true
        } else {
            false
        }
    }
}

impl Default for Debounce {
    fn default() -> Self {
        Self::new(std::time::Duration::from_secs(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    // ---- 原子写 ----

    fn atomic_test_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("flint-atomic-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn write_file_atomic_writes_content_without_tmp_leftovers() {
        let dir = atomic_test_dir("basic");
        let path = dir.join("a.txt");
        write_file_atomic(&path, b"hello").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"hello");
        write_file_atomic(&path, b"world!").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"world!");
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "临时文件不得残留: {leftovers:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn write_file_atomic_preserves_executable_permission() {
        use std::os::unix::fs::PermissionsExt;
        let dir = atomic_test_dir("exec");
        let path = dir.join("run.sh");
        std::fs::write(&path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        write_file_atomic(&path, b"#!/bin/sh\necho hi\n").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755, "保存后可执行权限必须保留");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn write_file_atomic_keeps_symlink_and_writes_target() {
        let dir = atomic_test_dir("link");
        let target = dir.join("real.txt");
        let link = dir.join("link.txt");
        std::fs::write(&target, "old").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        write_file_atomic(&link, b"new").unwrap();
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "符号链接不得被替换成普通文件"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- 提交守卫 ----

    /// 构造一个带指定 `in_progress_op` / 冲突数的 store，用于守卫测试。
    fn store_with(op: Option<flint_core::InProgressOp>, conflicts: usize) -> RepoStore {
        let mut store = RepoStore::placeholder();
        let mut status = flint_core::RepoStatus {
            in_progress_op: op,
            ..Default::default()
        };
        for i in 0..conflicts {
            status.entries.push(flint_core::FileStatusEntry {
                path: format!("c{i}.txt"),
                orig_path: None,
                staged: flint_core::FileStatusKind::Conflicted,
                unstaged: flint_core::FileStatusKind::Conflicted,
                is_conflicted: true,
                intent_to_add: false,
            });
        }
        store.status = Some(Arc::new(status));
        store
    }

    #[test]
    fn sync_guard_rejects_concurrent_and_clears_on_end() {
        let mut store = RepoStore::placeholder();
        assert!(store.try_begin_sync(SyncKind::Fetch));
        // 同种与异种同步都被拒：联网动作串行，不排队重复执行。
        assert!(!store.try_begin_sync(SyncKind::Fetch));
        assert!(!store.try_begin_sync(SyncKind::Push));
        // 异种 end 不误清在飞标记。
        store.end_sync(SyncKind::Push);
        assert_eq!(store.sync_in_flight, Some(SyncKind::Fetch));
        store.end_sync(SyncKind::Fetch);
        assert_eq!(store.sync_in_flight, None);
        assert!(store.try_begin_sync(SyncKind::Pull));
    }

    #[test]
    fn clean_repo_allows_commit_and_amend() {
        let store = store_with(None, 0);
        assert_eq!(store.ensure_commit_allowed(false), Ok(()));
        assert_eq!(store.ensure_commit_allowed(true), Ok(()));
    }

    #[test]
    fn rebase_blocks_commit_and_amend() {
        use flint_core::InProgressOp;
        let store = store_with(Some(InProgressOp::Rebase), 0);
        assert_eq!(
            store.ensure_commit_allowed(false),
            Err(CommitBlocked::DuringRebase),
            "rebase 期间普通提交必须被拦（否则产生游离 HEAD 提交）"
        );
        assert_eq!(
            store.ensure_commit_allowed(true),
            Err(CommitBlocked::DuringRebase)
        );
    }

    /// rebase 卡在冲突时，指引必须是「继续 Rebase」而不是「先解决冲突」。
    ///
    /// 两个条件同时成立，判定顺序决定用户看到哪句话。指引错了会让用户去按
    /// 提交按钮，再撞一次拦截，白白绕一圈。
    #[test]
    fn rebase_with_conflicts_reports_rebase_not_conflicts() {
        use flint_core::InProgressOp;
        let store = store_with(Some(InProgressOp::Rebase), 3);
        assert_eq!(
            store.ensure_commit_allowed(false),
            Err(CommitBlocked::DuringRebase),
            "有冲突时仍应优先报 rebase，因为可操作建议是 Continue/Abort"
        );
    }

    #[test]
    fn conflicts_block_commit_but_message_differs_from_rebase() {
        let store = store_with(None, 2);
        assert_eq!(
            store.ensure_commit_allowed(false),
            Err(CommitBlocked::UnmergedConflicts)
        );
    }

    /// Merge/CherryPick/Revert 期间：提交允许（这正是结案方式），amend 禁止。
    #[test]
    fn other_operations_allow_commit_but_block_amend() {
        use flint_core::InProgressOp;
        for op in [
            InProgressOp::Merge,
            InProgressOp::CherryPick,
            InProgressOp::Revert,
        ] {
            let store = store_with(Some(op), 0);
            assert_eq!(
                store.ensure_commit_allowed(false),
                Ok(()),
                "{op:?} 期间应允许提交（解决冲突后靠它结案）"
            );
            assert_eq!(
                store.ensure_commit_allowed(true),
                Err(CommitBlocked::AmendDuringOperation),
                "{op:?} 期间 amend 必须被拦（会改写无关历史）"
            );
        }
    }

    /// 其他操作进行中且仍有冲突：提交被拦，原因是冲突。
    #[test]
    fn other_operations_with_conflicts_block_commit() {
        use flint_core::InProgressOp;
        let store = store_with(Some(InProgressOp::Merge), 1);
        assert_eq!(
            store.ensure_commit_allowed(false),
            Err(CommitBlocked::UnmergedConflicts)
        );
    }

    /// 状态未读取时不拦：残缺信息下误拦比放行更糟。
    #[test]
    fn missing_status_does_not_block() {
        let store = RepoStore::placeholder();
        assert!(store.status.is_none());
        assert_eq!(store.ensure_commit_allowed(false), Ok(()));
        assert_eq!(store.ensure_commit_allowed(true), Ok(()));
    }

    // ---- 冲突入口的点按时判定 ----

    #[test]
    fn is_path_conflicted_reads_live_status() {
        let store = store_with(None, 2);
        assert!(store.is_path_conflicted("c0.txt"));
        assert!(store.is_path_conflicted("c1.txt"));
        assert!(!store.is_path_conflicted("plain.txt"));
        assert!(!store.is_path_conflicted("c0.txt "));
    }

    #[test]
    fn is_path_conflicted_false_without_status() {
        let store = RepoStore::placeholder();
        assert!(!store.is_path_conflicted("c0.txt"));
    }

    #[test]
    fn blocked_messages_are_non_empty_and_distinct() {
        let all = [
            CommitBlocked::DuringRebase,
            CommitBlocked::AmendDuringOperation,
            CommitBlocked::UnmergedConflicts,
        ];
        for b in all {
            assert!(!b.message().is_empty());
        }
        // 三种原因的文案必须互不相同，否则用户无法区分该做什么。
        let msgs: std::collections::HashSet<&str> = all.iter().map(|b| b.message()).collect();
        assert_eq!(msgs.len(), all.len(), "每种拦截原因的文案应唯一");
    }

    // ---- request_id ----

    #[test]
    fn request_ids_are_monotonic_and_independent() {
        let ids = RequestIds::default();
        let s1 = ids.next_status();
        let d1 = ids.next_diff();
        let s2 = ids.next_status();

        assert_eq!((s1, d1, s2), (1, 1, 2));
        assert!(ids.is_current_status(s2));
        assert!(!ids.is_current_status(s1), "旧的 status 序号应已过期");
        assert!(ids.is_current_diff(d1), "diff 序号不应被 status 递增影响");
    }

    #[test]
    fn stale_commit_diffs_result_is_dropped() {
        // 快速连点提交：先点 A 后点 B，A 的详情晚到时必须被丢弃，
        // 否则详情区会显示上一提交的变更（审计小问题）。
        let ids = RequestIds::default();
        let a = ids.next_commit_diffs();
        let b = ids.next_commit_diffs();
        assert!(!ids.is_current_commit_diffs(a));
        assert!(ids.is_current_commit_diffs(b));
    }

    #[test]
    fn stale_result_is_dropped() {
        let ids = RequestIds::default();
        let first = ids.next_diff();
        let _second = ids.next_diff();
        assert!(!ids.is_current_diff(first), "先发的请求返回时应被丢弃");
    }

    // ---- 变更树 ----

    #[test]
    fn change_tree_groups_by_directory() {
        let paths = vec![
            "src/main.rs".to_string(),
            "src/git/diff.rs".to_string(),
            "README.md".to_string(),
        ];
        let (dirs, root_files) = build_change_tree(&paths);

        assert_eq!(root_files, vec!["README.md"]);
        let src = dirs.iter().find(|d| d.path == "src").unwrap();
        assert_eq!(src.files, vec!["main.rs"]);
        assert_eq!(src.children, vec!["src/git"]);

        let git = dirs.iter().find(|d| d.path == "src/git").unwrap();
        assert_eq!(git.files, vec!["diff.rs"]);
    }

    #[test]
    fn change_tree_is_stable_across_calls() {
        // 顺序不稳定会让用户勾选时列表跳动。
        let paths = vec!["b/x.rs".to_string(), "a/y.rs".to_string()];
        let (a, _) = build_change_tree(&paths);
        let (b, _) = build_change_tree(&paths);
        assert_eq!(a, b);
        assert_eq!(a[0].path, "a");
        assert_eq!(a[1].path, "b");
    }

    #[test]
    fn change_tree_handles_root_level_files_only() {
        let paths = vec!["a.txt".to_string(), "b.txt".to_string()];
        let (dirs, root_files) = build_change_tree(&paths);
        assert!(dirs.is_empty());
        assert_eq!(root_files, vec!["a.txt", "b.txt"]);
    }

    // ---- 模糊匹配 ----

    #[test]
    fn fuzzy_matches_subsequence() {
        assert!(fuzzy_score("main", "src/main.rs").is_some());
        assert!(fuzzy_score("smr", "src/main.rs").is_some());
        assert!(fuzzy_score("zzz", "src/main.rs").is_none());
    }

    #[test]
    fn fuzzy_prefers_basename_and_continuity() {
        let paths = vec![
            "src/content/main.rs".to_string(),
            "main.rs".to_string(),
            "docs/misc/average_input.md".to_string(),
        ];
        let ranked = rank_paths("main.rs", &paths, 10);
        assert_eq!(ranked[0].0, "main.rs", "精确短路径应排第一");
    }

    #[test]
    fn fuzzy_is_case_insensitive() {
        assert!(fuzzy_score("MAIN", "src/main.rs").is_some());
        assert!(fuzzy_score("main", "src/MAIN.rs").is_some());
    }

    #[test]
    fn fuzzy_rank_respects_limit() {
        let paths: Vec<String> = (0..50).map(|i| format!("f{i}.rs")).collect();
        assert_eq!(rank_paths("f", &paths, 5).len(), 5);
    }

    #[test]
    fn empty_needle_matches_everything() {
        assert_eq!(fuzzy_score("", "anything"), Some(0));
    }

    #[test]
    fn rank_empty_query_puts_normal_files_before_hidden_paths() {
        let paths = vec![
            ".agent/notes.md".to_string(),
            ".gitignore".to_string(),
            "src/.hidden/f.rs".to_string(),
            "src/main.rs".to_string(),
            "README.md".to_string(),
        ];
        let ranked = rank_paths("", &paths, 10);
        let order: Vec<&str> = ranked.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            order,
            vec![
                "README.md",
                "src/main.rs",
                ".agent/notes.md",
                ".gitignore",
                "src/.hidden/f.rs"
            ],
            "空查询同为 0 分时隐藏路径不应靠字典序顶到前面"
        );
    }

    #[test]
    fn rank_hidden_paths_demote_on_tied_score() {
        // "src/.hidden.rs" 与 "src/x.rs" 对查询 "src" 同分，且字典序更靠前，
        // 降权后仍应排在普通文件之后，但依然能被搜到。
        assert_eq!(
            fuzzy_score("src", "src/.hidden.rs"),
            fuzzy_score("src", "src/x.rs")
        );
        let paths = vec!["src/.hidden.rs".to_string(), "src/x.rs".to_string()];
        let ranked = rank_paths("src", &paths, 10);
        let order: Vec<&str> = ranked.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(order, vec!["src/x.rs", "src/.hidden.rs"]);
    }

    #[test]
    fn rank_hidden_tier_orders_by_score_within_tier() {
        // 隐藏 tier 内部仍按分数降序：词首命中的 .agent/main.rs
        // 应排在 .agent/xmain.rs 之前；两者都排在普通文件之后，
        // 即便普通文件的分数更低。
        let paths = vec![
            ".agent/xmain.rs".to_string(),
            ".agent/main.rs".to_string(),
            "xmain.rs".to_string(),
        ];
        let ranked = rank_paths("main", &paths, 10);
        let order: Vec<&str> = ranked.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(order, vec!["xmain.rs", ".agent/main.rs", ".agent/xmain.rs"]);
    }

    // ---- 日志环形缓冲 ----

    fn outcome(cmd: &str, success: bool) -> CommandOutcome {
        CommandOutcome {
            command: cmd.to_string(),
            success,
            exit_code: if success { Some(0) } else { Some(1) },
            stdout: String::new(),
            stderr: String::new(),
            duration_ms: 1,
        }
    }

    #[test]
    fn log_ring_caps_at_capacity() {
        let mut log = GitLogStore::new();
        for i in 0..(GitLogStore::CAPACITY + 25) {
            log.push(outcome(&format!("git cmd {i}"), true));
        }
        assert_eq!(log.entries().len(), GitLogStore::CAPACITY);
        // 应保留最新的，丢掉最老的。
        assert_eq!(
            log.entries().last().unwrap().command,
            format!("git cmd {}", GitLogStore::CAPACITY + 24)
        );
        assert!(!log.entries()[0].command.ends_with(" 0"));
    }

    #[test]
    fn failed_command_marks_unseen_until_acknowledged() {
        let mut log = GitLogStore::new();
        log.push(outcome("git status", true));
        assert!(!log.has_unseen_failure);

        log.push(outcome("git commit", false));
        assert!(log.has_unseen_failure, "失败应点亮底栏入口");
        assert_eq!(log.last_failure().unwrap().command, "git commit");

        log.mark_seen();
        assert!(!log.has_unseen_failure);
    }

    // ---- 撤销环形栈 ----

    fn undo(path: &str, patch: &str) -> UndoEntry {
        UndoEntry {
            path: path.to_string(),
            patch: patch.to_string(),
            label: format!("回滚 {path}"),
        }
    }

    #[test]
    fn undo_ring_is_lifo() {
        let mut ring = UndoRing::new();
        ring.push(undo("a.rs", "p1"));
        ring.push(undo("b.rs", "p2"));
        assert_eq!(ring.pop().unwrap().path, "b.rs");
        assert_eq!(ring.pop().unwrap().path, "a.rs");
        assert!(ring.pop().is_none());
    }

    #[test]
    fn undo_ring_evicts_oldest_at_capacity() {
        let mut ring = UndoRing::with_capacity(20);
        for i in 0..25 {
            ring.push(undo(&format!("f{i}.rs"), "p"));
        }
        assert_eq!(ring.len(), 20);
        // 最早 5 条应被挤掉：剩下的最老一条是 f5。
        let mut oldest = None;
        while let Some(e) = ring.pop() {
            oldest = Some(e.path);
        }
        assert_eq!(oldest.unwrap(), "f5.rs");
    }

    // ---- 防抖 ----

    #[test]
    fn debounce_fires_only_after_quiet_window() {
        let mut d = Debounce::new(Duration::from_millis(30));
        assert!(!d.is_due(), "从未变更时不应到期");

        d.touch();
        assert!(!d.is_due(), "刚变更不应立即到期");
        std::thread::sleep(Duration::from_millis(45));
        assert!(d.is_due());

        assert!(d.take_due(), "到期后取一次应为 true");
        assert!(!d.take_due(), "取走后不应重复触发");
    }

    #[test]
    fn debounce_touch_restarts_window() {
        let mut d = Debounce::new(Duration::from_millis(40));
        d.touch();
        std::thread::sleep(Duration::from_millis(25));
        d.touch(); // 重新计时
        assert!(!d.is_due(), "重新变更应重置静默窗口");
    }

    // ---- 错误人话化 ----

    #[test]
    fn humanizes_command_failure_with_first_stderr_line() {
        let err = flint_core::GitError::CommandFailed {
            code: Some(1),
            stderr: "fatal: hook declined\nmore detail".to_string(),
        };
        let msg = humanize_error(&err);
        assert!(msg.contains("退出码 1"), "{msg}");
        assert!(msg.contains("hook declined"), "{msg}");
        assert!(!msg.contains("more detail"), "只取第一行，其余留给底栏原文");
    }

    #[test]
    fn humanizes_timeout_distinctly_from_failure() {
        let err = flint_core::GitError::Timeout {
            command: "git push".to_string(),
            timeout_ms: 120_000,
            stderr: String::new(),
        };
        let msg = humanize_error(&err);
        assert!(msg.contains("git push"), "{msg}");
        assert!(msg.contains("超时"), "{msg}");
        assert!(
            msg.contains("仍在后台执行"),
            "超时必须提示状态未知，不能与普通失败混淆: {msg}"
        );
    }

    #[test]
    fn humanizes_timeout_with_partial_stderr() {
        let err = flint_core::GitError::Timeout {
            command: "git fetch".to_string(),
            timeout_ms: 5000,
            stderr: "Could not resolve host: example.invalid\nmore".to_string(),
        };
        let msg = humanize_error(&err);
        assert!(msg.contains("Could not resolve host"), "{msg}");
        assert!(!msg.contains("more"), "只取第一行: {msg}");
    }

    #[test]
    fn humanizes_empty_patch() {
        assert_eq!(
            humanize_error(&flint_core::GitError::EmptyPatch),
            "选中的行没有可合成变更"
        );
    }

    // ---- 同步摘要 ----

    #[test]
    fn sync_summary_formats_ahead_behind() {
        let mut st = RepoStatus::default();
        assert_eq!(sync_summary(&st), "");
        st.branch.ahead = 2;
        assert_eq!(sync_summary(&st), "↑2");
        st.branch.behind = 3;
        assert_eq!(sync_summary(&st), "↑2 ↓3");
        st.branch.ahead = 0;
        assert_eq!(sync_summary(&st), "↓3");
    }

    // ---- 文件列举 ----

    #[test]
    fn list_files_skips_noise_dirs() {
        let dir = std::env::temp_dir().join(format!("flint_list_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("target/debug")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "x").unwrap();
        std::fs::write(dir.join("README.md"), "x").unwrap();
        std::fs::write(dir.join("target/debug/flint"), "x").unwrap();
        std::fs::write(dir.join(".DS_Store"), "x").unwrap();
        std::fs::write(dir.join("src/._main.rs"), "x").unwrap();
        std::fs::write(dir.join("Thumbs.db"), "x").unwrap();
        std::fs::write(dir.join(".gitignore"), "x").unwrap();

        let files = list_tracked_files(&dir, 100);
        assert!(files.contains(&"src/main.rs".to_string()));
        assert!(files.contains(&"README.md".to_string()));
        assert!(
            !files.iter().any(|f| f.starts_with("target/")),
            "构建产物不应进入 Quick Open: {files:?}"
        );
        assert!(
            !files
                .iter()
                .any(|f| f.contains("DS_Store") || f.contains("._main") || f.contains("Thumbs")),
            "系统垃圾不应进入文件树 / Quick Open: {files:?}"
        );
        assert!(
            files.contains(&".gitignore".to_string()),
            "正常点文件必须显示: {files:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_files_skips_gradle_cache_dir() {
        let dir = std::env::temp_dir().join(format!("flint_list_gradle_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".gradle/9.9.4")).unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join(".gradle/9.9.4/cache.bin"), "x").unwrap();
        std::fs::write(dir.join("src/main.rs"), "x").unwrap();

        let files = list_tracked_files(&dir, 100);
        assert!(files.contains(&"src/main.rs".to_string()));
        assert!(
            !files.iter().any(|f| f.starts_with(".gradle/")),
            ".gradle 缓存不应进入 Quick Open: {files:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_dirs_includes_empty_and_skips_noise() {
        let dir = std::env::temp_dir().join(format!("flint_list_dirs_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("empty")).unwrap();
        std::fs::create_dir_all(dir.join("src/git")).unwrap();
        std::fs::create_dir_all(dir.join("target/debug")).unwrap();
        std::fs::create_dir_all(dir.join(".git/objects")).unwrap();
        std::fs::create_dir_all(dir.join(".Trashes/501")).unwrap();
        std::fs::create_dir_all(dir.join(".github/workflows")).unwrap();

        let dirs = list_repo_dirs(&dir, 100);
        assert!(
            dirs.contains(&"empty".to_string()),
            "空目录必须出现: {dirs:?}"
        );
        assert!(dirs.contains(&"src".to_string()));
        assert!(dirs.contains(&"src/git".to_string()));
        assert!(
            !dirs.iter().any(|d| d == "target"
                || d.starts_with("target/")
                || d == ".git"
                || d.starts_with(".git/")),
            "噪声目录不应进入文件树: {dirs:?}"
        );
        assert!(
            !dirs.iter().any(|d| d.starts_with(".Trashes")),
            "系统垃圾目录不应进入文件树: {dirs:?}"
        );
        assert!(
            dirs.contains(&".github/workflows".to_string()),
            "正常点目录必须显示: {dirs:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn grouped_hides_untracked_os_junk_but_keeps_tracked() {
        use flint_core::FileStatusKind as K;
        let entry = |path: &str, staged: K, unstaged: K| flint_core::FileStatusEntry {
            path: path.to_string(),
            orig_path: None,
            staged,
            unstaged,
            is_conflicted: false,
            intent_to_add: false,
        };
        let mut store = RepoStore::placeholder();
        store.status = Some(Arc::new(flint_core::RepoStatus {
            entries: vec![
                entry(".DS_Store", K::Unmodified, K::Untracked),
                entry("src/Thumbs.db", K::Unmodified, K::Untracked),
                entry("src/main.rs", K::Unmodified, K::Untracked),
                // 已跟踪的同名文件是真实改动，不能藏。
                entry("tracked/.DS_Store", K::Unmodified, K::Modified),
                entry("staged/desktop.ini", K::Added, K::Unmodified),
            ],
            ..Default::default()
        }));
        let (staged, unstaged) = store.grouped();
        let unstaged_paths: Vec<&str> = unstaged.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(unstaged_paths, ["src/main.rs", "tracked/.DS_Store"]);
        assert_eq!(staged.len(), 1);
        assert_eq!(staged[0].path, "staged/desktop.ini");
    }

    #[test]
    fn list_files_respects_limit() {
        let dir = std::env::temp_dir().join(format!("flint_list_limit_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..30 {
            std::fs::write(dir.join(format!("f{i}.txt")), "x").unwrap();
        }
        assert_eq!(list_tracked_files(&dir, 10).len(), 10);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- Commit and Push outcome 合并 ----

    fn push_outcome(success: bool, stderr: &str) -> CommandOutcome {
        CommandOutcome {
            command: "git x".to_string(),
            success,
            exit_code: Some(if success { 0 } else { 1 }),
            stdout: String::new(),
            stderr: stderr.to_string(),
            duration_ms: 5,
        }
    }

    #[test]
    fn commit_and_push_success_composes_both_steps() {
        let merged =
            compose_commit_and_push_outcome(push_outcome(true, ""), push_outcome(true, ""));
        assert!(merged.success);
        assert_eq!(merged.command, "git x && git x");
        assert_eq!(merged.duration_ms, 10);
    }

    #[test]
    fn commit_and_push_failure_states_commit_is_kept() {
        let merged = compose_commit_and_push_outcome(
            push_outcome(true, ""),
            push_outcome(false, "! [rejected] main -> main (fetch first)"),
        );
        assert!(!merged.success);
        assert!(
            merged.stderr.starts_with(COMMIT_KEPT_PUSH_FAILED),
            "首行必须说明提交已保留: {}",
            merged.stderr
        );
        assert!(merged.stderr.contains("rejected"), "原始 stderr 必须保留");
    }
    #[test]
    fn text_fingerprint_matches_only_identical_text() {
        let fp = TextFingerprint::of("fn main() {}\n");
        assert!(fp.matches("fn main() {}\n"));
        assert!(!fp.matches("fn main() {} \n"));
        assert!(!fp.matches("fn main() {}\n\n"));
        assert!(TextFingerprint::empty().matches(""));
        assert!(!TextFingerprint::empty().matches("x"));
    }

    #[test]
    fn tab_store_close_preserves_active_tab_when_closing_earlier_tab() {
        let make_tab = |path: &str| Tab {
            path: path.to_string(),
            display: path.to_string(),
            editor: None,
            saved_fingerprint: TextFingerprint::empty(),
            dirty: false,
            large_file: false,
            encoding: "UTF-8".to_string(),
            line_ending: "LF",
            encoding_choice: EncodingChoice::Utf8,
            line_ending_kind: LineEnding::Lf,
            has_bom: false,
            guard: LargeFileGuard {
                large_file_mode: false,
                has_overlong_line: false,
                byte_len: 0,
                longest_line_bytes: 0,
            },
            lazy: None,
        };
        let mut store = TabStore::new();
        store.tabs = vec![make_tab("a.rs"), make_tab("b.rs"), make_tab("c.rs")];
        store.active = 1; // b.rs

        store.close(0); // close a.rs
        assert_eq!(store.active, 0);
        assert_eq!(store.active_tab().map(|t| t.path.as_str()), Some("b.rs"));

        store.close(1); // close c.rs (after active)
        assert_eq!(store.active, 0);
        assert_eq!(store.active_tab().map(|t| t.path.as_str()), Some("b.rs"));

        store.close(0); // close last tab
        assert!(store.tabs.is_empty());
        assert_eq!(store.active, 0);
    }

    #[test]
    fn tab_store_reorder_moves_tab_and_active_follows() {
        let make_tab = |path: &str| Tab {
            path: path.to_string(),
            display: path.to_string(),
            editor: None,
            saved_fingerprint: TextFingerprint::empty(),
            dirty: false,
            large_file: false,
            encoding: "UTF-8".to_string(),
            line_ending: "LF",
            encoding_choice: EncodingChoice::Utf8,
            line_ending_kind: LineEnding::Lf,
            has_bom: false,
            guard: LargeFileGuard {
                large_file_mode: false,
                has_overlong_line: false,
                byte_len: 0,
                longest_line_bytes: 0,
            },
            lazy: None,
        };
        let paths = |store: &TabStore| {
            store
                .tabs
                .iter()
                .map(|t| t.path.clone())
                .collect::<Vec<_>>()
        };
        let mut store = TabStore::new();
        store.tabs = vec![
            make_tab("a.rs"),
            make_tab("b.rs"),
            make_tab("c.rs"),
            make_tab("d.rs"),
        ];
        store.active = 0; // a.rs

        // 向后拖：a 移到末尾，激活跟随。
        assert!(store.reorder(0, 3));
        assert_eq!(paths(&store), ["b.rs", "c.rs", "d.rs", "a.rs"]);
        assert_eq!(store.active, 3);

        // 向前拖非激活 Tab 跨过激活位：d(2) -> 0，a 顺移一位。
        assert!(store.reorder(2, 0));
        assert_eq!(paths(&store), ["d.rs", "b.rs", "c.rs", "a.rs"]);
        assert_eq!(store.active_tab().map(|t| t.path.as_str()), Some("a.rs"));

        // 原地与越界不改状态。
        assert!(!store.reorder(1, 1));
        assert!(!store.reorder(9, 0));
        assert!(!store.reorder(0, 9));
        assert_eq!(paths(&store), ["d.rs", "b.rs", "c.rs", "a.rs"]);
    }
    fn branch(name: &str, is_remote: bool, committer_date: i64) -> BranchEntry {
        BranchEntry {
            name: name.into(),
            is_head: false,
            is_remote,
            upstream: None,
            short_oid: "0000".into(),
            summary: String::new(),
            committer_date,
        }
    }

    #[test]
    fn branch_sort_recent_switch_first_then_committer_date() {
        let mut branches = vec![
            branch("old-but-recent-commit", false, 300),
            branch("switched-earlier", false, 100),
            branch("switched-last", false, 50),
            branch("never-switched-older", false, 200),
            branch("origin/newest", true, 999),
            branch("origin/older", true, 10),
        ];
        let history = vec!["switched-last".to_string(), "switched-earlier".to_string()];
        sort_branches(&mut branches, &history);
        let names: Vec<&str> = branches.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "switched-last",
                "switched-earlier",
                "old-but-recent-commit",
                "never-switched-older",
                "origin/newest",
                "origin/older",
            ]
        );
    }

    #[test]
    fn branch_sort_without_history_uses_committer_date_then_name() {
        let mut branches = vec![
            branch("b-same-date", false, 100),
            branch("a-same-date", false, 100),
            branch("newest", false, 200),
        ];
        sort_branches(&mut branches, &[]);
        let names: Vec<&str> = branches.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["newest", "a-same-date", "b-same-date"]);
    }

    #[test]
    fn branch_history_push_dedupes_and_normalize_cleans() {
        let mut history = vec!["a".to_string(), "b".to_string()];
        push_branch_history(&mut history, "b");
        assert_eq!(history, ["b", "a"]);
        push_branch_history(&mut history, "  ");
        assert_eq!(history, ["b", "a"]);
        assert_eq!(
            normalize_branch_history(vec![" x ".into(), "".into(), "x".into(), "y".into()]),
            ["x", "y"]
        );
    }
}
