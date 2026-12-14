//! Local Changes：树 / 列表双视图 + Commit / Amend 面板。
//!
//! 几条硬性要求，逐条落在下面的实现里：
//! - 按 `Staged` / `Unstaged`（含 `Untracked`）分组。同一文件可以同时出现在
//!   两组——「暂存了一半」是 git 的正常状态，UI 不能强行归到一边。
//! - Untracked 文件尝试行级暂存时，先入队 `git add -N`，再复用 `diff_file`
//!   + `stage_lines`。这样未跟踪文件也能像已跟踪文件一样逐行挑。
//! - 整文件 Discard 等高危操作必须二次确认，且**默认焦点不落在确认按钮上**
//!   （否则一个回车就把用户的改动删了）。
//! - Commit 面板支持 Commit / Amend / 历史消息复用 / Conventional Commits 前缀。

use crate::ui_kit::prelude::*;

use flint_core::git::status::{FileStatusEntry, FileStatusKind, InProgressOp};

use crate::state::{CommitBlocked, RepoStore};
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
            Self::Staged => "已暂存",
            Self::Unstaged => "未暂存",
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
                })
                .collect()
        }
        ChangesViewMode::Tree => {
            let paths: Vec<String> = entries.iter().map(|e| e.path.clone()).collect();
            let mut status_of = std::collections::HashMap::new();
            for e in entries {
                status_of.insert(e.path.clone(), side_status(e, side));
            }

            let (dirs, root_files) = crate::state::build_change_tree(&paths);
            let dir_map: std::collections::HashMap<&str, &crate::state::DirNode> =
                dirs.iter().map(|d| (d.path.as_str(), d)).collect();
            let mut rows = Vec::new();

            #[allow(clippy::too_many_arguments)]
            fn emit_dir(
                dir_path: &str,
                depth: usize,
                dir_map: &std::collections::HashMap<&str, &crate::state::DirNode>,
                paths: &[String],
                status_of: &std::collections::HashMap<String, FileStatusKind>,
                side: ChangeSide,
                rows: &mut Vec<ChangeRow>,
            ) {
                let Some(dir) = dir_map.get(dir_path).copied() else {
                    return;
                };
                let label = dir.path.rsplit('/').next().unwrap_or(&dir.path).to_string();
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
                });

                for child in &dir.children {
                    emit_dir(child, depth + 1, dir_map, paths, status_of, side, rows);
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
                    });
                }
            }

            // 根级目录按 DFS 展开，保持「子文件/子目录紧跟父目录」的层级关系，
            // 最后放根目录的直接文件。
            for dir in &dirs {
                if !dir.path.contains('/') {
                    emit_dir(&dir.path, 0, &dir_map, &paths, &status_of, side, &mut rows);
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
        return Some("存在未解决的冲突，先解决再提交");
    }
    if message.trim().is_empty() {
        return Some("提交信息不能为空");
    }
    if !has_staged && !commit_all {
        return Some("没有已暂存的改动");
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
        return (false, Some("存在未解决的冲突，先解决再提交"));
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
        "(空提交信息)".to_string()
    } else if has_body {
        format!("{title} …")
    } else {
        title.to_string()
    }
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
    DiscardFile {
        path: String,
        is_untracked: bool,
    },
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
}

impl EventEmitter<ChangesEvent> for ChangesPanel {}

/// Local Changes 面板。
pub struct ChangesPanel {
    repo_store: Entity<RepoStore>,
    /// 停靠面板必需的焦点句柄；`dock.rs` 里的 `Focusable` 实现要读它。
    pub(crate) focus: FocusHandle,
    pub mode: ChangesViewMode,
    /// 正在等待二次确认的整文件 Discard 目标（路径 + 是否 untracked）。
    pub pending_discard: Option<(String, bool)>,
    /// Commit 消息草稿（与 `RepoStore.commit_draft` 双向同步）。
    pub message: String,
    /// 多行提交信息输入控件。
    message_input: Option<Entity<TextareaState>>,
    pub amend: bool,
    /// 勾选 Amend 前的草稿，取消勾选时恢复（见 `amend_toggle_message`）。
    pub pre_amend_draft: Option<String>,
    /// 提交信息历史列表是否展开。
    pub history_open: bool,
    pub commit_all: bool,
    /// 最近一次操作的错误提示。
    pub error: Option<String>,
}

