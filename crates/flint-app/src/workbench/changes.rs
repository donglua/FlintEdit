//! Local Changes：树 / 列表双视图 + Commit / Amend 面板。
//!
//! 几条硬性要求，逐条落在下面的实现里：
//! - 按 `Staged` / `Unstaged`（含 `Untracked`）分组。同一文件可以同时出现在
//!   两组——「暂存了一半」是 git 的正常状态，UI 不能强行归到一边。
//! - Untracked 文件预览 Diff 走只读 `--no-index`，不写 Index；只有
//!   真正行级暂存时才建立 intent-to-add 占位。
//! - 整文件 Rollback 等高危操作必须二次确认，且**默认焦点落在
//!   Cancel 上**（否则一个回车就把用户的改动删了）。右键菜单与
//!   行内按钮按 Android Studio Commit 工具窗习惯：`Rollback…`
//!   为危险项，确认框列出文件与不可撤销说明。
//! - Commit 面板支持 Commit / Amend / 历史消息复用 / Conventional Commits 前缀。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::i18n::tr;
use crate::ui_kit::prelude::*;
use crate::workbench::settings::AppSettings;

use flint_core::git::repo::{RollbackScope, RollbackTarget};
use flint_core::git::status::{FileStatusEntry, FileStatusKind, InProgressOp};

use crate::state::{CommitBlocked, RepoStore};
use crate::ui_kit::motion;
use crate::ui_kit::theme;
use crate::workbench::dialog_shell as shell;

/// Conventional Commits 快捷前缀。
///
/// 只做「点一下就插入前缀」这一件事，不校验格式——强校验会在用户
/// 还没写完时不断报错，反而干扰。
pub const CONVENTIONAL_PREFIXES: &[(&str, &str)] = &[
    ("feat", "feat: "),
    ("fix", "fix: "),
    ("docs", "docs: "),
    ("style", "style: "),
    ("refactor", "refactor: "),
    ("perf", "perf: "),
    ("test", "test: "),
    ("chore", "chore: "),
    ("build", "build: "),
    ("ci", "ci: "),
];

/// 变更列表的展示形态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangesViewMode {
    /// 目录树（默认）。
    Tree,
    /// 扁平列表。
    Flat,
}

/// 变更列表里的一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRow {
    /// 展示文字。树模式下目录行是目录名，文件行是文件名。
    pub label: String,
    /// 缩进层级。
    pub depth: usize,
    /// 仓库相对路径；目录行为目录路径。
    pub path: String,
    pub is_dir: bool,
    /// 目录行时表示内部文件数。
    pub count: usize,
    pub status: FileStatusKind,
    /// 该行属于哪一侧。
    pub side: ChangeSide,
    /// 语义上仍是未跟踪（纯未跟踪或 intent-to-add 占位），来自
    /// `FileStatusEntry::is_untracked_like` 谓词；目录行为 `false`。
    /// 打开 Diff / Discard / 加入 .gitignore 的分流统一用此字段，
    /// 不得再按 `status` 猜测。
    pub is_untracked_like: bool,
}

/// 变更行所属分组。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeSide {
    Staged,
    Unstaged,
}

impl ChangeSide {
    pub fn label(self) -> &'static str {
        match self {
            Self::Staged => tr("Staged", "已暂存"),
            Self::Unstaged => tr("Unstaged", "未暂存"),
        }
    }
}

/// 双击取消 / 暂存时，把「行」翻译成「文件路径」。
///
/// 目录行自身不能直接操作（暂存一个目录 = 暂存目录下全部文件），
/// 因此返回该目录下的全部文件路径；文件行返回自身。
pub fn rows_to_paths(rows: &[ChangeRow], target: &ChangeRow) -> Vec<String> {
    if !target.is_dir {
        return vec![target.path.clone()];
    }
    let prefix = format!("{}/", target.path);
    rows.iter()
        .filter(|r| !r.is_dir && r.path.starts_with(&prefix) && r.side == target.side)
        .map(|r| r.path.clone())
        .collect()
}

/// 一次待确认的整文件回滚请求（单文件或目录批量）。
///
/// 确认框与执行共用同一份文件清单：用户在对话框里看到的每个
/// 文件，就是确认后发给内核的目标，不存在「框里列 A、执行 B」
/// 的快照漂移。执行时内核还会以最新状态复核并跳过已干净项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackRequest {
    pub side: ChangeSide,
    /// 触发行标签：文件路径或目录路径（确认文案点名用）。
    pub label: String,
    pub files: Vec<RollbackFile>,
}

/// 回滚请求里的一个文件。`is_untracked` 只影响确认文案
/// （未跟踪文件回滚即删除，必须在框里说清），执行分类由
/// 内核以最新状态复核，不采信这份渲染快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackFile {
    pub path: String,
    pub is_untracked: bool,
}

impl RollbackRequest {
    /// 翻译成内核回滚目标（侧别决定恢复到 HEAD 还是只丢工作区）。
    pub fn targets(&self) -> Vec<RollbackTarget> {
        let scope = match self.side {
            ChangeSide::Staged => RollbackScope::Staged,
            ChangeSide::Unstaged => RollbackScope::Unstaged,
        };
        self.files
            .iter()
            .map(|f| RollbackTarget {
                path: f.path.clone(),
                scope,
            })
            .collect()
    }

    pub fn untracked_count(&self) -> usize {
        self.files.iter().filter(|f| f.is_untracked).count()
    }
}

/// 把一行（文件或目录）翻译成回滚请求：目录展开为其下全部
/// 同侧文件（与勾选框的目录语义一致），文件即自身。
pub fn rollback_request(rows: &[ChangeRow], target: &ChangeRow) -> RollbackRequest {
    let files = if target.is_dir {
        let prefix = format!("{}/", target.path);
        rows.iter()
            .filter(|r| !r.is_dir && r.path.starts_with(&prefix) && r.side == target.side)
            .map(|r| RollbackFile {
                path: r.path.clone(),
                is_untracked: r.is_untracked_like,
            })
            .collect()
    } else {
        vec![RollbackFile {
            path: target.path.clone(),
            is_untracked: target.is_untracked_like,
        }]
    };
    RollbackRequest {
        side: target.side,
        label: target.path.clone(),
        files,
    }
}

/// 右键菜单 / 行内按钮的回滚文案（Android Studio 习惯：
/// `Rollback…`，省略号表示还要过确认框；目录批量带文件数）。
pub fn rollback_menu_label(request: &RollbackRequest, is_dir: bool) -> String {
    if is_dir {
        if crate::i18n::is_zh() {
            format!("回滚 {} 个文件…", request.files.len())
        } else if request.files.len() == 1 {
            "Rollback 1 File…".to_string()
        } else {
            format!("Rollback {} Files…", request.files.len())
        }
    } else {
        tr("Rollback…", "回滚…").to_string()
    }
}

/// 把一侧的变更文件列表拍成可渲染行。
///
/// `mode = Flat` 时每个文件一行、无缩进；`mode = Tree` 时按目录聚合。
/// 两种模式共用同一份排序（目录在前、字典序），这样切换视图时
/// 用户的「第几个文件」直觉不会被打乱。
fn side_status(entry: &FileStatusEntry, side: ChangeSide) -> FileStatusKind {
    let preferred = match side {
        ChangeSide::Staged => entry.staged,
        ChangeSide::Unstaged => entry.unstaged,
    };
    if preferred != FileStatusKind::Unmodified {
        preferred
    } else {
        crate::workbench::file_tree::merge_status(entry)
    }
}

pub fn build_rows(
    entries: &[&FileStatusEntry],
    side: ChangeSide,
    mode: ChangesViewMode,
) -> Vec<ChangeRow> {
    match mode {
        ChangesViewMode::Flat => {
            let mut sorted: Vec<&&FileStatusEntry> = entries.iter().collect();
            sorted.sort_by(|a, b| a.path.cmp(&b.path));
            sorted
                .into_iter()
                .map(|e| ChangeRow {
                    label: e.path.clone(),
                    depth: 0,
                    path: e.path.clone(),
                    is_dir: false,
                    count: 0,
                    status: side_status(e, side),
                    side,
                    is_untracked_like: e.is_untracked_like(),
                })
                .collect()
        }
        ChangesViewMode::Tree => {
            let paths: Vec<String> = entries.iter().map(|e| e.path.clone()).collect();
            let mut status_of = std::collections::HashMap::new();
            let mut untracked_of = std::collections::HashMap::new();
            for e in entries {
                status_of.insert(e.path.clone(), side_status(e, side));
                untracked_of.insert(e.path.clone(), e.is_untracked_like());
            }

            let (dirs, root_files) = crate::state::build_change_tree(&paths);
            let dir_map: std::collections::HashMap<&str, &crate::state::DirNode> =
                dirs.iter().map(|d| (d.path.as_str(), d)).collect();
            let mut rows = Vec::new();

            #[allow(clippy::too_many_arguments)]
            fn emit_dir(
                dir_path: &str,
                parent_path: &str,
                depth: usize,
                dir_map: &std::collections::HashMap<&str, &crate::state::DirNode>,
                paths: &[String],
                status_of: &std::collections::HashMap<String, FileStatusKind>,
                untracked_of: &std::collections::HashMap<String, bool>,
                side: ChangeSide,
                rows: &mut Vec<ChangeRow>,
            ) {
                let Some(mut dir) = dir_map.get(dir_path).copied() else {
                    return;
                };
                // 单链目录合并：目录下只有一个子目录且无直接文件时，
                // 不逐层展开，合并成一行相对路径（如 crates/flint-core/src），
                // 文件直接挂在合并行下。合并行的 path 取最深目录，
                // 勾选/右键回滚等目录级操作按 path 前缀作用于整条链。
                while dir.files.is_empty() && dir.children.len() == 1 {
                    let Some(child) = dir_map.get(dir.children[0].as_str()).copied() else {
                        break;
                    };
                    dir = child;
                }
                let label = if parent_path.is_empty() {
                    dir.path.clone()
                } else {
                    dir.path
                        .strip_prefix(parent_path)
                        .and_then(|rest| rest.strip_prefix('/'))
                        .unwrap_or(&dir.path)
                        .to_string()
                };
                let prefix = format!("{}/", dir.path);
                let under: Vec<&String> = paths.iter().filter(|p| p.starts_with(&prefix)).collect();
                let status = under
                    .iter()
                    .filter_map(|p| status_of.get(*p).copied())
                    .fold(FileStatusKind::Unmodified, |acc, s| {
                        if status_rank(s) > status_rank(acc) {
                            s
                        } else {
                            acc
                        }
                    });
                rows.push(ChangeRow {
                    label,
                    depth,
                    path: dir.path.clone(),
                    is_dir: true,
                    count: under.len(),
                    status,
                    side,
                    is_untracked_like: false,
                });

                for child in &dir.children {
                    emit_dir(
                        child,
                        &dir.path,
                        depth + 1,
                        dir_map,
                        paths,
                        status_of,
                        untracked_of,
                        side,
                        rows,
                    );
                }
                for name in &dir.files {
                    let full = format!("{prefix}{name}");
                    rows.push(ChangeRow {
                        label: name.clone(),
                        depth: depth + 1,
                        path: full.clone(),
                        is_dir: false,
                        count: 0,
                        status: status_of
                            .get(&full)
                            .copied()
                            .unwrap_or(FileStatusKind::Unmodified),
                        side,
                        is_untracked_like: untracked_of.get(&full).copied().unwrap_or(false),
                    });
                }
            }

            // 根级目录按 DFS 展开，保持「子文件/子目录紧跟父目录」的层级关系，
            // 最后放根目录的直接文件。
            for dir in &dirs {
                if !dir.path.contains('/') {
                    emit_dir(
                        &dir.path,
                        "",
                        0,
                        &dir_map,
                        &paths,
                        &status_of,
                        &untracked_of,
                        side,
                        &mut rows,
                    );
                }
            }

            for name in root_files {
                rows.push(ChangeRow {
                    label: name.clone(),
                    depth: 0,
                    path: name.clone(),
                    is_dir: false,
                    count: 0,
                    status: status_of
                        .get(&name)
                        .copied()
                        .unwrap_or(FileStatusKind::Unmodified),
                    side,
                    is_untracked_like: untracked_of.get(&name).copied().unwrap_or(false),
                });
            }

            rows
        }
    }
}

/// 状态优先级排序值，越大越需要提醒。
fn status_rank(kind: FileStatusKind) -> u8 {
    use FileStatusKind as K;
    match kind {
        K::Conflicted => 8,
        K::Deleted => 7,
        K::Renamed => 6,
        K::TypeChanged => 5,
        K::Added => 4,
        K::Modified => 3,
        K::Copied => 2,
        K::Untracked => 1,
        K::Unmodified => 0,
    }
}

/// Commit 面板能否提交。
///
/// 三个条件缺一不可：有非空消息、有已暂存内容（或开了 `-a`）、没有未解决冲突。
/// 冲突时禁止提交是硬要求——git 自己也会拒绝，但提前禁用按钮比让用户
/// 点完再看到报错好。
pub fn can_commit(message: &str, has_staged: bool, has_conflicts: bool, commit_all: bool) -> bool {
    !message.trim().is_empty() && !has_conflicts && (has_staged || commit_all)
}

/// 给 Commit 按钮算一句禁用理由，供 tooltip 使用。
pub fn commit_blocked_reason(
    message: &str,
    has_staged: bool,
    has_conflicts: bool,
    commit_all: bool,
) -> Option<&'static str> {
    if has_conflicts {
        return Some(CommitBlocked::UnmergedConflicts.message());
    }
    if message.trim().is_empty() {
        return Some(tr("Commit message is empty", "提交信息不能为空"));
    }
    if !has_staged && !commit_all {
        return Some(tr("No staged changes", "没有已暂存的改动"));
    }
    None
}

/// 综合「进行中多步操作 + 冲突 + 暂存 + 消息」计算 Commit 面板按钮状态与提示文案。
///
/// 与 [`RepoStore::ensure_commit_allowed`] 保持同一套优先级规则：
/// - `Rebase` 期间禁止一切普通提交/Amend，引导走 Continue/Abort；
/// - `Merge` / `CherryPick` / `Revert` 期间禁止 `Amend`，但允许普通 Commit 结案；
/// - 存在冲突时禁止一切提交。
pub fn commit_panel_state(
    message: &str,
    has_staged: bool,
    has_conflicts: bool,
    commit_all: bool,
    amend: bool,
    in_progress_op: Option<InProgressOp>,
) -> (bool, Option<&'static str>) {
    match in_progress_op {
        Some(InProgressOp::Rebase) => return (false, Some(CommitBlocked::DuringRebase.message())),
        Some(_) if amend => return (false, Some(CommitBlocked::AmendDuringOperation.message())),
        _ => {}
    }
    if has_conflicts {
        return (false, Some(CommitBlocked::UnmergedConflicts.message()));
    }
    if amend {
        return (true, None);
    }
    let can = can_commit(message, has_staged, false, commit_all);
    let reason = commit_blocked_reason(message, has_staged, false, commit_all);
    (can, reason)
}

/// 在消息开头插入 Conventional Commit 前缀。
///
/// 已经带前缀时替换而不是叠加：连续点 `fix` 再点 `feat` 应该得到
/// `feat: ` 而不是 `feat: fix: `。
pub fn apply_prefix(message: &str, prefix: &str) -> String {
    let trimmed = message.trim_start();
    for (_, p) in CONVENTIONAL_PREFIXES {
        if let Some(rest) = trimmed.strip_prefix(p) {
            return format!("{prefix}{rest}");
        }
    }
    format!("{prefix}{trimmed}")
}

/// 切换 Amend 时提交框内容的去向（纯逻辑，便于单测）。
///
/// - 勾选 Amend：当前草稿存入 `saved`，输入框回填上次提交信息；
///   没有上次提交信息（空仓库 / 缓存未就绪）时保留当前内容不清空。
/// - 取消 Amend：若输入框仍是回填原文，恢复勾选前的草稿；
///   若用户已改过回填内容，保留改后的内容作为新草稿，不回滚编辑。
///
/// 返回 `(输入框新内容, 新的 saved)`。
pub fn amend_toggle_message(
    turning_on: bool,
    current: &str,
    last: Option<&str>,
    saved: Option<&str>,
) -> (String, Option<String>) {
    if turning_on {
        let next = last
            .map(str::to_string)
            .unwrap_or_else(|| current.to_string());
        (next, Some(current.to_string()))
    } else if Some(current) == last {
        (saved.unwrap_or_default().to_string(), None)
    } else {
        (current.to_string(), None)
    }
}

/// 历史列表条目的展示文案：只显示标题行，有正文时以省略号提示。
///
/// 点击条目回填的是完整信息（含正文），列表里只给标题避免
/// 多行正文把提交面板撑高。
pub fn history_entry_label(message: &str) -> String {
    let mut lines = message.lines();
    let title = lines.next().unwrap_or_default().trim();
    let has_body = lines.any(|l| !l.trim().is_empty());
    if title.is_empty() {
        tr("(empty commit message)", "(空提交信息)").to_string()
    } else if has_body {
        format!("{title} …")
    } else {
        title.to_string()
    }
}

/// AI 生成的 diff 字符预算：超预算按文件截断并在提示中声明
/// （见 `flint_core::ai::truncate_diff`），不静默丢弃。
pub const AI_DIFF_BUDGET_CHARS: usize = 24_000;

/// AI 生成按钮的禁用理由（纯逻辑）。
///
/// 未配置档案时不禁用：点击引导到 Settings 的 AI 区。已配置但
/// 无暂存变更时禁用——输入唯一来源是 staged diff，勾选
/// commit-all（`-a`）也不例外，不静默改喂 unstaged。
pub fn ai_generate_blocked_reason(has_staged: bool, has_profile: bool) -> Option<&'static str> {
    if has_profile && !has_staged {
        Some(tr(
            "AI generation needs staged changes (staged diff only; -a does not count)",
            "AI 生成需要已暂存的改动（只用暂存 diff，-a 不算）",
        ))
    } else {
        None
    }
}

/// 状态行去重：与任一常驻提示同文案时不重复渲染。
///
/// 同一阻止原因只在一处显示：常驻提示（Commit 禁用理由、
/// AI 禁用理由）是唯一展示位，状态行与 Toast 不再复述。
pub fn visible_status<'a>(status: Option<&'a str>, residents: &[Option<&str>]) -> Option<&'a str> {
    status.filter(|s| !residents.contains(&Some(*s)))
}

/// 清理模型输出：去掉整体代码块围栏与首尾空白，保留正文原样。
pub fn clean_generated_message(text: &str) -> String {
    let trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        // 首行可能是语言标记（```text），围栏只在整体包裹时剥离。
        if let Some(end) = rest.rfind("```") {
            let inner = &rest[..end];
            let inner = match inner.split_once('\n') {
                Some((first, body)) if !first.contains(' ') && first.len() <= 16 => body,
                _ => inner,
            };
            return inner.trim().to_string();
        }
    }
    trimmed.to_string()
}

/// Local Changes 面板向工作台发出的交互事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangesEvent {
    OpenDiff {
        path: String,
        staged: bool,
        is_untracked: bool,
    },
    /// 点了冲突文件：应打开三方合并视图而不是普通 Diff。
    ///
    /// 单独一个事件而不是在 `OpenDiff` 上加 `is_conflicted` 标志：
    /// 两者的下游处理完全不同（一个走 `refresh_diff`，一个走 `merge_file`
    /// 并切换中心面板），加标志会让 dock 里的 match 分支再嵌一层 if。
    OpenMerge {
        path: String,
    },
    StagePaths(Vec<String>),
    UnstagePaths(Vec<String>),
    /// 确认框已通过的整文件回滚（单文件或目录批量展开）。
    RollbackFiles(Vec<RollbackTarget>),
    Commit {
        message: String,
        amend: bool,
        all: bool,
        /// 提交成功后自动 Push（Amend 时恒为 false：改写已推送
        /// 历史需要 force-with-lease，不走自动 Push）。
        push_after: bool,
    },
    Push,
    Pull,
    Fetch,
    ContinueOperation,
    AbortOperation,
    /// 把某个未跟踪路径加进 `.gitignore`（决策 #11 / #50）。
    ///
    /// 只对未跟踪文件开放：已跟踪文件加 ignore 不会让它从变更里消失，
    /// 反而会让用户误以为生效了。
    AddToGitignore(String),
    MessageDraftChanged(String),
    /// 未配置 AI 档案时点击生成：引导到 Settings 的 AI 区。
    OpenAiSettings,
    /// 启动 AI 代码审查（优先暂存变更，无暂存时回退未暂存变更）。
    StartAiReview,
}

impl EventEmitter<ChangesEvent> for ChangesPanel {}

/// Local Changes 面板。
pub struct ChangesPanel {
    repo_store: Entity<RepoStore>,
    /// 停靠面板必需的焦点句柄；`dock.rs` 里的 `Focusable` 实现要读它。
    pub(crate) focus: FocusHandle,
    pub mode: ChangesViewMode,
    /// 正在等待二次确认的整文件回滚请求。确认框由工作台在
    /// 窗口层居中渲染（面板只有 240px 宽，框内文件清单放不下），
    /// 状态仍归本面板：请求、取消、确认都在这里收口。
    pub pending_rollback: Option<RollbackRequest>,
    /// 确认框 Cancel 按钮的焦点句柄：打开确认框时主动聚焦，
    /// 默认回车落在安全侧而不是危险确认上。
    rollback_cancel_focus: FocusHandle,
    /// Commit 消息草稿（与 `RepoStore.commit_draft` 双向同步）。
    pub message: String,
    /// 多行提交信息输入控件。
    message_input: Option<Entity<TextareaState>>,
    pub amend: bool,
    /// 勾选 Amend 前的草稿，取消勾选时恢复（见 `amend_toggle_message`）。
    pub pre_amend_draft: Option<String>,
    /// 提交信息历史弹出层是否打开。
    pub history_open: bool,
    /// 提交选项弹出层（前缀 / AI / Amend / 全部）是否打开。
    pub options_open: bool,
    pub commit_all: bool,
    /// 当前选中文件（路径 + 是否已暂存侧）：行高亮，Diff 跟随选中。
    selected: Option<(String, bool)>,
    /// AI 生成世代号：取消 / 用户编辑 / 新一轮生成都会递增，
    /// 过期流式结果一律作废，不覆盖用户编辑。
    ai_generation: u64,
    ai_generating: bool,
    ai_cancel: Option<Arc<AtomicBool>>,
    /// 生成前草稿：撤销回生成前内容；生成失败且无产出时自动恢复。
    ai_before: Option<String>,
    /// 最近一次由流式填入的文本（区分程序填入与用户编辑）。
    ai_last_applied: String,
    ai_applying: bool,
    /// AI 状态行（生成中 / 完成 / 失败原因）。
    ai_status: Option<String>,
    ai_status_is_error: bool,
    /// 临时切换的档案 id（None = 用默认档案，不落盘）。
    ai_profile_override: Option<String>,
    ai_profiles_open: bool,
    /// 档案元数据缓存（id, 名称），按 settings.json mtime 刷新。
    ai_profiles: Vec<(String, String)>,
    ai_default_profile_id: Option<String>,
    ai_settings_mtime: Option<std::time::SystemTime>,
    ai_profiles_loaded: bool,
}

impl ChangesPanel {
    pub fn new(repo_store: Entity<RepoStore>, cx: &mut Context<Self>) -> Self {
        Self {
            repo_store,
            focus: cx.focus_handle(),
            mode: ChangesViewMode::Tree,
            pending_rollback: None,
            rollback_cancel_focus: cx.focus_handle(),
            message: String::new(),
            message_input: None,
            amend: false,
            pre_amend_draft: None,
            history_open: false,
            options_open: false,
            commit_all: false,
            selected: None,
            ai_generation: 0,
            ai_generating: false,
            ai_cancel: None,
            ai_before: None,
            ai_last_applied: String::new(),
            ai_applying: false,
            ai_status: None,
            ai_status_is_error: false,
            ai_profile_override: None,
            ai_profiles_open: false,
            ai_profiles: Vec::new(),
            ai_default_profile_id: None,
            ai_settings_mtime: None,
            ai_profiles_loaded: false,
        }
    }