impl ChangesPanel {
    pub fn new(repo_store: Entity<RepoStore>, cx: &mut Context<Self>) -> Self {
        Self {
            repo_store,
            focus: cx.focus_handle(),
            mode: ChangesViewMode::Tree,
            pending_discard: None,
            message: String::new(),
            message_input: None,
            amend: false,
            pre_amend_draft: None,
            history_open: false,
            commit_all: false,
            error: None,
        }
    }

    pub fn with_window(
        repo_store: Entity<RepoStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder(format!(
                "输入提交信息 ({}+Enter 提交)",
                crate::platform::shortcut_hint_name()
            ))
        });
        cx.subscribe(&input, |this, state, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                let text = state.read(cx).value().to_string();
                this.message = text.clone();
                cx.emit(ChangesEvent::MessageDraftChanged(text));
                cx.notify();
            }
            InputEvent::PressEnter {
                secondary: true, ..
            } => {
                this.try_commit(false, cx);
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
        "变更"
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

    /// 请求整文件 Discard：进入二次确认态，不立即执行。
    pub fn request_discard(&mut self, path: String, is_untracked: bool, cx: &mut Context<Self>) {
        self.pending_discard = Some((path, is_untracked));
        cx.notify();
    }

    pub fn cancel_discard(&mut self, cx: &mut Context<Self>) {
        self.pending_discard = None;
        cx.notify();
    }

    pub fn try_commit(&mut self, push_after: bool, cx: &mut Context<Self>) {
        // Amend + 自动 Push 需要 force-with-lease，超出本入口语义。
        let push_after = push_after && !self.amend;
        let (has_staged, has_conflicts, blocked) = {
            let store = self.repo_store.read(cx);
            let (s, _) = store.grouped();
            let conflicts = store
                .status
                .as_ref()
                .map(|st| st.conflicted_count() > 0)
                .unwrap_or(false);
            (
                !s.is_empty(),
                conflicts,
                store.ensure_commit_allowed(self.amend).err(),
            )
        };
        if let Some(reason) = blocked {
            cx.emit(ChangesEvent::Commit {
                message: self.message.clone(),
                amend: self.amend,
                all: self.commit_all,
                push_after,
            });
            let _ = reason;
            return;
        }
        if can_commit(&self.message, has_staged, has_conflicts, self.commit_all)
            || (self.amend && !has_conflicts)
        {
            cx.emit(ChangesEvent::Commit {
                message: self.message.clone(),
                amend: self.amend,
                all: self.commit_all,
                push_after,
            });
        }
    }
}

/// 二次确认框的文案。
///
/// 刻意把文件名放进去：用户在高危操作时最需要确认的就是「删的是不是这个」。
pub fn discard_confirm_text(path: &str) -> String {
    format!("确定丢弃 {path} 的全部未暂存改动？此操作不可撤销。")
}