    pub fn with_window(
        repo_store: Entity<RepoStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder(if crate::i18n::is_zh() {
                format!(
                    "输入提交信息 ({}+Enter 提交)",
                    crate::platform::shortcut_hint_name()
                )
            } else {
                format!(
                    "Commit message ({}+Enter to commit)",
                    crate::platform::shortcut_hint_name()
                )
            })
        });
        cx.subscribe(&input, |this, state, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                let text = state.read(cx).value().to_string();
                // 生成中用户手动编辑：作废本轮流式结果并取消请求，
                // 已生成部分与用户编辑都保留，绝不被后续增量覆盖。
                if this.ai_generating && !this.ai_applying && text != this.ai_last_applied {
                    this.ai_generation += 1;
                    if let Some(cancel) = &this.ai_cancel {
                        cancel.store(true, Ordering::Relaxed);
                    }
                    this.ai_generating = false;
                    this.ai_status = Some(
                        tr(
                            "Generation stopped: message was edited",
                            "已停止生成：提交信息已被编辑",
                        )
                        .to_string(),
                    );
                    this.ai_status_is_error = false;
                }
                this.message = text.clone();
                cx.emit(ChangesEvent::MessageDraftChanged(text));
                cx.notify();
            }
            InputEvent::PressEnter {
                secondary: true, ..
            } => {
                // 被阻止时理由已常驻显示在面板内，不再另贴一份。
                let _ = this.try_commit(false, cx);
            }
            _ => {}
        })
        .detach();

        let mut this = Self::new(repo_store, cx);
        this.message_input = Some(input);
        this
    }

    /// 面板标题（停靠 Tab 上显示）。
    pub fn panel_title(&self) -> &'static str {
        tr("Changes", "变更")
    }

    pub fn set_message(&mut self, msg: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.message = msg.to_string();
        if let Some(input) = self.message_input.clone() {
            input.update(cx, |state, cx| {
                state.set_value(msg.to_string(), window, cx);
            });
        }
        cx.emit(ChangesEvent::MessageDraftChanged(self.message.clone()));
        cx.notify();
    }

    /// 关闭提交面板弹出层（历史 / 选项 / AI 档案），返回此前是否打开。
    pub fn close_history(&mut self) -> bool {
        let was_open = self.history_open || self.options_open || self.ai_profiles_open;
        self.history_open = false;
        self.options_open = false;
        self.ai_profiles_open = false;
        was_open
    }

    pub fn toggle_mode(&mut self, cx: &mut Context<Self>) {
        self.mode = match self.mode {
            ChangesViewMode::Tree => ChangesViewMode::Flat,
            ChangesViewMode::Flat => ChangesViewMode::Tree,
        };
        cx.notify();
    }

    /// 切换 Amend：勾选时回填上次提交信息，取消时恢复原草稿。
    ///
    /// 上次提交信息取 `RepoStore` 的后台缓存（`load_commit_messages`
    /// 在接入仓库 / 写后 / watcher 变化时刷新），点击回调里不跑 git。
    pub fn toggle_amend(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.repo_store.read(cx).last_commit_message.clone();
        let (next, saved) = amend_toggle_message(
            !self.amend,
            &self.message,
            last.as_deref(),
            self.pre_amend_draft.as_deref(),
        );
        self.amend = !self.amend;
        self.pre_amend_draft = saved;
        if next != self.message {
            self.set_message(&next, window, cx);
        } else {
            cx.notify();
        }
    }

    /// 请求整文件回滚：进入二次确认态，不立即执行。
    /// 打开时把焦点送到 Cancel（安全默认），回车不会误触确认。
    pub fn request_rollback(
        &mut self,
        request: RollbackRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if request.files.is_empty() {
            return;
        }
        self.pending_rollback = Some(request);
        self.rollback_cancel_focus.focus(window, cx);
        cx.notify();
    }

    pub fn cancel_rollback(&mut self, cx: &mut Context<Self>) {
        self.pending_rollback = None;
        cx.notify();
    }

    /// 确认回滚：取走待确认请求并发事件。`take` 即防双发——
    /// 连点确认第二次拿到的是 `None`，不会重复执行。
    pub fn confirm_rollback(&mut self, cx: &mut Context<Self>) {
        if let Some(request) = self.pending_rollback.take() {
            cx.emit(ChangesEvent::RollbackFiles(request.targets()));
        }
        cx.notify();
    }

    /// 确认框 Cancel 按钮要挂的焦点句柄（工作台渲染确认框用）。
    pub fn rollback_cancel_focus(&self) -> FocusHandle {
        self.rollback_cancel_focus.clone()
    }

    /// 按 settings.json 的 mtime 刷新档案元数据缓存（渲染期调用，
    /// 只 stat 不读盘；文件变化才重读）。
    fn refresh_ai_profiles(&mut self) {
        let mtime = std::fs::metadata(AppSettings::path())
            .and_then(|m| m.modified())
            .ok();
        if self.ai_profiles_loaded && mtime == self.ai_settings_mtime {
            return;
        }
        self.ai_profiles_loaded = true;
        self.ai_settings_mtime = mtime;
        let settings = AppSettings::load();
        self.ai_profiles = settings
            .ai
            .profiles
            .iter()
            .map(|p| (p.id.clone(), p.name.clone()))
            .collect();
        self.ai_default_profile_id = settings.ai.default_profile().map(|p| p.id.clone());
        if let Some(id) = &self.ai_profile_override {
            if !self.ai_profiles.iter().any(|(pid, _)| pid == id) {
                self.ai_profile_override = None;
            }
        }
    }

    pub fn ai_active_profile_id(&self) -> Option<String> {
        self.ai_profile_override
            .clone()
            .filter(|id| self.ai_profiles.iter().any(|(pid, _)| pid == id))
            .or_else(|| self.ai_default_profile_id.clone())
    }

    fn ai_active_profile_name(&self) -> Option<String> {
        let id = self.ai_active_profile_id()?;
        self.ai_profiles
            .iter()
            .find(|(pid, _)| *pid == id)
            .map(|(_, name)| name.clone())
    }

    /// 程序化填入生成文本（与用户编辑区分，见订阅里的守卫）。
    fn apply_ai_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.ai_last_applied = text.to_string();
        self.ai_applying = true;
        self.set_message(text, window, cx);
        self.ai_applying = false;
    }

    /// 取消生成：保留已生成部分，撤销入口仍可用。
    pub fn cancel_ai_generate(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = &self.ai_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        self.ai_status = Some(tr("Cancelling…", "正在取消…").to_string());
        self.ai_status_is_error = false;
        cx.notify();
    }

    /// 撤销回生成前内容。
    pub fn undo_ai_generate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ai_generating {
            return;
        }
        if let Some(before) = self.ai_before.take() {
            self.ai_status = None;
            self.set_message(&before, window, cx);
        }
    }

    /// 启动 AI Commit 生成：staged diff 为唯一输入，后台线程流式
    /// 请求，增量经 channel 回主线程逐段填入。结果只是草稿，
    /// 不自动 commit。未配置档案时引导 Settings AI 区。
    pub fn start_ai_generate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ai_generating {
            return;
        }
        self.refresh_ai_profiles();
        let settings = AppSettings::load();
        let profile = self
            .ai_active_profile_id()
            .and_then(|id| settings.ai.profiles.iter().find(|p| p.id == id).cloned())
            .or_else(|| settings.ai.default_profile().cloned());
        let Some(profile) = profile else {
            cx.emit(ChangesEvent::OpenAiSettings);
            return;
        };
        let (has_staged, repo, recent_titles) = {
            let store = self.repo_store.read(cx);
            let (staged, _) = store.grouped();
            let titles = store
                .commit_message_history
                .iter()
                .filter_map(|m| m.lines().next().map(str::to_string))
                .collect::<Vec<_>>();
            (!staged.is_empty(), store.repo().cloned(), titles)
        };
        if !has_staged {
            // 禁用理由由渲染层常驻显示，不再写入状态行，避免重复。
            self.ai_status = None;
            self.ai_status_is_error = false;
            cx.notify();
            return;
        }
        let Some(repo) = repo else {
            self.ai_status = Some(tr("No repository is open", "未打开仓库").to_string());
            self.ai_status_is_error = true;
            cx.notify();
            return;
        };

        self.ai_generation += 1;
        let generation = self.ai_generation;
        let cancel = Arc::new(AtomicBool::new(false));
        self.ai_cancel = Some(cancel.clone());
        self.ai_generating = true;
        self.ai_profiles_open = false;
        self.ai_before = Some(self.message.clone());
        self.ai_last_applied = String::new();
        self.ai_status = Some(if crate::i18n::is_zh() {
            format!("正在用 {} 生成…暂存 diff 将发送到所配置端点", profile.name)
        } else {
            format!(
                "Generating with {}… the staged diff is sent to the configured endpoint",
                profile.name
            )
        });
        self.ai_status_is_error = false;
        cx.notify();

        enum AiStreamMsg {
            Delta(String),
            Done { truncated: bool },
            Failed(String),
            Cancelled,
        }
        // 失败标题按界面语言本地化，服务端细节（已脱敏）附后。
        fn localized_failure(e: &flint_core::ai::AiError) -> String {
            use flint_core::ai::AiErrorKind as K;
            let headline = match e.kind {
                K::Auth => tr(
                    "Authentication failed; check the API key and endpoint",
                    "鉴权失败：请检查 API key 与端点",
                ),
                K::RateLimit => tr(
                    "Rate limited (429); try again later",
                    "请求被限流（429），请稍后重试",
                ),
                K::Timeout => tr("Request timed out", "请求超时"),
                K::Network => tr("Network request failed", "网络请求失败"),
                K::Server => tr("Server error", "服务端错误"),
                K::EmptyResponse => tr("The model returned an empty response", "模型返回了空响应"),
                K::InvalidConfig => tr("Invalid AI profile configuration", "AI 档案配置无效"),
                K::InvalidResponse => tr("Unexpected response from endpoint", "端点响应不符合预期"),
                K::Cancelled => tr("Generation cancelled", "已取消生成"),
            };
            match e.message.split_once('：') {
                Some((_, detail)) if !detail.trim().is_empty() => {
                    format!("{headline}: {}", detail.trim())
                }
                _ => headline.to_string(),
            }
        }
        let (tx, rx) = std::sync::mpsc::channel::<AiStreamMsg>();
        let ai_settings = settings.ai.clone();
        std::thread::spawn(move || {
            let send_failed = |tx: &std::sync::mpsc::Sender<AiStreamMsg>, msg: String| {
                let _ = tx.send(AiStreamMsg::Failed(msg));
            };
            let staged = match repo.staged_diff() {
                Ok(staged) => staged,
                Err(e) => {
                    send_failed(
                        &tx,
                        if crate::i18n::is_zh() {
                            format!("读取暂存 diff 失败：{e}")
                        } else {
                            format!("Failed to read staged diff: {e}")
                        },
                    );
                    return;
                }
            };
            if staged.is_empty() {
                send_failed(
                    &tx,
                    tr(
                        "No staged changes; stage files first",
                        "没有已暂存的改动，请先暂存文件",
                    )
                    .to_string(),
                );
                return;
            }
            let truncated = flint_core::ai::truncate_diff(&staged.raw, AI_DIFF_BUDGET_CHARS);
            let (system, user) =
                flint_core::ai::build_commit_prompt(&ai_settings, &truncated.text, &recent_titles);
            let api_key = profile
                .key_ref
                .as_deref()
                .and_then(|r| crate::ai::KeyVault::new().get(r));
            let delta_tx = tx.clone();
            let result = crate::ai::chat_stream(
                &profile,
                api_key.as_deref(),
                &system,
                &user,
                &cancel,
                move |delta| {
                    let _ = delta_tx.send(AiStreamMsg::Delta(delta.to_string()));
                },
            );
            match result {
                Ok(_) => {
                    let _ = tx.send(AiStreamMsg::Done {
                        truncated: truncated.truncated,
                    });
                }
                Err(e) if e.kind == flint_core::ai::AiErrorKind::Cancelled => {
                    let _ = tx.send(AiStreamMsg::Cancelled);
                }
                // AiError 已分类且脱敏，不暴露原始响应体；不自动重试。
                Err(e) => send_failed(&tx, localized_failure(&e)),
            }
        });

        cx.spawn_in(window, async move |this, cx| {
            let mut accumulated = String::new();
            loop {
                let mut terminal: Option<AiStreamMsg> = None;
                loop {
                    match rx.try_recv() {
                        Ok(AiStreamMsg::Delta(delta)) => accumulated.push_str(&delta),
                        Ok(msg) => {
                            terminal = Some(msg);
                            break;
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            terminal = Some(AiStreamMsg::Failed(
                                tr("Generation thread ended unexpectedly", "生成线程异常结束")
                                    .to_string(),
                            ));
                            break;
                        }
                    }
                }
                let snapshot = accumulated.clone();
                let is_terminal = terminal.is_some();
                let keep_going = this
                    .update_in(cx, |this, window, cx| {
                        if this.ai_generation != generation {
                            return false;
                        }
                        if !snapshot.is_empty() && snapshot != this.ai_last_applied {
                            this.apply_ai_text(&snapshot, window, cx);
                        }
                        match &terminal {
                            None => true,
                            Some(AiStreamMsg::Done { truncated }) => {
                                this.ai_generating = false;
                                let cleaned = clean_generated_message(&snapshot);
                                if !cleaned.is_empty() && cleaned != snapshot {
                                    this.apply_ai_text(&cleaned, window, cx);
                                }
                                this.ai_status = Some(if *truncated {
                                    tr(
                                        "Draft generated (diff was truncated to budget); review before committing",
                                        "草稿已生成（diff 已按预算截断），提交前请检查",
                                    )
                                    .to_string()
                                } else {
                                    tr(
                                        "Draft generated; review before committing",
                                        "草稿已生成，提交前请检查",
                                    )
                                    .to_string()
                                });
                                this.ai_status_is_error = false;
                                cx.notify();
                                false
                            }
                            Some(AiStreamMsg::Cancelled) => {
                                this.ai_generating = false;
                                this.ai_status = Some(
                                    tr(
                                        "Generation cancelled; partial draft kept",
                                        "已取消生成，保留已生成部分",
                                    )
                                    .to_string(),
                                );
                                this.ai_status_is_error = false;
                                cx.notify();
                                false
                            }
                            Some(AiStreamMsg::Failed(msg)) => {
                                this.ai_generating = false;
                                // 无产出时恢复原输入；有部分产出则保留草稿。
                                if snapshot.trim().is_empty() {
                                    if let Some(before) = this.ai_before.take() {
                                        this.apply_ai_text(&before, window, cx);
                                    }
                                }
                                this.ai_status = Some(msg.clone());
                                this.ai_status_is_error = true;
                                cx.notify();
                                false
                            }
                            Some(AiStreamMsg::Delta(_)) => unreachable!(),
                        }
                    })
                    .unwrap_or(false);
                if !keep_going || is_terminal {
                    break;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(40))
                    .await;
            }
        })
        .detach();
    }

    /// 获取提交信息输入控件句柄（`Cmd/Ctrl+K` 呼出 Commit 面板时用于聚焦）。
    pub fn message_input(&self) -> Option<Entity<TextareaState>> {
        self.message_input.clone()
    }

    /// 尝试提交：可提交时发出 `ChangesEvent::Commit` 并返回 `None`；
    /// 被阻止时返回原因。原因的唯一展示位是面板内常驻提示，
    /// 调用方只需据此聚焦输入框，不再另发 Toast 或错误行复述。
    pub fn try_commit(&mut self, push_after: bool, cx: &mut Context<Self>) -> Option<&'static str> {
        // 生成中不提交半截草稿；等生成完成或取消后再提交。
        if self.ai_generating {
            return Some(tr(
                "Generating commit message, please wait",
                "正在生成提交信息，请稍候",
            ));
        }
        // Amend + 自动 Push 需要 force-with-lease，超出本入口语义。
        let push_after = push_after && !self.amend;
        let (has_staged, has_conflicts, in_progress_op, blocked) = {
            let store = self.repo_store.read(cx);
            let (s, _) = store.grouped();
            let conflicts = store
                .status
                .as_ref()
                .map(|st| st.conflicted_count() > 0)
                .unwrap_or(false);
            let op = store.status.as_ref().and_then(|st| st.in_progress_op);
            (
                !s.is_empty(),
                conflicts,
                op,
                store.ensure_commit_allowed(self.amend).err(),
            )
        };
        if let Some(blocked) = blocked {
            // 与面板常驻提示同一文案（commit_panel_state 同源），
            // 不再把注定被拦的提交发给下游换一条 Toast。
            cx.notify();
            return Some(blocked.message());
        }
        let (can, reason) = commit_panel_state(
            &self.message,
            has_staged,
            has_conflicts,
            self.commit_all,
            self.amend,
            in_progress_op,
        );
        if can {
            cx.emit(ChangesEvent::Commit {
                message: self.message.clone(),
                amend: self.amend,
                all: self.commit_all,
                push_after,
            });
            None
        } else {
            let msg = reason.unwrap_or(tr("Cannot commit yet", "当前无法提交"));
            cx.notify();
            Some(msg)
        }
    }
}

/// 回滚确认框标题（Android Studio 的 Rollback Changes 对话框）。
pub fn rollback_dialog_title() -> &'static str {
    tr("Rollback Changes", "回滚改动")
}

/// 回滚确认框正文：点名文件 / 数量、说明作用侧与不可撤销。
///
/// 作用侧必须说清：已暂存侧恢复到 HEAD（连未暂存一起丢），
/// 未暂存侧只丢工作区（暂存保留），未跟踪文件是删除。三种
/// 后果差别很大，只写一句「确定回滚？」等于让用户猜。
pub fn rollback_confirm_text(request: &RollbackRequest) -> String {
    let zh = crate::i18n::is_zh();
    let count = request.files.len();
    let untracked = request.untracked_count();
    let head = if count == 1 {
        let file = &request.files[0];
        if file.is_untracked {
            if zh {
                format!("删除未跟踪文件 {}？", file.path)
            } else {
                format!("Delete untracked file {}?", file.path)
            }
        } else {
            match request.side {
                ChangeSide::Staged => {
                    if zh {
                        format!(
                            "将 {} 恢复到 HEAD？已暂存与未暂存改动都会被丢弃。",
                            file.path
                        )
                    } else {
                        format!(
                            "Restore {} to HEAD? Both staged and unstaged changes will be discarded.",
                            file.path
                        )
                    }
                }
                ChangeSide::Unstaged => {
                    if zh {
                        format!("丢弃 {} 的未暂存改动？已暂存内容保留。", file.path)
                    } else {
                        format!(
                            "Discard unstaged changes in {}? Staged changes will be kept.",
                            file.path
                        )
                    }
                }
            }
        }
    } else if zh {
        match request.side {
            ChangeSide::Staged => format!(
                "将 {} 下 {count} 个文件恢复到 HEAD？已暂存与未暂存改动都会被丢弃。",
                request.label
            ),
            ChangeSide::Unstaged => format!(
                "丢弃 {} 下 {count} 个文件的未暂存改动？已暂存内容保留。",
                request.label
            ),
        }
    } else {
        match request.side {
            ChangeSide::Staged => format!(
                "Restore {count} files in {} to HEAD? Both staged and unstaged changes will be discarded.",
                request.label
            ),
            ChangeSide::Unstaged => format!(
                "Discard unstaged changes in {count} files in {}? Staged changes will be kept.",
                request.label
            ),
        }
    };
    let mut text = head;
    if count > 1 && untracked > 0 {
        if zh {
            text.push_str(&format!("其中 {untracked} 个未跟踪文件将被删除。"));
        } else {
            text.push_str(&format!(" {untracked} untracked file(s) will be deleted."));
        }
    }
    if zh {
        text.push_str("此操作不可撤销。");
    } else {
        text.push_str(" This operation cannot be undone.");
    }
    text
}