impl Render for ChangesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);
        let (staged, unstaged, has_conflicts, in_progress_op, message_history) = {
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
            )
        };

        let mut root = div().flex().flex_col().size_full().bg(colors.sidebar_bg);

        // 面板头：Dock 分组条已消掉，面板标题由这里承担（同文件树的
        // `FILES · PROJECT`）。工具条在面板头之下，互不挤占。
        root = root.child(panel_header("CHANGES · LOCAL", vec![], &colors));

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
                    div()
                        .id("changes-mode-toggle")
                        .px_1()
                        .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                        .cursor_pointer()
                        .bg(colors.diff_hunk_bg)
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(SharedString::from(match self.mode {
                            ChangesViewMode::Tree => "树视图",
                            ChangesViewMode::Flat => "列表",
                        }))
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
                        div()
                            .id("changes-fetch")
                            .px_1()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                            .cursor_pointer()
                            .bg(colors.diff_hunk_bg)
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(icon(FlintIconName::RefreshCw))
                            .child("Fetch")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ChangesEvent::Fetch))),
                    )
                    .child(
                        div()
                            .id("changes-pull")
                            .px_1()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                            .cursor_pointer()
                            .bg(colors.diff_hunk_bg)
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(icon(FlintIconName::ArrowDownToLine))
                            .child("Pull")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ChangesEvent::Pull))),
                    )
                    .child(
                        div()
                            .id("changes-push")
                            .px_1()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                            .cursor_pointer()
                            .bg(colors.diff_hunk_bg)
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(icon(FlintIconName::ArrowUpFromLine))
                            .child("Push")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ChangesEvent::Push))),
                    ),
            );

        root = root.child(header);

        if let Some(op) = in_progress_op {
            let banner_label = if has_conflicts {
                format!("正在进行 {}（存在未解决冲突）", op.label())
            } else {
                format!("正在进行 {}（冲突已处理，可继续或中止）", op.label())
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
                                div()
                                    .id("changes-op-continue")
                                    .px_1()
                                    .py_0p5()
                                    .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                                    .cursor_pointer()
                                    .bg(if has_conflicts {
                                        colors.diff_hunk_bg
                                    } else {
                                        colors.accent
                                    })
                                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                                    .text_color(if has_conflicts {
                                        colors.text_muted
                                    } else {
                                        colors.accent_fg
                                    })
                                    .child("继续")
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(ChangesEvent::ContinueOperation);
                                    })),
                            )
                            .child(
                                div()
                                    .id("changes-op-abort")
                                    .px_1()
                                    .py_0p5()
                                    .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                                    .cursor_pointer()
                                    .bg(colors.danger_bg)
                                    .hover(|s| s.bg(colors.danger_bg_hover))
                                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                                    .text_color(colors.accent_fg)
                                    .child("中止")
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
                    .child("存在未解决冲突"),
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
                .items_center()
                .justify_between()
                .px_2()
                .py_1()
                .border_b_1()
                .border_color(colors.border)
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
                    div()
                        .id(ElementId::Name(SharedString::from(format!(
                            "chg-all-{}",
                            side.label()
                        ))))
                        .px_1()
                        .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                        .cursor_pointer()
                        .bg(colors.diff_hunk_bg)
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(match side {
                            ChangeSide::Unstaged => "全部暂存",
                            ChangeSide::Staged => "全部取消",
                        })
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
                        .px_2()
                        .py_1()
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child("（无）"),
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
                let text_color = colors.text;
                let row_path = row.path.clone();
                let is_dir = row.is_dir;
                let is_untracked = row.status == FileStatusKind::Untracked;
                let is_conflicted = row.status == FileStatusKind::Conflicted;
                let expand_paths = rows_to_paths(&rows_snapshot, &row);

                let mut line = div()
                    .id(ElementId::Name(SharedString::from(format!(
                        "chg-{}-{}",
                        side.label(),
                        row.path
                    ))))
                    .flex()
                    .flex_row()
                    .items_center()
                    .w_full()
                    .h(px(26.))
                    .pl(indent)
                    .pr_2()
                    .gap_1()
                    .cursor_pointer()
                    .hover(|s| s.bg(colors.surface_hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if is_dir {
                            return;
                        }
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
                            .flex_1()
                            .overflow_hidden()
                            .text_size(px(crate::ui_kit::theme::ui_font_size()))
                            .text_color(text_color)
                            .child(SharedString::from(label)),
                    );

                // 行操作：暂存 / 取消暂存；未暂存文件额外提供 Discard 按钮。
                line = line.child(
                    div()
                        .id(ElementId::Name(SharedString::from(format!(
                            "chg-act-{}-{}",
                            side.label(),
                            row_idx
                        ))))
                        .px_1()
                        .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                        .cursor_pointer()
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .hover(|s| s.bg(colors.surface_hover).text_color(colors.text))
                        // Phase 3：暂存 / 取消暂存用 `FlintIcons` 的 Plus /
                        // Minus，**不用「+ / −」字符替身**。
                        .child(match side {
                            ChangeSide::Unstaged => icon(FlintIconName::Plus),
                            ChangeSide::Staged => icon(FlintIconName::Minus),
                        })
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
                );

                // 未跟踪文件才给「加入 .gitignore」：已跟踪文件加 ignore
                // 不会让它从变更列表消失，只会造成误解。
                if side == ChangeSide::Unstaged && !is_dir && is_untracked {
                    let ignore_path = row.path.clone();
                    line = line.child(
                        div()
                            .id(ElementId::Name(SharedString::from(format!(
                                "chg-ignore-{row_idx}"
                            ))))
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
                    );
                }

                if side == ChangeSide::Unstaged && !is_dir {
                    let discard_path = row.path.clone();
                    line = line.child(
                        div()
                            .id(ElementId::Name(SharedString::from(format!(
                                "chg-discard-{row_idx}"
                            ))))
                            .px_1()
                            .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                            .cursor_pointer()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.danger)
                            .hover(|s| s.bg(colors.log_error))
                            // Phase 3：丢弃用 `FlintIcons` 的 X，**不用 Unicode「✕」替身**。
                            .child(icon(FlintIconName::X))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.request_discard(discard_path.clone(), is_untracked, cx);
                            })),
                    );
                }

                line = line.child(
                    div()
                        .w(px(10.))
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(status_color)
                        .child(SharedString::from(glyph)),
                );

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

        let mut prefix_bar = div().flex().flex_row().flex_wrap().gap_1();
        for (short, full_prefix) in CONVENTIONAL_PREFIXES.iter().take(6) {
            let p = (*full_prefix).to_string();
            prefix_bar = prefix_bar.child(
                div()
                    .id(ElementId::Name(SharedString::from(format!("cc-{short}"))))
                    .px_1()
                    .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                    .cursor_pointer()
                    .bg(colors.chrome_bg)
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.text_muted)
                    .hover(|s| s.bg(colors.surface_hover).text_color(colors.text))
                    .child(SharedString::from(*short))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let next = apply_prefix(&this.message, &p);
                        this.set_message(&next, window, cx);
                    })),
            );
        }

        let mut commit_panel = div()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .border_t_1()
            .border_color(colors.border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(if self.amend {
                                "Amend 上次提交"
                            } else {
                                "提交信息"
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .id("commit-history-toggle")
                                    .px_1()
                                    .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                                    .cursor_pointer()
                                    .bg(if self.history_open {
                                        colors.selection_bg
                                    } else {
                                        colors.chrome_bg
                                    })
                                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                                    .text_color(colors.text_muted)
                                    .child("历史")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.history_open = !this.history_open;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("amend-toggle")
                                    .px_1()
                                    .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                                    .cursor_pointer()
                                    .bg(if self.amend {
                                        colors.selection_bg
                                    } else {
                                        colors.chrome_bg
                                    })
                                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                                    .text_color(colors.text_muted)
                                    .child("Amend")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_amend(window, cx)
                                    })),
                            ),
                    ),
            )
            .child(prefix_bar);

        if self.history_open {
            let mut history_list = div()
                .flex()
                .flex_col()
                .gap_1()
                .p_1()
                .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                .bg(colors.chrome_bg)
                .border_1()
                .border_color(colors.border);
            if message_history.is_empty() {
                history_list = history_list.child(
                    div()
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child("暂无历史提交信息"),
                );
            }
            for (idx, entry) in message_history.iter().take(8).enumerate() {
                let full = entry.clone();
                history_list = history_list.child(
                    div()
                        .id(ElementId::Name(SharedString::from(format!(
                            "commit-history-{idx}"
                        ))))
                        .px_1()
                        .py_0p5()
                        .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                        .cursor_pointer()
                        .overflow_hidden()
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .hover(|st| st.bg(colors.surface_hover).text_color(colors.text))
                        .child(SharedString::from(history_entry_label(entry)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.history_open = false;
                            this.set_message(&full, window, cx);
                        })),
                );
            }
            commit_panel = commit_panel.child(history_list);
        }

        if let Some(input) = &self.message_input {
            commit_panel = commit_panel.child(
                div()
                    .h(px(64.))
                    .w_full()
                    .child(Textarea::new(input).h(px(64.))),
            );
        } else {
            let _ = window;
        }

        if let Some(err) = self.error.clone() {
            commit_panel = commit_panel.child(
                div()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.danger)
                    .child(SharedString::from(err)),
            );
        }

        if let Some(reason) = reason {
            commit_panel = commit_panel.child(
                div()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.text_muted)
                    .child(SharedString::from(reason)),
            );
        }

        // Amend 时不提供 Commit & Push：改写已推送历史需要
        // force-with-lease，应走带预览的 PushDialog 显式确认。
        let commit_and_push_button = (!self.amend).then(|| {
            div()
                .id("commit-and-push-button")
                .px_2()
                .py_1()
                .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                .cursor_pointer()
                .bg(if can {
                    colors.accent
                } else {
                    colors.diff_hunk_bg
                })
                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                .text_color(if can {
                    colors.accent_fg
                } else {
                    colors.text_muted
                })
                .child("Commit & Push")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.try_commit(true, cx);
                }))
        });

        commit_panel = commit_panel.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .id("commit-button")
                        .px_2()
                        .py_1()
                        .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                        .cursor_pointer()
                        .bg(if can {
                            colors.accent
                        } else {
                            colors.diff_hunk_bg
                        })
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(if can {
                            colors.accent_fg
                        } else {
                            colors.text_muted
                        })
                        .child(if self.amend { "Amend" } else { "Commit" })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.try_commit(false, cx);
                        })),
                )
                .children(commit_and_push_button)
                .child(
                    div()
                        .id("commit-all-toggle")
                        .px_2()
                        .py_1()
                        .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                        .cursor_pointer()
                        .bg(if self.commit_all {
                            colors.selection_bg
                        } else {
                            colors.chrome_bg
                        })
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child("全部(-a)")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.commit_all = !this.commit_all;
                            cx.notify();
                        })),
                ),
        );

        root = root.child(commit_panel);

        // 二次确认浮层：与确认对话框同一套卡片/按钮样式，
        // 不整块染危险色；取消在左、危险动作在右。
        if let Some((target, is_untracked)) = self.pending_discard.clone() {
            root = root.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .m_2()
                    .p_4()
                    .rounded(px(crate::ui_kit::theme::RADIUS_XL))
                    .border_1()
                    .border_color(colors.border_strong)
                    .bg(colors.surface_overlay)
                    .shadow(crate::ui_kit::theme::overlay_shadow(&colors))
                    .child(shell::body_text(discard_confirm_text(&target), cx))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .justify_end()
                            .gap_2()
                            .child(
                                shell::dialog_button(
                                    "discard-cancel",
                                    "取消",
                                    ButtonVariant::Secondary,
                                    cx,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.cancel_discard(cx);
                                    },
                                )),
                            )
                            .child(
                                shell::dialog_button(
                                    "discard-confirm",
                                    "确认丢弃",
                                    ButtonVariant::Danger,
                                    cx,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.pending_discard = None;
                                        cx.emit(ChangesEvent::DiscardFile {
                                            path: target.clone(),
                                            is_untracked,
                                        });
                                        cx.notify();
                                    },
                                )),
                            ),
                    ),
            );
        }

        root
    }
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
            Some("存在未解决的冲突，先解决再提交")
        );
    }

    #[test]
    fn blocked_reason_order_prefers_conflicts() {
        // 同时有冲突和空消息时，先说冲突——那是用户必须先去处理的事。
        assert_eq!(
            commit_blocked_reason("", false, true, false),
            Some("存在未解决的冲突，先解决再提交")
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

    #[test]
    fn discard_confirm_text_names_the_file() {
        let text = discard_confirm_text("src/main.rs");
        assert!(text.contains("src/main.rs"), "必须点名具体文件: {text}");
        assert!(text.contains("不可撤销"), "必须说明不可撤销: {text}");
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
        assert_eq!(history_entry_label(""), "(空提交信息)");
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
            entry("src/sub/b.rs", FileStatusKind::Unmodified, FileStatusKind::Modified),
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
}