/// 构造变更行右键菜单（文件行与目录行共用，Android Studio
/// Commit 工具窗形态）：查看 Diff、暂存切换、加入 .gitignore
/// 与危险项 `Rollback…`。回滚只发确认请求，真正执行要过
/// 确认框；冲突行回滚禁用（先走合并解决器，内核也会整批拒绝）。
///
/// `PopupMenuItem::on_click` 拿到的是 `&mut App`，与文件树 /
/// GitGraph 右键菜单同一解法：捕获面板 `WeakEntity` 回到
/// `Context<Self>` 再发事件。
fn changes_context_menu(
    weak: WeakEntity<ChangesPanel>,
    row: ChangeRow,
    expand_paths: Vec<String>,
    request: RollbackRequest,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu {
    move |menu, _window, _app| {
        let side = row.side;
        let is_dir = row.is_dir;
        let is_conflicted = row.status == FileStatusKind::Conflicted;
        let emit = {
            let weak = weak.clone();
            move |event: ChangesEvent, app: &mut App| {
                if let Some(panel) = weak.upgrade() {
                    panel.update(app, |_, cx| {
                        cx.emit(event);
                        cx.notify();
                    });
                }
            }
        };

        let mut menu = menu;
        if !is_dir {
            let emit_diff = emit.clone();
            let path = row.path.clone();
            let is_untracked = row.is_untracked_like;
            menu = menu.item(
                PopupMenuItem::new(if is_conflicted {
                    tr("Resolve Conflicts…", "解决冲突…")
                } else {
                    tr("Show Diff", "查看 Diff")
                })
                .on_click(move |_, _, app| {
                    if is_conflicted {
                        emit_diff(ChangesEvent::OpenMerge { path: path.clone() }, app);
                    } else {
                        emit_diff(
                            ChangesEvent::OpenDiff {
                                path: path.clone(),
                                staged: side == ChangeSide::Staged,
                                is_untracked,
                            },
                            app,
                        );
                    }
                }),
            );
        }
        {
            let emit_stage = emit.clone();
            let paths = expand_paths.clone();
            menu = menu.item(
                PopupMenuItem::new(match side {
                    ChangeSide::Unstaged => tr("Stage", "暂存"),
                    ChangeSide::Staged => tr("Unstage", "取消暂存"),
                })
                .on_click(move |_, _, app| match side {
                    ChangeSide::Unstaged => {
                        emit_stage(ChangesEvent::StagePaths(paths.clone()), app)
                    }
                    ChangeSide::Staged => {
                        emit_stage(ChangesEvent::UnstagePaths(paths.clone()), app)
                    }
                }),
            );
        }
        if side == ChangeSide::Unstaged && !is_dir && row.is_untracked_like {
            let emit_ignore = emit.clone();
            let path = row.path.clone();
            menu = menu.item(
                PopupMenuItem::new(tr("Add to .gitignore", "加入 .gitignore")).on_click(
                    move |_, _, app| emit_ignore(ChangesEvent::AddToGitignore(path.clone()), app),
                ),
            );
        }
        let weak_rollback = weak.clone();
        let request = request.clone();
        menu.separator().item(
            PopupMenuItem::new(rollback_menu_label(&request, is_dir))
                .danger()
                .disabled(is_conflicted)
                .on_click(move |_, window, app| {
                    if let Some(panel) = weak_rollback.upgrade() {
                        let request = request.clone();
                        panel.update(app, |this, cx| {
                            this.request_rollback(request, window, cx);
                        });
                    }
                }),
        )
    }
}

impl Render for ChangesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);
        let (staged, unstaged, has_conflicts, in_progress_op, message_history, ahead, behind) = {
            let store = self.repo_store.read(cx);
            let (s, u) = store.grouped();
            let conflicts = store
                .status
                .as_ref()
                .map(|st| st.conflicted_count() > 0)
                .unwrap_or(false);
            let op = store.status.as_ref().and_then(|st| st.in_progress_op);
            (
                s.into_iter().cloned().collect::<Vec<_>>(),
                u.into_iter().cloned().collect::<Vec<_>>(),
                conflicts,
                op,
                store.commit_message_history.clone(),
                store.status.as_ref().map(|st| st.branch.ahead).unwrap_or(0),
                store
                    .status
                    .as_ref()
                    .map(|st| st.branch.behind)
                    .unwrap_or(0),
            )
        };

        self.refresh_ai_profiles();
        let mut root = div().flex().flex_col().size_full().bg(colors.sidebar_bg);

        // 面板头：Dock 分组条已消掉，面板标题由这里承担（同文件树的
        // `FILES · PROJECT`）。工具条在面板头之下，互不挤占。
        root = root.child(panel_header(
            tr("CHANGES · LOCAL", "变更 · 本地"),
            vec![],
            &colors,
        ));

        // 顶部工具条：视图切换 + 远程操作 + 冲突提示。分支胶囊已移
        // 到窗口顶部 chrome 条（点击开 BranchPopover），不在这里重复。
        let mut header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px_2()
            .py_1()
            .bg(colors.chrome_bg)
            .border_b_1()
            .border_color(colors.border);

        header = header
            .child(
                div().flex().flex_row().items_center().gap_1().child(
                    FlintButton::new(match self.mode {
                        ChangesViewMode::Tree => tr("Tree", "树视图"),
                        ChangesViewMode::Flat => tr("List", "列表"),
                    })
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .muted(true)
                    .render(&colors)
                    .id("changes-mode-toggle")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_mode(cx);
                    })),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .child(
                        FlintButton::new("Fetch")
                            .icon(FlintIconName::RefreshCw)
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Xs)
                            .muted(true)
                            .render(&colors)
                            .id("changes-fetch")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ChangesEvent::Fetch))),
                    )
                    .child(
                        FlintButton::new(crate::workbench::sync_count_label(
                            "Pull",
                            '↓',
                            behind,
                            crate::workbench::settings::sync_arrow_style(),
                        ))
                        .icon(FlintIconName::ArrowDownToLine)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .muted(true)
                        .render(&colors)
                        .id("changes-pull")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(ChangesEvent::Pull))),
                    )
                    .child(
                        FlintButton::new(crate::workbench::sync_count_label(
                            "Push",
                            '↑',
                            ahead,
                            crate::workbench::settings::sync_arrow_style(),
                        ))
                        .icon(FlintIconName::ArrowUpFromLine)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .muted(true)
                        .render(&colors)
                        .id("changes-push")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(ChangesEvent::Push))),
                    ),
            );

        root = root.child(header);

        if let Some(op) = in_progress_op {
            let banner_label = if crate::i18n::is_zh() {
                if has_conflicts {
                    format!("正在进行 {}（存在未解决冲突）", op.label())
                } else {
                    format!("正在进行 {}（冲突已处理，可继续或中止）", op.label())
                }
            } else if has_conflicts {
                format!("{} in progress (unresolved conflicts)", op.label())
            } else {
                format!(
                    "{} in progress (conflicts resolved; continue or abort)",
                    op.label()
                )
            };
            root = root.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .bg(colors.log_error)
                    .border_b_1()
                    .border_color(colors.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.status_conflicted)
                            .child(SharedString::from(banner_label)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .child(
                                FlintButton::new(tr("Continue", "继续"))
                                    .variant(ButtonVariant::Primary)
                                    .size(ButtonSize::Xs)
                                    .disabled(has_conflicts)
                                    .render(&colors)
                                    .id("changes-op-continue")
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(ChangesEvent::ContinueOperation);
                                    })),
                            )
                            .child(
                                FlintButton::new(tr("Abort", "中止"))
                                    .variant(ButtonVariant::Danger)
                                    .size(ButtonSize::Xs)
                                    .render(&colors)
                                    .id("changes-op-abort")
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(ChangesEvent::AbortOperation);
                                    })),
                            ),
                    ),
            );
        } else if has_conflicts {
            root = root.child(
                div()
                    .px_2()
                    .py_0p5()
                    .bg(colors.log_error)
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.status_conflicted)
                    .child(tr("Unresolved conflicts", "存在未解决冲突")),
            );
        }

        // 两个分组（滚动列表区占据剩余高度）。
        let mut lists_area = div()
            .id("changes-lists-area")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        for (side, entries) in [
            (ChangeSide::Unstaged, &unstaged),
            (ChangeSide::Staged, &staged),
        ] {
            let refs: Vec<&FileStatusEntry> = entries.iter().collect();
            let rows = build_rows(&refs, side, self.mode);
            let file_paths: Vec<String> = entries.iter().map(|e| e.path.clone()).collect();

            let count_color = match side {
                ChangeSide::Staged => colors.status_added,
                ChangeSide::Unstaged => colors.status_modified,
            };

            let mut group_hdr = div()
                .flex()
                .flex_row()
                .flex_shrink_0()
                .items_center()
                .justify_between()
                .mx_1()
                .mt_1()
                .px_2()
                .py_1()
                .rounded(px(theme::RADIUS_SM))
                .bg(colors.surface_card)
                .border_1()
                .border_color(colors.border_hairline)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                                .text_color(colors.text)
                                .child(SharedString::from(side.label())),
                        )
                        .child(
                            div()
                                .px_1()
                                .rounded(px(theme::RADIUS_SM))
                                .bg(colors.surface_input)
                                .border_1()
                                .border_color(colors.border_subtle)
                                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                                .text_color(count_color)
                                .child(SharedString::from(
                                    rows.iter().filter(|r| !r.is_dir).count().to_string(),
                                )),
                        ),
                );

            if !file_paths.is_empty() {
                let all_paths = file_paths.clone();
                group_hdr = group_hdr.child(
                    FlintButton::new(match side {
                        ChangeSide::Unstaged => tr("Stage All", "全部暂存"),
                        ChangeSide::Staged => tr("Unstage All", "全部取消"),
                    })
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .muted(true)
                    .render(&colors)
                    .id(ElementId::Name(SharedString::from(format!(
                        "chg-all-{}",
                        side.label()
                    ))))
                    .on_click(cx.listener(move |_, _, _, cx| match side {
                        ChangeSide::Unstaged => {
                            cx.emit(ChangesEvent::StagePaths(all_paths.clone()))
                        }
                        ChangeSide::Staged => {
                            cx.emit(ChangesEvent::UnstagePaths(all_paths.clone()))
                        }
                    })),
                );
            }

            lists_area = lists_area.child(group_hdr);

            if rows.is_empty() {
                lists_area = lists_area.child(
                    div()
                        .flex_shrink_0()
                        .px_2()
                        .py_1()
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(tr("(none)", "（无）")),
                );
            }

            let rows_snapshot = rows.clone();
            for (row_idx, row) in rows.into_iter().enumerate() {
                let status_color = theme::status_color(&colors, super::ui_file_status(row.status));
                let glyph = theme::status_glyph(super::ui_file_status(row.status));
                let indent = px(8. + row.depth as f32 * 12.);
                let label = if row.is_dir {
                    format!("{}/ ({})", row.label, row.count)
                } else {
                    row.label.clone()
                };
                // 删除文件行整名降权：灰字 + 删除线，扫读时与现存文件
                // 一眼分开（只靠 D 角标区分度不够）。目录行状态是聚合值，
                // 不代表整目录删除，不参与。D 角标保留原色。
                let is_deleted = !row.is_dir && row.status == FileStatusKind::Deleted;
                let text_color = if is_deleted {
                    colors.text_muted
                } else {
                    colors.text
                };
                let row_path = row.path.clone();
                let is_dir = row.is_dir;
                let is_untracked = row.is_untracked_like;
                let is_conflicted = row.status == FileStatusKind::Conflicted;
                let expand_paths = rows_to_paths(&rows_snapshot, &row);
                let expand_paths_menu = expand_paths.clone();
                let request = rollback_request(&rows_snapshot, &row);

                let row_selected = self.selected.as_ref().is_some_and(|(path, staged_side)| {
                    path == &row.path && *staged_side == (side == ChangeSide::Staged)
                });
                let mut line = apply_list_row_state(
                    div()
                        .id(ElementId::Name(SharedString::from(format!(
                            "chg-{}-{}",
                            side.label(),
                            row.path
                        ))))
                        .flex()
                        .flex_row()
                        .flex_shrink_0()
                        .items_center()
                        .mx_1()
                        .h(px(26.))
                        .overflow_hidden()
                        .pl(indent)
                        .pr_2()
                        .gap_1(),
                    if row_selected {
                        ListRowState::active()
                    } else {
                        ListRowState::default()
                    },
                    &colors,
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener({
                        let row_path = row_path.clone();
                        move |this, _, _, cx| {
                            // 右键先选中该行（AS 习惯），菜单目标与
                            // 高亮行恒一致，不会出现「菜单作用于
                            // 另一行」的错位。
                            this.selected = Some((row_path.clone(), side == ChangeSide::Staged));
                            cx.notify();
                        }
                    }),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected = Some((row_path.clone(), side == ChangeSide::Staged));
                    if is_dir {
                        cx.notify();
                        return;
                    }
                    cx.notify();
                    // 冲突文件必须进三方合并视图：普通 Diff 只给出
                    // 「工作区 vs Index」的两侧对比，而冲突文件的
                    // 工作区内容里带着 `<<<<<<<` 标记，逐行暂存毫无意义。
                    //
                    // 行状态是渲染快照：外部合并后字形可能滞后，点按时
                    // 再以 store 的最新状态复核一次（文件树同款问题，
                    // 见 `RepoStore::is_path_conflicted`）。
                    if is_conflicted || this.repo_store.read(cx).is_path_conflicted(&row_path) {
                        cx.emit(ChangesEvent::OpenMerge {
                            path: row_path.clone(),
                        });
                        return;
                    }
                    cx.emit(ChangesEvent::OpenDiff {
                        path: row_path.clone(),
                        staged: side == ChangeSide::Staged,
                        is_untracked,
                    });
                }))
                .child(
                    div()
                        .id(ElementId::Name(SharedString::from(format!(
                            "chg-check-{}-{}",
                            side.label(),
                            row_idx
                        ))))
                        .flex_shrink_0()
                        .cursor_pointer()
                        .child(checkbox_box(side == ChangeSide::Staged, &colors))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.stop_propagation();
                            match side {
                                ChangeSide::Unstaged => {
                                    cx.emit(ChangesEvent::StagePaths(expand_paths.clone()));
                                }
                                ChangeSide::Staged => {
                                    cx.emit(ChangesEvent::UnstagePaths(expand_paths.clone()));
                                }
                            }
                        })),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .pr_1()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(crate::ui_kit::theme::ui_font_size()))
                        .text_color(text_color)
                        .when(is_deleted, |d| d.line_through())
                        .child(SharedString::from(label)),
                );

                // 未跟踪文件才给「加入 .gitignore」：已跟踪文件加 ignore
                // 不会让它从变更列表消失，只会造成误解。
                if side == ChangeSide::Unstaged && !is_dir && is_untracked {
                    let ignore_path = row.path.clone();
                    line = line.child(attach_tooltip(
                        div()
                            .id(ElementId::Name(SharedString::from(format!(
                                "chg-ignore-{row_idx}"
                            ))))
                            .flex_shrink_0()
                            .px_1()
                            .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                            .cursor_pointer()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .hover(|s| s.bg(colors.surface_hover))
                            // Phase 3：「加入 .gitignore」用 `FlintIcons` 的 Ban
                            //（带斜线的圆），**不用 Unicode「⊘」替身**。
                            .child(icon(FlintIconName::Ban))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.stop_propagation();
                                cx.emit(ChangesEvent::AddToGitignore(ignore_path.clone()));
                            })),
                        tr("Add to .gitignore", "加入 .gitignore"),
                    ));
                }

                // 行内回滚按钮（文件与目录、两侧都有）：右键菜单
                // 之外的可发现入口，图标与 Diff 的 Rollback Hunk
                // 同为 Undo2。冲突行禁用并以 Tooltip 说明原因。
                {
                    let request = request.clone();
                    let rollback_label = rollback_menu_label(&request, is_dir);
                    let tooltip = if is_conflicted {
                        tr("Resolve conflicts before rollback", "解决冲突后才能回滚").to_string()
                    } else {
                        rollback_label
                    };
                    line = line.child(attach_tooltip(
                        div()
                            .id(ElementId::Name(SharedString::from(format!(
                                "chg-rollback-{}-{}",
                                side.label(),
                                row_idx
                            ))))
                            .flex_shrink_0()
                            .px_1()
                            .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                            .cursor_pointer()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(if is_conflicted {
                                colors.text_muted
                            } else {
                                colors.danger
                            })
                            .hover(|s| s.bg(colors.log_error))
                            .child(icon(FlintIconName::Undo2))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                if !is_conflicted {
                                    this.request_rollback(request.clone(), window, cx);
                                }
                            })),
                        tooltip,
                    ));
                }

                line = line.child(
                    div()
                        .w(px(18.))
                        .h(px(18.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .rounded(px(theme::RADIUS_SM))
                        .bg(colors.surface_input)
                        .border_1()
                        .border_color(colors.border_hairline)
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(status_color)
                        .child(SharedString::from(glyph)),
                );

                let line = line.context_menu(changes_context_menu(
                    cx.weak_entity(),
                    row.clone(),
                    expand_paths_menu,
                    request.clone(),
                ));
                lists_area = lists_area.child(line);
            }
        }

        root = root.child(lists_area);

        // Commit 面板。
        let has_staged = !staged.is_empty();
        let (can, reason) = commit_panel_state(
            &self.message,
            has_staged,
            has_conflicts,
            self.commit_all,
            self.amend,
            in_progress_op,
        );

        // 历史消息弹出层：锚定在 Commit Message 标题行上方展开
        // （标题行 `relative`，卡片 `absolute` 底边距标题行 4px），
        // 覆盖变更列表区，不挤压提交面板布局。样式走全局浮层规范
        // （`overlay_card_with_radius`：surface_overlay + border_strong + RADIUS_LG
        // + 双层投影）；标题 + 可滚动列表，点击填入并把焦点还给输入框。
        let history_popup = self.history_open.then(|| {
            let mut list = div()
                .id("commit-history-list")
                .flex()
                .flex_col()
                .max_h(px(264.))
                .overflow_y_scroll();
            if message_history.is_empty() {
                list = list.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(tr("No previous commit messages", "暂无历史提交信息")),
                );
            }
            for (idx, entry) in message_history.iter().enumerate() {
                let full = entry.clone();
                list = list.child(
                    div()
                        .id(ElementId::Name(SharedString::from(format!(
                            "commit-history-{idx}"
                        ))))
                        .flex()
                        .items_center()
                        .h(px(28.))
                        .px_2()
                        .rounded(px(crate::ui_kit::theme::RADIUS_MD))
                        .cursor_pointer()
                        .text_size(px(crate::ui_kit::theme::ui_font_size()))
                        .text_color(colors.text)
                        .hover(|st| st.bg(colors.surface_hover))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(SharedString::from(history_entry_label(entry))),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.history_open = false;
                            this.set_message(&full, window, cx);
                            if let Some(input) = this.message_input.clone() {
                                input.update(cx, |state, cx| state.focus(window, cx));
                            }
                        })),
                );
            }
            overlay_card_with_radius(vec![], &colors, crate::ui_kit::theme::RADIUS_LG)
                .id("commit-history-popup")
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(24.))
                .p_2()
                .gap_1()
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .px_2()
                        .pt_1()
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(tr("Recent messages", "最近提交信息")),
                )
                .child(list)
        });

        let ai_has_profile = !self.ai_profiles.is_empty();
        let ai_blocked = ai_generate_blocked_reason(has_staged, ai_has_profile);

        // 更多选项弹出层：收纳前缀 / AI 生成 / 审查 / AI 档案(如 JZ) / Amend / 全部(-a)。
        let options_popup = self.options_open.then(|| {
            let mut prefix_bar = div().flex().flex_row().flex_wrap().gap_1().px_1();
            for (short, full_prefix) in CONVENTIONAL_PREFIXES.iter().take(6) {
                let p = (*full_prefix).to_string();
                prefix_bar = prefix_bar.child(
                    FlintButton::new(*short)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .muted(true)
                        .render(&colors)
                        .id(ElementId::Name(SharedString::from(format!("cc-{short}"))))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let next = apply_prefix(&this.message, &p);
                            this.options_open = false;
                            this.ai_profiles_open = false;
                            this.set_message(&next, window, cx);
                            if let Some(input) = this.message_input.clone() {
                                input.update(cx, |state, cx| state.focus(window, cx));
                            }
                        })),
                );
            }
            let ai_gen_tip = if self.ai_generating {
                tr("Stop generating commit message", "停止生成提交信息").to_string()
            } else {
                ai_blocked.map(str::to_string).unwrap_or_else(|| {
                    tr(
                        "Generate commit message from staged diff",
                        "根据已暂存的 Diff 生成提交信息",
                    )
                    .to_string()
                })
            };
            let ai_gen_item = attach_tooltip(
                menu_item_shell(
                    "ai-generate-button",
                    MenuItemState {
                        disabled: !self.ai_generating && ai_blocked.is_some(),
                        ..Default::default()
                    },
                    &colors,
                )
                .child(icon(if self.ai_generating {
                    FlintIconName::X
                } else {
                    FlintIconName::Sparkles
                }))
                .child(if self.ai_generating {
                    tr("Cancel generation", "取消生成")
                } else if ai_has_profile {
                    tr("AI Generate", "AI 生成")
                } else {
                    tr("AI Generate (configure…)", "AI 生成（去配置…）")
                })
                .on_click(cx.listener(|this, _, window, cx| {
                    this.options_open = false;
                    this.ai_profiles_open = false;
                    if this.ai_generating {
                        this.cancel_ai_generate(cx);
                    } else {
                        this.start_ai_generate(window, cx);
                    }
                })),
                ai_gen_tip,
            );
            let ai_review_item = attach_tooltip(
                menu_item_shell("ai-review-button", MenuItemState::default(), &colors)
                    .child(icon(FlintIconName::Eye))
                    .child(tr("Review", "审查"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.options_open = false;
                        this.ai_profiles_open = false;
                        cx.emit(ChangesEvent::StartAiReview);
                    })),
                if ai_has_profile {
                    tr(
                        "Run AI code review (staged, falls back to unstaged)",
                        "运行 AI 代码审查（优先已暂存，无暂存时回退未暂存）",
                    )
                } else {
                    tr(
                        "Configure an AI profile in Settings to run code review",
                        "请先在设置中配置 AI 档案以运行代码审查",
                    )
                },
            );
            let mut card = overlay_card_with_radius(vec![], &colors, theme::RADIUS_LG)
                .id("commit-options-popup")
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(24.))
                .p_2()
                .gap_1()
                .occlude()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .px_1()
                        .text_size(px(theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(tr("Type prefix", "类型前缀")),
                )
                .child(prefix_bar)
                .child(div().h(px(1.)).bg(colors.border_subtle).my_0p5())
                .child(ai_gen_item);
            if let Some(blocked) = ai_blocked {
                if !self.ai_generating {
                    card = card.child(
                        div()
                            .px_2()
                            .text_size(px(theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(blocked),
                    );
                }
            }
            card = card.child(ai_review_item);
            if ai_has_profile {
                let profile_label = self
                    .ai_active_profile_name()
                    .unwrap_or_else(|| tr("Default profile", "默认档案").to_string());
                card = card.child(
                    menu_item_shell(
                        "ai-profile-picker",
                        MenuItemState {
                            selected: self.ai_profiles_open,
                            ..Default::default()
                        },
                        &colors,
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(if crate::i18n::is_zh() {
                                format!("AI 档案：{profile_label}")
                            } else {
                                format!("AI Profile: {profile_label}")
                            }),
                    )
                    .child(icon(if self.ai_profiles_open {
                        FlintIconName::ChevronUp
                    } else {
                        FlintIconName::ChevronDown
                    }))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.refresh_ai_profiles();
                        this.ai_profiles_open = !this.ai_profiles_open;
                        cx.notify();
                    })),
                );
                if self.ai_profiles_open {
                    let mut picker = div().flex().flex_col().gap_0p5().pl_2().pr_1().py_0p5();
                    for (idx, (pid, name)) in self.ai_profiles.clone().into_iter().enumerate() {
                        let is_default =
                            self.ai_default_profile_id.as_deref() == Some(pid.as_str());
                        let is_active =
                            self.ai_active_profile_id().as_deref() == Some(pid.as_str());
                        let label = if is_default {
                            if crate::i18n::is_zh() {
                                format!("{name}（默认）")
                            } else {
                                format!("{name} (default)")
                            }
                        } else {
                            name
                        };
                        picker = picker.child(
                            div()
                                .id(ElementId::Name(SharedString::from(format!(
                                    "ai-profile-{idx}"
                                ))))
                                .px_2()
                                .py_0p5()
                                .rounded(px(theme::RADIUS_SM))
                                .cursor_pointer()
                                .text_size(px(theme::ui_font_size_xs()))
                                .text_color(if is_active {
                                    colors.text
                                } else {
                                    colors.text_muted
                                })
                                .hover(|st| st.bg(colors.surface_hover).text_color(colors.text))
                                .child(SharedString::from(label))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.ai_profile_override = Some(pid.clone());
                                    this.ai_profiles_open = false;
                                    cx.notify();
                                })),
                        );
                    }
                    card = card.child(picker);
                }
            }
            card.child(div().h(px(1.)).bg(colors.border_subtle).my_0p5())
                .child(
                    menu_item_shell("amend-toggle", MenuItemState::default(), &colors)
                        .child(checkbox_box(self.amend, &colors))
                        .child("Amend")
                        .on_click(cx.listener(|this, _, window, cx| this.toggle_amend(window, cx))),
                )
                .child(
                    menu_item_shell("commit-all-toggle", MenuItemState::default(), &colors)
                        .child(checkbox_box(self.commit_all, &colors))
                        .child(tr("All (-a)", "全部 (-a)"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.commit_all = !this.commit_all;
                            cx.notify();
                        })),
                )
        });

        let mut commit_panel = div()
            .flex()
            .flex_col()
            .gap_1()
            .m_2()
            .p_2()
            .rounded(px(theme::RADIUS_MD))
            .bg(colors.surface_card)
            .border_1()
            .border_color(colors.border_subtle)
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(if self.amend {
                                tr("Amend Last Commit", "Amend 上次提交")
                            } else {
                                tr("Commit Message", "提交信息")
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_0p5()
                            .flex_shrink_0()
                            .child(
                                FlintButton::icon_only(FlintIconName::Clock)
                                    .variant(ButtonVariant::Ghost)
                                    .size(ButtonSize::Xs)
                                    .muted(true)
                                    .active(self.history_open)
                                    .tooltip(tr("Commit history", "提交历史"))
                                    .render(&colors)
                                    .id("commit-history-toggle")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.history_open = !this.history_open;
                                        if this.history_open {
                                            this.options_open = false;
                                            this.ai_profiles_open = false;
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                // AI 生成是高频动作，顶栏保留图标直达，不埋进
                                // 更多选项。禁用口径与菜单项共用 ai_blocked：
                                // 无档案不禁用（点击引导 Settings 配置），有档案
                                // 无暂存禁用并在 tooltip 说明；生成中变取消。
                                FlintButton::icon_only(if self.ai_generating {
                                    FlintIconName::X
                                } else {
                                    FlintIconName::Sparkles
                                })
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Xs)
                                .muted(true)
                                .disabled(!self.ai_generating && ai_blocked.is_some())
                                .tooltip(if self.ai_generating {
                                    tr("Cancel generation", "取消生成").to_string()
                                } else if let Some(blocked) = ai_blocked {
                                    blocked.to_string()
                                } else if ai_has_profile {
                                    tr(
                                        "AI Generate (from staged diff)",
                                        "AI 生成（根据已暂存的 Diff）",
                                    )
                                    .to_string()
                                } else {
                                    tr("AI Generate (configure…)", "AI 生成（去配置…）").to_string()
                                })
                                .render(&colors)
                                .id("commit-ai-generate")
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        // 禁用态按钮的 on_click 仍会触发，这里按渲染期
                                        // ai_blocked 快照拦截；无档案时 ai_blocked 为
                                        // None，放行到 start_ai_generate 引导配置，
                                        // 其内部还会做实时暂存检查。
                                        if this.ai_generating {
                                            this.cancel_ai_generate(cx);
                                        } else if ai_blocked.is_none() {
                                            this.options_open = false;
                                            this.ai_profiles_open = false;
                                            this.start_ai_generate(window, cx);
                                        }
                                    },
                                )),
                            )
                            .child(
                                FlintButton::icon_only(FlintIconName::Ellipsis)
                                    .variant(ButtonVariant::Ghost)
                                    .size(ButtonSize::Xs)
                                    .muted(true)
                                    .active(self.options_open)
                                    .tooltip(tr(
                                        "More options (prefix, AI, Amend, -a)",
                                        "更多选项（前缀、AI、Amend、-a）",
                                    ))
                                    .render(&colors)
                                    .id("commit-options-toggle")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.options_open = !this.options_open;
                                        if this.options_open {
                                            this.history_open = false;
                                            this.refresh_ai_profiles();
                                        } else {
                                            this.ai_profiles_open = false;
                                        }
                                        cx.notify();
                                    })),
                            ),
                    )
                    .children(history_popup)
                    .children(options_popup),
            );

        // 仅在生成中、可撤销或有状态/错误时显示紧凑反馈行；不再常驻 AI 禁用提示。
        let show_ai_undo = !self.ai_generating
            && self
                .ai_before
                .as_deref()
                .is_some_and(|before| before != self.message);
        let ai_status_text =
            visible_status(self.ai_status.as_deref(), &[ai_blocked, reason]).map(str::to_string);
        if self.ai_generating || show_ai_undo || ai_status_text.is_some() {
            let mut ai_feedback = div()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .min_w_0()
                .w_full();
            if let Some(status) = ai_status_text {
                ai_feedback = ai_feedback.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(theme::ui_font_size_xs()))
                        .text_color(if self.ai_status_is_error {
                            colors.danger
                        } else {
                            colors.text_muted
                        })
                        .child(SharedString::from(status)),
                );
            }
            if self.ai_generating {
                ai_feedback = ai_feedback.child(
                    FlintButton::new(tr("Cancel generation", "取消生成"))
                        .variant(ButtonVariant::Secondary)
                        .size(ButtonSize::Xs)
                        .render(&colors)
                        .id("ai-cancel-button")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_ai_generate(cx))),
                );
            } else if show_ai_undo {
                ai_feedback = ai_feedback.child(
                    FlintButton::new(tr("Undo", "撤销"))
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .muted(true)
                        .render(&colors)
                        .id("ai-undo-button")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.undo_ai_generate(window, cx)),
                        ),
                );
            }
            commit_panel = commit_panel.child(ai_feedback);
        }

        if let Some(input) = &self.message_input {
            commit_panel = commit_panel.child(
                div()
                    .h(px(112.))
                    .w_full()
                    .rounded(px(crate::ui_kit::theme::RADIUS_MD))
                    .bg(colors.surface_input)
                    .child(Textarea::new(input).h(px(112.))),
            );
        } else {
            let _ = window;
        }

        // 禁用理由不再常驻一行：挂在 Commit / Commit & Push 的
        // Tooltip 上（见下方按钮构造），悬停即可见，面板高度不随
        // 理由出现/消失跳动。

        // Amend 时不提供 Commit & Push：改写已推送历史需要
        // force-with-lease，应走带预览的 PushDialog 显式确认。
        let commit_and_push_button = (!self.amend).then(|| {
            FlintButton::new("Commit & Push")
                .variant(ButtonVariant::Secondary)
                .size(ButtonSize::Sm)
                .disabled(!can)
                .tooltip(match reason {
                    Some(reason) => reason.to_string(),
                    None => tooltip_label(
                        tr("Commit and push", "提交并推送"),
                        Some(&crate::platform::shortcut_label(false, true, "K")),
                    ),
                })
                .render_stateful("commit-and-push-button", &colors, window, cx)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.try_commit(true, cx);
                }))
        });

        // 紧凑状态行：单行省略 + Tooltip 完整说明，避免窄侧边栏右侧裁切。
        let check_line = {
            let (staged_n, unstaged_n) = (staged.len(), unstaged.len());
            let (mark, short_text, full_text, color) = if has_conflicts {
                let msg = tr(
                    "Unresolved conflicts block committing",
                    "存在未解决冲突，不能提交",
                )
                .to_string();
                ("!", msg.clone(), msg, colors.danger)
            } else if self.message.trim().is_empty() {
                let short = if crate::i18n::is_zh() {
                    format!("已选 {staged_n} 个文件")
                } else {
                    format!("{staged_n} selected")
                };
                let full = if crate::i18n::is_zh() {
                    format!("已勾选 {staged_n} 个文件 · 填写提交信息后可提交")
                } else {
                    format!("{staged_n} file(s) checked · add a message to commit")
                };
                ("·", short, full, colors.text_muted)
            } else if staged_n == 0 && !self.commit_all && !self.amend {
                (
                    "!",
                    tr("No files selected", "尚未勾选文件").to_string(),
                    tr(
                        "No files checked; check files above to include them",
                        "尚未勾选文件，勾选上方文件即纳入提交",
                    )
                    .to_string(),
                    colors.text_muted,
                )
            } else {
                let scope = if self.commit_all {
                    staged_n + unstaged_n
                } else {
                    staged_n
                };
                let short = if crate::i18n::is_zh() {
                    format!("将提交 {scope} 个")
                } else {
                    format!("{scope} to commit")
                };
                let full = if crate::i18n::is_zh() {
                    if unstaged_n > 0 && !self.commit_all {
                        format!("将提交 {scope} 个文件 · 另有 {unstaged_n} 个未勾选不会提交")
                    } else {
                        format!("将提交 {scope} 个文件")
                    }
                } else if unstaged_n > 0 && !self.commit_all {
                    format!("Committing {scope} file(s) · {unstaged_n} unchecked left out")
                } else {
                    format!("Committing {scope} file(s)")
                };
                ("✓", short, full, colors.status_added)
            };
            attach_tooltip(
                div()
                    .id("commit-check-status")
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .w_full()
                    .overflow_hidden()
                    .text_size(px(theme::ui_font_size_xs()))
                    .text_color(color)
                    .child(SharedString::from(mark))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(SharedString::from(short_text)),
                    ),
                full_text,
            )
        };
        commit_panel = commit_panel.child(check_line);

        let mut active_modes = div().flex().flex_row().items_center().gap_1().min_w_0();
        if self.amend {
            active_modes = active_modes.child(
                FlintButton::new("Amend")
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .active(true)
                    .tooltip(tr("Click to turn off Amend", "点击关闭 Amend"))
                    .render(&colors)
                    .id("commit-mode-amend")
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_amend(window, cx))),
            );
        }
        if self.commit_all {
            active_modes = active_modes.child(
                FlintButton::new("-a")
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .active(true)
                    .tooltip(tr(
                        "Commit all tracked changes (-a); click to turn off",
                        "提交全部已跟踪改动 (-a)，点击关闭",
                    ))
                    .render(&colors)
                    .id("commit-mode-all")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.commit_all = false;
                        cx.notify();
                    })),
            );
        }
        commit_panel = commit_panel.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_1()
                .min_w_0()
                .child(active_modes)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .flex_shrink_0()
                        .child(
                            FlintButton::new(if self.amend { "Amend" } else { "Commit" })
                                .variant(ButtonVariant::Primary)
                                .size(ButtonSize::Sm)
                                .disabled(!can)
                                .tooltip(match reason {
                                    Some(reason) => reason.to_string(),
                                    None => tooltip_label(
                                        if self.amend {
                                            tr("Amend last commit", "Amend 上次提交")
                                        } else {
                                            tr("Commit staged changes", "提交已暂存的改动")
                                        },
                                        Some(&crate::platform::shortcut_label(false, false, "K")),
                                    ),
                                })
                                .render_stateful("commit-button", &colors, window, cx)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.try_commit(false, cx);
                                })),
                        )
                        .children(commit_and_push_button),
                ),
        );

        root = root.child(commit_panel);

        // 回滚确认框不在面板内渲染：面板只有 240px 宽，文件
        // 清单与后果说明放不下。工作台读 `pending_rollback`
        // 在窗口层居中渲染模态框（见 `render_rollback_dialog`）。

        motion::panel_in("panel-changes-in", root)
    }
}

/// 回滚确认框卡片（工作台在窗口层居中挂载，遮罩与焦点陷阱
/// 由工作台负责，与其它模态框同一套）。
///
/// Android Studio Rollback Changes 形态：标题、正文说明作用
/// 侧与不可撤销、文件清单、Cancel 在左 / 危险确认在右。
/// `dirty_open` 是目标中已打开且有未保存改动的 Tab 数——回滚
/// 后这些 buffer 会被重载丢弃，必须在确认前说清。
pub fn render_rollback_dialog(
    panel: Entity<ChangesPanel>,
    request: &RollbackRequest,
    dirty_open: usize,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let colors = theme::colors(cx);
    let mut list = div()
        .id("rollback-file-list")
        .flex()
        .flex_col()
        .max_h(px(180.))
        .overflow_y_scroll()
        .rounded(px(theme::RADIUS_MD))
        .border_1()
        .border_color(colors.border)
        .bg(colors.surface_input)
        .p_1();
    for file in &request.files {
        let mut row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .h(px(26.))
            .px_2()
            .rounded(px(theme::RADIUS_SM))
            .text_size(px(crate::ui_kit::theme::ui_font_size()))
            .text_color(colors.text)
            .child(
                div()
                    .text_color(colors.text_muted)
                    .child(icon(FlintIconName::File)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(SharedString::from(file.path.clone())),
            );
        if file.is_untracked {
            row = row.child(
                div()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.danger)
                    .child(tr("untracked · will be deleted", "未跟踪 · 将删除")),
            );
        }
        list = list.child(row);
    }

    let cancel_focus = panel.read(cx).rollback_cancel_focus();
    let panel_cancel = panel.clone();
    let panel_confirm = panel.clone();
    let mut card = shell::card("rollback-dialog", 480., cx)
        .child(shell::dialog_header(
            rollback_dialog_title(),
            tr("Esc to cancel", "Esc 取消"),
            cx,
        ))
        .child(shell::body_text(rollback_confirm_text(request), cx))
        .child(list);
    if dirty_open > 0 {
        card = card.child(shell::error_text(
            if crate::i18n::is_zh() {
                format!(
                    "{dirty_open} 个已打开文件有未保存改动，回滚后将被丢弃并重载。"
                )
            } else {
                format!(
                    "{dirty_open} open file(s) have unsaved changes; they will be discarded and reloaded."
                )
            },
            cx,
        ));
    }
    card.child(
        div()
            .flex()
            .flex_row()
            .justify_end()
            .gap_2()
            .child(
                shell::dialog_button_with_focus(
                    "rollback-cancel",
                    tr("Cancel", "取消"),
                    ButtonVariant::Secondary,
                    &cancel_focus,
                    cx,
                )
                .on_click(move |_, _, app| {
                    panel_cancel.update(app, |this, cx| this.cancel_rollback(cx));
                }),
            )
            .child(
                shell::dialog_button(
                    "rollback-confirm",
                    tr("Rollback", "回滚"),
                    ButtonVariant::Danger,
                    window,
                    cx,
                )
                .on_click(move |_, _, app| {
                    panel_confirm.update(app, |this, cx| this.confirm_rollback(cx));
                }),
            ),
    )
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, staged: FileStatusKind, unstaged: FileStatusKind) -> FileStatusEntry {
        FileStatusEntry {
            path: path.to_string(),
            orig_path: None,
            staged,
            unstaged,
            is_conflicted: false,
            intent_to_add: false,
        }
    }

    #[test]
    fn flat_mode_lists_sorted_paths() {
        let entries = [
            entry("b.rs", FileStatusKind::Unmodified, FileStatusKind::Modified),
            entry("a.rs", FileStatusKind::Unmodified, FileStatusKind::Modified),
        ];
        let refs: Vec<&FileStatusEntry> = entries.iter().collect();
        let rows = build_rows(&refs, ChangeSide::Unstaged, ChangesViewMode::Flat);

        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].label, "a.rs");
        assert_eq!(rows[1].label, "b.rs");
        assert_eq!(rows[0].depth, 0);
        assert!(!rows[0].is_dir);
    }

    #[test]
    fn tree_mode_groups_by_directory() {
        let entries = [
            entry(
                "src/main.rs",
                FileStatusKind::Unmodified,
                FileStatusKind::Modified,
            ),
            entry(
                "README.md",
                FileStatusKind::Unmodified,
                FileStatusKind::Modified,
            ),
        ];
        let refs: Vec<&FileStatusEntry> = entries.iter().collect();
        let rows = build_rows(&refs, ChangeSide::Unstaged, ChangesViewMode::Tree);

        let dir = rows.iter().find(|r| r.is_dir).unwrap();
        assert_eq!(dir.path, "src");
        assert_eq!(dir.count, 1);
        let file = rows.iter().find(|r| r.label == "README.md").unwrap();
        assert!(!file.is_dir);
    }

    #[test]
    fn tree_mode_puts_dirs_first() {
        let entries = [
            entry(
                "zzz.txt",
                FileStatusKind::Unmodified,
                FileStatusKind::Modified,
            ),
            entry(
                "aaa/x.rs",
                FileStatusKind::Unmodified,
                FileStatusKind::Modified,
            ),
        ];
        let refs: Vec<&FileStatusEntry> = entries.iter().collect();
        let rows = build_rows(&refs, ChangeSide::Unstaged, ChangesViewMode::Tree);
        assert!(rows[0].is_dir, "目录应排在最前");
    }

    #[test]
    fn tree_mode_merges_single_chain_directories() {
        let entries = [entry(
            "crates/flint-core/src/lib.rs",
            FileStatusKind::Unmodified,
            FileStatusKind::Modified,
        )];
        let refs: Vec<&FileStatusEntry> = entries.iter().collect();
        let rows = build_rows(&refs, ChangeSide::Unstaged, ChangesViewMode::Tree);

        assert_eq!(rows.len(), 2, "单链应合并为一行目录 + 一行文件");
        assert!(rows[0].is_dir);
        assert_eq!(rows[0].label, "crates/flint-core/src");
        assert_eq!(rows[0].path, "crates/flint-core/src");
        assert_eq!(rows[0].depth, 0);
        assert_eq!(rows[0].count, 1);
        assert_eq!(rows[1].label, "lib.rs");
        assert_eq!(rows[1].depth, 1);
        // 合并行目录级操作按 path 前缀覆盖整条链。
        assert_eq!(rows_to_paths(&rows, &rows[0]).len(), 1);
    }

    #[test]
    fn tree_mode_stops_merging_at_branch() {
        let entries = [
            entry(
                "a/b/c/x.rs",
                FileStatusKind::Unmodified,
                FileStatusKind::Modified,
            ),
            entry(
                "a/b/d/y.rs",
                FileStatusKind::Unmodified,
                FileStatusKind::Modified,
            ),
            entry(
                "a/top.rs",
                FileStatusKind::Unmodified,
                FileStatusKind::Modified,
            ),
        ];
        let refs: Vec<&FileStatusEntry> = entries.iter().collect();
        let rows = build_rows(&refs, ChangeSide::Unstaged, ChangesViewMode::Tree);

        let dirs: Vec<(&str, &str, usize)> = rows
            .iter()
            .filter(|r| r.is_dir)
            .map(|r| (r.label.as_str(), r.path.as_str(), r.depth))
            .collect();
        // a 有直接文件不合并；b 分支不合并；c/d 各自单段。
        assert_eq!(
            dirs,
            vec![
                ("a", "a", 0),
                ("b", "a/b", 1),
                ("c", "a/b/c", 2),
                ("d", "a/b/d", 2)
            ]
        );
    }

    #[test]
    fn tree_mode_merges_chain_below_branch_with_relative_label() {
        let entries = [
            entry(
                "a/b/c/x.rs",
                FileStatusKind::Unmodified,
                FileStatusKind::Modified,
            ),
            entry(
                "a/other.rs",
                FileStatusKind::Unmodified,
                FileStatusKind::Modified,
            ),
        ];
        let refs: Vec<&FileStatusEntry> = entries.iter().collect();
        let rows = build_rows(&refs, ChangeSide::Unstaged, ChangesViewMode::Tree);

        let merged = rows.iter().find(|r| r.path == "a/b/c").unwrap();
        assert_eq!(merged.label, "b/c", "合并标签应相对父目录");
        assert_eq!(merged.depth, 1);
        let file = rows.iter().find(|r| r.label == "x.rs").unwrap();
        assert_eq!(file.depth, 2);
    }

    #[test]
    fn rows_to_paths_expands_directory() {
        let entries = [
            entry(
                "src/a.rs",
                FileStatusKind::Unmodified,
                FileStatusKind::Modified,
            ),
            entry(
                "src/b.rs",
                FileStatusKind::Unmodified,
                FileStatusKind::Modified,
            ),
            entry(
                "other.rs",
                FileStatusKind::Unmodified,
                FileStatusKind::Modified,
            ),
        ];
        let refs: Vec<&FileStatusEntry> = entries.iter().collect();
        let rows = build_rows(&refs, ChangeSide::Unstaged, ChangesViewMode::Tree);

        let dir = rows.iter().find(|r| r.is_dir).unwrap();
        let paths = rows_to_paths(&rows, dir);
        assert_eq!(paths.len(), 2);
        assert!(paths.iter().all(|p| p.starts_with("src/")));
    }

    #[test]
    fn rows_to_paths_returns_single_file() {
        let row = ChangeRow {
            label: "a.rs".into(),
            depth: 0,
            path: "a.rs".into(),
            is_dir: false,
            count: 0,
            status: FileStatusKind::Modified,
            side: ChangeSide::Unstaged,
            is_untracked_like: false,
        };
        assert_eq!(
            rows_to_paths(std::slice::from_ref(&row), &row),
            vec!["a.rs"]
        );
    }

    // ---- 提交门禁 ----

    #[test]
    fn commit_requires_message_and_staged_content() {
        assert!(can_commit("feat: x", true, false, false));
        assert!(!can_commit("", true, false, false), "空消息不能提交");
        assert!(!can_commit("   ", true, false, false), "纯空白也不能提交");
        assert!(
            !can_commit("feat: x", false, false, false),
            "无暂存内容不能提交"
        );
        assert!(
            can_commit("feat: x", false, false, true),
            "开 -a 时无需暂存"
        );
    }

    #[test]
    fn commit_is_blocked_by_conflicts() {
        // 冲突时即使消息和暂存都齐备也必须拦住。
        assert!(!can_commit("fix: x", true, true, true));
        assert_eq!(
            commit_blocked_reason("fix: x", true, true, true),
            Some(CommitBlocked::UnmergedConflicts.message())
        );
    }

    #[test]
    fn blocked_reason_order_prefers_conflicts() {
        // 同时有冲突和空消息时，先说冲突——那是用户必须先去处理的事。
        assert_eq!(
            commit_blocked_reason("", false, true, false),
            Some(CommitBlocked::UnmergedConflicts.message())
        );
    }

    #[test]
    fn blocked_reason_is_none_when_allowed() {
        assert_eq!(commit_blocked_reason("feat: x", true, false, false), None);
    }

    // ---- Conventional Commits ----

    #[test]
    fn prefix_is_prepended_to_plain_message() {
        assert_eq!(apply_prefix("add login", "feat: "), "feat: add login");
    }

    #[test]
    fn prefix_replaces_existing_prefix() {
        // 不应叠加成 "feat: fix: x"。
        assert_eq!(apply_prefix("fix: x", "feat: "), "feat: x");
        assert_eq!(apply_prefix("chore: y", "docs: "), "docs: y");
    }

    #[test]
    fn prefix_preserves_message_after_leading_space() {
        assert_eq!(apply_prefix("  add x", "fix: "), "fix: add x");
    }

    #[test]
    fn all_known_prefixes_are_recognized_as_replaceable() {
        for (_, p) in CONVENTIONAL_PREFIXES {
            let msg = format!("{p}body");
            assert_eq!(
                apply_prefix(&msg, "feat: "),
                "feat: body",
                "前缀 {p} 应能被替换而不是叠加"
            );
        }
    }

    // ---- 危险操作文案 ----

    fn rollback_req(side: ChangeSide, label: &str, files: &[(&str, bool)]) -> RollbackRequest {
        RollbackRequest {
            side,
            label: label.to_string(),
            files: files
                .iter()
                .map(|(path, untracked)| RollbackFile {
                    path: path.to_string(),
                    is_untracked: *untracked,
                })
                .collect(),
        }
    }

    #[test]
    fn rollback_confirm_text_names_file_and_side_effect() {
        let staged = rollback_confirm_text(&rollback_req(
            ChangeSide::Staged,
            "src/main.rs",
            &[("src/main.rs", false)],
        ));
        assert!(staged.contains("src/main.rs"), "必须点名具体文件: {staged}");
        assert!(
            staged.contains("cannot be undone") || staged.contains("不可撤销"),
            "必须说明不可撤销: {staged}"
        );
        assert!(
            staged.contains("HEAD"),
            "已暂存侧必须说明恢复到 HEAD: {staged}"
        );

        let unstaged = rollback_confirm_text(&rollback_req(
            ChangeSide::Unstaged,
            "src/main.rs",
            &[("src/main.rs", false)],
        ));
        assert_ne!(staged, unstaged, "两侧后果文案必须区分");

        let untracked = rollback_confirm_text(&rollback_req(
            ChangeSide::Unstaged,
            "new.txt",
            &[("new.txt", true)],
        ));
        assert!(
            untracked.contains("new.txt")
                && (untracked.contains("Delete") || untracked.contains("删除")),
            "未跟踪回滚必须说明是删除: {untracked}"
        );
    }

    #[test]
    fn rollback_confirm_text_counts_directory_batch() {
        let text = rollback_confirm_text(&rollback_req(
            ChangeSide::Unstaged,
            "src",
            &[("src/a.rs", false), ("src/b.rs", true)],
        ));
        assert!(text.contains('2'), "批量必须写清数量: {text}");
        assert!(text.contains("src"), "批量必须点名目录: {text}");
        assert!(
            text.contains('1') && (text.contains("deleted") || text.contains("删除")),
            "批量里的未跟踪删除数必须说明: {text}"
        );
    }

    #[test]
    fn rollback_request_expands_directory_same_side_only() {
        let entries = [
            entry(
                "src/a.rs",
                FileStatusKind::Modified,
                FileStatusKind::Unmodified,
            ),
            entry(
                "src/b.rs",
                FileStatusKind::Added,
                FileStatusKind::Unmodified,
            ),
            entry(
                "other.rs",
                FileStatusKind::Modified,
                FileStatusKind::Unmodified,
            ),
        ];
        let refs: Vec<&FileStatusEntry> = entries.iter().collect();
        let rows = build_rows(&refs, ChangeSide::Staged, ChangesViewMode::Tree);
        let dir = rows.iter().find(|r| r.is_dir).unwrap();
        let request = rollback_request(&rows, dir);
        assert_eq!(request.files.len(), 2);
        assert!(request.files.iter().all(|f| f.path.starts_with("src/")));
        let targets = request.targets();
        assert!(targets.iter().all(|t| t.scope == RollbackScope::Staged));
        assert!(rollback_menu_label(&request, true).contains('2'));
    }

    #[test]
    fn side_labels_are_distinct() {
        assert_ne!(ChangeSide::Staged.label(), ChangeSide::Unstaged.label());
    }

    #[test]
    fn commit_panel_state_blocks_commit_and_amend_during_rebase() {
        let (can, reason) =
            commit_panel_state("msg", true, false, false, false, Some(InProgressOp::Rebase));
        assert!(!can);
        assert_eq!(reason, Some(CommitBlocked::DuringRebase.message()));

        let (can_amend, _) =
            commit_panel_state("msg", true, false, false, true, Some(InProgressOp::Rebase));
        assert!(!can_amend);
    }

    #[test]
    fn commit_panel_state_allows_commit_but_blocks_amend_during_merge() {
        let (can, reason) = commit_panel_state(
            "merge",
            true,
            false,
            false,
            false,
            Some(InProgressOp::Merge),
        );
        assert!(can);
        assert_eq!(reason, None);

        let (can_amend, amend_reason) =
            commit_panel_state("merge", true, false, false, true, Some(InProgressOp::Merge));
        assert!(!can_amend);
        assert_eq!(
            amend_reason,
            Some(CommitBlocked::AmendDuringOperation.message())
        );
    }

    // ---- Amend 回填 ----

    #[test]
    fn amend_on_backfills_last_message_and_saves_draft() {
        let (next, saved) = amend_toggle_message(true, "feat: draft", Some("fix: last"), None);
        assert_eq!(next, "fix: last");
        assert_eq!(saved.as_deref(), Some("feat: draft"));
    }

    #[test]
    fn amend_on_without_last_message_keeps_current() {
        let (next, saved) = amend_toggle_message(true, "feat: draft", None, None);
        assert_eq!(next, "feat: draft");
        assert_eq!(saved.as_deref(), Some("feat: draft"));
    }

    #[test]
    fn amend_off_restores_saved_draft_when_untouched() {
        let (next, saved) =
            amend_toggle_message(false, "fix: last", Some("fix: last"), Some("feat: draft"));
        assert_eq!(next, "feat: draft");
        assert_eq!(saved, None);
    }

    #[test]
    fn amend_off_keeps_user_edits_to_backfilled_message() {
        let (next, saved) = amend_toggle_message(
            false,
            "fix: last (edited)",
            Some("fix: last"),
            Some("feat: draft"),
        );
        assert_eq!(next, "fix: last (edited)");
        assert_eq!(saved, None);
    }

    #[test]
    fn history_label_shows_title_and_marks_body() {
        assert_eq!(history_entry_label("fix: x"), "fix: x");
        assert_eq!(history_entry_label("fix: x\n\nbody"), "fix: x …");
        assert_eq!(history_entry_label("fix: x\n\n"), "fix: x");
        assert_eq!(history_entry_label(""), "(empty commit message)");
    }

    #[test]
    fn amend_off_without_saved_draft_clears_backfill() {
        let (next, saved) = amend_toggle_message(false, "fix: last", Some("fix: last"), None);
        assert_eq!(next, "");
        assert_eq!(saved, None);
    }

    #[test]
    fn tree_mode_keeps_children_under_parent_directory_and_uses_side_status() {
        let entries = [
            entry("README.md", FileStatusKind::Added, FileStatusKind::Modified),
            entry("src/a.rs", FileStatusKind::Added, FileStatusKind::Deleted),
            entry(
                "src/sub/b.rs",
                FileStatusKind::Unmodified,
                FileStatusKind::Modified,
            ),
        ];
        let refs: Vec<&FileStatusEntry> = entries.iter().collect();

        let unstaged = build_rows(&refs, ChangeSide::Unstaged, ChangesViewMode::Tree);
        let paths: Vec<&str> = unstaged.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(
            paths,
            vec!["src", "src/sub", "src/sub/b.rs", "src/a.rs", "README.md"]
        );
        assert_eq!(unstaged[3].status, FileStatusKind::Deleted);
        assert_eq!(unstaged[4].status, FileStatusKind::Modified);

        let staged = build_rows(&refs, ChangeSide::Staged, ChangesViewMode::Tree);
        let readme_staged = staged.iter().find(|r| r.path == "README.md").unwrap();
        assert_eq!(readme_staged.status, FileStatusKind::Added);
    }

    #[test]
    fn ai_generate_blocked_only_when_profile_without_staged() {
        // 无档案不禁用（点击引导配置）；有档案无暂存禁用，
        // commit-all 勾选也不改变这一口径（函数不接收该标志）。
        assert_eq!(ai_generate_blocked_reason(false, false), None);
        assert_eq!(ai_generate_blocked_reason(true, false), None);
        assert_eq!(ai_generate_blocked_reason(true, true), None);
        assert!(ai_generate_blocked_reason(false, true).is_some());
    }

    #[test]
    fn visible_status_dedupes_resident_reasons() {
        let ai_blocked = ai_generate_blocked_reason(false, true);
        let commit_reason = commit_blocked_reason("", true, false, false);
        // 与任一常驻提示同文案都不再渲染第二份。
        assert_eq!(
            visible_status(ai_blocked, &[ai_blocked, commit_reason]),
            None
        );
        assert_eq!(
            visible_status(commit_reason, &[ai_blocked, commit_reason]),
            None
        );
        assert_eq!(
            visible_status(Some("done"), &[ai_blocked, commit_reason]),
            Some("done")
        );
        assert_eq!(visible_status(None, &[ai_blocked, commit_reason]), None);
        assert_eq!(visible_status(Some("done"), &[None, None]), Some("done"));
    }

    #[test]
    fn commit_panel_state_conflict_reason_matches_guard_message() {
        // 面板常驻提示与提交守卫必须同文案，去重才成立。
        let (can, reason) = commit_panel_state("msg", true, true, false, false, None);
        assert!(!can);
        assert_eq!(reason, Some(CommitBlocked::UnmergedConflicts.message()));
    }

    #[test]
    fn clean_generated_message_strips_fence_only_when_wrapped() {
        assert_eq!(clean_generated_message("feat: x\n"), "feat: x");
        assert_eq!(
            clean_generated_message("```text\nfeat: x\n\nbody\n```"),
            "feat: x\n\nbody"
        );
        assert_eq!(
            clean_generated_message("feat: keep ``` inside"),
            "feat: keep ``` inside"
        );
    }
}
