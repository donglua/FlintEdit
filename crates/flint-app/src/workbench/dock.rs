// Donglu Huang (donglua)
//! 工作台 Dock 装配：三栏布局（左：文件/变更，中：主区，下：Git 日志底栏）。
//!
//! 装配顺序固定：先建 `DockArea`，再依次 `set_dock(Left)` / `set_center` /
//! `set_dock(Bottom)`。`DockArea::set_dock` 会保留被替换 dock 的尺寸与开关
//! 状态，因此用户拖动过的栏宽在重新装配后不会丢。

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use flint_core::session::{SessionSnapshot, SessionStore};
use flint_core::RepoWatcher;

use crate::i18n;
use crate::platform::menus::{self, app_actions::*};
use crate::state::{RepoEvent, RepoStore, StoreHandle, SyncKind};
use crate::ui_kit::motion;
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme;
use crate::views::{
    DiffEvent, EditableDiff, GitGraphEvent, GitGraphView, MergeView, MergeViewEvent,
};
use crate::window_manager::ExitFlush;
use crate::workbench::ai_review_modal::{
    choose_review_scope, AiReviewModal, AiReviewModalEvent, ReviewScope,
};
use crate::workbench::bottom_bar::BottomBar;
use crate::workbench::branch_compare::{BranchCompareDialog, BranchCompareEvent};
use crate::workbench::branch_popover::{BranchPopover as BranchPopoverDialog, BranchPopoverEvent};
use crate::workbench::changes::{render_rollback_dialog, ChangesEvent, ChangesPanel};
use crate::workbench::command_palette::{
    CommandId, CommandPalette as CommandPaletteModal, CommandPaletteEvent,
};
use crate::workbench::conflict_dialog::{
    ConflictDialog as ConflictDialogModal, ConflictDialogEvent,
};
use crate::workbench::file_ops_dialog::{FileOpsDialog, FileOpsEvent};
use crate::workbench::file_tree::{
    is_at_or_under, parent_rel, remap_prefix, FileTreeEvent, FileTreePanel,
};
use crate::workbench::find_in_files::{
    FindInFilesEvent, FindInFilesPanel, FindResultsEvent, FindResultsPanel, FindTab,
};
use crate::workbench::nav_rail::{NavRailItem, WorkspaceMode, NAV_RAIL_WIDTH_PX};
use crate::workbench::push_dialog::{PushDialog as PushDialogModal, PushDialogEvent};
use crate::workbench::quick_open::{QuickOpen as QuickOpenModal, QuickOpenEvent};
use crate::workbench::recent_files::{RecentFiles as RecentFilesModal, RecentFilesEvent};
use crate::workbench::settings::{AppSettings, SettingsEvent, SettingsModal, SyncArrowStyle};
use crate::workbench::stash::{StashEvent, StashPanel};
use crate::workbench::status_bar::{StatusBar, StatusBarEvent, ToastKind};
use crate::workbench::tabs::{TabHost, TabHostEvent, WelcomeAction};
use crate::workbench::tag_dialog::{TagDialog as TagDialogModal, TagDialogEvent};
use crate::workbench::terminal::TerminalPanel;
use crate::workbench::toast::ToastStack;

/// 左侧栏宽度（逻辑像素）。Darcula 的默认观感约 240，够放两级目录。
pub const LEFT_DOCK_WIDTH: Pixels = px(240.);
/// 左侧栏拖拽下限：再窄文件名与提交面板按钮就挤成一团。
pub const LEFT_DOCK_MIN_WIDTH: Pixels = px(180.);
/// 左侧栏拖拽上限：再宽主区被挤掉；小窗口另按窗宽一半收紧。
pub const LEFT_DOCK_MAX_WIDTH: Pixels = px(480.);

/// 左侧栏宽度钳制：`[180, min(480, 窗宽一半)]`。
///
/// Dock 组件只保证通用最小尺寸（100px）、没有最大宽度，拖拽可以把
/// 左栏拉到几乎占满窗口。窗宽一半的比例上限保证小窗口下主区至少
/// 留一半；窗口极窄时上限不低于下限，钳制区间始终非空。
fn clamp_left_dock_width(width: Pixels, window_width: Pixels) -> Pixels {
    let max = (f32::from(window_width) * 0.5).clamp(
        f32::from(LEFT_DOCK_MIN_WIDTH),
        f32::from(LEFT_DOCK_MAX_WIDTH),
    );
    px(f32::from(width).clamp(f32::from(LEFT_DOCK_MIN_WIDTH), max))
}
/// 主窗口顶部「进行中操作」提示条的展示模型（纯函数，可单测）。
///
/// 数据与变更面板内的横幅同源（同一份 `RepoStatus`)，职责不同：
/// 面板内横幅是就地操作区（Continue / Abort / 提交），这里是
/// AS 式的主窗口常驻提示——不管用户停在哪个面板，进行中的
/// merge / rebase 停在半路都必须一眼可见。这里只做「提示 +
/// 领路」：有冲突时打开冲突文件列表弹窗逐个解决，冲突清完时
/// 领用户去变更面板走既有 Commit / Continue 流程完成操作，
/// 不在这里另建第二套提交路径。
#[derive(Debug, Clone, PartialEq, Eq)]
struct OpBannerModel {
    /// 主文案，如「正在合并 ohos · 3 个文件冲突」。
    label: String,
    /// 是否有未解决冲突（决定配色与按钮行为）。
    has_conflicts: bool,
    /// 冲突弹窗的来源名（点「解决冲突」时传给 ConflictDialog）。
    dialog_source: String,
}

/// 进行中操作的人类可读短语，如「正在合并 ohos」/「Merging ohos」。
/// 来源缺失（解析不到）时回退为只报操作名，不猜。
fn op_phrase(op: Option<flint_core::InProgressOp>, source: Option<&str>, zh: bool) -> String {
    use flint_core::InProgressOp as Op;
    match (op, zh) {
        (Some(Op::Merge), true) => source.map_or_else(
            || "正在合并".to_string(),
            |s| format!("正在合并 {s}"),
        ),
        (Some(Op::Merge), false) => source.map_or_else(
            || "Merge in progress".to_string(),
            |s| format!("Merging {s}"),
        ),
        (Some(Op::Rebase), true) => source.map_or_else(
            || "正在变基".to_string(),
            |s| format!("正在变基 {s}"),
        ),
        (Some(Op::Rebase), false) => source.map_or_else(
            || "Rebase in progress".to_string(),
            |s| format!("Rebasing {s}"),
        ),
        (Some(Op::CherryPick), true) => source.map_or_else(
            || "正在拣选提交".to_string(),
            |s| format!("正在拣选 {s}"),
        ),
        (Some(Op::CherryPick), false) => source.map_or_else(
            || "Cherry-pick in progress".to_string(),
            |s| format!("Cherry-picking {s}"),
        ),
        (Some(Op::Revert), true) => source.map_or_else(
            || "正在回退提交".to_string(),
            |s| format!("正在回退 {s}"),
        ),
        (Some(Op::Revert), false) => source.map_or_else(
            || "Revert in progress".to_string(),
            |s| format!("Reverting {s}"),
        ),
        (None, true) => "存在未解决冲突".to_string(),
        (None, false) => "Unresolved conflicts".to_string(),
    }
}

/// 由仓库状态推导提示条模型：无进行中操作且无冲突时不画。
fn op_banner_model(status: &flint_core::RepoStatus, zh: bool) -> Option<OpBannerModel> {
    let op = status.in_progress_op;
    let conflicts = status.conflicted_count();
    if op.is_none() && conflicts == 0 {
        return None;
    }
    let phrase = op_phrase(op, status.in_progress_source.as_deref(), zh);
    let label = if conflicts > 0 {
        if op.is_none() {
            // 无哨兵的冲突（如 squash 合并冲突）：短语本身就是
            // 「存在未解决冲突」，只补文件数，不重复措辞。
            if zh {
                format!("{conflicts} 个文件存在未解决冲突")
            } else {
                format!("{conflicts} conflicted file(s) need resolution")
            }
        } else if zh {
            format!("{phrase} · {conflicts} 个文件冲突")
        } else {
            format!("{phrase} — {conflicts} conflicted file(s)")
        }
    } else {
        match op {
            Some(flint_core::InProgressOp::Merge) => {
                if zh {
                    format!("{phrase} · 冲突已解决，提交即可完成合并")
                } else {
                    format!("{phrase} — conflicts resolved; commit to complete the merge")
                }
            }
            _ => {
                if zh {
                    format!("{phrase} · 冲突已解决，可在变更面板继续或中止")
                } else {
                    format!("{phrase} — conflicts resolved; continue or abort from the Changes panel")
                }
            }
        }
    };
    Some(OpBannerModel {
        label,
        has_conflicts: conflicts > 0,
        // 弹窗文案是「{source} 产生 N 个冲突文件」：有操作时用
        // 短语（「正在合并 ohos 产生…」可读），无操作时用 Git。
        dialog_source: if op.is_some() {
            phrase
        } else {
            "Git".to_string()
        },
    })
}

/// 底栏默认高度。Git 命令日志一行约 20px，8 行是「一眼能看出是 hook 挂了」的量。
pub const BOTTOM_DOCK_HEIGHT: Pixels = px(160.);
/// 拓扑图每页提交条数。
///
/// 500 条实测滚动流畅；再大则首次分配与泳道计算的耗时会进入用户可感知区间。
pub const HISTORY_PAGE_SIZE: usize = 500;

/// 工作台向上层入口发出的全局应用事件（开新仓、退出）。
#[derive(Debug, Clone)]
pub enum WorkbenchEvent {
    OpenRepo(PathBuf),
    /// 在一个非 Git 目录上点「初始化 Git 仓库」（决策 #50）。
    ///
    /// 事件带路径而不是让 `Workbench` 自己执行 `git init`：初始化完成后要
    /// 重建整个 `RepoStore` 并开新窗口，那是 `main.rs` 的职责，不是视图的。
    InitRepo(PathBuf),
    /// 新建空窗口（Cmd+N / Ctrl+N / 菜单「新建窗口」）。
    ///
    /// 与 `OpenRepo` 一样由 `main.rs` 执行：开窗与窗口注册表
    /// 都在入口层，视图只表达意图。新窗口是空窗口，用户在其中
    /// 用「打开仓库」选目录；已打开的仓库仍按仓库去重激活。
    NewWindow,
    QuitApp,
}

impl EventEmitter<WorkbenchEvent> for Workbench {}

/// 模态浮层种类。同一时刻只允许一个打开（见
/// `Workbench::close_overlays_except`）：快捷键在浮层打开时仍可
/// 触发其它浮层入口，不互斥就会叠出两层遮罩、焦点互相抢夺，
/// Esc 也只能逐层关。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverlayKind {
    QuickOpen,
    CommandPalette,
    Branch,
    AiReview,
    BranchCompare,
    Tag,
    Push,
    RecentFiles,
    Definition,
    Settings,
    FileOps,
    FindInFiles,
    Conflicts,
}

/// 顶部栏右侧同步动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncAction {
    Fetch,
    Pull,
    Push,
}

/// 工作台根视图。
///
/// 它是整个窗口的内容根：上方 `DockArea`，下方 `StatusBar`，顶层按需叠加 `QuickOpen`。
/// 状态栏放在 `DockArea` 之外而不是作为一个 dock，是因为它必须永远可见——
/// 分支、编码、EOL、ahead/behind 这些信息在任何布局下都不能被折叠掉。
pub struct Workbench {
    pub dock_area: Entity<DockArea>,
    pub status_bar: Entity<StatusBar>,
    /// 右下角事件通知浮层（状态栏只留常驻状态）。
    pub toast_stack: Entity<ToastStack>,
    /// 共享的仓库状态。所有面板持同一个 `Entity`，写后刷新只需通知一次。
    pub repo_store: Entity<RepoStore>,
    pub left_panel: Entity<FileTreePanel>,
    pub changes_panel: Entity<ChangesPanel>,
    pub bottom_bar: Entity<BottomBar>,
    /// 内置终端面板（惰性构造，首次 `Ctrl+\`` 打开时建实体并 spawn shell）。
    pub terminal_panel: Option<Entity<TerminalPanel>>,
    pub tab_host: Entity<TabHost>,
    pub diff_view: Entity<EditableDiff>,
    // ---- 非首屏面板：按需构造（启动惰性化）----
    //
    // 首屏一定可见的六个面板（上面前六个 + 状态栏）保持 `Entity` 直接持有；
    // 下面四个只在用户触发对应动作时才建实体。理由不是省内存，而是省**首帧
    // 时间**：每个 `Entity` 的构造闭包都要建 `InputState`、`EditorState` 或
    // 自带的只读 `EditableDiff`，这些工作在窗口出图之前全部要排队做完。
    //
    // `Option` 契约（三条不变量，见各自的 `ensure_*`）：
    // 1. 首次调用才 `cx.new`；之后一律返回既存实体的克隆，绝不重建
    //    （重建会丢状态，也会让 Dock 里留着一个没有实体的幽灵面板）。
    // 2. `cx.subscribe` 只在构造时注册一次，不在每次打开时重复挂载。
    // 3. 构造闭包内**不同步触发 `repo_store.update`**：数据拉取一律放在
    //    `ensure_*` 返回之后由调用方发起，避免构造期重入。
    pub graph_view: Option<Entity<GitGraphView>>,
    pub merge_view: Option<Entity<MergeView>>,
    pub stash_panel: Option<Entity<StashPanel>>,
    /// 设置模态窗（Phase 4 落地为左栏面板，后改为模态窗，
    /// 见 RFC 附录 E）。惰性构造，与分支弹窗同组；不是 Dock 面板。
    pub settings_modal: Option<Entity<SettingsModal>>,
    pub quick_open: Option<Entity<QuickOpenModal>>,
    /// 命令面板（Cmd/Ctrl+Shift+P），与 QuickOpen 同构的顶层 overlay。
    pub command_palette: Option<Entity<CommandPaletteModal>>,
    pub branch_popover: Option<Entity<BranchPopoverDialog>>,
    /// 文件操作弹窗（文件树右键新建 / 重命名）。惰性构造，同上。
    pub file_ops_dialog: Option<Entity<FileOpsDialog>>,
    pub ai_review_modal: Option<Entity<AiReviewModal>>,
    ai_review_generation: u64,
    ai_review_cancel: Option<Arc<AtomicBool>>,
    pub branch_compare: Option<Entity<BranchCompareDialog>>,
    pub tag_dialog: Option<Entity<TagDialogModal>>,
    /// Pull 冲突文件列表弹窗（AS 式 Conflicts 对话框）。惰性构造。
    pub conflict_dialog: Option<Entity<ConflictDialogModal>>,
    pub push_dialog: Option<Entity<PushDialogModal>>,
    /// 最近文件弹窗（Cmd+E），与 QuickOpen 同构的顶层 overlay。
    pub recent_files: Option<Entity<RecentFilesModal>>,
    /// 全局搜索模态框（Cmd+Shift+F）。居中 overlay，不再整屏盖编辑器。
    pub find_in_files: Option<Entity<FindInFilesPanel>>,
    /// 底部 Find 工具窗：模态框 Enter 后钉住的一批结果，可逐条遍历。
    pub find_results: Option<Entity<FindResultsPanel>>,
    /// 符号索引持有者（F12 / Cmd+Click）。随仓库切换重建。
    pub symbols_host: Option<crate::symbols_host::SymbolsHost>,
    /// 是否已挂上后台轮询，等待符号索引构建完成。
    ///
    /// `SymbolsHost::poll_build()` 需要被周期调用才能把 `phase` 从
    /// `Building` 推进到 `Ready`。这个标志保证同一时刻只有一个轮询循环。
    symbols_polling: bool,
    /// 轮询任务句柄。保存它而不是 `detach`：切仓时能主动丢弃旧轮询，
    /// 否则旧循环会一直跑到它自己发现 host 换了为止。
    symbols_poll_task: Option<Task<()>>,
    /// 打开失败的非 Git 目录：显示空状态与「初始化 Git 仓库」按钮。
    ///
    /// 决策 #50 的目标是「不要让用户对着空窗口无从下手」——原行为是
    /// `eprintln!` 后开一个完全空白的窗口。
    pub pending_init_root: Option<PathBuf>,
    /// `Cmd+Click` 请求跳转的待处理标记。
    ///
    /// 订阅回调拿不到 `&mut Window`，而 `goto_definition_at_cursor` 需要它
    /// （要打开 Tab 并可能弹候选面板）。因此记下意图，由 `render` 在下一个
    /// 有窗口的帧里消费——与 `pending_materialize` 同一套解法。
    goto_definition_requested: bool,
    /// hover 点击带入的待跳转符号 `(符号名, 所在文件)`，由 `render`
    /// 消费（与 `goto_definition_requested` 同一套解法）。
    pending_goto_symbol: Option<(String, String)>,
    /// 索引构建完成后要自动补做的跳转 `(符号名, 所在文件)`。
    /// hover 触发的构建不设此项（只建索引，不跳）。
    symbols_poll_retry: Option<(String, String)>,
    /// 多结果定义跳转的候选面板。
    pub definition_picker: Option<Entity<crate::workbench::DefinitionPicker>>,
    /// 从 GitGraph 右键菜单「在此提交打标签」带入的目标提交。
    ///
    /// `None` 表示从菜单/快捷键打开标签弹窗，此时标签指向 `HEAD`。
    /// 存在时说明用户是对某个历史提交右键的，新建的标签必须落在那个提交上
    /// —— 否则用户会以为标了 v1.0 在旧版本上，实际标在了最新提交。
    /// 该值在一次创建后即清空，避免后续无关的标签创建沿用旧目标。
    tag_target_oid: Option<String>,
    pub focus: FocusHandle,
    /// 底栏抽屉是否展开（命令日志或 Git Log 拓扑图）。
    pub bottom_open: bool,
    /// 底栏抽屉当前挂载的内容。
    bottom_kind: BottomKind,
    /// 主题偏好（默认跟随系统；Phase 4 设置持久化后由此读配置）。
    pub theme_preference: theme::ThemePreference,
    /// 系统外观订阅句柄。必须存在实体上：`Subscription` 一丢订阅即失效。
    /// 订阅在 `Workbench::new` 里挂上（见 `subscribe_system_appearance`）。
    appearance_subscription: Option<Subscription>,
    /// 焦点丢失兜底订阅：焦点元素被卸载（关闭 Tab 落到 Markdown
    /// Preview、切面板、浮层恢复到已卸载句柄等）时把焦点恢复到
    /// 当前激活内容，否则全局快捷键沿空焦点路径分发、全部失效。
    focus_lost_subscription: Option<Subscription>,
    /// 当前工作区模式（单文件 / 草稿 / 普通目录 / Git 仓库）。
    ///
    /// `attach_repo` 后以仓库为准（见 `effective_mode`）；非 Git 窗口
    /// 由 `attach_plain_directory` 或这里的默认值 `Directory` 决定。
    pub workspace_mode: WorkspaceMode,
    /// NavRail 当前高亮项。
    nav_rail_active: NavRailItem,
    /// 左栏当前是否展开（`ToggleToolWindows` 可整体收起与恢复）。
    left_open: bool,
    /// 左栏当前实际挂载的面板（单面板组，见 `show_left_panel`）。
    left_shown: NavRailItem,
    /// 中心当前实际挂载的面板（单面板组，见 `show_center_panel`）。
    center_shown: CenterKind,
    /// 上一次同步给 `EditableDiff` 的代数，防止重复刷新清空选区。
    last_diff_gen: u64,
    last_diff_scope: crate::state::DiffScope,
    /// 上一次同步给拓扑图的历史代数。
    last_history_gen: u64,
    /// 上一次同步给拓扑图的提交文件列表代数。
    last_commit_diffs_gen: u64,
    /// 上一次同步给 Diff 预览的 Stash 差异代数。
    last_stash_diff_gen: u64,
    /// 上一次同步给合并解决器的代数。
    last_merge_gen: u64,
    /// 上一次同步给编辑器 Blame 栏的代数。
    last_blame_gen: u64,
    /// 上一次已通知左栏/角标刷新的 status 代数与 stash 数。
    last_status_gen: u64,
    last_stash_count: usize,
    /// 当前请求的历史总条数（分页累加）。
    history_limit: usize,
    /// 当前仓库的文件监听停止开关（切仓/销毁时置 true 释放 FSEvents/inotify）。
    watcher_stop: Option<Arc<AtomicBool>>,
    /// 顶部栏项目下拉菜单是否展开。
    project_menu_open: bool,
    /// 项目菜单展开时读到的最近项目路径（展开瞬间快照）。
    project_menu_recent: Vec<String>,
}

impl Drop for Workbench {
    fn drop(&mut self) {
        if let Some(stop) = self.watcher_stop.take() {
            stop.store(true, Ordering::SeqCst);
        }
    }
}

/// 中心区域当前挂载的面板种类。
///
/// 中心与左栏一样是**单面板组**：编辑器 / 拓扑图 / 合并解决器 / 全局
/// 互斥挂载，切换时整体替换（`show_center_panel`），而不是同组
/// 多面板靠 Dock 分组条切换——分组条正是效果图里不存在的那一层 tab。
/// Diff 已经是 TabHost 里的一页，不在这里出现。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CenterKind {
    Editor,
    Merge,
}

/// 底栏抽屉内容：命令日志（Ctrl+J）与 Git Log 拓扑图（NavRail Log）
/// 共用底部抽屉，互斥挂载，编辑器始终留在中心区。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BottomKind {
    CommandLog,
    Graph,
    Terminal,
    Find,
}

/// 终端抽屉默认高度：容纳约 12 行网格 + 面板头，可拖拽调整。
pub const TERMINAL_DRAWER_HEIGHT: Pixels = px(260.);

/// Git Log 抽屉高度：要同时容纳拓扑行与右侧详情。
pub const GRAPH_DRAWER_HEIGHT: Pixels = px(340.);

/// Find 工具窗抽屉高度：容纳约 9 行分组结果。
pub const FIND_DRAWER_HEIGHT: Pixels = px(260.);

/// 单面板组切换是否需要重建布局：目标与当前不同、或调用方强制
/// （模式切换后左栏必须回到文件树，哪怕当前显示的已经是文件树，
/// 也要把可能残留的旧布局清掉）。
fn needs_rebuild<T: PartialEq>(shown: T, target: T, force: bool) -> bool {
    force || shown != target
}

/// `Cmd/Ctrl+W` 是否应先关闭中心特殊面板（合并解决器 / 全局
/// 搜索）回编辑器，而不是关闭其后的文件 Tab。Git Log 是底部
/// 抽屉、不占中心，关闭走 NavRail 再次点击，不在此列。
fn close_tab_returns_to_editor(center: CenterKind) -> bool {
    center != CenterKind::Editor
}

impl Workbench {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // `DockSkin::dock_area` 一次性建好带皮肤的 DockArea 与它的设置句柄。
        let (dock_area, skin) = DockSkin::dock_area("flint-dock", Some(1), window, cx);
        // Auto + 单面板组 + 各面板 `title_bar() -> false`：分组条与
        // 朴素标题都不画，左栏/中心只剩面板自己的内容（面板头在面板
        // 内部渲染）。多面板组才会画 Tab 条，而本应用不再建多面板组。
        skin.set_panel_style(PanelStyle::Auto, cx);

        // 跨面板共享的仓库状态在本函数之外注入（`main.rs` 先构造再传）。
        // 这里用一个「未打开仓库」的占位，由 `attach_repo` 替换。
        let repo_store = cx.new(|_| RepoStore::placeholder());

        // 首屏必可见的六个面板：无条件构造。
        let left_panel = cx.new(|cx| FileTreePanel::new(repo_store.clone(), cx));
        let changes_panel = cx.new(|cx| ChangesPanel::with_window(repo_store.clone(), window, cx));
        let bottom_bar = cx.new(BottomBar::new);
        let tab_host = cx.new(|cx| TabHost::new(repo_store.clone(), window, cx));
        let diff_view = cx.new(EditableDiff::with_context);
        let status_bar = cx.new(|_cx| StatusBar::new(repo_store.clone()));
        let toast_stack = cx.new(|_| ToastStack::new());

        // 非首屏的四个面板默认不构造（启动惰性化）。
        //
        // `FLINT_EAGER_RESTORE=1` 退回老行为：四个面板在首帧前通过 `ensure_*`
        // 建好并完成事件订阅（避免旧行为直接 `Some(cx.new(...))` 漏掉订阅）。
        let eager = crate::startup_trace::eager_restore_from_env();

        // Phase 4：设置持久化——启动时读 `settings.json`（不存在则默认），
        // 主题偏好与字号由此生效；`install()` 的默认深色随后由外观订阅纠正。
        let settings = AppSettings::load();
        if let Some(notice) = crate::workbench::settings::take_settings_notice() {
            let stack = toast_stack.clone();
            cx.spawn(async move |_, cx| {
                stack.update(cx, |stack, cx| {
                    stack.push(notice, ToastKind::Warning, cx);
                    cx.notify();
                });
            })
            .detach();
        }
        theme::set_font_sizes(settings.font_size_px, settings.mono_font_size_px);
        crate::workbench::settings::set_sync_arrow_style(settings.sync_arrow_style);
        crate::workbench::settings::set_merge_accept_style(settings.merge_accept_style);
        theme::set_glass(settings.glass);
        // 界面语言同理：首帧渲染前把持久化语言装进全局，
        // 面板与菜单文案从第一帧起就是该语言。
        i18n::set_current(settings.language);

        let mut workbench = Self {
            dock_area: dock_area.clone(),
            status_bar,
            toast_stack,
            repo_store,
            left_panel: left_panel.clone(),
            changes_panel: changes_panel.clone(),
            bottom_bar: bottom_bar.clone(),
            terminal_panel: None,
            tab_host: tab_host.clone(),
            diff_view: diff_view.clone(),
            graph_view: None,
            merge_view: None,
            stash_panel: None,
            settings_modal: None,
            quick_open: None,
            command_palette: None,
            // 三个弹窗一律惰性构造：它们只在用户显式触发时才需要，
            // eager 模式下也没有理由为它们付首帧代价。
            branch_popover: None,
            file_ops_dialog: None,
            ai_review_modal: None,
            ai_review_generation: 0,
            ai_review_cancel: None,
            branch_compare: None,
            tag_dialog: None,
            conflict_dialog: None,
            push_dialog: None,
            recent_files: None,
            find_in_files: None,
            find_results: None,
            symbols_host: None,
            symbols_polling: false,
            symbols_poll_task: None,
            goto_definition_requested: false,
            pending_goto_symbol: None,
            symbols_poll_retry: None,
            pending_init_root: None,
            definition_picker: None,
            tag_target_oid: None,
            focus: cx.focus_handle(),
            // Git 日志抽屉默认收起（效果图首屏不展示）；需要时 Cmd+J 打开。
            bottom_open: false,
            bottom_kind: BottomKind::CommandLog,
            theme_preference: settings.theme,
            appearance_subscription: None,
            focus_lost_subscription: None,
            workspace_mode: WorkspaceMode::Directory,
            nav_rail_active: NavRailItem::Files,
            left_open: true,
            left_shown: NavRailItem::Files,
            center_shown: CenterKind::Editor,
            last_diff_gen: 0,
            last_diff_scope: crate::state::DiffScope::Unstaged,
            last_history_gen: 0,
            last_commit_diffs_gen: 0,
            last_stash_diff_gen: 0,
            last_merge_gen: 0,
            last_blame_gen: 0,
            last_status_gen: 0,
            last_stash_count: 0,
            history_limit: HISTORY_PAGE_SIZE,
            watcher_stop: None,
            project_menu_open: false,
            project_menu_recent: Vec::new(),
        };

        // Phase 4：Diff 进 TabHost（单层 TabBar），而不是中心 Dock 组的
        // 独立面板。注入必须在 `install_layout` 之前：布局一旦装好，
        // 中心组就不该再出现第二个面板。
        tab_host.update(cx, |host, _| host.set_diff_view(diff_view.clone()));

        workbench.install_layout(window, cx);
        // 非首屏面板（eager 构造的也一样）不在此刻挂进 Dock：左栏与
        // 中心都是单面板组，面板只在被选中时才挂载（`show_left_panel`
        // / `show_center_panel`），提前挂进去只会把分组条带回来。
        workbench.bind_subscriptions(window, cx);
        if eager {
            let _ = workbench.ensure_graph_view(window, cx);
            let _ = workbench.ensure_merge_view(window, cx);
            let _ = workbench.ensure_stash_panel(window, cx);
            let _ = workbench.ensure_quick_open(window, cx);
        }
        // 系统外观订阅：`theme::install()` 在开窗前执行、当时尚无 `Window`，
        // 这里是首个同时持有 `Window` 与 `Context<Self>` 的地方。
        workbench.subscribe_system_appearance(window, cx);
        // 焦点丢失兜底：见 `focus_lost_subscription` 字段说明。
        // 恢复目标必须是当前已挂载的元素（编辑器 / TabHost 本体 /
        // 工作台根节点），否则会再次触发 focus-lost 形成循环。
        workbench.focus_lost_subscription = Some(cx.on_focus_lost(window, |this, window, cx| {
            if this.center_shown == CenterKind::Editor {
                this.tab_host.update(cx, |host, cx| {
                    host.focus_active_content(window, cx);
                });
            } else {
                window.focus(&this.focus, cx);
            }
        }));

        // 全局快捷键的 Action 处理器挂在根节点上，靠焦点路径冒泡分发。
        // 启动时若不给根节点焦点，用户还没点击任何面板就按 Ctrl+P 会
        // 毫无反应（实机复现）；先聚焦根节点，后续打开文件时编辑器会
        // 按自己的路径接管焦点。
        window.focus(&workbench.focus, cx);

        workbench
    }

    /// 订阅系统外观变更（Phase 2 接线点，见 `theme::sync_with_system`）。
    ///
    /// 开窗当下先按真实外观纠正一次主题（`install()` 只装了默认深色，
    /// Light 系统上否则会先暗后亮地闪一下）；之后系统外观每次变化，
    /// 回调里再按当前外观跟随。偏好不是 `System` 时 `sync_with_system`
    /// 是空操作，`Dark`/`Light` 不受系统牵连。
    ///
    /// 回调不读 `self` 的字段，只读开窗时定的偏好：偏好变更（Phase 4
    /// 设置模态窗）会另起一次 `install_with_preference` + 重订阅，不在
    /// 回调里追一个会变的值。
    fn subscribe_system_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let preference = self.theme_preference;
        // 开窗当下先按存储的偏好应用一次：`install()` 只装了默认深色，
        // 而 `sync_with_system` 对非 System 偏好是空操作，不补这一步
        // 存储的 Light/Dark 偏好在启动后不会生效。
        theme::apply_preference(cx, preference, theme::system_dark(window));
        let subscription = cx.observe_window_appearance(window, move |_, window, cx| {
            theme::sync_with_system(cx, preference, theme::system_dark(window));
        });
        self.appearance_subscription = Some(subscription);
    }

    fn bind_subscriptions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 左栏宽度上限：拖拽结束 / 窗口缩放触发布局事件时兜底钳制
        // （拖拽过程中的实时钳制在根节点 mouse_move）。
        let dock_area = self.dock_area.clone();
        cx.subscribe_in(
            &dock_area,
            window,
            |this, _, event: &DockEvent, window, cx| {
                if matches!(event, DockEvent::LayoutChanged) {
                    this.clamp_left_dock(window, cx);
                }
            },
        )
        .detach();
        // 监听 RepoStore 状态变化：同步 EditableDiff 与窗口标题。
        let repo_store_for_obs = self.repo_store.clone();
        cx.observe_in(&repo_store_for_obs, window, |this, store, window, cx| {
            let (diff_gen, diff_scope, path, rows, file_diff, binary_compare, branch, root) = {
                let s = store.read(cx);
                let (rows, file_diff, binary_compare) = match s.diff_scope {
                    crate::state::DiffScope::Uncommitted => (
                        s.uncommitted_diff.clone(),
                        s.uncommitted_file_diff.clone(),
                        s.uncommitted_binary_compare.clone(),
                    ),
                    crate::state::DiffScope::Unstaged => (
                        s.worktree_diff.clone(),
                        s.active_file_diff.clone(),
                        s.worktree_binary_compare.clone(),
                    ),
                    crate::state::DiffScope::Staged => (
                        s.staged_diff.clone(),
                        s.staged_file_diff.clone(),
                        s.staged_binary_compare.clone(),
                    ),
                };
                (
                    s.diff_generation,
                    s.diff_scope,
                    s.active_path.clone(),
                    rows,
                    file_diff,
                    binary_compare,
                    s.branch_name().to_string(),
                    s.root_key().to_string(),
                )
            };

            if !root.is_empty() {
                window.set_window_title(&window_title(&root, &branch));
            }

            if diff_gen != this.last_diff_gen || diff_scope != this.last_diff_scope {
                this.last_diff_gen = diff_gen;
                this.last_diff_scope = diff_scope;
                this.diff_view.update(cx, |diff, cx| {
                    let p = path.unwrap_or_default();
                    let r = rows.unwrap_or_else(|| Arc::new(Vec::new()));
                    diff.read_only = false;
                    diff.scope = diff_scope;
                    diff.viewing_staged = diff_scope == crate::state::DiffScope::Staged;
                    diff.load(p, r, file_diff);
                    diff.set_binary_compare(binary_compare);
                    cx.notify();
                });
            }

            // status / stash 变化时通知左栏与 NavRail 角标重渲染。
            // 文件树字形是在它自己的 render 里按 status_generation
            // 重建的，但没人 notify 它时 render 根本不会跑：外部
            // `git stash` 后 watcher 刷了 store，树上却仍挂着旧字形、
            // Stash 角标停在旧计数（实机复现）。这里按代数/计数变化
            // 精确通知，避免每次 store 变化都全量重绘。
            let (status_gen, stash_count) = {
                let s = store.read(cx);
                (s.status_generation, s.stashes.len())
            };
            if status_gen != this.last_status_gen || stash_count != this.last_stash_count {
                this.last_status_gen = status_gen;
                this.last_stash_count = stash_count;
                this.left_panel.update(cx, |_, cx| cx.notify());
                this.changes_panel.update(cx, |_, cx| cx.notify());
                if let Some(stash) = this.stash_panel.clone() {
                    stash.update(cx, |_, cx| cx.notify());
                }
                cx.notify();
            }

            // 历史、提交文件、Stash 预览、冲突文件与 Blame 仅在 generation 变化时按需同步，
            // 避免每帧重复 clone 大数据或覆盖用户选择。
            let (history_gen, commit_diffs_gen, stash_diff_gen, merge_gen, blame_gen) = {
                let s = store.read(cx);
                (
                    s.history_generation,
                    s.commit_diffs_generation,
                    s.stash_diff_generation,
                    s.merge_generation,
                    s.blame_generation,
                )
            };

            // 拓扑图/合并解决器只在**已经存在**时同步，绝不在这里构造。
            // 数据代数的变化一律由「先 ensure、后发起拉取」的动作产生
            //（`open_git_graph` / `OpenFileHistory` / `OpenMerge`），因此
            // 走到这里时面板必然已存在；`None` 只意味着用户还没打开过它，
            // 此时无事可做——`ensure_*` 会自己从 store 补齐当前状态。
            if history_gen != this.last_history_gen {
                this.last_history_gen = history_gen;
                if let Some(graph) = this.graph_view.clone() {
                    let history_page = store.read(cx).history_page.clone();
                    graph.update(cx, |view, cx| {
                        view.load_page(history_page, cx);
                        cx.notify();
                    });
                }
            }

            if commit_diffs_gen != this.last_commit_diffs_gen {
                this.last_commit_diffs_gen = commit_diffs_gen;
                if let Some(graph) = this.graph_view.clone() {
                    let (commit_diffs, commit_detail) = {
                        let s = store.read(cx);
                        (s.commit_diffs.to_vec(), s.commit_detail.clone())
                    };
                    graph.update(cx, |view, cx| {
                        view.load_commit_diffs(commit_diffs, cx);
                        view.load_commit_detail(commit_detail);
                        cx.notify();
                    });
                }
            }

            if stash_diff_gen != this.last_stash_diff_gen {
                this.last_stash_diff_gen = stash_diff_gen;
                let stash_diffs = store.read(cx).stash_diffs.clone();
                let (preview_path, preview_rows, preview_file_diff) =
                    build_stash_preview(&stash_diffs);
                this.diff_view.update(cx, |diff, cx| {
                    diff.read_only = true;
                    diff.scope = crate::state::DiffScope::Unstaged;
                    diff.viewing_staged = false;
                    diff.load(preview_path, Arc::new(preview_rows), preview_file_diff);
                    cx.notify();
                });
            }

            if merge_gen != this.last_merge_gen {
                this.last_merge_gen = merge_gen;
                if let Some(merge) = this.merge_view.clone() {
                    let (merge_file, ours_branch) = {
                        let s = store.read(cx);
                        let branch = s.branch_name();
                        let ours = (!branch.trim().is_empty()).then(|| branch.to_string());
                        (s.merge_file.clone(), ours)
                    };
                    merge.update(cx, |view, cx| {
                        match merge_file {
                            Some(file) => {
                                let same = view.file.as_ref().is_some_and(|f| f.path == file.path);
                                if !same {
                                    view.load(file);
                                } else {
                                    view.saving = false;
                                }
                                view.set_branch_labels(ours_branch, None);
                            }
                            None => view.clear(),
                        }
                        cx.notify();
                    });
                }
            }

            if blame_gen != this.last_blame_gen {
                this.last_blame_gen = blame_gen;
                let (blame_path, blame_lines) = {
                    let s = store.read(cx);
                    (s.blame_path.clone(), s.blame_lines.to_vec())
                };
                if this.tab_host.read(cx).active_path() == blame_path {
                    this.tab_host.update(cx, |host, cx| {
                        host.set_blame_lines(blame_lines, cx);
                    });
                }
            }

            // P1 dialogs sync their data from the store here. They show the
            // cached value on open and the refresh arrives asynchronously, so
            // without this they would keep showing the snapshot from the
            // moment they opened. Uses set_* rather than show_and_focus:
            // the latter clears whatever filter the user is typing.
            if let Some(popover) = this.branch_popover.clone() {
                if popover.read(cx).open {
                    let branches = store.read(cx).branches.clone();
                    popover.update(cx, |p, cx| {
                        p.set_branches(branches);
                        cx.notify();
                    });
                }
            }

            if let Some(dialog) = this.tag_dialog.clone() {
                if dialog.read(cx).open {
                    let tags = store.read(cx).tags.clone();
                    dialog.update(cx, |d, cx| {
                        d.set_tags(tags);
                        cx.notify();
                    });
                }
            }

            if let Some(dialog) = this.push_dialog.clone() {
                if dialog.read(cx).open {
                    let (remotes, preview, refreshed) = {
                        let s = store.read(cx);
                        (
                            s.remotes.clone(),
                            s.push_preview.as_ref().map(|p| (**p).clone()),
                            s.push_preview_refreshed,
                        )
                    };
                    dialog.update(cx, |d, cx| {
                        d.sync_remotes(remotes);
                        if let Some(p) = preview {
                            if d.selected_remote().is_none()
                                || d.selected_remote().as_deref() == Some(p.remote.as_str())
                            {
                                d.apply_preview(p, refreshed);
                            }
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();

        // 监听 RepoStore 命令日志与 Toast 事件。
        let repo_store = self.repo_store.clone();
        cx.subscribe_in(
            &repo_store,
            window,
            |this, _, event: &RepoEvent, window, cx| match event {
                RepoEvent::CommandFinished(outcome) => {
                    let outcome = outcome.clone();
                    // 状态栏失败文案只跟随**最近一条**命令的结果：失败才贴，
                    // 成功就清。此前按 `has_unseen_failure` 判定，失败后任何
                    // 一条后续命令（哪怕成功，如 Fetch）都会把上一条失败文案
                    // 重新贴回状态栏，看起来像新操作也失败了（审计小问题）。
                    // 失败记录本身仍留在底栏日志里，清的只是状态栏摘要与
                    // 未读标记。
                    let failure_summary = if outcome.success {
                        None
                    } else {
                        Some(if i18n::is_zh() {
                            format!("命令失败：{} (点击查看)", outcome.command)
                        } else {
                            format!("Command failed: {} (click to view)", outcome.command)
                        })
                    };
                    let succeeded = outcome.success;
                    this.bottom_bar.update(cx, |bar, cx| {
                        bar.record(outcome, cx);
                        if succeeded {
                            bar.log.mark_seen();
                        }
                    });
                    this.status_bar.update(cx, |sb, cx| {
                        if sb.last_failure != failure_summary {
                            sb.last_failure = failure_summary;
                            cx.notify();
                        }
                    });
                }
                RepoEvent::ConflictsDetected { source, paths } => {
                    // Pull 停在冲突态：弹冲突文件列表按提示解决，
                    // 而不是只留一条失败 Toast 让用户自己找文件。
                    let (source, paths) = (source.clone(), paths.clone());
                    this.open_conflict_dialog(source, paths, window, cx);
                }
                RepoEvent::MergeFailed(err) => {
                    let err = err.clone();
                    // 失败只可能来自「已经打开过解决器」的写回路径，
                    // 因此这里 `None` 等价于无事可做，不需要构造面板。
                    if let Some(merge) = this.merge_view.clone() {
                        merge.update(cx, |m, cx| {
                            m.fail_saving(err);
                            cx.notify();
                        });
                    }
                }
                RepoEvent::Toast(msg, kind) => {
                    let msg = msg.clone();
                    let kind = *kind;
                    this.toast_stack.update(cx, |stack, cx| {
                        stack.push(msg, kind, cx);
                        cx.notify();
                    });
                }
                RepoEvent::FilesRolledBack { restored, deleted } => {
                    // 回滚已落地：重载已打开文件、关闭已删文件 Tab、
                    // 清 Diff 草稿，旧 buffer 不得保存覆盖回滚结果。
                    // Git 状态与 Diff 刷新由写后 after_write 完成。
                    let restored = restored.clone();
                    let deleted = deleted.clone();
                    let mut all = restored.clone();
                    all.extend(deleted.iter().cloned());
                    this.diff_view.update(cx, |diff, cx| {
                        diff.discard_drafts_for(&all);
                        cx.notify();
                    });
                    this.tab_host.update(cx, |host, cx| {
                        host.reload_paths(&restored, window, cx);
                        host.discard_tabs(&deleted, cx);
                    });
                }
            },
        )
        .detach();

        // 监听 ChangesPanel 交互事件。
        let changes = self.changes_panel.clone();
        cx.subscribe_in(
            &changes,
            window,
            |this, _, event: &ChangesEvent, window, cx| {
                let store_entity = this.repo_store.clone();
                match event.clone() {
                    ChangesEvent::OpenDiff {
                        path,
                        staged,
                        is_untracked,
                    } => {
                        let handle = store_entity.update(cx, |s, _| {
                            s.diff_scope = if staged {
                                crate::state::DiffScope::Staged
                            } else {
                                crate::state::DiffScope::Unstaged
                            };
                            let _ = is_untracked;
                            StoreHandle::from_store(s)
                        });
                        // 未跟踪文件预览走只读 --no-index，不写 Index；
                        // 与已跟踪文件共用同一条刷新路径。
                        store_entity.update(cx, |_, cx| {
                            handle.refresh_diff(path, cx);
                        });
                        // Phase 4：Diff 是 TabHost 里的一页，切页 + 切中心面板。
                        this.tab_host.update(cx, |host, cx| {
                            host.show_diff(cx);
                        });
                        this.show_editor(window, cx);
                    }
                    ChangesEvent::OpenMerge { path } => {
                        this.open_merge_resolver(path, window, cx);
                    }
                    ChangesEvent::StagePaths(paths) => {
                        // 空列表不计数：stage_files 提前返回、无完成
                        // 回调扣减，计数会只涨不落卡住「处理中」。
                        if !paths.is_empty() {
                            let handle = StoreHandle::from_store(store_entity.read(cx));
                            store_entity.update(cx, |s, cx| {
                                s.pending_writes += 1;
                                handle.stage_files(paths, cx);
                            });
                        }
                    }
                    ChangesEvent::UnstagePaths(paths) => {
                        if !paths.is_empty() {
                            let handle = StoreHandle::from_store(store_entity.read(cx));
                            store_entity.update(cx, |s, cx| {
                                s.pending_writes += 1;
                                handle.unstage_files(paths, cx);
                            });
                        }
                    }
                    ChangesEvent::RollbackFiles(targets) => {
                        if !targets.is_empty() {
                            let handle = StoreHandle::from_store(store_entity.read(cx));
                            store_entity.update(cx, |s, cx| {
                                s.pending_writes += 1;
                                handle.rollback_files(targets, cx);
                            });
                        }
                    }
                    ChangesEvent::Commit {
                        message,
                        amend,
                        all,
                        push_after,
                    } => {
                        // 提交守卫在**进入写队列之前**完成（决策 #25 / #25b）。
                        //
                        // 放在这里的理由：`StoreHandle` 刻意不持有 `RepoStore`
                        // （会触发 GPUI 重入 abort），因此它读不到 `status`；而本处
                        // 在 `update` 闭包之外，可以安全 `read` 实体拿到最新状态。
                        //
                        // 三个提交入口（快捷键 / 菜单 / 面板按钮）最终都会汇到这条
                        // `ChangesEvent::Commit`，所以这里是唯一的收口点。
                        let blocked = store_entity.read(cx).ensure_commit_allowed(amend).err();
                        if let Some(_blocked) = blocked {
                            // 不进写队列，也不留一个注定失败的 git 子进程。
                            // 理由挂在 Commit 按钮的 Tooltip 上（与守卫同文案），
                            // 这里只把面板带到前台并聚焦，不再发 Toast 复述。
                            // 输入框内容保持原样，用户处理完冲突后可以直接再提交。
                            this.select_nav_item(NavRailItem::Changes, window, cx);
                            this.focus_changes_input(window, cx);
                            return;
                        }

                        let handle = StoreHandle::from_store(store_entity.read(cx));
                        store_entity.update(cx, |s, cx| {
                            s.pending_writes += 1;
                            if push_after {
                                handle.commit_and_push(message, all, cx);
                            } else {
                                handle.commit(message, amend, all, cx);
                            }
                        });
                        // 提交发起后同步清空输入框（若失败用户可从日志回看；成功由 RepoStore 清 draft）。
                        this.changes_panel.update(cx, |panel, cx| {
                            panel.set_message("", window, cx);
                            panel.amend = false;
                            panel.pre_amend_draft = None;
                        });
                    }
                    ChangesEvent::Push => this.run_sync(SyncAction::Push, cx),
                    ChangesEvent::Pull => this.run_sync(SyncAction::Pull, cx),
                    ChangesEvent::Fetch => this.run_sync(SyncAction::Fetch, cx),
                    ChangesEvent::AddToGitignore(path) => {
                        let handle = StoreHandle::from_store(store_entity.read(cx));
                        store_entity.update(cx, |s, cx| {
                            s.pending_writes += 1;
                            handle.add_to_gitignore(path.clone(), cx);
                        });
                    }
                    ChangesEvent::ContinueOperation => {
                        let handle = StoreHandle::from_store(store_entity.read(cx));
                        store_entity.update(cx, |s, cx| {
                            s.pending_writes += 1;
                            handle.continue_operation(cx);
                        });
                    }
                    ChangesEvent::AbortOperation => {
                        let handle = StoreHandle::from_store(store_entity.read(cx));
                        store_entity.update(cx, |s, cx| {
                            s.pending_writes += 1;
                            handle.abort_operation(cx);
                        });
                    }
                    ChangesEvent::MessageDraftChanged(draft) => {
                        store_entity.update(cx, |s, _| {
                            s.commit_draft = draft;
                        });
                    }
                    ChangesEvent::OpenAiSettings => {
                        this.open_ai_settings(window, cx);
                    }
                    ChangesEvent::StartAiReview => {
                        this.start_ai_review(window, cx);
                    }
                }
            },
        )
        .detach();

        // 监听 EditableDiff 交互事件。
        let diff_view = self.diff_view.clone();
        cx.subscribe(&diff_view, |this, _, event: &DiffEvent, cx| {
            let store_entity = this.repo_store.clone();
            let handle = StoreHandle::from_store(store_entity.read(cx));
            match event.clone() {
                DiffEvent::StageLines {
                    path,
                    old_lines,
                    new_lines,
                } => {
                    store_entity.update(cx, |s, cx| {
                        s.pending_writes += 1;
                        handle.stage_lines(path, old_lines, new_lines, cx);
                    });
                }
                DiffEvent::UnstageLines {
                    path,
                    old_lines,
                    new_lines,
                } => {
                    store_entity.update(cx, |s, cx| {
                        s.pending_writes += 1;
                        handle.unstage_lines(path, old_lines, new_lines, cx);
                    });
                }
                DiffEvent::DiscardLines {
                    path,
                    old_lines,
                    new_lines,
                    label,
                } => {
                    store_entity.update(cx, |s, cx| {
                        s.pending_writes += 1;
                        handle.discard_lines(path, old_lines, new_lines, label, cx);
                    });
                }
                DiffEvent::StageHunk { path, hunk_index } => {
                    store_entity.update(cx, |s, cx| {
                        s.pending_writes += 1;
                        handle.stage_hunk(path, hunk_index, cx);
                    });
                }
                DiffEvent::UnstageHunk { path, hunk_index } => {
                    store_entity.update(cx, |s, cx| {
                        s.pending_writes += 1;
                        handle.unstage_hunk(path, hunk_index, cx);
                    });
                }
                DiffEvent::DiscardHunk { path, hunk_index } => {
                    store_entity.update(cx, |s, cx| {
                        s.pending_writes += 1;
                        handle.discard_hunk(path, hunk_index, cx);
                    });
                }
                DiffEvent::SetDiffScope(scope) => {
                    store_entity.update(cx, |s, cx| {
                        s.diff_scope = scope;
                        cx.notify();
                    });
                }
                DiffEvent::BeginRightEdit { path } => {
                    // 读工作区原文作为编辑初值。
                    //
                    // 注意两个约束：
                    // 1. 仓库根必须在**进入 async 块之前**取出来 —— 在后台
                    //    线程里读 `Entity` 会要求 `Read` 不在 `Send` 边界外，
                    //    编译器会直接拒绝（`Weak<AppCell>` 不是 `Send`）。
                    // 2. 编辑器实体不在这里创建：订阅回调拿不到 `&mut Window`。
                    //    `EditableDiff::render` 会在发现「处于编辑态但没有
                    //    编辑器实体」时补建一个，那时窗口上下文是现成的。
                    let Some(root) = store_entity.read(cx).root().map(|p| p.to_path_buf()) else {
                        return;
                    };
                    // 超大文件不进 Diff 原地编辑：整读进编辑器会重演卡死。
                    if std::fs::metadata(root.join(&path))
                        .map(|m| flint_core::text::large_file::is_huge_file(m.len()))
                        .unwrap_or(false)
                    {
                        store_entity.update(cx, |_, cx| {
                            cx.emit(crate::state::RepoEvent::toast_warning(
                                "大文件只读，不支持在 Diff 中编辑".to_string(),
                            ));
                        });
                        return;
                    }
                    let path_bg = path.clone();
                    cx.spawn(async move |weak_this, cx| {
                        let decoded = cx
                            .background_executor()
                            .spawn(async move {
                                std::fs::read(root.join(&path_bg)).ok().map(|bytes| {
                                    let d =
                                        flint_core::text::encoding::detect_encoding(&bytes, None);
                                    (d.text, d.encoding, d.line_ending, d.has_bom)
                                })
                            })
                            .await;
                        let Some((text, encoding, line_ending, has_bom)) = decoded else {
                            return;
                        };
                        let _ = weak_this.update(cx, |wb, cx| {
                            wb.diff_view.update(cx, |diff, cx| {
                                // 用户可能在读盘期间切走了文件。
                                if diff.path == path {
                                    diff.set_edit_meta(encoding, line_ending, has_bom);
                                    diff.enter_edit_mode(text);
                                }
                                cx.notify();
                            });
                        });
                    })
                    .detach();
                }
                DiffEvent::RecomputeLiveDiff { path, content } => {
                    // 纯读重算，不进写队列：用户打字时每 200ms 触发一次，
                    // 若排队会与真正的写操作互相阻塞。
                    store_entity.update(cx, |_, cx| {
                        handle.recompute_live_diff(path, content, cx);
                    });
                }
                DiffEvent::SaveRightEdit {
                    path,
                    content,
                    encoding,
                    line_ending,
                    has_bom,
                } => {
                    this.diff_view.update(cx, |diff, cx| {
                        diff.exit_edit_mode();
                        cx.notify();
                    });
                    store_entity.update(cx, |s, cx| {
                        s.pending_writes += 1;
                        handle.save_worktree_text(
                            path,
                            content,
                            encoding,
                            line_ending,
                            has_bom,
                            cx,
                        );
                    });
                }
            }
        })
        .detach();

        // 监听 FileTreePanel 打开文件事件。
        let tree = self.left_panel.clone();
        cx.subscribe_in(
            &tree,
            window,
            |this, _, event: &FileTreeEvent, window, cx| match event {
                FileTreeEvent::OpenFile(path) => {
                    this.open_editor_path(path.clone(), window, cx);
                }
                FileTreeEvent::OpenMerge(path) => {
                    this.open_merge_resolver(path.clone(), window, cx);
                }
                FileTreeEvent::RequestCreate { parent, is_dir } => {
                    this.open_file_ops_create(parent.clone(), *is_dir, window, cx);
                }
                FileTreeEvent::RequestRename { path, is_dir } => {
                    this.open_file_ops_rename(path.clone(), *is_dir, window, cx);
                }
                FileTreeEvent::RequestDelete { path, is_dir } => {
                    this.open_file_ops_delete(path.clone(), *is_dir, window, cx);
                }
                FileTreeEvent::SelectOpenedFile => {
                    this.select_opened_file(window, cx);
                }
                FileTreeEvent::RevealInFileManager { path, is_dir: _ } => {
                    this.reveal_in_file_manager(path, cx);
                }
            },
        )
        .detach();

        // 监听 TabHost 激活标签页变化 -> 同步状态栏编码/EOL。
        let tabs = self.tab_host.clone();
        cx.subscribe_in(
            &tabs,
            window,
            |this, _, event: &TabHostEvent, window, cx| match event {
                // Cmd+Click 与 F12 走同一条路径：符号提取、候选面板、Toast
                // 全部共用，只是触发方式不同。
                TabHostEvent::GotoDefinitionAtCursor => {
                    this.goto_definition_requested = true;
                    cx.notify();
                }
                TabHostEvent::GotoDefinitionSymbol { symbol, path } => {
                    this.pending_goto_symbol = Some((symbol.clone(), path.clone()));
                    cx.notify();
                }
                TabHostEvent::ActiveTabChanged {
                    path,
                    encoding,
                    line_ending,
                    large_file,
                } => {
                    let active_file = path.clone();
                    // Tab 切换同步文件树高亮（展开祖先 + 滚进可见区，
                    // 不抢焦点，见 FileTreePanel::reveal_path）。
                    if let Some(path) = path {
                        this.left_panel.update(cx, |tree, cx| {
                            tree.reveal_path(path);
                            cx.notify();
                        });
                    }
                    this.status_bar.update(cx, |sb, cx| {
                        if sb.active_file != active_file {
                            sb.active_file = active_file;
                            cx.notify();
                        }
                    });
                    let enc = encoding.clone();
                    let eol = *line_ending;
                    let lf = *large_file;
                    this.repo_store.update(cx, |s, cx| {
                        s.active_encoding = enc;
                        s.active_line_ending = eol;
                        s.large_file_mode = lf;
                        cx.notify();
                    });
                }
                TabHostEvent::BlameNeeded(path) => {
                    let path = path.clone();
                    let store_entity = this.repo_store.clone();
                    let handle = StoreHandle::from_store(store_entity.read(cx));
                    store_entity.update(cx, |_, cx| {
                        handle.load_blame(path, cx);
                    });
                }
                TabHostEvent::CursorChanged(cursor) => {
                    let cursor = *cursor;
                    this.status_bar.update(cx, |sb, cx| {
                        if sb.cursor != cursor {
                            sb.cursor = cursor;
                            cx.notify();
                        }
                    });
                }
                TabHostEvent::BlameCommit(oid) => {
                    // 点击 Blame 行跳转：打开 Git Log 抽屉并定位该提交。
                    let oid = oid.clone();
                    this.nav_rail_active = NavRailItem::GitLog;
                    this.open_git_graph(window, cx);
                    if let Some(graph) = this.graph_view.clone() {
                        graph.update(cx, |view, cx| {
                            view.select_commit(oid.clone(), cx);
                            cx.notify();
                        });
                    }
                    let store_entity = this.repo_store.clone();
                    let handle = StoreHandle::from_store(store_entity.read(cx));
                    store_entity.update(cx, |_, cx| {
                        handle.load_commit_diffs(oid, cx);
                    });
                }
                TabHostEvent::Toast(msg, kind) => {
                    let msg = msg.clone();
                    let kind = *kind;
                    this.toast_stack.update(cx, |stack, cx| {
                        stack.push(msg, kind, cx);
                        cx.notify();
                    });
                }
                TabHostEvent::Welcome(action) => match action {
                    WelcomeAction::OpenFolder => this.open_repo_picker(cx),
                    WelcomeAction::QuickOpen => this.toggle_quick_open(window, cx),
                    WelcomeAction::FindInFiles => this.open_find_in_files(window, cx),
                    WelcomeAction::RecentFiles => this.open_recent_files(window, cx),
                    WelcomeAction::OpenRecentProject(path) => {
                        cx.emit(WorkbenchEvent::OpenRepo(path.clone()));
                    }
                },
            },
        )
        .detach();

        // 监听 StatusBar 点击事件。
        let sb = self.status_bar.clone();
        cx.subscribe_in(
            &sb,
            window,
            |this, _, event: &StatusBarEvent, window, cx| match event {
                StatusBarEvent::OpenBottomBar => {
                    if !(this.bottom_open && this.bottom_kind == BottomKind::CommandLog) {
                        this.toggle_bottom(window, cx);
                    }
                    this.bottom_bar.update(cx, |bar, cx| bar.mark_seen(cx));
                    this.status_bar.update(cx, |sb, cx| {
                        sb.last_failure = None;
                        cx.notify();
                    });
                }
                StatusBarEvent::ToggleTerminal => {
                    this.toggle_terminal(window, cx);
                }
                StatusBarEvent::UndoDiscard => {
                    this.perform_undo_discard(cx);
                }
                StatusBarEvent::ToggleLineEnding => {
                    this.tab_host.update(cx, |host, cx| {
                        host.toggle_active_eol(cx);
                    });
                }
                StatusBarEvent::ReopenEncoding(choice) => {
                    let choice = choice.clone();
                    this.tab_host.update(cx, |host, cx| {
                        host.reopen_active_encoding(choice, window, cx);
                    });
                }
                StatusBarEvent::ConvertEncoding(choice) => {
                    let choice = choice.clone();
                    this.tab_host.update(cx, |host, cx| {
                        host.convert_active_encoding(choice, cx);
                    });
                }
            },
        )
        .detach();
    }

    /// 异步打开文件并切到编辑器面板。
    pub fn open_editor_path(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.repo_store.read(cx).root().map(|p| p.to_path_buf()) else {
            return;
        };
        self.tab_host.update(cx, |host, cx| {
            host.open_path_in_window(path, root, true, window, cx);
        });
        self.show_editor(window, cx);
    }

    /// 打开指定冲突文件的三方合并解决器（变更面板、文件树与
    /// 「解决冲突…」菜单共用同一入口）。
    ///
    /// 顺序固定：先 ensure 拿到实体（构造期不碰 store），再发起异步
    /// 拉取，最后切面板。拉取完成后的 `merge_file` 同步走
    /// `bind_subscriptions` 里的 `merge_generation` 分支。
    pub fn open_merge_resolver(
        &mut self,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let merge = self.ensure_merge_view(window, cx);
        let store_entity = self.repo_store.clone();
        let handle = StoreHandle::from_store(store_entity.read(cx));
        store_entity.update(cx, |_, cx| {
            handle.load_merge_file(path, cx);
        });
        self.show_center_panel(CenterKind::Merge, merge.clone(), window, cx);
    }

    /// 跳转到光标处符号的定义（F12 / 未命中 hover 的 Cmd+Click）。
    ///
    /// 跳转路由自建（决策 #18 / #39 的实质）：取光标词 → 查本地
    /// 符号索引 → 单结果直跳、多结果开 `DefinitionPicker`。编辑器的
    /// `DefinitionProvider` 只负责 hover 下划线呈现，点击经
    /// `show_document` 钩子回到这里（见 `tabs::TabHost` 安装处），
    /// 不走编辑器只取 `locations.first()` 的内置跳转。
    fn goto_definition_at_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ctx_snapshot) = self.tab_host.read(cx).active_cursor_context(cx) else {
            return;
        };
        let Some(symbol) =
            crate::symbols_host::word_at(&ctx_snapshot.line_text, ctx_snapshot.character)
        else {
            // 光标不在标识符上：静默忽略。弹「没找到定义」在这里是噪音 ——
            // 用户在空白处按 F12 是常态。
            return;
        };
        self.goto_definition_for_symbol(symbol, ctx_snapshot.path, window, cx);
    }

    /// 按符号名跳转到定义（F12 / Cmd+Click / hover 点击共用）。
    ///
    /// 索引是**惰性构建**的（`symbols_host.rs`）：冷启动第一次跳转会先
    /// 发起后台解析并提示「索引构建中」，构建完成后自动补做本次跳转，
    /// 而不是报「未找到定义」的假否定。
    fn goto_definition_for_symbol(
        &mut self,
        symbol: String,
        current_file: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.repo_store.read(cx).root().is_none() {
            return;
        }
        let (ready, started) =
            self.ensure_symbols_index(window, cx, Some((symbol.clone(), current_file.clone())));
        if !ready {
            if started {
                // 构建是异步的：这一帧先如实告知，别让用户以为符号不存在。
                self.repo_store.update(cx, |_, cx| {
                    cx.emit(crate::state::RepoEvent::toast_info(
                        i18n::tr(
                            "Building symbol index; will jump when ready",
                            "符号索引构建中，完成后自动跳转",
                        )
                        .to_string(),
                    ));
                });
            }
            return;
        }

        let Some(host) = self.symbols_host.as_ref() else {
            return;
        };
        let query = host.goto_definition(&symbol, Some(&current_file));
        if !query.candidates.is_empty() {
            if query.candidates.len() == 1 {
                let loc = &query.candidates[0];
                let path = loc.file_path.clone();
                // `SymbolLocation.line` 是 0-based，而 `open_editor_at` 要
                // 1-based 行号（内核搜索契约），这里 +1 转换。
                let line = loc.line + 1;
                let col = loc.col_utf16;
                self.open_editor_at_utf16(path, line, col, window, cx);
                return;
            }
            // 多结果：开候选面板让用户选（决策 #39）。
            self.open_definition_picker(symbol, query.candidates, window, cx);
            return;
        }

        // 空结果要区分「索引还没好」与「确实没有」，否则冷启动后
        // 第一次跳转会看到假否定。
        let msg = if query.phase == crate::symbols_host::IndexPhase::Building {
            i18n::tr(
                "Building symbol index; retry shortly",
                "符号索引构建中，请稍后重试",
            )
        } else {
            i18n::tr("No definition found", "未找到定义")
        };
        self.repo_store.update(cx, |_, cx| {
            cx.emit(crate::state::RepoEvent::toast_warning(msg.to_string()));
        });
    }

    /// 确保符号索引已构建（或正在构建）。
    ///
    /// 返回 `(可直接查询, 本次发起了构建)`。`retry` 为构建完成后
    /// 要自动补做的跳转；hover 触发时传 `None`（只建索引不跳）。
    /// 文件列表复用文件树的 `git ls-files` 缓存，天然尊重
    /// `.gitignore`；未加载时退回同一条扫描，不另起 git 子进程。
    fn ensure_symbols_index(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        retry: Option<(String, String)>,
    ) -> (bool, bool) {
        let Some(root) = self.repo_store.read(cx).root().map(|p| p.to_path_buf()) else {
            return (false, false);
        };
        if self.symbols_host.is_none() {
            self.symbols_host = Some(crate::symbols_host::SymbolsHost::new(root.clone()));
            self.install_definition_context(cx);
        }
        let Some(host) = self.symbols_host.as_ref() else {
            return (false, false);
        };
        if host.phase() == crate::symbols_host::IndexPhase::Ready {
            return (true, false);
        }
        // 文件树未加载时不在 UI 线程同步扫仓：触发后台扫描，
        // 完成后重试（retry 意图保留在 symbols_poll_retry）。
        let files = {
            let tree = self.left_panel.read(cx);
            if tree.loaded && !tree.all_files.is_empty() {
                tree.all_files.clone()
            } else {
                let panel = self.left_panel.clone();
                let root_for_scan = root.clone();
                panel.update(cx, |tree, cx| tree.load_files_async(root_for_scan, cx));
                if retry.is_some() {
                    self.symbols_poll_retry = retry;
                }
                let weak = cx.weak_entity();
                cx.spawn_in(window, async move |this, cx| {
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(100))
                            .await;
                        let done = this.update_in(cx, |wb, window, cx| {
                            if wb.left_panel.read(cx).loaded {
                                let retry = wb.symbols_poll_retry.take();
                                wb.ensure_symbols_index(window, cx, retry);
                                true
                            } else {
                                false
                            }
                        });
                        match done {
                            Ok(true) | Err(_) => break,
                            Ok(false) => continue,
                        }
                    }
                    let _ = weak;
                })
                .detach();
                return (false, false);
            }
        };
        let Some(host) = self.symbols_host.as_mut() else {
            return (false, false);
        };
        let started = host.ensure_built(files);
        if host.phase() == crate::symbols_host::IndexPhase::Building {
            self.start_symbols_poll(window, cx, retry);
            (false, started)
        } else {
            (true, started)
        }
    }

    /// 把符号索引句柄注入 TabHost，供编辑器 hover 查询。
    ///
    /// 索引本体与 `symbols_host` 共享同一 `Arc`，hover、F12 与
    /// 文件变更增量更新看同一份数据。`on_index_needed` 在索引
    /// 未构建时由 hover 调用，触发惰性构建（不跳转、不提示）。
    fn install_definition_context(&mut self, cx: &mut Context<Self>) {
        let Some(host) = &self.symbols_host else {
            self.tab_host.update(cx, |host, cx| {
                host.set_definition_context(None, cx);
            });
            return;
        };
        let weak = cx.weak_entity();
        #[allow(clippy::type_complexity)]
        let on_index_needed: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new(move |window, app| {
            if let Some(wb) = weak.upgrade() {
                wb.update(app, |wb, cx| {
                    wb.ensure_symbols_index(window, cx, None);
                });
            }
        });
        let context = crate::workbench::tabs::DefinitionContext {
            index: host.index_handle(),
            root: host.root().to_path_buf(),
            on_index_needed: Some(on_index_needed),
        };
        self.tab_host.update(cx, |host, cx| {
            host.set_definition_context(Some(context), cx);
        });
    }

    /// 后台轮询符号索引构建状态，就绪后补做待跳转（若有）。
    ///
    /// 为什么需要它：`SymbolsHost::ensure_built` 只是**发起**构建，`phase`
    /// 会停在 `Building`，直到有人调 `poll_build()` 才推进到 `Ready`。
    /// 若不轮询，首次构建之后 `phase` 永久停在 `Building`，后续每次查不到
    /// 符号都会提示「构建中」而永远不会变成「未找到定义」——索引其实早就
    /// 建好了，只是没人去取结果。
    ///
    /// 用 `background_executor().timer()` 而不是 `std::thread::sleep`：
    /// 后者会占住一个系统线程且无法被 GPUI 取消。
    fn start_symbols_poll(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        retry: Option<(String, String)>,
    ) {
        if retry.is_some() {
            self.symbols_poll_retry = retry;
        }
        if self.symbols_polling {
            return;
        }
        self.symbols_polling = true;
        let task = cx.spawn_in(window, async move |this, cx| {
            loop {
                // 250ms 一轮：索引构建在中等仓库上是几百毫秒量级，
                // 更细的轮询没有收益，只会多占调度。
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;

                let done = this
                    .update_in(cx, |wb, window, cx| {
                        let Some(host) = wb.symbols_host.as_mut() else {
                            wb.symbols_polling = false;
                            wb.symbols_poll_retry = None;
                            return true;
                        };
                        let ready = host.poll_build().is_some()
                            || host.phase() != crate::symbols_host::IndexPhase::Building;
                        if ready {
                            wb.symbols_polling = false;
                            // 就绪：补做构建前那次跳转，不用用户再按一次。
                            if let Some((symbol, path)) = wb.symbols_poll_retry.take() {
                                wb.goto_definition_for_symbol(symbol, path, window, cx);
                            }
                        }
                        ready
                    })
                    .unwrap_or(true);
                if done {
                    break;
                }
            }
        });
        // 不 detach 到无主状态：任务随 Workbench 一起丢弃。
        self.symbols_poll_task = Some(task);
    }

    /// 多结果时打开候选面板。
    fn open_definition_picker(
        &mut self,
        symbol: String,
        candidates: Vec<flint_core::symbols::SymbolLocation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_overlays_except(OverlayKind::Definition, window, cx);
        let picker = self.ensure_definition_picker(window, cx);
        picker.update(cx, |p, cx| {
            // 用 show_and_focus 而不是 show：没有焦点，↑/↓/Enter/Esc 全部
            // 收不到（GPUI 只把键盘事件派发给持焦点的元素）。
            p.show_and_focus(symbol, candidates, window, cx);
        });
    }

    fn ensure_definition_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<crate::workbench::DefinitionPicker> {
        if let Some(existing) = &self.definition_picker {
            return existing.clone();
        }
        let picker = cx.new(|_cx| crate::workbench::DefinitionPicker::new());
        cx.subscribe_in(
            &picker,
            window,
            |this, _, event: &crate::workbench::DefinitionPickerEvent, window, cx| {
                if let crate::workbench::DefinitionPickerEvent::Jump(loc) = event {
                    // `SymbolLocation.line` 是 0-based，`open_editor_at_utf16` 要 1-based。
                    this.open_editor_at_utf16(
                        loc.file_path.clone(),
                        loc.line + 1,
                        loc.col_utf16,
                        window,
                        cx,
                    );
                }
            },
        )
        .detach();
        self.definition_picker = Some(picker.clone());
        picker
    }

    /// 定位当前 Hunk 并按 `stage` 派发已有的 `DiffEvent`。
    ///
    /// 暂存侧（`viewing_staged == true`）与工作区侧的语义相反：
    /// - 工作区：`ToggleStageHunk` 应「暂存」，`RollbackHunk` 应「回滚」；
    /// - 暂存区：`ToggleStageHunk` 应「取消暂存」，而「回滚已暂存内容」
    ///   不是一个安全的单独动作（要去改 index），因此不发事件。
    ///
    /// 这个方向判断必须在这里做而不是在 `EditableDiff` 里：视图知道
    /// `viewing_staged`，但它不该知道「回滚 index 是危险的」这种产品规则。
    fn diff_is_active_and_writable(&self, cx: &App) -> bool {
        if self.center_shown != CenterKind::Editor || !self.tab_host.read(cx).is_showing_diff() {
            return false;
        }
        let d = self.diff_view.read(cx);
        !d.read_only && !d.is_binary() && d.scope != crate::state::DiffScope::Uncommitted
    }

    fn dispatch_current_hunk(&mut self, cx: &mut Context<Self>, stage: bool) {
        if !self.diff_is_active_and_writable(cx) {
            return;
        }
        let (path, viewing_staged, hunk_index) = {
            let d = self.diff_view.read(cx);
            let Some(hunk) = d.current_hunk_index() else {
                // 当前行不在任何 Hunk 内：静默忽略而不是弹提示。
                // 用户按快捷键时位置不对是常态（刚打开文件、光标在头部）。
                return;
            };
            (d.path.clone(), d.viewing_staged, hunk)
        };
        if path.is_empty() {
            return;
        }

        let event = match (stage, viewing_staged) {
            (true, false) => DiffEvent::StageHunk { path, hunk_index },
            (true, true) => DiffEvent::UnstageHunk { path, hunk_index },
            (false, false) => DiffEvent::DiscardHunk { path, hunk_index },
            // 暂存侧不做「回滚」：那等于直接改 index，风险远超一次快捷键。
            (false, true) => return,
        };

        self.diff_view.update(cx, |d, cx| {
            d.dispatch(event, cx);
        });
    }

    /// 打开文件并跳转到指定行列（全局搜索用 UTF-8 字节列）。
    pub fn open_editor_at(
        &mut self,
        path: String,
        line_number: usize,
        column: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.repo_store.read(cx).root().is_none() {
            return;
        }
        self.tab_host.update(cx, |host, cx| {
            host.open_path_at(&path, line_number, column, window, cx);
        });
        self.show_editor(window, cx);
    }

    /// 打开文件并跳转到指定行列（符号定义跳转用 UTF-16 码元列）。
    pub fn open_editor_at_utf16(
        &mut self,
        path: String,
        line_number: usize,
        col_utf16: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.repo_store.read(cx).root().is_none() {
            return;
        }
        self.tab_host.update(cx, |host, cx| {
            host.open_path_at_utf16(&path, line_number, col_utf16, window, cx);
        });
        self.show_editor(window, cx);
    }

    /// 打开 Git Log 底部抽屉并确保历史已加载。
    ///
    /// 拓扑图挂在底部抽屉而不是替换中心编辑器：看历史时编辑上下文
    /// 不丢失，方向键选中提交后详情在抽屉右侧联动。
    pub fn open_git_graph(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 先 ensure 建实体。构造期不碰 store，因此下面的
        // `update` 不会与构造闭包形成嵌套重入。
        let graph = self.ensure_graph_view(window, cx);
        let branch_names: Vec<String> = self
            .repo_store
            .read(cx)
            .branches
            .iter()
            .map(|b| b.name.clone())
            .collect();
        let rev = graph.read(cx).branch_filter.clone();
        graph.update(cx, |view, cx| {
            view.set_file_filter(None);
            view.branches = branch_names;
            cx.notify();
        });
        let store_entity = self.repo_store.clone();
        let handle = StoreHandle::from_store(store_entity.read(cx));
        store_entity.update(cx, |_, cx| {
            handle.load_history_page(rev, 0, HISTORY_PAGE_SIZE, false, cx);
            handle.refresh_branches(cx);
            handle.refresh_stashes(cx);
        });
        self.show_bottom_graph(graph, window, cx);
    }

    /// 把拓扑图挂进底部抽屉并聚焦（方向键导航依赖焦点）。
    fn show_bottom_graph(
        &mut self,
        graph: Entity<GitGraphView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dock_area.update(cx, |area, cx| {
            area.set_dock(
                DockPlacement::Bottom,
                DockLayout::tabs()
                    .panel_view(Arc::new(PanelHandle::new(graph.clone())), cx)
                    .active_index(0),
                window,
                cx,
            );
            area.set_dock_size(DockPlacement::Bottom, GRAPH_DRAWER_HEIGHT, window, cx);
        });
        self.bottom_open = true;
        self.bottom_kind = BottomKind::Graph;
        if let Some(focus) = graph.read(cx).focus.clone() {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    /// 关闭底部抽屉。
    fn close_bottom_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.bottom_open {
            self.dock_area.update(cx, |area, cx| {
                area.remove_dock(DockPlacement::Bottom, window, cx);
            });
            self.bottom_open = false;
        }
        cx.notify();
    }

    fn perform_undo_discard(&mut self, cx: &mut Context<Self>) {
        let entry = self.repo_store.update(cx, |s, _| s.undo_ring.pop());
        let Some(entry) = entry else {
            return;
        };
        let handle = StoreHandle::from_store(self.repo_store.read(cx));
        self.repo_store.update(cx, |s, cx| {
            s.pending_writes += 1;
            handle.undo_discard(entry, cx);
        });
    }

    /// 装配三栏。
    ///
    /// 只装**首屏必可见**的四个面板，全部从 `self` 上取——不做参数传递是
    /// 刻意的：惰性化之后「装布局」与「已有哪些面板」必须严格一致，
    /// 若参数列表还留着一份实体，就多了一处可以传错的地方。
    ///
    /// 其余面板由各自的 `ensure_*` 惰性构造、被选中时才单面板挂载
    /// （`show_left_panel` / `show_center_panel`），不在首屏布局里。
    fn install_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let left_panel = self.left_panel.clone();
        let tab_host = self.tab_host.clone();

        self.dock_area.update(cx, |area, cx| {
            // 面板一律经 `PanelHandle` 包装后再交给 dock。
            //
            // `DockLayout::panel()` / `DockArea::add_panel()` 收裸 `Entity<P>`
            // 后直接 `Arc::new(panel)`，dock 侧就拿不到本 crate 的
            // `PanelHandle`，渲染只能回落到 `panel_name()` —— 结果是 Tab 上
            // 显示 `flint-changes` 这类内部注册名。`panel_view()` /
            // `add_panel_view()` 才是保留标题的注册路径。
            //
            // 左栏与中心都是**单面板组**：同一时刻只挂一个面板，切换
            // 面板时整体替换布局（`show_left_panel` / `show_center_panel`）。
            // 单面板 + `title_bar() -> false` 时 gpui-kit 不画分组条，
            // 效果图里不存在的那层 Dock tab 就此消失；面板自己的标题
            // 由面板内部的面板头承担。`set_dock` 保留被替换 dock 的
            // 尺寸与开关状态，用户拖过的栏宽不会因切面板丢失。
            //
            // 首屏左栏是文件树（NavRail 默认高亮 Files），中心是 TabHost；
            // Diff 是 TabHost 里的一页（Phase 4），40px TabBar 是唯一
            // Tab 条。拓扑图 / 合并解决器 / 全局搜索打开时替换中心
            // 单面板，不再与编辑器同组。
            area.set_dock(
                DockPlacement::Left,
                DockLayout::tabs()
                    .panel_view(Arc::new(PanelHandle::new(left_panel)), cx)
                    .active_index(0),
                window,
                cx,
            );
            area.set_dock_size(DockPlacement::Left, LEFT_DOCK_WIDTH, window, cx);

            area.set_center(
                DockLayout::tabs()
                    .panel_view(Arc::new(PanelHandle::new(tab_host)), cx)
                    .active_index(0),
                window,
                cx,
            );

            // 底栏 Git 日志默认不挂载：折叠的 Dock 仍会留一条 tab 条，
            // 与效果图首屏不一致。首次打开时由 `toggle_bottom` 挂载；
            // `bottom_bar` 实体本身照常构造（命令日志要持续累积）。
        });
    }

    /// 把左栏切换为指定面板（单面板组整体替换）。
    ///
    /// 面板实体始终活在 `Workbench` 字段里，移出布局不销毁状态；
    /// `set_dock` 保留栏宽与开关状态。已显示该面板且不强制时不重建，
    /// 避免无谓地让面板走一遍移除/挂载（焦点与滚动位置都可能受扰）。
    fn show_left_panel<P: Panel>(
        &mut self,
        item: NavRailItem,
        panel: Entity<P>,
        force: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reopen = !self.left_open;
        if !needs_rebuild(self.left_shown, item, force || reopen) {
            return;
        }
        self.left_open = true;
        self.left_shown = item;
        self.dock_area.update(cx, |area, cx| {
            area.set_dock(
                DockPlacement::Left,
                DockLayout::tabs()
                    .panel_view(Arc::new(PanelHandle::new(panel)), cx)
                    .active_index(0),
                window,
                cx,
            );
            if reopen {
                area.set_dock_size(DockPlacement::Left, LEFT_DOCK_WIDTH, window, cx);
            }
        });
    }

    /// 隐藏或恢复全部工具栏（左栏 + 底栏，对应 JetBrains `Cmd/Ctrl+Shift+F12`）。
    pub fn toggle_tool_windows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.left_open || self.bottom_open {
            if self.left_open {
                self.dock_area.update(cx, |area, cx| {
                    area.remove_dock(DockPlacement::Left, window, cx);
                });
                self.left_open = false;
            }
            self.close_bottom_drawer(window, cx);
            cx.notify();
            return;
        }
        self.restore_left_panel(window, cx);
        cx.notify();
    }

    /// 按 `left_shown` 恢复左栏面板（工具窗恢复与顶栏开关共用）。
    fn restore_left_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.left_shown {
            NavRailItem::Changes if self.effective_mode(cx).is_git() => {
                let panel = self.changes_panel.clone();
                self.show_left_panel(NavRailItem::Changes, panel, true, window, cx);
            }
            NavRailItem::Stash if self.effective_mode(cx).is_git() => {
                let stash = self.ensure_stash_panel(window, cx);
                self.show_left_panel(NavRailItem::Stash, stash, true, window, cx);
            }
            _ => {
                let panel = self.left_panel.clone();
                self.show_left_panel(NavRailItem::Files, panel, true, window, cx);
            }
        }
    }

    /// 顶栏侧栏开关：只收起 / 恢复左栏，不动底栏抽屉。
    fn toggle_left_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.left_open {
            self.dock_area.update(cx, |area, cx| {
                area.remove_dock(DockPlacement::Left, window, cx);
            });
            self.left_open = false;
        } else {
            self.restore_left_panel(window, cx);
        }
        cx.notify();
    }

    fn focus_changes_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = self.changes_panel.read(cx).message_input() {
            input.update(cx, |state, cx| {
                state.focus(window, cx);
            });
        }
    }

    /// 触发 Commit 快捷键（`Cmd/Ctrl+K` / `Cmd/Ctrl+Alt+K`）：
    /// - 若当前未打开 Changes/Commit 面板，先展开并聚焦提交输入框；
    /// - 已在 Changes 面板时直接尝试提交；条件未齐则聚焦输入框，
    ///   阻止原因常驻显示在面板内，不再发 Toast 复述同一句。
    fn handle_commit_shortcut(
        &mut self,
        push_after: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.effective_mode(cx).is_git() {
            self.select_nav_item(NavRailItem::Changes, window, cx);
            return;
        }
        let changes_visible = self.left_open && self.left_shown == NavRailItem::Changes;
        if !changes_visible {
            self.select_nav_item(NavRailItem::Changes, window, cx);
            self.focus_changes_input(window, cx);
            if !push_after {
                cx.notify();
                return;
            }
        }
        let blocked_reason = self
            .changes_panel
            .update(cx, |panel, cx| panel.try_commit(push_after, cx));
        if blocked_reason.is_some() {
            self.focus_changes_input(window, cx);
        }
        cx.notify();
    }

    /// 步进调整编辑器字号（并持久到设置，保证 Settings 面板同步）。
    fn step_editor_font(&mut self, delta: f32, window: &mut Window, cx: &mut Context<Self>) {
        let mut settings = AppSettings::load();
        let next = (settings.mono_font_size_px + delta).clamp(
            crate::workbench::settings::MONO_FONT_SIZE_MIN,
            crate::workbench::settings::MONO_FONT_SIZE_MAX,
        );
        if (next - settings.mono_font_size_px).abs() < f32::EPSILON {
            return;
        }
        settings.mono_font_size_px = next;
        let _ = settings.save();
        theme::set_font_sizes(settings.font_size_px, settings.mono_font_size_px);
        theme::apply_preference(cx, self.theme_preference, theme::system_dark(window));
        self.toast_stack.update(cx, |stack, cx| {
            stack.push(
                if i18n::is_zh() {
                    format!("编辑器字号：{}px", next as i32)
                } else {
                    format!("Editor font size: {}px", next as i32)
                },
                ToastKind::Info,
                cx,
            );
            cx.notify();
        });
        cx.notify();
    }

    /// 把中心切换为指定面板（单面板组整体替换）。
    fn show_center_panel<P: Panel>(
        &mut self,
        kind: CenterKind,
        panel: Entity<P>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !needs_rebuild(self.center_shown, kind, false) {
            return;
        }
        self.center_shown = kind;
        self.dock_area.update(cx, |area, cx| {
            area.set_center(
                DockLayout::tabs()
                    .panel_view(Arc::new(PanelHandle::new(panel)), cx)
                    .active_index(0),
                window,
                cx,
            );
        });
    }

    /// 切回编辑器（TabHost）。打开文件、看 Diff 等路径共用；
    /// 已在编辑器时不重建中心面板，不扰动焦点。
    ///
    /// 若当前高亮是 GitLog，说明中心正显示拓扑图；切回编辑器后
    /// 高亮必须回到左栏实际显示的面板，否则轨与左栏会对不上。
    fn show_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.nav_rail_active = nav_active_after_show_editor(self.nav_rail_active, self.left_shown);
        let tab_host = self.tab_host.clone();
        self.show_center_panel(CenterKind::Editor, tab_host, window, cx);
    }

    // -----------------------------------------------------------------------
    // 非首屏面板的惰性构造入口
    // -----------------------------------------------------------------------
    //
    // 四个 `ensure_*` 共享同一套「激活与焦点移交不变量」契约：
    //
    // - **防实体重入**：`cx.new` 的闭包内只建视图与订阅，不碰 `repo_store`。
    //   数据拉取（`history_page` / `stash_list` / `merge_file`）由调用方在
    //   `ensure_*` 返回之后发起，因此构造期不存在对同一实体的嵌套 `update`。
    // - **防重复订阅**：`cx.subscribe` 只在这里注册一次，`ensure_*` 的
    //   `if let Some(existing)` 早返回保证它不会被二次执行。
    // - **幂等**：重复调用返回同一个实体，绝不重建。

    /// 取（必要时构造）拓扑图。挂载由调用方经 `show_center_panel` 做。
    fn ensure_graph_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<GitGraphView> {
        if let Some(existing) = &self.graph_view {
            return existing.clone();
        }
        let view = cx.new(|cx| GitGraphView::with_window(window, cx));

        // 订阅：选中提交 → 拉 commit_diffs；加载更多 → 追加一页。
        //
        // 用 `subscribe_in` 而非 `subscribe`：`TagAt` 需要打开标签弹窗，
        // 而弹窗构造与 `show_and_focus` 都要 `&mut Window`。`subscribe` 的
        // 闭包签名不含 window，硬用会导致「borrowed data escapes」。
        cx.subscribe_in(
            &view,
            window,
            |this, _, event: &GitGraphEvent, window, cx| match event {
                GitGraphEvent::SelectCommit(oid) => {
                    let oid = oid.clone();
                    let store_entity = this.repo_store.clone();
                    let handle = StoreHandle::from_store(store_entity.read(cx));
                    store_entity.update(cx, |_, cx| {
                        handle.load_commit_diffs(oid, cx);
                    });
                }
                GitGraphEvent::LoadMore => {
                    let store_entity = this.repo_store.clone();
                    let handle = StoreHandle::from_store(store_entity.read(cx));
                    this.history_limit = this.history_limit.saturating_add(HISTORY_PAGE_SIZE);
                    let (skip, filter, rev) = match &this.graph_view {
                        Some(g) => {
                            let g = g.read(cx);
                            (
                                g.page.rows.len(),
                                g.file_filter().map(str::to_string),
                                g.branch_filter.clone(),
                            )
                        }
                        None => (0, None, None),
                    };
                    let limit = HISTORY_PAGE_SIZE;
                    store_entity.update(cx, |_, cx| match filter {
                        Some(path) => handle.load_file_history(path, skip, limit, true, cx),
                        None => handle.load_history_page(rev, skip, limit, true, cx),
                    });
                }
                // 右键菜单的提交级操作。视图只发「请求」，落地在这里 ——
                // GitGraphView 不持有 RepoStore，也不该知道写队列的存在。
                GitGraphEvent::CherryPick(oid) => {
                    let oid = oid.clone();
                    let store_entity = this.repo_store.clone();
                    let handle = StoreHandle::from_store(store_entity.read(cx));
                    store_entity.update(cx, |s, cx| {
                        s.pending_writes += 1;
                        handle.cherry_pick(oid, cx);
                    });
                }
                GitGraphEvent::Revert { oid, is_merge } => {
                    let (oid, is_merge) = (oid.clone(), *is_merge);
                    let store_entity = this.repo_store.clone();
                    let handle = StoreHandle::from_store(store_entity.read(cx));
                    store_entity.update(cx, |s, cx| {
                        s.pending_writes += 1;
                        handle.revert_commit(oid, is_merge, cx);
                    });
                }
                GitGraphEvent::Reset { oid, mode } => {
                    let (oid, mode) = (oid.clone(), *mode);
                    let store_entity = this.repo_store.clone();
                    let handle = StoreHandle::from_store(store_entity.read(cx));
                    store_entity.update(cx, |s, cx| {
                        s.pending_writes += 1;
                        handle.reset_to_commit(oid, mode, cx);
                    });
                }
                GitGraphEvent::BranchFilter(rev) => {
                    let rev = rev.clone();
                    this.history_limit = HISTORY_PAGE_SIZE;
                    let store_entity = this.repo_store.clone();
                    let handle = StoreHandle::from_store(store_entity.read(cx));
                    store_entity.update(cx, |_, cx| {
                        handle.load_history_page(rev, 0, HISTORY_PAGE_SIZE, false, cx);
                    });
                }
                GitGraphEvent::Refresh => {
                    this.history_limit = HISTORY_PAGE_SIZE;
                    let (filter, rev) = match &this.graph_view {
                        Some(g) => {
                            let g = g.read(cx);
                            (g.file_filter().map(str::to_string), g.branch_filter.clone())
                        }
                        None => (None, None),
                    };
                    let store_entity = this.repo_store.clone();
                    let handle = StoreHandle::from_store(store_entity.read(cx));
                    store_entity.update(cx, |_, cx| match filter {
                        Some(path) => {
                            handle.load_file_history(path, 0, HISTORY_PAGE_SIZE, false, cx)
                        }
                        None => handle.load_history_page(rev, 0, HISTORY_PAGE_SIZE, false, cx),
                    });
                }
                GitGraphEvent::TagAt(oid) => {
                    // 在该提交上建标签：复用 TagDialog，但把目标提交记下来，
                    // 避免用户建出来的是 HEAD 而不是他右键的那个提交。
                    let oid = oid.clone();
                    this.tag_target_oid = Some(oid);
                    this.open_tag_dialog(window, cx);
                }
            },
        )
        .detach();

        self.graph_view = Some(view.clone());
        view
    }

    /// 取（必要时构造）合并解决器。挂载由调用方经 `show_center_panel` 做。
    fn ensure_merge_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<MergeView> {
        if let Some(existing) = &self.merge_view {
            return existing.clone();
        }
        let view = cx.new(MergeView::with_context);

        cx.subscribe_in(
            &view,
            window,
            |this, _, event: &MergeViewEvent, window, cx| {
                let store_entity = this.repo_store.clone();
                let handle = StoreHandle::from_store(store_entity.read(cx));
                match event.clone() {
                    MergeViewEvent::Resolve { path, content } => {
                        store_entity.update(cx, |s, cx| {
                            s.pending_writes += 1;
                            handle.resolve_merge_file(path, content, cx);
                        });
                    }
                    MergeViewEvent::ResolveBinary { path, accept_ours } => {
                        store_entity.update(cx, |s, cx| {
                            s.pending_writes += 1;
                            handle.resolve_binary_merge(path, accept_ours, cx);
                        });
                    }
                    MergeViewEvent::Close => {
                        this.show_editor(window, cx);
                        window.focus(&this.focus, cx);
                        cx.notify();
                    }
                }
            },
        )
        .detach();

        self.merge_view = Some(view.clone());
        view
    }

    /// 取（必要时构造）Stash 面板。挂载由调用方经 `show_left_panel` 做。
    fn ensure_stash_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<StashPanel> {
        if let Some(existing) = &self.stash_panel {
            return existing.clone();
        }
        // 构造闭包只拿 `repo_store` 的克隆用于渲染读取，不发起任何拉取。
        let repo_store = self.repo_store.clone();
        let view = cx.new(|cx| StashPanel::with_window(repo_store, window, cx));

        cx.subscribe_in(&view, window, |this, _, event: &StashEvent, window, cx| {
            let store_entity = this.repo_store.clone();
            let handle = StoreHandle::from_store(store_entity.read(cx));
            match event.clone() {
                StashEvent::Refresh => {
                    store_entity.update(cx, |_, cx| handle.refresh_stashes(cx));
                }
                StashEvent::Create {
                    message,
                    include_untracked,
                } => {
                    store_entity.update(cx, |s, cx| {
                        s.pending_writes += 1;
                        handle.create_stash(message, include_untracked, cx);
                    });
                }
                StashEvent::Preview(index) => {
                    store_entity.update(cx, |_, cx| handle.load_stash_diff(index, cx));
                    // Phase 4：Diff 是 TabHost 里的一页，切页 + 切中心面板。
                    this.tab_host.update(cx, |host, cx| {
                        host.show_diff(cx);
                    });
                    this.show_editor(window, cx);
                }
                StashEvent::Apply { index, pop } => {
                    store_entity.update(cx, |s, cx| {
                        s.pending_writes += 1;
                        handle.apply_stash(index, pop, cx);
                    });
                }
                StashEvent::Drop(index) => {
                    store_entity.update(cx, |s, cx| {
                        s.pending_writes += 1;
                        handle.drop_stash(index, cx);
                    });
                }
            }
        })
        .detach();

        self.stash_panel = Some(view.clone());
        view
    }

    /// 语言切换后通知全部已构造的面板与弹窗重渲染。
    ///
    /// 面板是独立实体，根视图 `cx.notify` 不保证子实体重渲染，
    /// 因此逐个通知；未构造的惰性面板构造时自然按当前语言渲染。
    fn notify_all_panels(&mut self, cx: &mut Context<Self>) {
        fn notify<T: 'static>(entity: &Entity<T>, cx: &mut App) {
            entity.update(cx, |_, cx| cx.notify());
        }
        notify(&self.left_panel, cx);
        notify(&self.changes_panel, cx);
        notify(&self.bottom_bar, cx);
        notify(&self.tab_host, cx);
        notify(&self.diff_view, cx);
        notify(&self.status_bar, cx);
        if let Some(entity) = &self.graph_view {
            notify(entity, cx);
        }
        if let Some(entity) = &self.merge_view {
            notify(entity, cx);
        }
        if let Some(entity) = &self.stash_panel {
            notify(entity, cx);
        }
        if let Some(entity) = &self.settings_modal {
            notify(entity, cx);
        }
        if let Some(entity) = &self.quick_open {
            notify(entity, cx);
        }
        if let Some(entity) = &self.command_palette {
            notify(entity, cx);
        }
        if let Some(entity) = &self.branch_popover {
            notify(entity, cx);
        }
        if let Some(entity) = &self.file_ops_dialog {
            notify(entity, cx);
        }
        if let Some(entity) = &self.ai_review_modal {
            notify(entity, cx);
        }
        if let Some(entity) = &self.branch_compare {
            notify(entity, cx);
        }
        if let Some(entity) = &self.tag_dialog {
            notify(entity, cx);
        }
        if let Some(entity) = &self.push_dialog {
            notify(entity, cx);
        }
        if let Some(entity) = &self.recent_files {
            notify(entity, cx);
        }
        if let Some(entity) = &self.find_in_files {
            notify(entity, cx);
        }
        if let Some(entity) = &self.find_results {
            notify(entity, cx);
        }
        if let Some(entity) = &self.definition_picker {
            notify(entity, cx);
        }
        if let Some(entity) = &self.terminal_panel {
            notify(entity, cx);
        }
        cx.notify();
    }

    /// 取（必要时构造）设置模态窗。
    ///
    /// 与 `ensure_branch_popover` 同一套惰性契约：首次点 Settings（⌘,）
    /// 时才构造；重复调用返回同一实体，绝不重建（重建会丢焦点往返状态）。
    /// 模态窗**不是** Dock 面板，不 `add_panel_view`、不进左栏；
    /// 打开 / 关闭由 `open_settings` 经 `show_and_focus` /
    /// `hide_and_restore` 控制，挂载走 `render` 里 `Modal::Settings`
    /// 的顶层遮罩。设置改动即保存（`settings.json`），事件由这里订阅
    /// 后应用到主题与字号。
    fn ensure_settings_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<SettingsModal> {
        if let Some(existing) = &self.settings_modal {
            return existing.clone();
        }
        let view = cx.new(|cx| SettingsModal::with_window(window, cx));

        cx.subscribe_in(
            &view,
            window,
            |this, _, event: &SettingsEvent, window, cx| {
                match event.clone() {
                    SettingsEvent::ThemeChanged(preference) => {
                        // 偏好变更：记下新偏好、重应用主题、重订阅系统外观
                        //（订阅闭包捕获的是旧偏好，不重订阅会一直跟旧值走——
                        // 见 `subscribe_system_appearance` 的注释）。
                        this.theme_preference = preference;
                        theme::install_with_preference(cx, preference, theme::system_dark(window));
                        this.subscribe_system_appearance(window, cx);
                    }
                    SettingsEvent::FontSizeChanged { ui, mono } => {
                        theme::set_font_sizes(ui, mono);
                        theme::apply_preference(
                            cx,
                            this.theme_preference,
                            theme::system_dark(window),
                        );
                    }
                    SettingsEvent::SyncArrowStyleChanged(style) => {
                        crate::workbench::settings::set_sync_arrow_style(style);
                        this.notify_all_panels(cx);
                        cx.refresh_windows();
                    }
                    SettingsEvent::MergeAcceptStyleChanged(style) => {
                        crate::workbench::settings::set_merge_accept_style(style);
                        this.notify_all_panels(cx);
                        cx.refresh_windows();
                    }
                    SettingsEvent::GlassChanged(glass) => {
                        theme::set_glass(glass);
                        // 组件主题 chrome 色的 alpha 随毛玻璃开关
                        // 变化，指纹含 glass 位，重应用才生效。
                        theme::apply_theme(cx, theme::current_variant());
                        let appearance = if glass {
                            WindowBackgroundAppearance::Blurred
                        } else {
                            WindowBackgroundAppearance::Opaque
                        };
                        for handle in cx.windows() {
                            let _ = handle.update(cx, |_, window, _| {
                                window.set_background_appearance(appearance);
                            });
                        }
                        this.notify_all_panels(cx);
                        cx.refresh_windows();
                    }
                    SettingsEvent::LanguageChanged(language) => {
                        // 全局语言已由设置模态窗更新；这里重建原生
                        // 菜单（macOS）并通知全部已构造面板重渲染，
                        // 使切换即时生效、无需重启。
                        i18n::set_current(language);
                        menus::install(cx);
                        this.notify_all_panels(cx);
                        cx.refresh_windows();
                    }
                }
            },
        )
        .detach();

        self.settings_modal = Some(view.clone());
        view
    }

    /// 远程同步动作的统一入口（顶栏按钮 / 变更面板 / 快捷键共用）。
    ///
    /// 防重复：已有同步在飞时直接拒绝并提示，不进写队列、不计数
    /// ——联网命令重复排队只会把同一动作执行两遍。开始标记在
    /// 实体更新内用 `try_begin_sync` 置位，完成时由
    /// `spawn_logged_write_sync` 清除（成功失败都清）。
    fn run_sync(&mut self, action: SyncAction, cx: &mut Context<Self>) {
        let kind = match action {
            SyncAction::Fetch => SyncKind::Fetch,
            SyncAction::Pull => SyncKind::Pull,
            SyncAction::Push => SyncKind::Push,
        };
        let store_entity = self.repo_store.clone();
        let handle = StoreHandle::from_store(store_entity.read(cx));
        let mut busy: Option<SyncKind> = None;
        store_entity.update(cx, |s, cx| {
            if !s.try_begin_sync(kind) {
                busy = s.sync_in_flight;
                return;
            }
            s.pending_writes += 1;
            match action {
                SyncAction::Fetch => handle.fetch(cx),
                SyncAction::Pull => handle.pull(AppSettings::load().pull_strategy, cx),
                SyncAction::Push => handle.push(false, cx),
            }
            cx.notify();
        });
        if let Some(running) = busy {
            self.toast_stack.update(cx, |stack, cx| {
                stack.push(
                    if i18n::is_zh() {
                        format!("{} 正在进行中，请等它完成", running.label())
                    } else {
                        format!("{} is already running", running.label())
                    },
                    ToastKind::Warning,
                    cx,
                );
                cx.notify();
            });
        }
        cx.notify();
    }

    /// 打开仓库目录选择器（顶部栏项目名点击 / OpenRepo 动作共用）。
    /// 展开 / 收起顶部栏项目下拉菜单。展开时先关其它小型下拉
    /// 并刷新最近项目快照（`windows.json` 由各窗口合并写入，
    /// 展开瞬间读到的才是最新顺序）。
    fn toggle_project_menu(&mut self, cx: &mut Context<Self>) {
        if self.project_menu_open {
            self.project_menu_open = false;
        } else {
            self.close_dropdown_menus(cx);
            self.project_menu_recent = SessionStore::new(crate::ui_kit::app_data_dir())
                .load_windows()
                .recent_repos;
            self.project_menu_open = true;
        }
        cx.notify();
    }

    /// 打开仓库目录选择器（项目菜单 Open… / OpenRepo 动作共用）。
    fn open_repo_picker(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(SharedString::from(i18n::tr(
                "Choose a Git repository directory",
                "选择 Git 仓库目录",
            ))),
        });
        let store = self.repo_store.downgrade();
        cx.spawn(async move |this, cx| match rx.await {
            Ok(Ok(Some(paths))) => {
                if let Some(dir) = paths.into_iter().next() {
                    let _ = this.update(cx, |_, cx| {
                        cx.emit(WorkbenchEvent::OpenRepo(dir));
                    });
                }
            }
            Ok(Ok(None)) => {}
            Ok(Err(err)) => {
                let msg = path_picker_failure_message(&err.to_string());
                let _ = store.update(cx, |s, cx| s.toast_with(msg, ToastKind::Error, cx));
            }
            Err(err) => {
                let msg = path_picker_failure_message(&err.to_string());
                let _ = store.update(cx, |s, cx| s.toast_with(msg, ToastKind::Error, cx));
            }
        })
        .detach();
    }

    /// 打开设置模态窗（NavRail 底部 Settings 图标 / `⌘,` / 菜单“设置…”）。
    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays_except(OverlayKind::Settings, window, cx);
        let modal = self.ensure_settings_modal(window, cx);
        modal.update(cx, |m, cx| {
            m.show_and_focus(window, cx);
        });
        cx.notify();
    }

    /// 打开设置模态并直达 AI 区（未配置档案时 AI 生成入口的引导）。
    fn open_ai_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays_except(OverlayKind::Settings, window, cx);
        let modal = self.ensure_settings_modal(window, cx);
        modal.update(cx, |m, cx| {
            m.show_ai_and_focus(window, cx);
        });
        cx.notify();
    }

    /// 取（必要时构造）Quick Open 弹窗。
    ///
    /// 弹窗互斥：打开 `keep` 之前先关掉其它所有模态浮层与小型
    /// 下拉。每个 `open_*` 入口都必须先调用本方法——互斥靠入口
    /// 收口，而不是靠渲染时只画一层（状态里留着两个 `open`，
    /// 关掉上层后下层会突然冒出来）。
    ///
    /// 关闭走各自的 `hide_and_restore`（恢复打开前焦点），随后新
    /// 浮层的 `show_and_focus` 再捕获当前焦点，焦点往返链不断。
    fn close_overlays_except(
        &mut self,
        keep: OverlayKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        macro_rules! close {
            ($kind:expr, $field:ident) => {
                if keep != $kind {
                    if let Some(modal) = self.$field.clone().filter(|m| m.read(cx).open) {
                        modal.update(cx, |m, cx| {
                            m.hide_and_restore(window, cx);
                            cx.notify();
                        });
                    }
                }
            };
        }
        close!(OverlayKind::QuickOpen, quick_open);
        close!(OverlayKind::CommandPalette, command_palette);
        close!(OverlayKind::Branch, branch_popover);
        if keep != OverlayKind::AiReview {
            if let Some(modal) = self.ai_review_modal.clone().filter(|m| m.read(cx).open) {
                self.cancel_ai_review();
                modal.update(cx, |m, cx| {
                    m.hide_and_restore(window, cx);
                    cx.notify();
                });
            }
        }
        close!(OverlayKind::BranchCompare, branch_compare);
        close!(OverlayKind::Tag, tag_dialog);
        close!(OverlayKind::Push, push_dialog);
        close!(OverlayKind::RecentFiles, recent_files);
        close!(OverlayKind::Definition, definition_picker);
        close!(OverlayKind::Settings, settings_modal);
        close!(OverlayKind::FileOps, file_ops_dialog);
        close!(OverlayKind::FindInFiles, find_in_files);
        close!(OverlayKind::Conflicts, conflict_dialog);
        self.close_dropdown_menus(cx);
    }

    /// 全局 Esc：关闭最上层浮层，返回是否已消费。
    ///
    /// 弹窗卡片自己的 `on_key_down` 只在焦点位于卡片内时触发；点击
    /// 列表行、遮罩或编辑器后焦点离开卡片，Esc 就无人响应。因此根节点
    /// 兜底：按键冒泡到根节点时按挂载逆序（后挂的在上层）只关一层。
    /// 确认态（删除/推送/强推）先取消确认、不关弹窗，与卡片内 Esc 一致。
    /// 无浮层打开时返回 `false`，不消费按键，编辑器等组件的 Esc 不受影响。
    fn dismiss_topmost_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        macro_rules! dismiss {
            ($field:ident) => {
                if let Some(modal) = self.$field.clone().filter(|m| m.read(cx).open) {
                    modal.update(cx, |m, cx| {
                        m.hide_and_restore(window, cx);
                        cx.notify();
                    });
                    cx.notify();
                    return true;
                }
            };
        }
        // 回滚确认框是危险操作模态，Esc 先取消它（安全默认）。
        let cancelled_rollback = self.changes_panel.update(cx, |panel, cx| {
            let was_open = panel.pending_rollback.is_some();
            if was_open {
                panel.cancel_rollback(cx);
            }
            was_open
        });
        if cancelled_rollback {
            cx.notify();
            return true;
        }
        dismiss!(conflict_dialog);
        dismiss!(find_in_files);
        if let Some(modal) = self.ai_review_modal.clone().filter(|m| m.read(cx).open) {
            self.cancel_ai_review();
            modal.update(cx, |m, cx| {
                m.hide_and_restore(window, cx);
                cx.notify();
            });
            cx.notify();
            return true;
        }
        dismiss!(branch_compare);
        dismiss!(file_ops_dialog);
        dismiss!(settings_modal);
        dismiss!(definition_picker);
        dismiss!(recent_files);
        if let Some(modal) = self.push_dialog.clone().filter(|m| m.read(cx).open) {
            modal.update(cx, |m, cx| {
                if m.force_prompt().is_some() {
                    m.cancel_force();
                } else {
                    m.hide_and_restore(window, cx);
                }
                cx.notify();
            });
            cx.notify();
            return true;
        }
        if let Some(modal) = self.tag_dialog.clone().filter(|m| m.read(cx).open) {
            modal.update(cx, |m, cx| {
                if m.confirm_prompt().is_some() {
                    m.cancel_intent();
                    m.focus_input(window, cx);
                } else {
                    m.hide_and_restore(window, cx);
                }
                cx.notify();
            });
            cx.notify();
            return true;
        }
        if let Some(modal) = self.branch_popover.clone().filter(|m| m.read(cx).open) {
            modal.update(cx, |m, cx| {
                if m.confirm_prompt().is_some() {
                    m.cancel_intent();
                    m.focus_input(window, cx);
                } else {
                    m.hide_and_restore(window, cx);
                }
                cx.notify();
            });
            cx.notify();
            return true;
        }
        dismiss!(command_palette);
        dismiss!(quick_open);
        // 小型下拉：项目菜单、提交历史弹出层、编码菜单与 Diff 范围菜单。
        if self.project_menu_open {
            self.project_menu_open = false;
            cx.notify();
            return true;
        }
        let closed_history = self.changes_panel.update(cx, |panel, cx| {
            let closed = panel.close_history();
            if closed {
                cx.notify();
            }
            closed
        });
        if closed_history {
            return true;
        }
        let closed_encoding = self.status_bar.update(cx, |bar, cx| {
            let closed = bar.close_encoding_menu();
            if closed {
                cx.notify();
            }
            closed
        });
        if closed_encoding {
            return true;
        }
        let tab_host = self.tab_host.clone();
        tab_host.update(cx, |host, cx| host.close_diff_scope_menu(cx))
    }

    /// 点击浮层外部时关闭小型下拉（项目菜单 / 提交历史 /
    /// 编码 / Diff 范围菜单）。弹窗类浮层由各自遮罩的点击关闭，
    /// 不在此处理。各下拉的切换按钮与面板自身都拦 `mouse_down`
    /// 冒泡，点到它们不会走到这里。
    fn close_dropdown_menus(&mut self, cx: &mut Context<Self>) {
        let closed_project = self.project_menu_open;
        self.project_menu_open = false;
        let closed_history = self.changes_panel.update(cx, |panel, cx| {
            let closed = panel.close_history();
            if closed {
                cx.notify();
            }
            closed
        });
        let closed_encoding = self.status_bar.update(cx, |bar, cx| {
            let closed = bar.close_encoding_menu();
            if closed {
                cx.notify();
            }
            closed
        });
        let tab_host = self.tab_host.clone();
        let closed_scope = tab_host.update(cx, |host, cx| host.close_diff_scope_menu(cx));
        if closed_project || closed_history || closed_encoding || closed_scope {
            cx.notify();
        }
    }

    /// 把左栏宽度钳回 `[LEFT_DOCK_MIN_WIDTH, LEFT_DOCK_MAX_WIDTH]`
    /// （小窗口再按窗宽一半收紧，见 `clamp_left_dock_width`）。
    ///
    /// 拖拽分隔条时 Dock 组件按指针直接改尺寸、不发布局事件，
    /// 因此根节点 `mouse_move` 里实时钳制；拖拽结束与窗口缩放后
    /// 的布局事件再兜底一次。宽度已在区间内时不写、不通知。
    fn clamp_left_dock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.left_open {
            return;
        }
        let window_width = window.bounds().size.width;
        self.dock_area.update(cx, |area, cx| {
            let Some(width) = area.dock_size(DockPlacement::Left) else {
                return;
            };
            let clamped = clamp_left_dock_width(width, window_width);
            if clamped != width {
                area.set_dock_size(DockPlacement::Left, clamped, window, cx);
            }
        });
    }

    /// 构造全局搜索模态框（`Cmd+Shift+F`）。
    ///
    /// 居中大模态框：左侧分组结果、右侧上下文预览；Enter 打开
    /// 文件并把整批结果钉到底部 Find 工具窗逐条遍历，不再整屏
    /// 盖住编辑器。
    fn ensure_find_in_files(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<FindInFilesPanel> {
        if let Some(existing) = &self.find_in_files {
            return existing.clone();
        }
        let panel = cx.new(|cx| FindInFilesPanel::with_window(window, cx));

        cx.subscribe_in(
            &panel,
            window,
            |this, panel, event: &FindInFilesEvent, window, cx| match event {
                FindInFilesEvent::OpenMatch {
                    path,
                    line_number,
                    column,
                    matches,
                    active_index,
                    query,
                } => {
                    panel.update(cx, |p, cx| {
                        p.hide();
                        cx.notify();
                    });
                    this.nav_rail_active = this.left_shown;
                    let results = this.ensure_find_results(window, cx);
                    results.update(cx, |r, cx| {
                        r.pin(query.clone(), matches.clone(), *active_index, cx);
                    });
                    this.show_bottom_find(results, window, cx);
                    this.open_editor_at(path.clone(), *line_number, *column, window, cx);
                    cx.notify();
                }
                FindInFilesEvent::Dismiss => {
                    this.nav_rail_active = this.left_shown;
                    cx.notify();
                }
                FindInFilesEvent::Replace { items } => {
                    this.execute_replace(items.clone(), window, cx);
                }
            },
        )
        .detach();

        self.find_in_files = Some(panel.clone());
        panel
    }

    /// 执行全局替换：走仓库写队列排他区，脏文件整文件跳过，
    /// 每条写前校验原文（内核 `apply_replacements`），完成后
    /// Toast 汇总并刷新搜索结果与仓库状态。
    fn execute_replace(
        &mut self,
        items: Vec<flint_core::ReplaceItem>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(repo) = self.repo_store.read(cx).repo().cloned() else {
            return;
        };
        let root = repo.root().to_path_buf();
        let dirty: std::collections::BTreeSet<String> =
            self.tab_host.read(cx).dirty_paths(cx).into_iter().collect();
        self.repo_store.update(cx, |s, _| s.pending_writes += 1);
        let store = self.repo_store.clone();
        let panel = self.find_in_files.clone();
        let toast_stack = self.toast_stack.clone();
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    repo.run_exclusive(|| flint_core::apply_replacements(&root, &items, &dirty))
                })
                .await;
            let _ = this.update(cx, |wb, cx| {
                store.update(cx, |s, cx| {
                    s.pending_writes = s.pending_writes.saturating_sub(1);
                    let handle = StoreHandle::from_store(s);
                    handle.refresh_status(cx);
                    cx.notify();
                });
                let (msg, kind) = match outcome {
                    Ok(o) => {
                        let mut msg = if crate::i18n::is_zh() {
                            format!("已替换 {} 条 · {} 个文件", o.replaced, o.files_changed)
                        } else {
                            format!(
                                "Replaced {} matches in {} files",
                                o.replaced, o.files_changed
                            )
                        };
                        if o.skipped_dirty > 0 {
                            msg.push_str(&if crate::i18n::is_zh() {
                                format!("；{} 条因文件未保存跳过", o.skipped_dirty)
                            } else {
                                format!("; {} skipped (unsaved changes)", o.skipped_dirty)
                            });
                        }
                        if o.skipped_stale > 0 {
                            msg.push_str(&if crate::i18n::is_zh() {
                                format!("；{} 条因内容已变化跳过", o.skipped_stale)
                            } else {
                                format!("; {} skipped (content changed)", o.skipped_stale)
                            });
                        }
                        let kind = if o.skipped_dirty + o.skipped_stale > 0 {
                            ToastKind::Warning
                        } else {
                            ToastKind::Success
                        };
                        (msg, kind)
                    }
                    Err(e) => (crate::state::humanize_error(&e), ToastKind::Error),
                };
                toast_stack.update(cx, |stack, cx| {
                    stack.push(msg, kind, cx);
                    cx.notify();
                });
                if let Some(panel) = panel {
                    panel.update(cx, |p, cx| p.rerun(cx));
                }
                wb.invalidate_search_index(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn invalidate_search_index(&self, cx: &App) {
        if let Some(panel) = &self.find_in_files {
            panel.read(cx).invalidate_index();
        }
    }

    /// 构造底部 Find 工具窗（钉住的搜索结果）。
    fn ensure_find_results(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<FindResultsPanel> {
        if let Some(existing) = &self.find_results {
            return existing.clone();
        }
        let panel = cx.new(FindResultsPanel::new);
        cx.subscribe_in(
            &panel,
            window,
            |this, _, event: &FindResultsEvent, window, cx| match event {
                FindResultsEvent::OpenMatch {
                    path,
                    line_number,
                    column,
                } => {
                    this.open_editor_at(path.clone(), *line_number, *column, window, cx);
                }
                FindResultsEvent::Close => {
                    this.close_bottom_drawer(window, cx);
                }
            },
        )
        .detach();
        self.find_results = Some(panel.clone());
        panel
    }

    /// 把 Find 工具窗挂进底部抽屉（不抢编辑器焦点）。
    fn show_bottom_find(
        &mut self,
        panel: Entity<FindResultsPanel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dock_area.update(cx, |area, cx| {
            area.set_dock(
                DockPlacement::Bottom,
                DockLayout::tabs()
                    .panel_view(Arc::new(PanelHandle::new(panel)), cx)
                    .active_index(0),
                window,
                cx,
            );
            area.set_dock_size(DockPlacement::Bottom, FIND_DRAWER_HEIGHT, window, cx);
        });
        self.bottom_open = true;
        self.bottom_kind = BottomKind::Find;
        cx.notify();
    }

    /// F3 / Shift+F3：遍历钉住的搜索结果。
    fn step_find_match(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.find_results.clone() else {
            return;
        };
        if panel.read(cx).is_empty() {
            return;
        }
        if !(self.bottom_open && self.bottom_kind == BottomKind::Find) {
            self.show_bottom_find(panel.clone(), window, cx);
        }
        let next = panel.update(cx, |p, cx| p.step(delta, cx));
        if let Some(m) = next {
            self.open_editor_at(m.path, m.line_number, m.column, window, cx);
        }
        cx.notify();
    }

    /// 打开全局搜索模态框：选中词预填、聚焦查询框。
    fn open_find_in_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays_except(OverlayKind::FindInFiles, window, cx);
        self.nav_rail_active = NavRailItem::Search;
        let panel = self.ensure_find_in_files(window, cx);
        // 仓库可能刚切换：每次都重新对齐，保证搜的是当前仓库。
        let root = self.repo_store.read(cx).root().map(|p| p.to_path_buf());
        let prefill = self.tab_host.read(cx).selected_text(cx);
        panel.update(cx, |p, cx| {
            p.attach_repo(root, cx);
            p.show_and_focus(prefill, window, cx);
        });
        // 模态刚挂载时编辑器卸载/焦点兜底可能清掉输入框焦点，
        // 挂载完成后再重申一次；已关闭时守卫保证不抢焦点。
        let panel_for_refocus = panel.clone();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(50))
                .await;
            let _ = this.update_in(cx, |_wb, window, cx| {
                if panel_for_refocus.read(cx).open {
                    panel_for_refocus.update(cx, |p, cx| {
                        p.focus_input(window, cx);
                    });
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// 打开全局搜索模态框的替换页签。
    fn open_replace_in_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays_except(OverlayKind::FindInFiles, window, cx);
        self.nav_rail_active = NavRailItem::Search;
        let panel = self.ensure_find_in_files(window, cx);
        let root = self.repo_store.read(cx).root().map(|p| p.to_path_buf());
        let prefill = self.tab_host.read(cx).selected_text(cx);
        panel.update(cx, |p, cx| {
            p.attach_repo(root, cx);
            p.show_tab_and_focus(FindTab::Replace, prefill, window, cx);
        });
        cx.notify();
    }

    /// 构造最近文件弹窗（overlay，与 QuickOpen 同构）。
    fn ensure_recent_files(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<RecentFilesModal> {
        if let Some(existing) = &self.recent_files {
            return existing.clone();
        }
        let modal = cx.new(|cx| RecentFilesModal::with_window(window, cx));
        cx.subscribe_in(
            &modal,
            window,
            |this, _, event: &RecentFilesEvent, window, cx| match event {
                RecentFilesEvent::OpenFile(path) => {
                    this.open_editor_path(path.clone(), window, cx);
                }
                RecentFilesEvent::Dismiss => {
                    cx.notify();
                }
            },
        )
        .detach();
        self.recent_files = Some(modal.clone());
        modal
    }

    /// 打开最近文件弹窗。
    fn open_recent_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 直接读 `TabHost` 的内存表：它由 `bind_session` 从盘上载入、
        // 由 `record_recent_file` 持续更新，是本次会话的权威顺序。
        // 走磁盘会既慢又可能读到比内存更旧的版本。
        self.close_overlays_except(OverlayKind::RecentFiles, window, cx);
        let recent = self.tab_host.read(cx).recent_files().to_vec();
        let modal = self.ensure_recent_files(window, cx);
        modal.update(cx, |m, cx| {
            m.show_and_focus(recent, window, cx);
        });
        cx.notify();
    }

    /// 打开 / 关闭 Quick Open（快捷键与欢迎页主操作共用）。
    fn toggle_quick_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 弹窗关闭时不构造实体：那等于「按 Esc 付出一次构造代价」。
        let is_open = self.quick_open.as_ref().is_some_and(|qo| qo.read(cx).open);
        if is_open {
            if let Some(qo) = self.quick_open.clone() {
                qo.update(cx, |qo, cx| {
                    qo.hide();
                    cx.notify();
                });
            }
            cx.notify();
            return;
        }
        // 绝不在 UI 线程同步扫全仓：文件树后台扫描未完成时
        // 先显示 indexing…，扫描完成后把候选换入弹窗。
        let (candidates, indexing, root) = {
            let tree = self.left_panel.read(cx);
            let root = self.repo_store.read(cx).root().map(|p| p.to_path_buf());
            if tree.loaded {
                (tree.all_files.clone(), false, root)
            } else {
                (Vec::new(), root.is_some(), root)
            }
        };
        self.close_overlays_except(OverlayKind::QuickOpen, window, cx);
        let qo = self.ensure_quick_open(window, cx);
        qo.update(cx, |qo, cx| {
            qo.show_and_focus(candidates, window, cx);
            qo.indexing = indexing;
            cx.notify();
        });
        if indexing {
            if let Some(root) = root.clone() {
                let panel = self.left_panel.clone();
                panel.update(cx, |tree, cx| tree.load_files_async(root, cx));
            }
            // 轮询文件树扫描完成（50ms），期间弹窗关闭或切仓
            // 则放弃换入，避免旧仓库候选落进新弹窗。
            cx.spawn(async move |this, cx| loop {
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
                let done = this.update(cx, |wb, cx| {
                    let Some(qo) = wb.quick_open.clone() else {
                        return true;
                    };
                    if !qo.read(cx).open {
                        return true;
                    }
                    if wb.repo_store.read(cx).root().map(|p| p.to_path_buf()) != root {
                        return true;
                    }
                    let tree = wb.left_panel.read(cx);
                    if tree.loaded {
                        let files = tree.all_files.clone();
                        qo.update(cx, |qo, cx| {
                            qo.set_candidates(files);
                            cx.notify();
                        });
                        return true;
                    }
                    false
                });
                match done {
                    Ok(true) | Err(_) => break,
                    Ok(false) => continue,
                }
            })
            .detach();
        }
        cx.notify();
    }

    /// Quick Open 不是 Dock 面板而是顶层叠加层，因此不需要 `add_panel`。
    fn ensure_quick_open(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<QuickOpenModal> {
        if let Some(existing) = &self.quick_open {
            return existing.clone();
        }
        let modal = cx.new(|cx| QuickOpenModal::with_window(window, cx));

        cx.subscribe_in(
            &modal,
            window,
            |this, _, event: &QuickOpenEvent, window, cx| match event {
                QuickOpenEvent::OpenFile(path) => {
                    this.open_editor_path(path.clone(), window, cx);
                }
                QuickOpenEvent::Dismiss => {
                    cx.notify();
                }
            },
        )
        .detach();

        self.quick_open = Some(modal.clone());
        modal
    }

    /// 打开 / 关闭命令面板（Cmd/Ctrl+Shift+P 与菜单共用）。
    fn toggle_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_open = self
            .command_palette
            .as_ref()
            .is_some_and(|palette| palette.read(cx).open);
        if is_open {
            if let Some(palette) = self.command_palette.clone() {
                palette.update(cx, |palette, cx| {
                    palette.hide_and_restore(window, cx);
                    cx.notify();
                });
            }
            cx.notify();
            return;
        }
        self.close_overlays_except(OverlayKind::CommandPalette, window, cx);
        let has_repo = self.repo_store.read(cx).has_repo();
        let palette = self.ensure_command_palette(window, cx);
        palette.update(cx, |palette, cx| {
            palette.show_and_focus(has_repo, window, cx);
        });
        cx.notify();
    }

    /// 命令面板不是 Dock 面板而是顶层叠加层，因此不需要 `add_panel`。
    fn ensure_command_palette(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<CommandPaletteModal> {
        if let Some(existing) = &self.command_palette {
            return existing.clone();
        }
        let modal = cx.new(|cx| CommandPaletteModal::with_window(window, cx));

        cx.subscribe_in(
            &modal,
            window,
            |this, _, event: &CommandPaletteEvent, window, cx| match event {
                CommandPaletteEvent::Execute(id) => {
                    // 先记最近使用并关闭、恢复焦点，再派发：命令若打开
                    // 其它浮层，其焦点捕获应落在打开面板前的位置，
                    // 而不是即将卸载的面板输入框。
                    if let Some(palette) = this.command_palette.clone() {
                        palette.update(cx, |palette, cx| {
                            palette.note_executed(*id);
                            palette.hide_and_restore(window, cx);
                            cx.notify();
                        });
                    }
                    this.execute_command(*id, window, cx);
                    cx.notify();
                }
                CommandPaletteEvent::Dismiss => {
                    cx.notify();
                }
            },
        )
        .detach();

        self.command_palette = Some(modal.clone());
        modal
    }

    /// 执行命令面板选中的命令。
    ///
    /// 除主题 / 界面语言外，全部映射回既有 action 并经
    /// `Window::dispatch_action` 派发，与菜单、快捷键走同一条
    /// `on_action` 处理路径，不维护第二套实现。主题与语言没有
    /// 既有 action，直接按设置模态窗的同一路径应用并持久化。
    fn execute_command(&mut self, id: CommandId, window: &mut Window, cx: &mut Context<Self>) {
        let theme_preference = match id {
            CommandId::ThemeSystem => Some(theme::ThemePreference::System),
            CommandId::ThemeDark => Some(theme::ThemePreference::Dark),
            CommandId::ThemeLight => Some(theme::ThemePreference::Light),
            _ => None,
        };
        if let Some(preference) = theme_preference {
            let mut settings = AppSettings::load();
            settings.theme = preference;
            let _ = settings.save();
            self.theme_preference = preference;
            theme::install_with_preference(cx, preference, theme::system_dark(window));
            self.subscribe_system_appearance(window, cx);
            cx.notify();
            return;
        }
        let language = match id {
            CommandId::LanguageEnglish => Some(i18n::Language::English),
            CommandId::LanguageChinese => Some(i18n::Language::SimplifiedChinese),
            _ => None,
        };
        if let Some(language) = language {
            let mut settings = AppSettings::load();
            settings.language = language;
            let _ = settings.save();
            i18n::set_current(language);
            menus::install(cx);
            self.notify_all_panels(cx);
            cx.refresh_windows();
            return;
        }
        if id == CommandId::ReplaceInFiles {
            self.open_replace_in_files(window, cx);
            return;
        }
        let action: Box<dyn Action> = match id {
            CommandId::NewWindow => Box::new(NewWindow),
            CommandId::OpenRepo => Box::new(OpenRepo),
            CommandId::SaveFile => Box::new(SaveFile),
            CommandId::CloseTab => Box::new(CloseTab),
            CommandId::QuickOpen => Box::new(QuickOpen),
            CommandId::RecentFiles => Box::new(RecentFiles),
            CommandId::FindInFiles => Box::new(FindInFiles),
            CommandId::FindInFile => Box::new(FindInFile),
            CommandId::ReplaceInFile => Box::new(ReplaceInFile),
            CommandId::GotoDefinition => Box::new(GotoDefinition),
            CommandId::SelectOpenedFile => Box::new(SelectOpenedFile),
            CommandId::SelectNextOccurrence => Box::new(SelectNextOccurrence),
            CommandId::NextTab => Box::new(NextTab),
            CommandId::PrevTab => Box::new(PrevTab),
            CommandId::ToggleMarkdownPreview => Box::new(ToggleMarkdownPreview),
            CommandId::ToggleDiffMode => Box::new(ToggleDiffMode),
            CommandId::NextHunk => Box::new(NextHunk),
            CommandId::PrevHunk => Box::new(PrevHunk),
            CommandId::ToggleStageHunk => Box::new(ToggleStageHunk),
            CommandId::RollbackHunk => Box::new(RollbackHunk),
            CommandId::ToggleBlame => Box::new(ToggleBlame),
            CommandId::OpenFileHistory => Box::new(OpenFileHistory),
            CommandId::OpenGitGraph => Box::new(OpenGitGraph),
            CommandId::ToggleBottomBar => Box::new(ToggleBottomBar),
            CommandId::ToggleTerminal => Box::new(ToggleTerminal),
            CommandId::ToggleToolWindows => Box::new(ToggleToolWindows),
            CommandId::ShowFilesPanel => Box::new(ShowFilesPanel),
            CommandId::ShowChangesPanel => Box::new(ShowChangesPanel),
            CommandId::ShowStashPanel => Box::new(ShowStashPanel),
            CommandId::ShowGitLog => Box::new(ShowGitLog),
            CommandId::ZoomInFont => Box::new(ZoomInFont),
            CommandId::ZoomOutFont => Box::new(ZoomOutFont),
            CommandId::OpenSettings => Box::new(OpenSettings),
            CommandId::RefreshStatus => Box::new(RefreshStatus),
            CommandId::Commit => Box::new(Commit),
            CommandId::CommitAndPush => Box::new(CommitAndPush),
            CommandId::ToggleAmend => Box::new(ToggleAmend),
            CommandId::Fetch => Box::new(Fetch),
            CommandId::Pull => Box::new(Pull),
            CommandId::OpenPushDialog => Box::new(OpenPushDialog),
            CommandId::OpenBranchPopover => Box::new(OpenBranchPopover),
            CommandId::OpenTagDialog => Box::new(OpenTagDialog),
            CommandId::CreateStash => Box::new(CreateStash),
            CommandId::OpenMergeResolver => Box::new(OpenMergeResolver),
            CommandId::ContinueOperation => Box::new(ContinueOperation),
            CommandId::AbortOperation => Box::new(AbortOperation),
            CommandId::StageSelectedLines => Box::new(StageSelectedLines),
            CommandId::UnstageSelectedLines => Box::new(UnstageSelectedLines),
            CommandId::DiscardSelectedLines => Box::new(DiscardSelectedLines),
            CommandId::UndoDiscard => Box::new(UndoDiscard),
            CommandId::MinimizeWindow => Box::new(MinimizeWindow),
            CommandId::ZoomWindow => Box::new(ZoomWindow),
            CommandId::ToggleFullscreen => Box::new(ToggleFullscreen),
            CommandId::CycleWindows => Box::new(CycleWindows),
            CommandId::HideApp => Box::new(HideApp),
            CommandId::HideOtherApps => Box::new(HideOtherApps),
            CommandId::ShowAllApps => Box::new(ShowAllApps),
            CommandId::ShowAbout => Box::new(ShowAbout),
            CommandId::QuitApp => Box::new(QuitApp),
            // 主题 / 语言已在上方处理，不会走到这里。
            CommandId::ReplaceInFiles
            | CommandId::ThemeSystem
            | CommandId::ThemeDark
            | CommandId::ThemeLight
            | CommandId::LanguageEnglish
            | CommandId::LanguageChinese => return,
        };
        window.dispatch_action(action, cx);
    }

    /// 文件树右键「新建文件 / 文件夹」：打开文件操作弹窗。
    fn open_file_ops_create(
        &mut self,
        parent: String,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.repo_store.read(cx).root().map(|p| p.to_path_buf()) else {
            self.toast(
                i18n::tr(
                    "No repository open; cannot create",
                    "尚未打开仓库，无法新建",
                )
                .to_string(),
                cx,
            );
            return;
        };
        self.close_overlays_except(OverlayKind::FileOps, window, cx);
        let modal = self.ensure_file_ops_dialog(window, cx);
        modal.update(cx, |d, cx| {
            d.show_create(root, parent, is_dir, window, cx);
        });
        cx.notify();
    }

    /// 文件树右键「重命名」：打开文件操作弹窗。
    fn open_file_ops_rename(
        &mut self,
        path: String,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.repo_store.read(cx).root().map(|p| p.to_path_buf()) else {
            self.toast(
                i18n::tr(
                    "No repository open; cannot rename",
                    "尚未打开仓库，无法重命名",
                )
                .to_string(),
                cx,
            );
            return;
        };
        self.close_overlays_except(OverlayKind::FileOps, window, cx);
        let modal = self.ensure_file_ops_dialog(window, cx);
        modal.update(cx, |d, cx| {
            d.show_rename(root, path, is_dir, window, cx);
        });
        cx.notify();
    }

    /// 文件树右键「删除」：打开删除确认弹窗。
    ///
    /// 未保存改动数在这里数好传给弹窗——弹窗不持有 TabHost，
    /// 但用户必须在确认前看到「会丢改动」的警告。
    fn open_file_ops_delete(
        &mut self,
        path: String,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.repo_store.read(cx).root().map(|p| p.to_path_buf()) else {
            self.toast(
                i18n::tr(
                    "No repository open; cannot delete",
                    "尚未打开仓库，无法删除",
                )
                .to_string(),
                cx,
            );
            return;
        };
        let dirty_open = self.tab_host.read(cx).count_dirty_under(&path, cx);
        self.close_overlays_except(OverlayKind::FileOps, window, cx);
        let modal = self.ensure_file_ops_dialog(window, cx);
        modal.update(cx, |d, cx| {
            d.show_delete(root, path, is_dir, dirty_open, window, cx);
        });
        cx.notify();
    }

    /// 文件树右键「在文件管理器中显示」。
    ///
    /// 此前 `platform::reveal_in_file_manager` 是无调用方的死代码
    /// （审计 #5）；这里接上。空路径 = 仓库根目录本身。
    fn reveal_in_file_manager(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(root) = self.repo_store.read(cx).root().map(|p| p.to_path_buf()) else {
            self.toast(
                i18n::tr("No repository open", "尚未打开仓库").to_string(),
                cx,
            );
            return;
        };
        let full = if path.is_empty() {
            root
        } else {
            root.join(path)
        };
        if !crate::platform::reveal_in_file_manager(&full) {
            self.toast(
                if i18n::is_zh() {
                    format!("无法在文件管理器中显示：{}", full.display())
                } else {
                    format!("Could not reveal in file manager: {}", full.display())
                },
                cx,
            );
        }
    }

    /// Select Opened File（⌥F1, 1 / 面板头瞄准按钮 / 命令面板）：
    /// 切到 Files 面板，展开当前文件的祖先目录、滚进可见区并高亮，
    /// 焦点交给文件树方便接着用方向键浏览。无打开文件或文件不在
    /// 项目内时 Toast 说明，不静默无反应。
    fn select_opened_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.status_bar.read(cx).active_file.clone();
        let Some(path) = active.filter(|p| !p.is_empty() && !p.starts_with("scratch:")) else {
            self.toast(
                i18n::tr("No file is open in the editor", "编辑器没有打开的文件").to_string(),
                cx,
            );
            return;
        };
        self.select_nav_item(NavRailItem::Files, window, cx);
        let found = self.left_panel.update(cx, |tree, cx| {
            let found = tree.reveal_path(&path);
            cx.notify();
            found
        });
        if found {
            let focus = self.left_panel.read(cx).focus.clone();
            focus.focus(window, cx);
        } else {
            self.toast(
                i18n::tr("Current file is not in this project", "当前文件不在项目内").to_string(),
                cx,
            );
        }
        cx.notify();
    }

    /// 阻断类提示（未打开仓库、无法显示等）：黄色语义。
    fn toast(&mut self, msg: String, cx: &mut Context<Self>) {
        self.toast_stack.update(cx, |stack, cx| {
            stack.push(msg, ToastKind::Warning, cx);
            cx.notify();
        });
    }

    /// 文件操作落盘后的统一刷新：文件树重扫 + Git 状态重读。
    ///
    /// 两者缺一都会露馅：只刷状态，新文件在树上不出现；
    /// 只重扫树，新文件的未跟踪标记（U）与重命名后的删除/新增
    /// 状态不更新，变更面板也看不到。
    fn refresh_after_file_op(&mut self, cx: &mut Context<Self>) {
        self.left_panel.update(cx, |panel, cx| {
            panel.reload(cx);
            cx.notify();
        });
        let store_entity = self.repo_store.clone();
        let handle = StoreHandle::from_store(store_entity.read(cx));
        store_entity.update(cx, |_, cx| {
            handle.refresh_status(cx);
            cx.notify();
        });
    }

    /// 取（必要时构造）文件操作弹窗。惰性契约同 `ensure_branch_popover`。
    fn ensure_file_ops_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<FileOpsDialog> {
        if let Some(existing) = &self.file_ops_dialog {
            return existing.clone();
        }
        let modal = cx.new(|cx| FileOpsDialog::with_window(window, cx));

        cx.subscribe_in(
            &modal,
            window,
            |this, _, event: &FileOpsEvent, window, cx| {
                match event {
                    FileOpsEvent::Created { path, is_dir } => {
                        let parent = parent_rel(path).to_string();
                        this.left_panel.update(cx, |panel, cx| {
                            panel.expand_to(&parent);
                            cx.notify();
                        });
                        this.refresh_after_file_op(cx);
                        if !is_dir {
                            // 新建文件立刻打开编辑：建完还要自己去树上找
                            // 是多余的一步（所有编辑器的共同行为）。
                            this.open_editor_path(path.clone(), window, cx);
                        }
                    }
                    FileOpsEvent::Renamed {
                        from,
                        to,
                        is_dir: _,
                    } => {
                        // 已打开 Tab 与 Diff 视图的路径跟随新位置，
                        // 否则保存会把文件写回旧路径。
                        this.tab_host.update(cx, |host, cx| {
                            host.rename_tabs(from, to, cx);
                        });
                        this.diff_view.update(cx, |diff, cx| {
                            if let Some(new_path) = remap_prefix(&diff.path, from, to) {
                                diff.path = new_path;
                                cx.notify();
                            }
                        });
                        this.left_panel.update(cx, |panel, cx| {
                            panel.remap_expanded(from, to);
                            cx.notify();
                        });
                        this.refresh_after_file_op(cx);
                    }
                    FileOpsEvent::Deleted { path, is_dir: _ } => {
                        // 关闭已删路径下的 Tab：留着可保存的 Tab
                        // 一按 Ctrl+S 就把文件写回来，删除等于白删。
                        this.tab_host.update(cx, |host, cx| {
                            host.close_tabs_under(path, cx);
                        });
                        this.diff_view.update(cx, |diff, cx| {
                            if is_at_or_under(&diff.path, path) {
                                diff.path = String::new();
                                cx.notify();
                            }
                        });
                        this.left_panel.update(cx, |panel, cx| {
                            panel.prune_expanded(path);
                            cx.notify();
                        });
                        this.refresh_after_file_op(cx);
                        this.toast(
                            if i18n::is_zh() {
                                format!("已删除 {path}")
                            } else {
                                format!("Deleted {path}")
                            },
                            cx,
                        );
                    }
                    FileOpsEvent::Dismiss => {}
                }
                cx.notify();
            },
        )
        .detach();

        self.file_ops_dialog = Some(modal.clone());
        modal
    }

    /// 打开分支弹窗。
    ///
    /// 先用**当前已缓存**的分支列表立刻显示（通常已在 `attach_repo` 与
    /// watcher 刷新中是最新的），同时发起一次异步刷新。刷新结果回到
    /// `RepoStore.branches` 后由 `sync_modals` 回填给弹窗 —— 不在打开路径上
    /// 同步等待 git 子进程，否则弹窗出现会有可感知的延迟。
    fn open_branch_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays_except(OverlayKind::Branch, window, cx);
        let branches = self.repo_store.read(cx).branches.clone();
        let modal = self.ensure_branch_popover(window, cx);
        modal.update(cx, |p, cx| {
            p.show_and_focus(branches, window, cx);
        });

        let store_entity = self.repo_store.clone();
        store_entity.update(cx, |s, cx| {
            StoreHandle::from_store(s).refresh_branches(cx);
        });
        cx.notify();
    }

    /// 打开标签弹窗。与分支弹窗同构：先显缓存再异步刷新。
    fn cancel_ai_review(&mut self) {
        if let Some(cancel) = self.ai_review_cancel.take() {
            cancel.store(true, Ordering::SeqCst);
        }
        self.ai_review_generation += 1;
    }

    fn ensure_ai_review_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<AiReviewModal> {
        if let Some(existing) = &self.ai_review_modal {
            return existing.clone();
        }
        let modal = cx.new(|cx| AiReviewModal::with_window(window, cx));
        cx.subscribe_in(
            &modal,
            window,
            |this, _, event: &AiReviewModalEvent, window, cx| {
                match event {
                    AiReviewModalEvent::Cancel => {
                        this.cancel_ai_review();
                    }
                    AiReviewModalEvent::OpenFinding { file, line, staged } => {
                        let store_entity = this.repo_store.clone();
                        let path = file.clone();
                        if let Some(target_line) = *line {
                            let target_path = path.clone();
                            this.diff_view.update(cx, |diff, _| {
                                diff.request_line_jump(target_path, target_line);
                            });
                        }
                        let handle = store_entity.update(cx, |s, _| {
                            s.diff_scope = if *staged {
                                crate::state::DiffScope::Staged
                            } else {
                                crate::state::DiffScope::Unstaged
                            };
                            StoreHandle::from_store(s)
                        });
                        store_entity.update(cx, |_, cx| {
                            handle.refresh_diff(path, cx);
                        });
                        this.tab_host.update(cx, |host, cx| {
                            host.show_diff(cx);
                        });
                        this.show_editor(window, cx);
                    }
                    AiReviewModalEvent::Dismiss => {
                        this.cancel_ai_review();
                    }
                }
                cx.notify();
            },
        )
        .detach();
        self.ai_review_modal = Some(modal.clone());
        modal
    }

    fn start_ai_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = AppSettings::load();
        let active_id = self.changes_panel.read(cx).ai_active_profile_id();
        let profile = active_id
            .and_then(|id| settings.ai.profiles.iter().find(|p| p.id == id).cloned())
            .or_else(|| settings.ai.default_profile().cloned());
        let Some(profile) = profile else {
            self.open_ai_settings(window, cx);
            return;
        };

        let (scope, repo, recent_titles) = {
            let store = self.repo_store.read(cx);
            let (staged, unstaged) = store.grouped();
            let scope = choose_review_scope(!staged.is_empty(), !unstaged.is_empty());
            let titles = store
                .commit_message_history
                .iter()
                .filter_map(|m| m.lines().next().map(str::to_string))
                .collect::<Vec<_>>();
            (scope, store.repo().cloned(), titles)
        };

        self.close_overlays_except(OverlayKind::AiReview, window, cx);
        let modal = self.ensure_ai_review_modal(window, cx);
        let Some(repo) = repo else {
            modal.update(cx, |m, cx| {
                m.show_error(
                    None,
                    i18n::tr("No repository is open", "未打开仓库").to_string(),
                    window,
                    cx,
                );
            });
            return;
        };
        let Some(scope) = scope else {
            modal.update(cx, |m, cx| {
                m.show_error(
                    None,
                    i18n::tr(
                        "No staged or unstaged changes to review",
                        "没有可审查的已暂存或未暂存改动",
                    )
                    .to_string(),
                    window,
                    cx,
                );
            });
            return;
        };

        self.cancel_ai_review();
        let gen = self.ai_review_generation;
        let cancel = Arc::new(AtomicBool::new(false));
        self.ai_review_cancel = Some(cancel.clone());
        let profile_name = profile.name.clone();
        modal.update(cx, |m, cx| {
            m.show_loading(scope.clone(), profile_name, window, cx);
        });

        enum ReviewOutcome {
            Done {
                prepared: flint_core::ai_review::PreparedReviewDiff,
                result: flint_core::ai_review::ReviewResult,
            },
            Cancelled,
            Failed(String),
        }

        let (tx, rx) = std::sync::mpsc::channel::<ReviewOutcome>();
        let ai_settings = settings.ai.clone();
        let scope_bg = scope.clone();
        std::thread::spawn(move || {
            let diff_res = match &scope_bg {
                ReviewScope::Staged => repo.staged_diff().map(|d| d.raw),
                ReviewScope::Unstaged => repo.unstaged_diff().map(|d| d.raw),
                ReviewScope::BranchCompare { base, head } => repo.compare_branches_raw(base, head),
            };
            let raw_diff = match diff_res {
                Ok(d) => d,
                Err(e) => {
                    let _ = tx.send(ReviewOutcome::Failed(if i18n::is_zh() {
                        format!("读取 diff 失败：{e}")
                    } else {
                        format!("Failed to read diff: {e}")
                    }));
                    return;
                }
            };
            let prepared = flint_core::ai_review::prepare_review_diff(
                &raw_diff,
                flint_core::ai_review::DEFAULT_REVIEW_MAX_CHARS,
            );
            if prepared.is_empty() {
                let _ = tx.send(ReviewOutcome::Failed(
                    i18n::tr(
                        "No reviewable code changes (only binary/noise files)",
                        "没有可审查的代码改动（均为二进制或噪声文件）",
                    )
                    .to_string(),
                ));
                return;
            }
            if cancel.load(Ordering::SeqCst) {
                let _ = tx.send(ReviewOutcome::Cancelled);
                return;
            }
            let (system, user) =
                flint_core::ai_review::build_review_prompt(&ai_settings, &prepared, &recent_titles);
            let api_key = profile
                .key_ref
                .as_deref()
                .and_then(|r| crate::ai::KeyVault::new().get(r));
            // 复用已有的流式取消通道：cancel 置位后在下一 SSE 分块边界
            // 立即中止读取，避免长响应期间继续等待/消耗 token。
            match crate::ai::chat_stream(
                &profile,
                api_key.as_deref(),
                &system,
                &user,
                cancel.as_ref(),
                |_| {},
            ) {
                Ok(raw_reply) => {
                    if cancel.load(Ordering::SeqCst) {
                        let _ = tx.send(ReviewOutcome::Cancelled);
                        return;
                    }
                    let result = flint_core::ai_review::parse_review_response(&raw_reply);
                    let _ = tx.send(ReviewOutcome::Done { prepared, result });
                }
                Err(e) => {
                    if e.kind == flint_core::ai::AiErrorKind::Cancelled
                        || cancel.load(Ordering::SeqCst)
                    {
                        let _ = tx.send(ReviewOutcome::Cancelled);
                    } else {
                        let _ = tx.send(ReviewOutcome::Failed(e.message));
                    }
                }
            }
        });

        let modal_weak = modal.clone();
        cx.spawn_in(window, async move |this, cx| {
            let outcome = loop {
                match rx.try_recv() {
                    Ok(res) => break Some(res),
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(32))
                            .await;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => break None,
                }
            };
            let _ = this.update(cx, |wb, cx| {
                if wb.ai_review_generation != gen {
                    return;
                }
                match outcome {
                    Some(ReviewOutcome::Done { prepared, result }) => {
                        modal_weak.update(cx, |m, cx| {
                            m.show_result(scope.clone(), &prepared, result, cx);
                        });
                    }
                    Some(ReviewOutcome::Cancelled) => {}
                    Some(ReviewOutcome::Failed(msg)) => {
                        modal_weak.update(cx, |m, cx| {
                            m.state =
                                crate::workbench::ai_review_modal::AiReviewModalState::Error {
                                    scope: Some(scope.clone()),
                                    message: msg,
                                };
                            cx.notify();
                        });
                    }
                    None => {
                        modal_weak.update(cx, |m, cx| {
                            m.state =
                                crate::workbench::ai_review_modal::AiReviewModalState::Error {
                                    scope: Some(scope.clone()),
                                    message: i18n::tr(
                                        "AI review task interrupted",
                                        "AI 审查任务意外中断",
                                    )
                                    .to_string(),
                                };
                            cx.notify();
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_branch_compare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays_except(OverlayKind::BranchCompare, window, cx);
        let (repo, head, upstream, branches) = {
            let store = self.repo_store.read(cx);
            let branch_info = store.status.as_ref().map(|s| &s.branch);
            let head = branch_info.map(|b| b.head.clone()).unwrap_or_default();
            let upstream = branch_info.and_then(|b| b.upstream.clone());
            let branches = store
                .branches
                .iter()
                .map(|b| b.name.clone())
                .collect::<Vec<_>>();
            (store.repo().cloned(), head, upstream, branches)
        };
        let modal = self.ensure_branch_compare(window, cx);
        modal.update(cx, |d, cx| {
            d.show_and_load(repo, &head, upstream.as_deref(), branches, window, cx);
        });
        cx.notify();
    }

    fn ensure_branch_compare(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<BranchCompareDialog> {
        if let Some(existing) = &self.branch_compare {
            return existing.clone();
        }
        let modal = cx.new(|cx| BranchCompareDialog::with_window(window, cx));
        cx.subscribe_in(
            &modal,
            window,
            |this, _, event: &BranchCompareEvent, window, cx| {
                match event {
                    BranchCompareEvent::OpenDiff { base, head, file } => {
                        let path = if !file.new_path.is_empty() && file.new_path != "/dev/null" {
                            file.new_path.clone()
                        } else {
                            file.old_path.clone()
                        };
                        let title = format!("{base}...{head}: {path}");
                        let rows = flint_core::git::align::align_file_diff(&file.diff);
                        let fd = Arc::new(file.diff.clone());
                        this.diff_view.update(cx, |diff, cx| {
                            diff.read_only = true;
                            diff.scope = crate::state::DiffScope::Unstaged;
                            diff.viewing_staged = false;
                            diff.load(title, Arc::new(rows), Some(fd));
                            cx.notify();
                        });
                        this.tab_host.update(cx, |host, cx| {
                            host.show_diff(cx);
                        });
                        this.show_editor(window, cx);
                    }
                    BranchCompareEvent::Dismiss => {}
                }
                cx.notify();
            },
        )
        .detach();
        self.branch_compare = Some(modal.clone());
        modal
    }

    /// 打开冲突文件列表弹窗（Pull 冲突时由 `ConflictsDetected` 触发）。
    fn open_conflict_dialog(
        &mut self,
        source: String,
        paths: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        self.close_overlays_except(OverlayKind::Conflicts, window, cx);
        let modal = self.ensure_conflict_dialog(window, cx);
        modal.update(cx, |d, cx| {
            d.show_and_focus(source, paths, window, cx);
        });
        cx.notify();
    }

    /// 取（必要时构造）冲突文件列表弹窗。
    fn ensure_conflict_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ConflictDialogModal> {
        if let Some(existing) = &self.conflict_dialog {
            return existing.clone();
        }
        let modal = cx.new(|cx| ConflictDialogModal::with_window(window, cx));
        cx.subscribe_in(
            &modal,
            window,
            |this, _, event: &ConflictDialogEvent, window, cx| {
                match event {
                    ConflictDialogEvent::Resolve(path) => {
                        this.open_merge_resolver(path.clone(), window, cx);
                    }
                    ConflictDialogEvent::Dismiss => {}
                }
                cx.notify();
            },
        )
        .detach();
        self.conflict_dialog = Some(modal.clone());
        modal
    }

    fn open_tag_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays_except(OverlayKind::Tag, window, cx);
        let tags = self.repo_store.read(cx).tags.clone();
        let modal = self.ensure_tag_dialog(window, cx);
        modal.update(cx, |d, cx| {
            d.show_and_focus(tags, window, cx);
        });

        let store_entity = self.repo_store.clone();
        store_entity.update(cx, |s, cx| {
            StoreHandle::from_store(s).refresh_tags(cx);
        });
        cx.notify();
    }

    /// 打开推送弹窗。
    ///
    /// **不联网**：先用本地 refs 算一份预览立刻显示，联网刷新交给弹窗里的
    /// 「刷新 (F)」显式触发。打开即 fetch 会在离线或 SSH 需要交互时把弹窗
    /// 挂死两分钟，而用户正是在等它显示要推什么。
    fn open_push_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_overlays_except(OverlayKind::Push, window, cx);
        let store_entity = self.repo_store.clone();
        store_entity.update(cx, |s, cx| {
            StoreHandle::from_store(s).refresh_remotes(cx);
        });
        let modal = self.ensure_push_dialog(window, cx);

        let (remotes, preview) = {
            let store = self.repo_store.read(cx);
            (
                store.remotes.clone(),
                store.push_preview.as_ref().map(|p| (**p).clone()),
            )
        };
        modal.update(cx, |d: &mut PushDialogModal, cx| {
            d.show_and_focus(remotes, preview, window, cx);
        });

        // 预览异步计算，算完回填到 RepoStore；弹窗下一帧读 store 显示。
        store_entity.update(cx, |s, cx| {
            StoreHandle::from_store(s).load_push_preview(None, cx);
        });
        cx.notify();
    }

    /// 取（必要时构造）分支弹窗。
    ///
    /// 三个弹窗共用同一套惰性构造契约（见 struct 字段上方的三条铁律）：
    /// 构造时只 `cx.new` + 注册订阅，**不同步触发 `repo_store.update`**；
    /// 数据拉取由调用方在 `ensure_*` 返回之后发起。
    fn ensure_branch_popover(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<BranchPopoverDialog> {
        if let Some(existing) = &self.branch_popover {
            return existing.clone();
        }
        let modal = cx.new(|cx| BranchPopoverDialog::with_window(window, cx));

        cx.subscribe_in(
            &modal,
            window,
            |this, _, event: &BranchPopoverEvent, _window, cx| {
                let store_entity = this.repo_store.clone();
                let handle = StoreHandle::from_store(store_entity.read(cx));
                match event {
                    BranchPopoverEvent::Switch(name) => {
                        store_entity.update(cx, |s, cx| {
                            s.pending_writes += 1;
                            handle.switch_branch(name.clone(), false, cx);
                        });
                    }
                    BranchPopoverEvent::SwitchRemote(name) => {
                        store_entity.update(cx, |s, cx| {
                            s.pending_writes += 1;
                            handle.switch_remote_branch(name.clone(), cx);
                        });
                    }
                    BranchPopoverEvent::Create(name) => {
                        store_entity.update(cx, |s, cx| {
                            s.pending_writes += 1;
                            handle.switch_branch(name.clone(), true, cx);
                        });
                    }
                    BranchPopoverEvent::Delete(name) => {
                        store_entity.update(cx, |s, cx| {
                            s.pending_writes += 1;
                            handle.delete_branch(name.clone(), cx);
                        });
                    }
                    BranchPopoverEvent::Merge(name) => {
                        store_entity.update(cx, |s, cx| {
                            s.pending_writes += 1;
                            handle.merge_branch(name.clone(), cx);
                        });
                    }
                    BranchPopoverEvent::Rebase(name) => {
                        store_entity.update(cx, |s, cx| {
                            s.pending_writes += 1;
                            handle.rebase_onto(name.clone(), cx);
                        });
                    }
                    BranchPopoverEvent::CheckoutAndRebase(name) => {
                        store_entity.update(cx, |s, cx| {
                            s.pending_writes += 1;
                            handle.checkout_and_rebase(name.clone(), cx);
                        });
                    }
                    BranchPopoverEvent::CheckoutAndMerge(name) => {
                        store_entity.update(cx, |s, cx| {
                            s.pending_writes += 1;
                            handle.checkout_and_merge(name.clone(), cx);
                        });
                    }
                    BranchPopoverEvent::CreateFrom { base, name } => {
                        store_entity.update(cx, |s, cx| {
                            s.pending_writes += 1;
                            handle.create_branch_from(name.clone(), base.clone(), cx);
                        });
                    }
                    BranchPopoverEvent::Rename { old, new } => {
                        store_entity.update(cx, |s, cx| {
                            s.pending_writes += 1;
                            handle.rename_branch(old.clone(), new.clone(), cx);
                        });
                    }
                    BranchPopoverEvent::Dismiss => {}
                }
                cx.notify();
            },
        )
        .detach();

        self.branch_popover = Some(modal.clone());
        modal
    }

    /// 取（必要时构造）标签弹窗。
    fn ensure_tag_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TagDialogModal> {
        if let Some(existing) = &self.tag_dialog {
            return existing.clone();
        }
        let modal = cx.new(|cx| TagDialogModal::with_window(window, cx));

        cx.subscribe_in(
            &modal,
            window,
            |this, _, event: &TagDialogEvent, _window, cx| {
                let store_entity = this.repo_store.clone();
                let handle = StoreHandle::from_store(store_entity.read(cx));
                match event {
                    TagDialogEvent::Create { name, message } => {
                        let (name, message) = (name.clone(), message.clone());
                        // 消费掉右键带入的目标：标签落在用户右键的那个提交上，
                        // 而不是 HEAD。取走后清空，避免下一次无关的创建沿用旧目标。
                        let target = this.tag_target_oid.take();
                        store_entity.update(cx, |s, cx| {
                            s.pending_writes += 1;
                            handle.create_tag_at(name, message, target, cx);
                        });
                    }
                    TagDialogEvent::Delete(name) => {
                        let name = name.clone();
                        store_entity.update(cx, |s, cx| {
                            s.pending_writes += 1;
                            handle.delete_tag(name, cx);
                        });
                    }
                    TagDialogEvent::Push(name) => {
                        let name = name.clone();
                        store_entity.update(cx, |s, cx| {
                            s.pending_writes += 1;
                            // 远端交给 core 的默认远端规则决定：弹窗不替用户
                            // 猜「推哪个远端」，pin 一个会让多远端仓库出错。
                            handle.push_tag(name, None, cx);
                        });
                    }
                    TagDialogEvent::Dismiss => {}
                }
                cx.notify();
            },
        )
        .detach();

        self.tag_dialog = Some(modal.clone());
        modal
    }

    /// 取（必要时构造）推送弹窗。
    fn ensure_push_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<PushDialogModal> {
        if let Some(existing) = &self.push_dialog {
            return existing.clone();
        }
        let modal = cx.new(|cx| PushDialogModal::with_window(window, cx));

        cx.subscribe_in(
            &modal,
            window,
            |this, _, event: &PushDialogEvent, _window, cx| {
                let store_entity = this.repo_store.clone();
                let handle = StoreHandle::from_store(store_entity.read(cx));
                match event {
                    PushDialogEvent::Push(opts) => {
                        let opts = opts.clone();
                        // 与顶栏同步共用在飞守卫：已有同步在跑时
                        // 不重复推送，提示后放弃本次确认。
                        let mut busy = None;
                        store_entity.update(cx, |s, cx| {
                            if !s.try_begin_sync(SyncKind::Push) {
                                busy = s.sync_in_flight;
                                return;
                            }
                            s.pending_writes += 1;
                            handle.push_with_options(opts, cx);
                            cx.notify();
                        });
                        if let Some(running) = busy {
                            this.toast_stack.update(cx, |stack, cx| {
                                stack.push(
                                    if i18n::is_zh() {
                                        format!("{} 正在进行中，请等它完成", running.label())
                                    } else {
                                        format!("{} is already running", running.label())
                                    },
                                    ToastKind::Warning,
                                    cx,
                                );
                                cx.notify();
                            });
                        }
                    }
                    PushDialogEvent::SelectRemote(remote) => {
                        let remote = remote.clone();
                        store_entity.update(cx, |_, cx| {
                            handle.load_push_preview(Some(remote), cx);
                        });
                    }
                    PushDialogEvent::Refresh(remote) => {
                        let remote = remote.clone();
                        // 联网刷新：显式触发，走 fetch_and_preview。
                        // 必须经 `update` 进入 `RepoStore` 上下文 —— 该方法要在
                        // 实体上回填 `push_preview`。
                        //
                        // **这里不能自己 `pending_writes += 1`。**
                        // `fetch_and_preview` 内部走 `spawn_write_with_result`，
                        // 那条路径在开始时已经加一、完成时减一。外面再加一次就
                        // 只加不减 —— 计数器只涨不落，`pending_writes` 永远 > 0，
                        // 后续所有「写操作进行中」的 UI 判定都会错。
                        let mut busy = None;
                        store_entity.update(cx, |s, cx| {
                            if !s.try_begin_sync(SyncKind::Fetch) {
                                busy = s.sync_in_flight;
                                return;
                            }
                            handle.fetch_and_preview(remote, cx);
                            cx.notify();
                        });
                        if let Some(running) = busy {
                            this.toast_stack.update(cx, |stack, cx| {
                                stack.push(
                                    if i18n::is_zh() {
                                        format!("{} 正在进行中，请等它完成", running.label())
                                    } else {
                                        format!("{} is already running", running.label())
                                    },
                                    ToastKind::Warning,
                                    cx,
                                );
                                cx.notify();
                            });
                        }
                    }
                    PushDialogEvent::Dismiss => {}
                }
                cx.notify();
            },
        )
        .detach();

        self.push_dialog = Some(modal.clone());
        modal
    }

    /// 绑定一个真实仓库并触发首轮刷新与文件监听。
    ///
    /// 换仓库时面板不重建，只换共享状态——重建会丢掉用户的栏宽调整。
    ///
    /// **顺序很重要：先做一次 `update` 把状态装进去，再在它外面单独发起
    /// 刷新。** 若把刷新塞进同一个 `update` 闭包内，闭包里的
    /// `StoreHandle::refresh_*` 又会 `update` 同一个实体，触发 GPUI 的
    /// `cannot update X while it is already being updated`（实测 abort）。
    pub fn attach_repo(
        &mut self,
        store: RepoStore,
        session_store: Arc<SessionStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(old_stop) = self.watcher_stop.take() {
            old_stop.store(true, Ordering::SeqCst);
        }

        // 切仓库时清理上一仓库的符号索引/轮询/标签目标/初始化提示。
        self.symbols_host = None;
        self.symbols_polling = false;
        self.symbols_poll_task = None;
        self.symbols_poll_retry = None;
        self.pending_goto_symbol = None;
        self.tag_target_oid = None;
        self.pending_init_root = None;

        let path = store.active_path.clone();
        let repo_handle = store.repo().cloned();
        let ids = store.ids();
        let branch = store.branch_name().to_string();
        let root = store.root_key().to_string();
        let root_path = store.root().map(|p| p.to_path_buf());

        // 切仓库前重置各视图增量同步游标，避免新仓库代数为 0 时被旧游标跳过。
        self.last_diff_gen = 0;
        self.last_diff_scope = crate::state::DiffScope::Unstaged;
        self.last_history_gen = 0;
        self.last_commit_diffs_gen = 0;
        self.last_stash_diff_gen = 0;
        self.last_merge_gen = 0;
        self.last_blame_gen = 0;
        self.last_status_gen = 0;
        self.last_stash_count = 0;

        // 第 1 步：装状态，并顺带置「加载中」标记。
        self.repo_store.update(cx, |slot, cx| {
            slot.replace_with(store);
            slot.loading_status = true;
            cx.notify();
        });

        if let Some(ref r) = root_path {
            let r_clone = r.clone();
            self.tab_host.update(cx, |host, _| {
                host.bind_session(r_clone, session_store);
            });
            self.start_watcher(r.clone(), cx);
            // 符号索引持有者随仓库绑定创建（只建持有者、不建索引，
            // 构建仍惰性触发），hover 查询上下文随之注入编辑器。
            self.symbols_host = Some(crate::symbols_host::SymbolsHost::new(r.clone()));
        }
        self.install_definition_context(cx);

        // 第 2 步：发起首轮刷新。`update` 已返回，实体不再处于 updated 状态，
        // 因此这里再 `update` 一次是安全的（refresh_* 内部只在 spawn 里写）。
        let store_entity = self.repo_store.clone();
        store_entity.update(cx, |_, cx| {
            let handle = StoreHandle::new(ids, repo_handle);
            handle.refresh_status(cx);
            handle.refresh_branches(cx);
            handle.refresh_stashes(cx);
            handle.load_commit_messages(cx);
            if let Some(p) = path {
                handle.refresh_diff(p, cx);
            }
        });

        // 窗口标题带上仓库名，多窗口时靠它区分。
        window.set_window_title(&window_title(&root, &branch));

        // 有仓库就是 Git 模式；非 Git 窗口不走这里（见 `attach_plain_directory`）。
        self.apply_workspace_mode(window, cx);
    }

    /// 接入一个非 Git 目录（或单文件的父目录）作为纯编辑工作区。
    ///
    /// 与 `attach_repo` 的区别：不建 `RepoStore`、不启动 watcher、不拉取
    /// 任何 Git 状态——占位 store 原样保留（`has_repo()` 为 false）。
    /// 只做编辑必需的事：绑定会话目录键（关窗时草稿与 Tab 才能落盘）、
    /// 加载文件树（`list_tracked_files` 是纯文件遍历，不依赖 git）、
    /// 关掉底栏 Git 日志。模式由调用方在调用前写入 `workspace_mode`
    ///（单文件 / 草稿 / 普通目录）；调用后按模式收起 Git 面板。
    pub fn attach_plain_directory(
        &mut self,
        root: PathBuf,
        session_store: Arc<SessionStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(old_stop) = self.watcher_stop.take() {
            old_stop.store(true, Ordering::SeqCst);
        }
        // 非 Git 工作区没有符号索引：清掉上一仓库的持有者与
        // hover 上下文，编辑器不再画定义下划线。
        self.symbols_host = None;
        self.symbols_polling = false;
        self.symbols_poll_task = None;
        self.symbols_poll_retry = None;
        self.install_definition_context(cx);
        self.repo_store.update(cx, |s, _| {
            s.bind_plain_directory(&root);
        });
        self.tab_host.update(cx, |host, _| {
            host.bind_session(root.clone(), session_store);
        });
        // 文件树后台扫描，不在 UI 线程同步遍历目录。
        self.left_panel.update(cx, |tree, cx| {
            tree.loaded = false;
            tree.load_files_async(root.clone(), cx);
        });
        let title = format!("FlintEdit — {}", root.to_string_lossy());
        window.set_window_title(&title);
        // 非 Git 窗口默认不展开底栏 Git 日志：里面没有可看的命令。
        if self.bottom_open {
            self.toggle_bottom(window, cx);
        }
        self.apply_workspace_mode(window, cx);
    }

    /// 在非 Git 工作区里打开单个文件（`flint <file>` 的入口）。
    ///
    /// `path` 是相对 `root`（父目录）的路径，`root` 是父目录。
    /// 打开后切到编辑器面板。
    pub fn open_single_file(
        &mut self,
        path: String,
        root: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tab_host.update(cx, |host, cx| {
            host.open_path(&path, &root, window, cx);
        });
        self.show_editor(window, cx);
    }

    /// 处理外部文件拖放：文件夹按打开仓库处理，文件逐个开 Tab
    ///（图片走图片预览 Tab，由 TabHost 按扩展名分流）。
    /// 工作区内的文件用相对路径打开，工作区外的文件以父目录为根
    /// 打开，与单文件启动路径一致。
    pub fn handle_dropped_paths(
        &mut self,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let root = self.repo_store.read(cx).root().map(|p| p.to_path_buf());
        let mut opened_file = false;
        for action in classify_dropped_paths(paths, root.as_deref()) {
            match action {
                DroppedPath::Directory(dir) => {
                    cx.emit(WorkbenchEvent::OpenRepo(dir));
                    return;
                }
                DroppedPath::File { root, rel } => {
                    self.tab_host.update(cx, |host, cx| {
                        host.open_path_in_window(rel, root, true, window, cx);
                    });
                    opened_file = true;
                }
            }
        }
        if opened_file {
            self.show_editor(window, cx);
        }
    }

    /// 打开一个无标题草稿 Tab（`scratch:untitled-1`，空内容）。
    ///
    /// 已有同名草稿时直接切过去，不重复建。内容为空；保存走 `save_active`
    /// 的 scratch 短路（仍需另存流程，Phase 2 不新造保存对话框）。
    pub fn open_untitled(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tab_host.update(cx, |host, cx| {
            host.open_scratch_with_content(
                "scratch:untitled-1".to_string(),
                String::new(),
                window,
                cx,
            );
        });
        self.show_editor(window, cx);
    }

    /// 启动后台 `RepoWatcher` 循环：外部 `git checkout` / 文件改动 500ms 内触发增量刷新。
    fn start_watcher(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let stop = Arc::new(AtomicBool::new(false));
        self.watcher_stop = Some(stop.clone());

        cx.spawn(async move |this, cx| {
            let watcher_res = cx
                .background_executor()
                .spawn(async move { RepoWatcher::new(&root) })
                .await;
            let Ok(mut watcher) = watcher_res else {
                return;
            };

            // **把 `RepoWatcher` 的所有权 move 进一个专属 OS 线程**（决策 #19），
            // 彻底消除原来的 `unsafe { &*(ptr as *const RepoWatcher) }`。
            //
            // 为什么不是 `Arc<RepoWatcher>`：`next_batch(&self)` 内部是
            // `mpsc::Receiver::recv_timeout`，而 `Receiver` 是 `!Sync`，
            // 装进 `Arc` 后 future 不再 `Send`，`background_executor().spawn`
            // 直接拒绝编译。这也是原实现不得不借用裸指针的真正原因。
            //
            // 为什么不是 `Arc<Mutex<RepoWatcher>>`：决策 #19 **明令禁止**。
            // 后台线程会在持锁状态下阻塞在 `recv_timeout` 里，此时切仓/销毁
            // 路径若也要取锁就会直接死锁。
            //
            // 采用「watcher 归线程 + batch 走 channel」：线程独占 watcher
            // 因而无需任何同步原语，GPUI 侧的 async 循环只消费 channel。
            // 线程在 `stop` 置位后自行退出并 drop watcher（释放 FSEvents）。
            let (batch_tx, batch_rx) = std::sync::mpsc::channel();
            // `Receiver` 是 `!Sync` 且不可 clone，因此用 `Mutex` 包一层让它
            // 能被 async 块共享。**这把锁与被禁止的
            // `Arc<Mutex<RepoWatcher>>` 是两回事**：此处锁里只有一次带超时
            // 的 `recv_timeout`，没有任何其它路径会去抢它（`stop` 是独立的
            // 原子量），因此不存在「持锁阻塞 + 另一路径等锁」的死锁组合。
            let batch_rx = Arc::new(std::sync::Mutex::new(batch_rx));
            let stop_for_thread = stop.clone();
            std::thread::Builder::new()
                .name("flint-repo-watcher".to_string())
                .spawn(move || {
                    while !stop_for_thread.load(Ordering::SeqCst) {
                        if let Some(batch) = watcher.next_batch(Duration::from_millis(250)) {
                            // 接收端已丢弃说明窗口关了，直接退出。
                            if batch_tx.send(batch).is_err() {
                                break;
                            }
                        }
                    }
                    watcher.shutdown();
                })
                .ok();

            while !stop.load(Ordering::SeqCst) {
                let batch = cx
                    .background_executor()
                    .spawn({
                        let rx_stop = stop.clone();
                        let rx = batch_rx.clone();
                        // 在后台阻塞等待一小批事件；退出路径最多等 250ms。
                        async move {
                            if rx_stop.load(Ordering::SeqCst) {
                                return None;
                            }
                            rx.lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .recv_timeout(Duration::from_millis(250))
                                .ok()
                        }
                    })
                    .await;

                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if let Some(b) = batch {
                    let needs_refresh = b.git_state_changed || !b.paths.is_empty() || b.is_bulk;
                    if needs_refresh {
                        let _ = this.update(cx, |wb, cx| {
                            let store_entity = wb.repo_store.clone();
                            let handle = StoreHandle::from_store(store_entity.read(cx));
                            store_entity.update(cx, |s, cx| {
                                handle.refresh_status(cx);
                                handle.refresh_branches(cx);
                                // 外部提交后 Amend 回填缓存也要跟上。
                                handle.load_commit_messages(cx);
                                // 外部 `git stash push/pop` 只动 .git，
                                // 不刷 stash 列表的话 NavRail 角标与
                                // Stash 面板会一直停在旧计数（实机复现）。
                                handle.refresh_stashes(cx);
                                if let Some(p) = s.active_path.clone() {
                                    handle.refresh_diff(p, cx);
                                }
                            });
                            if b.is_bulk || !b.paths.is_empty() {
                                if let Some(root) =
                                    store_entity.read(cx).root().map(|p| p.to_path_buf())
                                {
                                    wb.left_panel.update(cx, |tree, cx| {
                                        tree.load_files_async(root, cx);
                                    });
                                }
                                // 路径增删即作废全局搜索的文件索引（决策 #35）。
                                // TTL 兜底丢失的事件，watcher 保证实时性 —— 两条
                                // 都要，缺任一条都会出现「新建的文件搜不到」。
                                if let Some(panel) = wb.find_in_files.clone() {
                                    panel.read(cx).invalidate_index();
                                }
                                // 符号索引同理做增量重解析。不接这一步的话，
                                // 用户改完一个函数名再按 F12 会跳到旧位置 ——
                                // 索引只在首次构建时读过文件，此后完全过期。
                                if let Some(host) = wb.symbols_host.as_mut() {
                                    host.apply_changes(&b.paths);
                                }
                            }
                        });
                    }
                }
            }
            // watcher 由专属线程持有并在其退出时 `shutdown()` 释放，
            // 这里不再碰它。
        })
        .detach();
    }

    /// 恢复上次会话的 Tab、Commit 草稿与布局（展开目录、左栏面板）。
    pub fn restore_tabs(
        &mut self,
        snapshot: SessionSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 布局先恢复，且不依赖 Tab 是否存在：展开目录直接灌回文件树
        // （文件列表异步加载回来后按同一集合摊平，顺序无关）；
        // 左栏面板走与 NavRail 点击相同的 `select_nav_item`，
        // Git 专属面板在非 Git 模式下由解析函数回退文件面板。
        let expanded: std::collections::HashSet<String> =
            snapshot.expanded_dirs.iter().cloned().collect();
        self.left_panel.update(cx, |tree, cx| {
            tree.expanded = expanded;
            cx.notify();
        });
        let left_item = parse_left_panel(&snapshot.left_panel, self.effective_mode(cx).is_git());
        if left_item != NavRailItem::Files {
            self.select_nav_item(left_item, window, cx);
        }

        if !snapshot.commit_draft.is_empty() {
            let draft = snapshot.commit_draft.clone();
            self.repo_store.update(cx, |s, _| {
                s.commit_draft = draft.clone();
            });
            self.changes_panel.update(cx, |panel, cx| {
                panel.set_message(&draft, window, cx);
            });
        }

        let root_for_eager = match self.repo_store.read(cx).root().map(|p| p.to_path_buf()) {
            Some(r) => r,
            None => return,
        };

        // 惰性路径（默认）：只为 `active_index` 那一个 Tab 建 `EditorState`，
        // 其余只落占位。`FLINT_EAGER_RESTORE=1` 时仍走老的全量加载，
        // 供 A/B 对照。
        if !crate::startup_trace::eager_restore_from_env() {
            self.tab_host.update(cx, |host, cx| {
                host.restore_session_tabs(&snapshot, window, cx);
            });
            return;
        }

        let active_idx = snapshot.active_index.unwrap_or(0);
        let session_store = self.tab_host.read(cx).session_store_handle();

        for (i, tab) in snapshot.tabs.into_iter().enumerate() {
            // 草稿缓冲区（`scratch:*`）没有磁盘文件，只能从 SessionStore
            // 的 drafts 里恢复内容。旧实现直接 `continue` 跳过，于是用户
            // 上次没保存的草稿在重启后整体消失。
            if crate::workbench::tabs::is_scratch_path(&tab.path) {
                let content = session_store
                    .as_ref()
                    .and_then(|store| {
                        store.load_draft(&root_for_eager.to_string_lossy(), &tab.path)
                    })
                    .unwrap_or_default();
                let path = tab.path.clone();
                self.tab_host.update(cx, |host, cx| {
                    host.open_scratch_with_content(path, content, window, cx);
                    if i == active_idx {
                        host.activate(host.tabs.tabs.len().saturating_sub(1), Some(window), cx);
                    }
                });
                continue;
            }
            let path = tab.path.clone();
            let root_clone = root_for_eager.clone();
            self.tab_host.update(cx, |host, cx| {
                host.open_path_in_window(path, root_clone, i == active_idx, window, cx);
            });
        }
    }

    /// 关窗 / 退出前同步拆除本窗口的 QuickLook 原生附件，
    /// 顺序要求见 `TabHost::teardown_quicklook_views`。
    pub fn teardown_quicklook_views(&self, cx: &mut App) {
        self.tab_host
            .update(cx, |host, _| host.teardown_quicklook_views());
    }

    /// 退出前同步采集会话快照与脏缓冲，供 `ExitFlush` 落盘。
    pub fn flush_session(&self, store: &SessionStore, cx: &App) -> Vec<String> {
        let (root_key, commit_draft) = {
            let s = self.repo_store.read(cx);
            (s.root_key().to_string(), s.commit_draft.clone())
        };
        if root_key.is_empty() {
            return Vec::new();
        }
        let data = self.tab_host.read(cx).collect_exit_data(cx);
        // `data.tabs` 已经是完整 `TabSnapshot`（惰性 Tab 原样带出它恢复时那份，
        // 因此光标与滚动位置不丢），直接装进会话快照即可。
        // `recent_files` 不是退出时才产生的数据：它由 `open_path` 持续写入
        // 已有的会话文件。退出时必须把盘上那份**原样带过去**，否则这里用
        // `..Default::default()` 就等于每次关窗都把 Cmd+E 的历史清空。
        let recent_files = store
            .load_snapshot(&root_key)
            .map(|s| s.recent_files)
            .unwrap_or_default();
        // 布局采集：展开目录排序后落盘（HashSet 迭代序不稳定，
        // 排序保证 state.json 可比对）；左栏面板只记实际挂载的
        // `left_shown`，GitLog / Settings 不是左栏面板、不入表。
        let mut expanded_dirs: Vec<String> =
            self.left_panel.read(cx).expanded.iter().cloned().collect();
        expanded_dirs.sort();
        let snapshot = SessionSnapshot {
            tabs: data.tabs,
            active_index: data.active,
            commit_draft,
            recent_files,
            expanded_dirs,
            left_panel: left_panel_id(self.left_shown).to_string(),
        };
        ExitFlush {
            store,
            repo_root: &root_key,
            snapshot,
            drafts: data.drafts,
        }
        .run()
    }

    /// 启动埋点用：`(尚未构造的非首屏面板数, 已建实体的 Tab 数, 惰性 Tab 数)`。
    ///
    /// 三个数字合起来就是「惰性化到底省掉了多少构造」的证据：
    /// 冷启动做完后期望 `lazy_panels = 4`、`lazy_tabs = N-1`。
    pub fn startup_counts(&self, cx: &App) -> (usize, usize, usize) {
        let lazy_panels = count_lazy_panels(
            self.graph_view.is_some(),
            self.merge_view.is_some(),
            self.stash_panel.is_some(),
            self.quick_open.is_some(),
        );
        let host = self.tab_host.read(cx);
        (
            lazy_panels,
            host.materialized_tab_count(),
            host.lazy_tab_count(),
        )
    }

    /// 切换底栏开关（Cmd+J 等）。
    ///
    /// 底栏默认不挂载（见 `install_layout`）：首次打开时才 `set_dock`，
    /// 之后用 `toggle_dock` 开关。开关状态以 DockArea 的 `is_dock_open`
    /// 为准同步回 `bottom_open`，避免用户点 Dock 自带折叠按钮后两边漂移。
    pub fn toggle_bottom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 已展开命令日志时关闭；抽屉里是 Git Log 时切换为命令日志。
        if self.bottom_open && self.bottom_kind == BottomKind::CommandLog {
            self.close_bottom_drawer(window, cx);
            return;
        }
        // 非 Git 模式没有 Git 命令日志可看，不允许打开。
        if !self.effective_mode(cx).is_git() {
            self.bottom_open = false;
            return;
        }
        let bottom_bar = self.bottom_bar.clone();
        self.dock_area.update(cx, |area, cx| {
            area.set_dock(
                DockPlacement::Bottom,
                DockLayout::tabs()
                    .panel_view(Arc::new(PanelHandle::new(bottom_bar)), cx)
                    .active_index(0),
                window,
                cx,
            );
            area.set_dock_size(DockPlacement::Bottom, BOTTOM_DOCK_HEIGHT, window, cx);
        });
        self.bottom_open = true;
        self.bottom_kind = BottomKind::CommandLog;
        self.bottom_bar.update(cx, |bar, cx| bar.mark_seen(cx));
        self.status_bar.update(cx, |sb, cx| {
            sb.last_failure = None;
            cx.notify();
        });
        cx.notify();
    }

    /// 切换内置终端抽屉（`Ctrl+\``）。首次打开才建面板实体并
    /// spawn shell（工作目录为仓库根，无仓库用主目录）；关闭只
    /// 收起抽屉，会话继续运行。非 Git 模式同样可用。
    pub fn toggle_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.bottom_open && self.bottom_kind == BottomKind::Terminal {
            self.close_bottom_drawer(window, cx);
            return;
        }
        let panel = match &self.terminal_panel {
            Some(panel) => panel.clone(),
            None => {
                let panel = cx.new(TerminalPanel::new);
                self.terminal_panel = Some(panel.clone());
                panel
            }
        };
        let store = self.repo_store.read(cx);
        let cwd = store
            .root()
            .map(|p| p.to_path_buf())
            .or_else(|| {
                // 非 Git 工作区：root_key 即绑定的目录路径。
                let key = store.root_key();
                (!key.is_empty()).then(|| std::path::PathBuf::from(key))
            })
            .filter(|p| p.is_dir())
            .or_else(|| std::env::var_os("HOME").map(std::path::PathBuf::from));
        panel.update(cx, |panel, cx| panel.ensure_session(cwd, cx));
        let panel_for_dock = panel.clone();
        self.dock_area.update(cx, |area, cx| {
            area.set_dock(
                DockPlacement::Bottom,
                DockLayout::tabs()
                    .panel_view(Arc::new(PanelHandle::new(panel_for_dock)), cx)
                    .active_index(0),
                window,
                cx,
            );
            area.set_dock_size(DockPlacement::Bottom, TERMINAL_DRAWER_HEIGHT, window, cx);
        });
        self.bottom_open = true;
        self.bottom_kind = BottomKind::Terminal;
        let focus = panel.read(cx).focus.clone();
        focus.focus(window, cx);
        cx.notify();
    }

    /// 当前生效的工作区模式：有仓库就是 Git 模式，否则用窗口的模式字段。
    ///
    /// `attach_repo` 之后仓库状态是唯一事实来源，`workspace_mode` 字段
    /// 只决定「没有仓库时」窗口算单文件、草稿还是普通目录。
    pub fn effective_mode(&self, cx: &App) -> WorkspaceMode {
        if self.repo_store.read(cx).has_repo() {
            WorkspaceMode::GitRepo
        } else {
            self.workspace_mode
        }
    }

    /// 按当前模式重建左栏（单面板组，默认回到文件树）。
    ///
    /// 非 Git 模式下 Changes / Stash 面板不存在于左栏：左栏只挂文件树，
    /// NavRail 的 Git 专属项也不画（`visible_items`），快捷键走
    /// `select_nav_item` 的提示兜底。Git 模式同样先回到文件树，
    /// 变更 / Stash 由 NavRail 点击时再单面板挂载。
    ///
    /// 只在 `attach_repo` / `attach_plain_directory` 末尾调用（开窗建仓
    /// 时），不在会话中途跑；`set_dock` 保留栏宽，不打乱用户拖过的宽度。
    fn apply_workspace_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_git = self.effective_mode(cx).is_git();
        if !is_git {
            // 非 Git 模式连底栏都不留。
            self.dock_area.update(cx, |area, cx| {
                area.remove_dock(DockPlacement::Bottom, window, cx);
            });
            self.bottom_open = false;
        }
        self.nav_rail_active = NavRailItem::Files;
        let left_panel = self.left_panel.clone();
        // force：模式切换后左栏必须确定是文件树，哪怕记录上已经是。
        self.show_left_panel(NavRailItem::Files, left_panel, true, window, cx);
    }

    /// NavRail 点击 / 快捷键的统一入口。
    ///
    /// 非 Git 模式下 Git 专属项（Changes / Stash / Git Log）不切面板，
    /// 只给一句提示——轨上这些项本来就不画，这条是快捷键（⌘0/⌘2/⌘9）
    /// 走进来的兜底。
    fn select_nav_item(&mut self, item: NavRailItem, window: &mut Window, cx: &mut Context<Self>) {
        if item.git_only() && !self.effective_mode(cx).is_git() {
            self.toast_stack.update(cx, |stack, cx| {
                stack.push(
                    i18n::tr(
                        "Not a Git repository; this panel is unavailable",
                        "当前不是 Git 仓库，该面板不可用",
                    )
                    .to_string(),
                    ToastKind::Warning,
                    cx,
                );
                cx.notify();
            });
            return;
        }
        // Settings 是模态窗，不切换左栏面板：轨的高亮保持在当前面板上，
        // 否则关窗后轨上还亮着 Settings，左栏却显示别的面板。
        if item != NavRailItem::Settings {
            self.nav_rail_active = item;
        }
        match item {
            NavRailItem::Files => {
                let panel = self.left_panel.clone();
                self.show_left_panel(NavRailItem::Files, panel, false, window, cx);
            }
            NavRailItem::Changes => {
                let panel = self.changes_panel.clone();
                self.show_left_panel(NavRailItem::Changes, panel, false, window, cx);
            }
            NavRailItem::Stash => {
                let stash = self.ensure_stash_panel(window, cx);
                self.show_left_panel(NavRailItem::Stash, stash, false, window, cx);
            }
            NavRailItem::Search => {
                // 模态已开时再点一次关闭，高亮回到左栏面板。
                let is_open = self.find_in_files.as_ref().is_some_and(|p| p.read(cx).open);
                if is_open {
                    if let Some(panel) = self.find_in_files.clone() {
                        panel.update(cx, |p, cx| {
                            p.hide_and_restore(window, cx);
                            cx.notify();
                        });
                    }
                    self.nav_rail_active = self.left_shown;
                } else {
                    self.open_find_in_files(window, cx);
                }
            }
            NavRailItem::GitLog => {
                // 抽屉已开着 Git Log 时再点一次关闭，高亮回到左栏面板。
                let graph_open = self.bottom_open
                    && self.bottom_kind == BottomKind::Graph
                    && self
                        .graph_view
                        .as_ref()
                        .is_some_and(|g| g.read(cx).file_filter().is_none());
                if graph_open {
                    self.close_bottom_drawer(window, cx);
                    self.nav_rail_active = self.left_shown;
                } else {
                    self.open_git_graph(window, cx);
                }
            }
            NavRailItem::Settings => {
                self.open_settings(window, cx);
            }
        }
        cx.notify();
    }

    /// 渲染 52px NavRail。
    ///
    /// 顶部 Files / Commit / Stash，底部 Log / Search / Settings；
    /// 非 Git 模式下 Git 专属项不画（`NavRailItem::visible_items`）。
    /// 轨上只画图标，名称与快捷键收进 Tooltip。
    ///
    /// 激活项蓝胶囊不随窗口焦点退平，失焦时仍可辨当前面板。
    fn render_nav_rail(&mut self, cx: &mut Context<Self>) -> Div {
        let colors = theme::colors(cx);
        let mode = self.effective_mode(cx);
        let active = self.nav_rail_active;
        let visible = NavRailItem::visible_items(mode);
        let top: Vec<NavRailItem> = visible
            .iter()
            .copied()
            .filter(|i| {
                !matches!(
                    i,
                    NavRailItem::GitLog | NavRailItem::Search | NavRailItem::Settings
                )
            })
            .collect();
        let bottom: Vec<NavRailItem> = visible
            .iter()
            .copied()
            .filter(|i| {
                matches!(
                    i,
                    NavRailItem::GitLog | NavRailItem::Search | NavRailItem::Settings
                )
            })
            .collect();

        // 角标计数：Changes 显示变更文件数，Stash 显示 stash 数；为 0 不画。
        let (change_count, stash_count) = {
            let store = self.repo_store.read(cx);
            (store.visible_change_count(), store.stashes.len())
        };
        let badge_for = |item: NavRailItem| match item {
            NavRailItem::Changes => badge_label(change_count),
            NavRailItem::Stash => badge_label(stash_count),
            _ => None,
        };
        let mut rail = div()
            .flex()
            .flex_col()
            .items_center()
            .w(px(NAV_RAIL_WIDTH_PX))
            .h_full()
            .flex_shrink_0()
            .bg(colors.surface_rail)
            .border_r_1()
            .border_color(colors.border);
        for item in top {
            let button = self.nav_rail_button(item, active, badge_for(item), &colors, cx);
            rail = rail.child(button);
        }
        rail = rail.child(div().flex_1());
        for item in bottom {
            let button = self.nav_rail_button(item, active, badge_for(item), &colors, cx);
            rail = rail.child(button);
        }
        rail
    }

    /// NavRail 上的一项按钮（纯图标，名称与快捷键在 Tooltip）。
    ///
    /// 图标继承父级的 `text_color`（与 Changes 面板的图标按钮同一写法）；
    /// 尺寸走 `Icon` 默认值，外层 20px 框只负责居中约束。选中态是
    /// 蓝胶囊底 + 白图标，非激活为银白图标。快捷键不在轨上显示，
    /// 只保留在菜单标注与键位绑定中。
    fn nav_rail_button(
        &mut self,
        item: NavRailItem,
        active: NavRailItem,
        badge: Option<String>,
        colors: &theme::FlintEditColors,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        // 前景与 hover / active 底一律走 rail_* token；
        // 激活态用柔和选中底搭配左侧 3px accent 竖条。
        let is_active = item == active;
        let bg = if is_active {
            colors.rail_active_bg
        } else {
            colors.surface_rail
        };
        let hover_bg = if is_active {
            colors.rail_active_bg
        } else {
            colors.rail_hover_bg
        };
        let fg = if is_active {
            colors.rail_fg
        } else {
            colors.rail_fg_muted
        };
        attach_tooltip(
            div().id(ElementId::Name(SharedString::from(format!(
                "nav-rail-{item:?}"
            )))),
            tooltip_label(item.label(), Some(&item.shortcut())),
        )
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .w(px(40.))
        .h(px(34.))
        .my_1()
        .rounded_full()
        .cursor_pointer()
        .bg(bg)
        .hover(move |style| style.bg(hover_bg))
        .active(move |style| style.bg(hover_bg))
        .text_color(fg)
        .child(
            div()
                .w(px(20.))
                .h(px(20.))
                .flex()
                .items_center()
                .justify_center()
                .child(icon(item.icon())),
        )
        .when_some(badge, |d, badge| {
            d.child(
                div()
                    .absolute()
                    .top(px(1.))
                    .right(px(1.))
                    .min_w(px(16.))
                    .h(px(16.))
                    .px_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .border_1()
                    .border_color(colors.surface_rail)
                    .bg(colors.accent)
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.accent_fg)
                    .child(SharedString::from(badge)),
            )
        })
        .on_click(cx.listener(move |this, _, window, cx| {
            this.select_nav_item(item, window, cx);
        }))
    }
}

/// 统计尚未构造的非首屏面板数（最多 4 个：拓扑图、合并解决器、Stash、QuickOpen）。
fn count_lazy_panels(
    has_graph: bool,
    has_merge: bool,
    has_stash: bool,
    has_quick_open: bool,
) -> usize {
    [!has_graph, !has_merge, !has_stash, !has_quick_open]
        .into_iter()
        .filter(|unbuilt| *unbuilt)
        .count()
}

/// 顶部支胶囊文案：`main ↑2 ↓0`（效果图样式，两个计数都显示）。
///
/// - 分支名为空（非 Git / 状态未读到）→ `None`，不画胶囊；
/// - 无上游 → 只显示分支名：ahead/behind 无从谈起，画 `↑0 ↓0`
///   会误导用户以为已与远程同步；
/// - 有上游 → 分支名 + `↑ahead ↓behind`，为 0 也显示，与效果图一致。
fn branch_pill_label(
    branch: &str,
    upstream: Option<&str>,
    ahead: usize,
    behind: usize,
    style: SyncArrowStyle,
) -> Option<String> {
    if branch.is_empty() {
        return None;
    }
    match (upstream, style) {
        (Some(_), SyncArrowStyle::Arrows) => Some(format!("{branch} ↑{ahead} ↓{behind}")),
        (Some(_), SyncArrowStyle::Plain) => Some(format!("{branch} +{ahead} -{behind}")),
        _ => Some(branch.to_string()),
    }
}

/// 顶部栏项目切换器文案：有项目显示项目名；空状态显示明确的
/// 打开动作，不显示应用名——紧邻窗口控制按钮时，应用名加下拉
/// 箭头容易被误读为应用菜单或窗口标题。省略号表示点击后打开
/// 目录选择器，与菜单项的省略号约定一致。
fn project_switcher_label(project_name: &str) -> String {
    if project_name.is_empty() {
        i18n::tr("Open Project…", "打开项目…").to_string()
    } else {
        project_name.to_string()
    }
}

/// 顶栏左侧内边距（`px_3` = 12px）。
const TOP_BAR_PADDING_LEFT_PX: f32 = 12.;
/// macOS 非全屏时为红绿灯预留的左内边距（12 + 3*14 + 2*8 + 8 = 78px）。
const MACOS_TRAFFIC_LIGHT_RESERVE_PX: f32 = 78.;
/// 顶栏最左侧 `top-panel-toggle` 图标按钮宽度（`ButtonSize::Md` icon-only）。
const TOP_BAR_TOGGLE_WIDTH_PX: f32 = 28.;
/// 顶栏子项间距（`gap_2` = 8px）。
const TOP_BAR_GAP_PX: f32 = 8.;

/// 计算 `#project-menu-anchor` 的左偏移，使其左边缘精确对齐 `#project-switcher`。
/// 顶栏 pill 单行文本容器：显式锁定 `line_height` 并保留省略截断块级语义，
/// 避免中英混排时回退字体默认行高撑偏行盒。
fn top_bar_pill_label(label: impl Into<SharedString>, font_size: f32) -> Div {
    div()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .text_size(px(font_size))
        .line_height(px(theme::ui_single_line_height(font_size)))
        .child(label.into())
}

fn project_menu_left(is_macos: bool, is_fullscreen: bool) -> f32 {
    let base = if is_macos && !is_fullscreen {
        MACOS_TRAFFIC_LIGHT_RESERVE_PX
    } else {
        TOP_BAR_PADDING_LEFT_PX
    };
    base + TOP_BAR_TOGGLE_WIDTH_PX + TOP_BAR_GAP_PX
}

/// 项目下拉菜单的「最近项目」条目：`(路径, 是否当前项目)`。
///
/// 当前项目始终在列并打勾——它可能不在最近列表里（普通目录、
/// 首次打开尚未落盘），此时插到最前；其余按最近顺序去重，
/// 总数截断到 `limit`，菜单内滚动查看。
fn project_menu_entries(
    recent: &[String],
    current: Option<&str>,
    limit: usize,
) -> Vec<(String, bool)> {
    let mut out: Vec<(String, bool)> = Vec::new();
    if let Some(current) = current.filter(|c| !c.is_empty()) {
        out.push((current.to_string(), true));
    }
    for path in recent {
        if path.is_empty() || out.iter().any(|(p, _)| p == path) {
            continue;
        }
        out.push((path.clone(), false));
        if out.len() >= limit {
            break;
        }
    }
    out.truncate(limit);
    out
}

/// 项目路径的父目录短标签：只留最后两级，前缀省略号表示
/// 前面还有层级。同名项目靠它区分，又不把整条长路径塞进菜单。
fn project_parent_label(path: &str) -> String {
    let parent = std::path::Path::new(path).parent();
    let Some(parent) = parent else {
        return String::new();
    };
    let parts: Vec<String> = parent
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(os) => Some(os.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    match parts.len() {
        0 => String::new(),
        1 => parts[0].clone(),
        2 => parts.join("/"),
        n => format!("…/{}/{}", parts[n - 2], parts[n - 1]),
    }
}

/// 项目路径的显示名：最后一级目录名；取不到时回退整条路径。
fn project_path_name(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| path.to_string())
}

/// 切回编辑器后的 NavRail 高亮。
///
/// GitLog 高亮对应的是中心拓扑图，不是左栏面板；离开拓扑图后
/// 回到左栏当前面板。其它高亮本来就与左栏一致，保持不变。
fn nav_active_after_show_editor(active: NavRailItem, left_shown: NavRailItem) -> NavRailItem {
    if matches!(active, NavRailItem::GitLog | NavRailItem::Search) {
        left_shown
    } else {
        active
    }
}

/// 左栏面板的持久化标识（`state.json` 的 `left_panel`）。
///
/// 只覆盖能真正挂在左栏的三项；GitLog 是底栏抽屉、Settings 是
/// 模态窗，都不是左栏面板，落盘时按文件面板记，恢复时不误切。
fn left_panel_id(item: NavRailItem) -> &'static str {
    match item {
        NavRailItem::Changes => "changes",
        NavRailItem::Stash => "stash",
        _ => "files",
    }
}

/// 解析持久化的左栏面板标识。
///
/// 空串（旧版 `state.json`）与未知值回退文件面板；Changes / Stash
/// 只在 Git 模式恢复，非 Git 模式回退文件面板——与快捷键走
/// `select_nav_item` 时的模式判定一致。
fn parse_left_panel(id: &str, is_git: bool) -> NavRailItem {
    match id {
        "changes" if is_git => NavRailItem::Changes,
        "stash" if is_git => NavRailItem::Stash,
        _ => NavRailItem::Files,
    }
}

/// NavRail 角标文案：0 不画，超过 99 显示 `99+`，避免撑宽 52px 轨。
fn badge_label(count: usize) -> Option<String> {
    match count {
        0 => None,
        1..=99 => Some(count.to_string()),
        _ => Some("99+".to_string()),
    }
}

/// 目录选择器失败时给用户看的文案。
///
/// 抽成纯函数是为了可测：真实调用点需要 GPUI `Context`（`toast` 发事件），
/// 而本仓库的测试全是普通 `#[test]`，不建 GPUI 上下文。
///
/// 文案必须把 Linux 的具体依赖说清楚：缺 `xdg-desktop-portal` 时
/// `prompt_for_paths` 返回错误，原来的 `if let Ok(Ok(Some(..)))` 会把它吞掉，
/// 用户按 `Ctrl+O` 毫无反应，无法判断是坏了还是自己没按对。
/// 窗口标题。非 Git / 单文件模式没有分支，只显示根路径，避免空的 `()`；
/// Git 模式分支未读到时 `branch_name()` 给 `(未知)`，标题保留该占位。
fn window_title(root: &str, branch: &str) -> String {
    if branch.is_empty() {
        format!("FlintEdit — {root}")
    } else {
        format!("FlintEdit — {root} ({branch})")
    }
}

fn path_picker_failure_message(reason: &str) -> String {
    if i18n::is_zh() {
        format!(
            "无法打开目录选择器：{reason}（Linux 需安装 xdg-desktop-portal \
             及桌面后端，如 xdg-desktop-portal-gtk）"
        )
    } else {
        format!(
            "Could not open the directory picker: {reason} (on Linux, install \
             xdg-desktop-portal and a desktop backend such as xdg-desktop-portal-gtk)"
        )
    }
}

// ---------------------------------------------------------------------------
// 面板的可停靠实现
// ---------------------------------------------------------------------------
//
// 所有停靠面板实现同一组 trait：`EventEmitter<PanelEvent>` + `Focusable` +
// `BasePanel` + `Panel`。

macro_rules! dockable_panel_impls {
    ($ty:ty, $name:literal, $title:expr) => {
        impl EventEmitter<PanelEvent> for $ty {}

        impl Focusable for $ty {
            fn focus_handle(&self, _: &App) -> FocusHandle {
                self.focus.clone()
            }
        }

        impl BasePanel for $ty {
            fn panel_name(&self) -> &'static str {
                $name
            }
        }

        impl Panel for $ty {
            /// 折叠成窄条时只剩这条标签，必须是给人看的文案。
            ///
            /// 不返回 `None` 会让渲染回落到 `panel_name()`，也就是
            /// `flint-changes` 这样的内部注册名直接显示在 Tab 上。
            fn tab_name(&self, _cx: &App) -> Option<SharedString> {
                Some(SharedString::from($title))
            }

            fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                $title
            }

            /// 单面板组不画 Dock 标题条：面板自带面板头（或 TabBar），
            /// 分组条是效果图里不存在的那一层。
            fn title_bar(&self, _cx: &App) -> bool {
                false
            }
        }
    };
}

dockable_panel_impls!(ChangesPanel, "flint-changes", i18n::tr("Changes", "变更"));
dockable_panel_impls!(FileTreePanel, "flint-file-tree", i18n::tr("Files", "文件"));
dockable_panel_impls!(TabHost, "flint-tab-host", i18n::tr("Editor", "编辑器"));
dockable_panel_impls!(BottomBar, "flint-git-log", i18n::tr("Git Log", "Git 日志"));
dockable_panel_impls!(
    TerminalPanel,
    "flint-terminal",
    i18n::tr("Terminal", "终端")
);

/// 三个新面板的 `focus` 都是 `Option<FocusHandle>`（便于无窗口单测），
/// 因此不能套上面那个宏 —— 宏假定 `focus: FocusHandle`。
/// 手写一遍这组 trait 只多十几行，换回的是「视图逻辑可以脱离 GPUI 测试」。
macro_rules! optional_focus_panel_impls {
    ($ty:ty, $name:literal, $title:expr) => {
        impl EventEmitter<PanelEvent> for $ty {}

        impl Focusable for $ty {
            fn focus_handle(&self, cx: &App) -> FocusHandle {
                self.focus.clone().unwrap_or_else(|| cx.focus_handle())
            }
        }

        impl BasePanel for $ty {
            fn panel_name(&self) -> &'static str {
                $name
            }
        }

        impl Panel for $ty {
            fn tab_name(&self, _cx: &App) -> Option<SharedString> {
                Some(SharedString::from($title))
            }

            fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
                $title
            }

            /// 单面板组不画 Dock 标题条（同 `dockable_panel_impls`）。
            fn title_bar(&self, _cx: &App) -> bool {
                false
            }
        }
    };
}

optional_focus_panel_impls!(GitGraphView, "flint-git-graph", i18n::tr("Graph", "拓扑图"));
optional_focus_panel_impls!(
    MergeView,
    "flint-merge",
    i18n::tr("Merge Conflicts", "冲突解决")
);
optional_focus_panel_impls!(StashPanel, "flint-stash", "Stash");

impl EventEmitter<PanelEvent> for EditableDiff {}

impl Focusable for EditableDiff {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.focus.clone().unwrap_or_else(|| cx.focus_handle())
    }
}

impl BasePanel for EditableDiff {
    fn panel_name(&self) -> &'static str {
        "flint-diff"
    }
}

impl Panel for EditableDiff {
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("Diff"))
    }

    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        "Diff"
    }

    fn title_bar(&self, _cx: &App) -> bool {
        false
    }
}

impl Focusable for Workbench {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Workbench {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // `first_render_done`：主门禁指标。
        //
        // 打点位置在**函数入口**而不是返回前：GPUI 的 `render` 只是构造
        // 元素树，真正的布局与上屏发生在它返回之后；而元素树构造完成时
        // 「本次首帧要画什么」已经确定，剩下的工作是引擎的而非应用的。
        // 用入口时间会低估、用下一次 tick 会高估，因此取「构造完成」这个
        // 语义边界——本函数返回前的最后一刻与入口之间只差几十微秒。
        crate::startup_trace::trace().mark_first_render_once();

        // 消费 `Cmd+Click` 的待处理跳转意图（订阅回调拿不到 `&mut Window`）。
        if self.goto_definition_requested {
            self.goto_definition_requested = false;
            self.goto_definition_at_cursor(window, cx);
        }
        if let Some((symbol, path)) = self.pending_goto_symbol.take() {
            self.goto_definition_for_symbol(symbol, path, window, cx);
        }
        let colors = theme::colors(cx);
        // 状态栏终端图标激活态跟随抽屉真实状态（菜单/快捷键/
        // 状态栏三处开关都收敛到 bottom_open + bottom_kind）。
        let terminal_open = self.bottom_open && self.bottom_kind == BottomKind::Terminal;
        self.status_bar.update(cx, |sb, cx| {
            if sb.terminal_open != terminal_open {
                sb.terminal_open = terminal_open;
                cx.notify();
            }
        });
        // 弹窗未构造时不可能处于打开状态，因此 `None` 直接等价于「不画」。
        let qo_open = self.quick_open.as_ref().is_some_and(|qo| qo.read(cx).open);
        // 52px NavRail：渲染在主体行最左侧，DockArea 之外。
        // 失焦态弱化（Phase 4）：把窗口聚焦态传进去，失焦时激活项退平。
        let nav_rail = self.render_nav_rail(cx);

        // 非 Git 目录的提示横幅（决策 #50 的后续）。
        //
        // Phase 2 之前这里是一块全屏遮罩：用户只能「初始化或换目录」，
        // 编辑被完全挡住。现在目录已作为普通工作区接入（文件树与编辑器
        // 立即可用），提示降级为顶部一条可关闭的横幅，初始化按钮还在这里。
        let init_banner = self.pending_init_root.clone().map(|dir| {
            let colors = theme::colors(cx);
            let dir_label = dir.display().to_string();
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .w_full()
                .px_3()
                .py_2()
                .bg(colors.sidebar_bg)
                .border_b_1()
                .border_color(colors.border)
                .child(
                    div()
                        .flex_1()
                        .text_size(px(crate::ui_kit::theme::ui_font_size()))
                        .text_color(colors.text_muted)
                        .child(SharedString::from(if i18n::is_zh() {
                            format!("这个目录还不是 Git 仓库：{dir_label}")
                        } else {
                            format!("This directory is not a Git repository yet: {dir_label}")
                        })),
                )
                .child(
                    FlintButton::new(i18n::tr("Initialize Git Repository", "初始化 Git 仓库"))
                        .variant(ButtonVariant::Primary)
                        .size(ButtonSize::Sm)
                        .render(&colors)
                        .id("init-repo-button")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(dir) = this.pending_init_root.clone() {
                                this.pending_init_root = None;
                                cx.emit(WorkbenchEvent::InitRepo(dir));
                            }
                        })),
                )
                .child(
                    FlintButton::icon_only(FlintIconName::X)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Sm)
                        .tooltip(i18n::tr("Dismiss", "关闭"))
                        .render(&colors)
                        .id("dismiss-init-banner")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.pending_init_root = None;
                            cx.notify();
                        })),
                )
        });

        // 进行中 Git 操作提示条（AS 顶部「Merging <branch>」式）：
        // 与初始化横幅同层，画在顶部 chrome 条之下、主体行之上。
        // 状态与变更面板同源，外部命令行制造的 merge 冲突经
        // watcher 刷新同一份 status 后同样会出现在这里。
        let op_banner = {
            let store = self.repo_store.read(cx);
            store
                .status
                .as_deref()
                .and_then(|status| op_banner_model(status, i18n::is_zh()))
                .map(|model| {
                    let colors = theme::colors(cx);
                    let (bg, fg) = if model.has_conflicts {
                        (colors.log_error, colors.status_conflicted)
                    } else {
                        (colors.sidebar_bg, colors.text)
                    };
                    let label = model.label.clone();
                    let dialog_source = model.dialog_source.clone();
                    let action_button = if model.has_conflicts {
                        FlintButton::new(i18n::tr("Resolve Conflicts", "解决冲突"))
                            .variant(ButtonVariant::Primary)
                            .size(ButtonSize::Xs)
                            .render(&colors)
                            .id("op-banner-resolve")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                // 点击时重读状态拿最新冲突列表，避免
                                // 渲染后又新增/减少冲突时列表过期。
                                let paths = this
                                    .repo_store
                                    .read(cx)
                                    .status
                                    .as_deref()
                                    .map(|s| s.conflicted_paths())
                                    .unwrap_or_default();
                                this.open_conflict_dialog(
                                    dialog_source.clone(),
                                    paths,
                                    window,
                                    cx,
                                );
                            }))
                    } else {
                        FlintButton::new(i18n::tr("Open Changes", "打开变更面板"))
                            .variant(ButtonVariant::Primary)
                            .size(ButtonSize::Xs)
                            .render(&colors)
                            .id("op-banner-open-changes")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.select_nav_item(NavRailItem::Changes, window, cx);
                            }))
                    };
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .w_full()
                        .px_3()
                        .py_1()
                        .bg(bg)
                        .border_b_1()
                        .border_color(colors.border)
                        .child(
                            div()
                                .flex_none()
                                .text_color(fg)
                                .child(icon(FlintIconName::TriangleAlert)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                                .text_color(fg)
                                .child(SharedString::from(label)),
                        )
                        .child(action_button)
                })
        };

        // 顶部 chrome 条：项目名 + 分支胶囊 + 标签入口。macOS 为
        // Overlay Titlebar（系统标题栏透明、红绿灯融入本栏，见
        // `main::window_options`），本栏即标题栏：常驻渲染，左侧为
        // 红绿灯预留空间（全屏时收回），空白区可拖拽移窗、双击
        // 走系统标题栏双击语义。Linux 原生标题栏之下、内容区顶部，
        // 形态不变。非 Git 或分支未读到时只保留项目切换器与
        // 搜索、设置入口，分支与同步动作不画；未打开项目时切换器
        // 显示打开动作（见 `project_switcher_label`）。分支胶囊点击沿用
        // BranchPopover（与 ⌘B / 菜单同一入口）；标签入口两平台一致。
        let (branch_pill, sync_ahead, sync_behind) = {
            let store = self.repo_store.read(cx);
            match store.status.as_ref() {
                Some(status) => (
                    branch_pill_label(
                        &status.branch.head,
                        // 无上游配置时用同名远程跟踪分支回退比对，
                        // 否则只 fetch 过的分支看不到任何差异计数。
                        status
                            .branch
                            .upstream
                            .as_deref()
                            .or(status.branch.remote_ref.as_deref()),
                        status.branch.ahead,
                        status.branch.behind,
                        crate::workbench::settings::sync_arrow_style(),
                    ),
                    status.branch.ahead,
                    status.branch.behind,
                ),
                None => (None, 0, 0),
            }
        };
        // 项目名：仓库根目录名；为空表示未打开项目。点击展开
        // 项目下拉菜单（Open… / New Window / 最近项目）。
        let project_name = self
            .repo_store
            .read(cx)
            .root()
            .and_then(|r| r.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        let has_branch = branch_pill.is_some();
        // 同步在飞状态：顶栏同步按钮据此禁用并显示进行中，
        // 与 `run_sync` 的入口守卫同一数据源。
        let sync_in_flight = self.repo_store.read(cx).sync_in_flight;
        let top_bar = {
            // 顶部栏右侧动作按钮（图标 + 英文标签，Ghost 样式）。
            let sync_button = |id: &'static str,
                               icon_name: FlintIconName,
                               text: String,
                               action: SyncAction,
                               window: &mut Window,
                               cx: &mut Context<Self>| {
                let kind = match action {
                    SyncAction::Fetch => SyncKind::Fetch,
                    SyncAction::Pull => SyncKind::Pull,
                    SyncAction::Push => SyncKind::Push,
                };
                let running = sync_in_flight == Some(kind);
                FlintButton::new(if running {
                    format!("{text}…")
                } else {
                    text.clone()
                })
                .icon(icon_name)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
                .muted(true)
                .disabled(sync_in_flight.is_some())
                .tooltip(if sync_in_flight.is_some() {
                    if i18n::is_zh() {
                        format!(
                            "{} 正在进行中",
                            sync_in_flight.map(|k| k.label()).unwrap_or(&text)
                        )
                    } else {
                        format!(
                            "{} is running",
                            sync_in_flight.map(|k| k.label()).unwrap_or(&text)
                        )
                    }
                } else {
                    tooltip_label(
                        &text,
                        Some(&match action {
                            SyncAction::Fetch => crate::platform::shortcut_label(true, true, "F"),
                            SyncAction::Pull => crate::platform::shortcut_label(false, false, "T"),
                            SyncAction::Push => crate::platform::shortcut_label(true, false, "K"),
                        }),
                    )
                })
                .render_stateful(id, &colors, window, cx)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.run_sync(action, cx);
                }))
            };
            div()
                .id("top-bar")
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .h(px(40.))
                .flex_shrink_0()
                .px_3()
                // macOS 红绿灯预留：12 左留白 + 3*14 按钮 + 2*8 间距
                // + 8 与项目名间隔 = 78；全屏红绿灯隐藏，收回预留。
                .when(cfg!(target_os = "macos") && !window.is_fullscreen(), |d| {
                    d.pl(px(78.))
                })
                .bg(colors.chrome_bg)
                .border_b_1()
                .border_color(colors.border)
                // 左侧栏开关放在顶栏最左（紧邻它控制的左栏），
                // 图标 PanelLeft + Tooltip 明示「左侧栏」，避免
                // 放在右上角被误解为右侧栏开关。
                .child(
                    FlintButton::icon_only(FlintIconName::PanelLeft)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Md)
                        .muted(true)
                        .active(self.left_open)
                        .tooltip(tooltip_label(
                            i18n::tr("Toggle Left Sidebar", "切换左侧栏"),
                            None,
                        ))
                        .render_stateful("top-panel-toggle", &colors, window, cx)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_left_panel(window, cx);
                        })),
                )
                .child(
                    attach_tooltip(
                        div().id("project-switcher"),
                        // 菜单展开时抑制 tooltip，避免压住菜单顶部。
                        if self.project_menu_open {
                            ""
                        } else {
                            i18n::tr("Open or switch project", "打开或切换项目")
                        },
                    )
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .h(px(theme::TOP_BAR_PILL_HEIGHT))
                    .px_2p5()
                    .rounded(px(crate::ui_kit::theme::RADIUS_MD))
                    .border_1()
                    .border_color(if self.project_menu_open {
                        colors.border_strong
                    } else {
                        colors.border_subtle
                    })
                    .cursor_pointer()
                    .bg(if self.project_menu_open {
                        colors.surface_active
                    } else {
                        colors.surface_input
                    })
                    .hover(|s| {
                        s.bg(colors.surface_hover)
                            .border_color(colors.border_strong)
                    })
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.text)
                    .child(icon(if project_name.is_empty() {
                        FlintIconName::FolderOpen
                    } else {
                        FlintIconName::FolderGit2
                    }))
                    .child(
                        top_bar_pill_label(
                            project_switcher_label(&project_name),
                            theme::ui_font_size(),
                        )
                        .max_w(px(220.)),
                    )
                    .child(icon(FlintIconName::ChevronDown))
                    // 拦 mouse_down 冒泡：根节点的点外关闭不能在
                    // click 切换之前先把菜单关掉。
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.toggle_project_menu(cx);
                    })),
                )
                .when_some(branch_pill, |bar, label| {
                    bar.child(
                        attach_tooltip(
                            div().id("branch-pill"),
                            tooltip_label(
                                i18n::tr("Switch branch", "切换分支"),
                                Some(&crate::platform::shortcut_label(false, false, "B")),
                            ),
                        )
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .h(px(theme::TOP_BAR_PILL_HEIGHT))
                        .px_3()
                        .rounded_full()
                        .border_1()
                        .border_color(colors.border_subtle)
                        .cursor_pointer()
                        .bg(colors.selection_bg)
                        .hover(|s| {
                            s.bg(colors.surface_active)
                                .border_color(colors.border_strong)
                        })
                        .text_color(colors.text)
                        .child(icon(FlintIconName::GitBranch))
                        .child(top_bar_pill_label(label, theme::ui_font_size_xs()).max_w(px(200.)))
                        .child(icon(FlintIconName::ChevronDown))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_branch_popover(window, cx);
                        })),
                    )
                })
                .when(has_branch, |bar| {
                    bar.child(
                        FlintButton::new(i18n::tr("Tags", "标签"))
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .muted(true)
                            .tooltip(i18n::tr("Tags", "标签"))
                            .render_stateful("tag-entry", &colors, window, cx)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.tag_target_oid = None;
                                this.open_tag_dialog(window, cx);
                            })),
                    )
                    .child(
                        FlintButton::new(i18n::tr("Compare", "对比"))
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .muted(true)
                            .tooltip(i18n::tr(
                                "Compare branches (read-only merge-base)",
                                "分支对比（只读 merge-base）",
                            ))
                            .render_stateful("compare-entry", &colors, window, cx)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_branch_compare(window, cx);
                            })),
                    )
                })
                // 空白拖拽区：macOS Overlay Titlebar 下拖拽移窗与
                // 双击缩放/最小化（系统设置语义）；Linux 原生标题栏
                // 已承担拖拽，本区仅作间隔。命令框两侧各一段，
                // 使命令框在剩余空间内居中。
                .child(div().id("top-bar-drag").flex_1().h_full().when(
                    cfg!(target_os = "macos"),
                    |d| {
                        d.window_control_area(WindowControlArea::Drag)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_, event: &MouseDownEvent, window, _| {
                                    if event.click_count == 1 {
                                        window.start_window_move();
                                    }
                                }),
                            )
                            .on_double_click(|_, window, _| {
                                window.titlebar_double_click();
                            })
                    },
                ))
                // 居中全局命令框：点击唤起命令面板（与快速打开
                // 快捷键同一入口），占位文案含快捷键提示。
                .child(
                    attach_tooltip(
                        search_bar_shell("top-command-box", false, &colors),
                        tooltip_label(
                            i18n::tr("Quick Open", "快速打开"),
                            Some(&crate::platform::shortcut_label(false, false, "P")),
                        ),
                    )
                    .w(px(420.))
                    .min_w(px(180.))
                    .flex_shrink_1()
                    .h(px(theme::TOP_BAR_PILL_HEIGHT))
                    .cursor_pointer()
                    .child(icon(FlintIconName::Search))
                    .child(
                        top_bar_pill_label(
                            format!(
                                "{} ({})",
                                i18n::tr("Search files...", "搜索文件...",),
                                crate::platform::shortcut_label(false, false, "P"),
                            ),
                            theme::ui_font_size_xs(),
                        )
                        .flex_1(),
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_quick_open(window, cx);
                    })),
                )
                .child(div().id("top-bar-drag-2").flex_1().h_full().when(
                    cfg!(target_os = "macos"),
                    |d| {
                        d.window_control_area(WindowControlArea::Drag)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_, event: &MouseDownEvent, window, _| {
                                    if event.click_count == 1 {
                                        window.start_window_move();
                                    }
                                }),
                            )
                            .on_double_click(|_, window, _| {
                                window.titlebar_double_click();
                            })
                    },
                ))
                .when(has_branch, |bar| {
                    bar.child(sync_button(
                        "top-fetch",
                        FlintIconName::Download,
                        "Fetch".to_string(),
                        SyncAction::Fetch,
                        window,
                        cx,
                    ))
                    .child(sync_button(
                        "top-pull",
                        FlintIconName::ArrowDownToLine,
                        crate::workbench::sync_count_label(
                            "Pull",
                            '↓',
                            sync_behind,
                            crate::workbench::settings::sync_arrow_style(),
                        ),
                        SyncAction::Pull,
                        window,
                        cx,
                    ))
                    .child(sync_button(
                        "top-push",
                        FlintIconName::ArrowUpFromLine,
                        crate::workbench::sync_count_label(
                            "Push",
                            '↑',
                            sync_ahead,
                            crate::workbench::settings::sync_arrow_style(),
                        ),
                        SyncAction::Push,
                        window,
                        cx,
                    ))
                })
                .child(
                    FlintButton::icon_only(FlintIconName::Settings)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Md)
                        .muted(true)
                        .tooltip(tooltip_label(
                            i18n::tr("Settings", "设置"),
                            Some(&crate::platform::shortcut_label(false, false, ",")),
                        ))
                        .render_stateful("top-settings", &colors, window, cx)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_settings(window, cx);
                        })),
                )
        };

        let current_root = self
            .repo_store
            .read(cx)
            .root()
            .map(|r| r.to_string_lossy().into_owned());
        // 项目下拉菜单：锚定顶栏项目名下方展开。Open… / New
        // Window 在上，最近项目（当前打勾）居中，Open in New
        // Window 列表在下；点选即关，Esc / 点击外部由根节点
        // 兜底关闭（同其它小型下拉）。
        let project_menu = self.project_menu_open.then(|| {
            let entries =
                project_menu_entries(&self.project_menu_recent, current_root.as_deref(), 12);
            let section = |label: &'static str| {
                div()
                    .px_2()
                    .pt_1()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.text_muted)
                    .child(label)
            };
            let action_row = |id: &'static str,
                              icon_name: FlintIconName,
                              label: &'static str,
                              shortcut: String| {
                menu_item_shell(id, MenuItemState::default(), &colors)
                    .child(icon(icon_name))
                    .child(div().flex_1().child(label))
                    .child(
                        div()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(SharedString::from(shortcut)),
                    )
            };
            let project_row =
                |id: String, leading: Option<FlintIconName>, path: &str, current: bool| {
                    menu_item_shell(
                        ElementId::Name(SharedString::from(id)),
                        MenuItemState {
                            selected: current,
                            ..Default::default()
                        },
                        &colors,
                    )
                    .child(
                        div()
                            .w(px(16.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .children(leading.map(icon)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .when(current, |d| d.font_weight(FontWeight::SEMIBOLD))
                            .child(SharedString::from(project_path_name(path))),
                    )
                    .child(
                        div()
                            .max_w(px(150.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(SharedString::from(project_parent_label(path))),
                    )
                };
            let mut recent_list = div()
                .id("project-menu-recent")
                .flex()
                .flex_col()
                .max_h(px(252.))
                .overflow_y_scroll();
            if entries.is_empty() {
                recent_list = recent_list.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(i18n::tr("No recent projects", "暂无最近项目")),
                );
            }
            for (idx, (path, current)) in entries.iter().enumerate() {
                let target = PathBuf::from(path);
                let is_current = *current;
                recent_list = recent_list.child(
                    project_row(
                        format!("project-recent-{idx}"),
                        is_current.then_some(FlintIconName::Check),
                        path,
                        is_current,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.project_menu_open = false;
                        if !is_current {
                            cx.emit(WorkbenchEvent::OpenRepo(target.clone()));
                        }
                        cx.notify();
                    })),
                );
            }
            let mut card =
                overlay_card_with_radius(vec![], &colors, crate::ui_kit::theme::RADIUS_LG)
                    .id("project-menu")
                    .w(px(360.))
                    .p_2()
                    .gap_1()
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        action_row(
                            "project-menu-open",
                            FlintIconName::FolderOpen,
                            i18n::tr("Open…", "打开…"),
                            crate::platform::shortcut_label(false, false, "O"),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.project_menu_open = false;
                            this.open_repo_picker(cx);
                            cx.notify();
                        })),
                    )
                    .child(
                        action_row(
                            "project-menu-new-window",
                            FlintIconName::Plus,
                            i18n::tr("New Window", "新建窗口"),
                            crate::platform::shortcut_label(false, false, "N"),
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.project_menu_open = false;
                            cx.emit(WorkbenchEvent::NewWindow);
                            cx.notify();
                        })),
                    )
                    .child(div().h(px(1.)).mx_1().bg(colors.border_subtle))
                    .child(section(i18n::tr("Recent Projects", "最近项目")))
                    .child(recent_list);
            let others: Vec<&(String, bool)> =
                entries.iter().filter(|(_, current)| !current).collect();
            if !others.is_empty() {
                let mut new_window_list = div()
                    .id("project-menu-new-window-list")
                    .flex()
                    .flex_col()
                    .max_h(px(196.))
                    .overflow_y_scroll();
                for (idx, (path, _)) in others.iter().enumerate() {
                    let target = PathBuf::from(path.as_str());
                    new_window_list = new_window_list.child(
                        project_row(
                            format!("project-new-window-{idx}"),
                            Some(FlintIconName::Plus),
                            path,
                            false,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.project_menu_open = false;
                            cx.emit(WorkbenchEvent::OpenRepo(target.clone()));
                            cx.notify();
                        })),
                    );
                }
                card = card
                    .child(div().h(px(1.)).mx_1().bg(colors.border_subtle))
                    .child(section(i18n::tr("Open in New Window", "在新窗口打开")))
                    .child(new_window_list);
            }
            div()
                .id("project-menu-anchor")
                .absolute()
                .top(px(44.))
                .left(px(project_menu_left(
                    cfg!(target_os = "macos"),
                    window.is_fullscreen(),
                )))
                .child(motion::pop_in("project-menu-pop", card))
        });

        let mut root = div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .size_full()
            .relative()
            // 毛玻璃开时根容器透明，chrome 半透明层后透出窗口
            // 模糊；编辑区各表面自带不透明 editor_bg，不受影响。
            .bg(if theme::glass_enabled() {
                transparent_black()
            } else {
                colors.editor_bg
            })
            // 拖拽悬停高亮：根容器底色会被子面板完全遮住，只改底色
            // 不可见；改用强调色粗边框环，悬停时窗口四周明确可见。
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style
                    .bg(colors.selection_bg)
                    .border_4()
                    .border_color(colors.accent)
            })
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                let paths = paths.paths().to_vec();
                this.handle_dropped_paths(&paths, window, cx);
            }))
            // 全局 Esc 兜底：焦点不在弹窗卡片内时卡片收不到按键，
            // 冒泡到根节点后关闭最上层浮层；无浮层时不消费。
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" && this.dismiss_topmost_overlay(window, cx) {
                    cx.stop_propagation();
                }
            }))
            // 点击外部关闭小型下拉；下拉自身的切换按钮与面板已
            // `stop_propagation`，不会被这里误关。
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.close_dropdown_menus(cx);
                }),
            )
            // 左栏分隔条拖拽不发布局事件，移动中实时钳制宽度；
            // 未拖拽时宽度在区间内，检查即返回，无额外开销。
            .on_mouse_move(cx.listener(|this, _: &MouseMoveEvent, window, cx| {
                this.clamp_left_dock(window, cx);
            }))
            // ---- 全局 Action 分发 ----
            .on_action(cx.listener(|this, _: &FindInFiles, window, cx| {
                this.open_find_in_files(window, cx);
            }))
            .on_action(cx.listener(|this, _: &NextFindMatch, window, cx| {
                this.step_find_match(1, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PrevFindMatch, window, cx| {
                this.step_find_match(-1, window, cx);
            }))
            .on_action(cx.listener(|_, _: &FindInFile, window, cx| {
                window.dispatch_action(Box::new(Search), cx);
            }))
            .on_action(cx.listener(|_, _: &ReplaceInFile, window, cx| {
                window.dispatch_action(Box::new(Replace), cx);
            }))
            .on_action(cx.listener(|this, _: &RecentFiles, window, cx| {
                this.open_recent_files(window, cx);
            }))
            .on_action(cx.listener(|this, _: &GotoDefinition, window, cx| {
                this.goto_definition_at_cursor(window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectOpenedFile, window, cx| {
                this.select_opened_file(window, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectNextOccurrence, _window, cx| {
                this.tab_host
                    .update(cx, |host, cx| host.select_next_occurrence(cx));
            }))
            .on_action(cx.listener(|this, _: &QuickOpen, window, cx| {
                this.toggle_quick_open(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenCommandPalette, window, cx| {
                this.toggle_command_palette(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenRepo, _window, cx| {
                let rx = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some(SharedString::from(i18n::tr(
                        "Choose a Git repository directory",
                        "选择 Git 仓库目录",
                    ))),
                });
                // 三路匹配不能塌缩成 `if let Ok(Ok(Some(..)))`：
                // 那样 `Ok(Err(e))` 会被静默丢弃，Linux 上缺 `xdg-desktop-portal`
                // 时用户按 `Ctrl+O` 会毫无反应，无从判断是没反应还是坏了。
                //
                // 必须用 `WeakEntity` 而非 `Entity`：`this.update` 之后窗口可能已
                // 释放 `RepoStore`，而 `Entity::update` 遇到已释放实体会 `unwrap`
                // panic（release 下 `panic = "abort"` 就是整个进程退出）。
                // `WeakEntity::update` 返回 `Result`，实体没了就静默跳过——
                // 提示发不出去也不算故障。
                let store = this.repo_store.downgrade();
                cx.spawn(async move |this, cx| {
                    match rx.await {
                        Ok(Ok(Some(paths))) => {
                            if let Some(dir) = paths.into_iter().next() {
                                let _ = this.update(cx, |_, cx| {
                                    cx.emit(WorkbenchEvent::OpenRepo(dir));
                                });
                            }
                        }
                        // 用户主动取消：合法意图，静默返回，不弹提示。
                        Ok(Ok(None)) => {}
                        Ok(Err(err)) => {
                            let msg = path_picker_failure_message(&err.to_string());
                            let _ =
                                store.update(cx, |s, cx| s.toast_with(msg, ToastKind::Error, cx));
                        }
                        Err(err) => {
                            // 分发给后台任务的那一侧失败（极少见），同样要说清楚。
                            let msg = path_picker_failure_message(&err.to_string());
                            let _ =
                                store.update(cx, |s, cx| s.toast_with(msg, ToastKind::Error, cx));
                        }
                    }
                })
                .detach();
            }))
            .on_action(cx.listener(|this, _: &SaveFile, _window, cx| {
                if this.center_shown == CenterKind::Editor
                    && this.tab_host.read(cx).is_showing_diff()
                    && this.diff_view.read(cx).editing_right
                {
                    this.diff_view.update(cx, |d, cx| d.save_right_edit(cx));
                    return;
                }
                this.tab_host.update(cx, |host, cx| {
                    host.save_active(cx);
                });
            }))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| {
                if close_tab_returns_to_editor(this.center_shown) {
                    this.show_editor(window, cx);
                    window.focus(&this.focus, cx);
                    cx.notify();
                } else {
                    let had_tab = this.tab_host.update(cx, |host, cx| {
                        let had_tab = host.has_closable_tab();
                        if had_tab {
                            host.close_active(cx);
                            // 立即恢复焦点到新激活内容：落到 Markdown
                            // Preview 等无编辑器页面时，旧编辑器卸载会让
                            // 焦点路径变空，下一次 Cmd/Ctrl+W 无人接收。
                            host.focus_active_content(window, cx);
                        }
                        had_tab
                    });
                    // macOS HIG：无标签页且无 Diff 页时 Cmd+W 回退到关闭当前窗口。
                    if !had_tab && cfg!(target_os = "macos") {
                        window.remove_window();
                    }
                }
            }))
            .on_action(cx.listener(|_, _: &CloseWindow, window, _cx| {
                window.remove_window();
            }))
            .on_action(cx.listener(|_, _: &NewWindow, _window, cx| {
                cx.emit(WorkbenchEvent::NewWindow);
            }))
            .on_action(cx.listener(|_, _: &QuitApp, _window, cx| {
                cx.emit(WorkbenchEvent::QuitApp);
            }))
            .on_action(cx.listener(|_, _: &MinimizeWindow, window, _cx| {
                window.minimize_window();
            }))
            .on_action(cx.listener(|_, _: &ZoomWindow, window, _cx| {
                window.zoom_window();
            }))
            .on_action(cx.listener(|_, _: &ToggleFullscreen, window, _cx| {
                window.toggle_fullscreen();
            }))
            .on_action(cx.listener(|_, _: &CycleWindows, _window, cx| {
                let windows = cx.windows();
                if windows.len() > 1 {
                    let active = cx.active_window();
                    let idx = active
                        .and_then(|a| windows.iter().position(|w| *w == a))
                        .unwrap_or(0);
                    let next = windows[(idx + 1) % windows.len()];
                    let _ = next.update(cx, |_, window, _| window.activate_window());
                }
            }))
            .on_action(cx.listener(|_, _: &BringAllToFront, _window, cx| {
                // 先前置非当前窗口，最后再激活当前焦点窗口，避免被列表末尾窗口抢走焦点。
                let active = cx.active_window();
                for handle in cx.windows() {
                    if Some(handle) != active {
                        let _ = handle.update(cx, |_, window, _| window.activate_window());
                    }
                }
                if let Some(active) = active {
                    let _ = active.update(cx, |_, window, _| window.activate_window());
                }
            }))
            .on_action(cx.listener(|_, _: &HideApp, _window, cx| {
                cx.hide();
            }))
            .on_action(cx.listener(|_, _: &HideOtherApps, _window, cx| {
                cx.hide_other_apps();
            }))
            .on_action(cx.listener(|_, _: &ShowAllApps, _window, cx| {
                cx.unhide_other_apps();
            }))
            .on_action(cx.listener(|this, _: &ShowAbout, _window, cx| {
                this.toast(
                    if i18n::is_zh() {
                        format!(
                            "FlintEdit {} — 轻量原生代码编辑器与 Git 工作台",
                            env!("CARGO_PKG_VERSION")
                        )
                    } else {
                        format!(
                            "FlintEdit {} — a lightweight native code editor and Git workbench",
                            env!("CARGO_PKG_VERSION")
                        )
                    },
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &RefreshStatus, _window, cx| {
                let store_entity = this.repo_store.clone();
                let handle = StoreHandle::from_store(store_entity.read(cx));
                store_entity.update(cx, |s, cx| {
                    s.loading_status = true;
                    handle.refresh_status(cx);
                    handle.refresh_branches(cx);
                    if let Some(p) = s.active_path.clone() {
                        handle.refresh_diff(p, cx);
                    }
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &Commit, window, cx| {
                this.handle_commit_shortcut(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CommitAndPush, window, cx| {
                this.handle_commit_shortcut(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleAmend, window, cx| {
                this.changes_panel.update(cx, |panel, cx| {
                    panel.toggle_amend(window, cx);
                });
            }))
            // Push 动作打开推送弹窗而非直接推送（决策 #51）。
            //
            // 直接推送的问题：用户在按下之前看不到 ahead/behind、待推提交、
            // 以及「本地已落后远端」这类关键信息，而这些恰恰决定了他该不该推。
            // 弹窗里按回车即可完成同样的推送，成本只多一次回车。
            .on_action(cx.listener(|this, _: &Push, window, cx| {
                this.open_push_dialog(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Pull, _window, cx| {
                this.run_sync(SyncAction::Pull, cx);
            }))
            .on_action(cx.listener(|this, _: &Fetch, _window, cx| {
                this.run_sync(SyncAction::Fetch, cx);
            }))
            // ---- P1 进阶 Git 操作 ----
            .on_action(cx.listener(|this, _: &OpenBranchPopover, window, cx| {
                this.open_branch_popover(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenTagDialog, window, cx| {
                // 从菜单/快捷键打开时目标固定是 HEAD，必须清掉可能残留的
                // 右键目标 —— 否则上次「在此提交打标签」选了一半又取消，
                // 这次新建的标签会意外落到那个历史提交上。
                this.tag_target_oid = None;
                this.open_tag_dialog(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenPushDialog, window, cx| {
                this.open_push_dialog(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ContinueOperation, _window, cx| {
                let store_entity = this.repo_store.clone();
                let handle = StoreHandle::from_store(store_entity.read(cx));
                store_entity.update(cx, |s, cx| {
                    s.pending_writes += 1;
                    handle.continue_operation(cx);
                });
            }))
            .on_action(cx.listener(|this, _: &AbortOperation, _window, cx| {
                let store_entity = this.repo_store.clone();
                let handle = StoreHandle::from_store(store_entity.read(cx));
                store_entity.update(cx, |s, cx| {
                    s.pending_writes += 1;
                    handle.abort_operation(cx);
                });
            }))
            // MergeBranch / RebaseBranch / CherryPickCommit / RevertCommit /
            // ResetToCommit 的目标来自 GitGraph 右键菜单（选中的那个提交/分支），
            // 作为不带参数的全局 action 无法得知目标，因此不在此处绑定。
            // 它们由 `views/git_graph.rs` 的右键菜单直接走 StoreHandle。
            .on_action(cx.listener(|this, _: &StageSelectedLines, _window, cx| {
                if !this.diff_is_active_and_writable(cx) {
                    return;
                }
                let (path, old_lines, new_lines, viewing_staged) = {
                    let d = this.diff_view.read(cx);
                    (
                        d.path.clone(),
                        d.selection.old_lines.clone(),
                        d.selection.new_lines.clone(),
                        d.viewing_staged,
                    )
                };
                if !viewing_staged
                    && !path.is_empty()
                    && (!old_lines.is_empty() || !new_lines.is_empty())
                {
                    let store_entity = this.repo_store.clone();
                    let handle = StoreHandle::from_store(store_entity.read(cx));
                    store_entity.update(cx, |s, cx| {
                        s.pending_writes += 1;
                        handle.stage_lines(path, old_lines, new_lines, cx);
                    });
                }
            }))
            .on_action(cx.listener(|this, _: &UnstageSelectedLines, _window, cx| {
                if !this.diff_is_active_and_writable(cx) {
                    return;
                }
                let (path, old_lines, new_lines, viewing_staged) = {
                    let d = this.diff_view.read(cx);
                    (
                        d.path.clone(),
                        d.selection.old_lines.clone(),
                        d.selection.new_lines.clone(),
                        d.viewing_staged,
                    )
                };
                if viewing_staged
                    && !path.is_empty()
                    && (!old_lines.is_empty() || !new_lines.is_empty())
                {
                    let store_entity = this.repo_store.clone();
                    let handle = StoreHandle::from_store(store_entity.read(cx));
                    store_entity.update(cx, |s, cx| {
                        s.pending_writes += 1;
                        handle.unstage_lines(path, old_lines, new_lines, cx);
                    });
                }
            }))
            .on_action(cx.listener(|this, _: &DiscardSelectedLines, _window, cx| {
                if !this.diff_is_active_and_writable(cx) {
                    return;
                }
                let (path, old_lines, new_lines, viewing_staged) = {
                    let d = this.diff_view.read(cx);
                    (
                        d.path.clone(),
                        d.selection.old_lines.clone(),
                        d.selection.new_lines.clone(),
                        d.viewing_staged,
                    )
                };
                if !viewing_staged
                    && !path.is_empty()
                    && (!old_lines.is_empty() || !new_lines.is_empty())
                {
                    let count = old_lines.len() + new_lines.len();
                    let label = if i18n::is_zh() {
                        format!("回滚 {path} 的 {count} 行")
                    } else {
                        format!("Discard {count} lines in {path}")
                    };
                    let store_entity = this.repo_store.clone();
                    let handle = StoreHandle::from_store(store_entity.read(cx));
                    store_entity.update(cx, |s, cx| {
                        s.pending_writes += 1;
                        handle.discard_lines(path, old_lines, new_lines, label, cx);
                    });
                }
            }))
            .on_action(cx.listener(|this, _: &UndoDiscard, _window, cx| {
                this.perform_undo_discard(cx);
            }))
            // Hunk 快捷（决策 #12）：**只做定位与派发，复用已有 `DiffEvent`**。
            // 新建一套 Event 会让两条处理路径慢慢漂移 —— stage/discard 的
            // 冲突检测、刷新时机、错误回显都在下游统一处理，不该分叉。
            .on_action(cx.listener(|this, _: &ToggleStageHunk, _window, cx| {
                this.dispatch_current_hunk(cx, true);
            }))
            .on_action(cx.listener(|this, _: &RollbackHunk, _window, cx| {
                this.dispatch_current_hunk(cx, false);
            }))
            .on_action(cx.listener(|this, _: &NextHunk, _window, cx| {
                // 合并框显示时 F7 跳下一处未解决冲突，而非 Diff Hunk：
                // 全局 action 分发先于合并框 on_key_down，不路由则 F7 被吞。
                if this.center_shown == CenterKind::Merge {
                    if let Some(merge) = this.merge_view.clone() {
                        merge.update(cx, |m, cx| {
                            m.jump_to_unresolved(true);
                            cx.notify();
                        });
                        return;
                    }
                }
                this.diff_view.update(cx, |d, cx| {
                    d.jump_hunk(true);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &PrevHunk, _window, cx| {
                if this.center_shown == CenterKind::Merge {
                    if let Some(merge) = this.merge_view.clone() {
                        merge.update(cx, |m, cx| {
                            m.jump_to_unresolved(false);
                            cx.notify();
                        });
                        return;
                    }
                }
                this.diff_view.update(cx, |d, cx| {
                    d.jump_hunk(false);
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &ToggleDiffMode, _window, cx| {
                this.diff_view.update(cx, |d, cx| {
                    d.toggle_mode();
                    cx.notify();
                });
            }))
            .on_action(cx.listener(|this, _: &ToggleMarkdownPreview, window, cx| {
                this.tab_host.update(cx, |host, cx| {
                    host.cycle_markdown_mode(cx);
                    host.focus_active_content(window, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &ToggleBottomBar, window, cx| {
                this.toggle_bottom(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleTerminal, window, cx| {
                this.toggle_terminal(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleToolWindows, window, cx| {
                this.toggle_tool_windows(window, cx);
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                this.show_editor(window, cx);
                this.tab_host
                    .update(cx, |host, cx| host.step_tab(1, Some(window), cx));
            }))
            .on_action(cx.listener(|this, _: &PrevTab, window, cx| {
                this.show_editor(window, cx);
                this.tab_host
                    .update(cx, |host, cx| host.step_tab(-1, Some(window), cx));
            }))
            .on_action(cx.listener(|this, _: &ZoomInFont, window, cx| {
                this.step_editor_font(1.0, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ZoomOutFont, window, cx| {
                this.step_editor_font(-1.0, window, cx);
            }))
            // ---- NavRail 快捷键（Phase 2，RFC-001 §4.3）----
            //
            // 与鼠标点击走同一条 `select_nav_item`，不另起状态。
            .on_action(cx.listener(|this, _: &ShowFilesPanel, window, cx| {
                this.select_nav_item(NavRailItem::Files, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowChangesPanel, window, cx| {
                this.select_nav_item(NavRailItem::Changes, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowStashPanel, window, cx| {
                this.select_nav_item(NavRailItem::Stash, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowGitLog, window, cx| {
                this.select_nav_item(NavRailItem::GitLog, window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.select_nav_item(NavRailItem::Settings, window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenGitGraph, window, cx| {
                this.open_git_graph(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenMergeResolver, window, cx| {
                // 取第一个冲突文件并直接打开；没有冲突时给出提示而不是静默。
                let conflicted: Option<String> =
                    this.repo_store.read(cx).status.as_ref().and_then(|s| {
                        s.entries
                            .iter()
                            .find(|e| {
                                e.unstaged == flint_core::git::status::FileStatusKind::Conflicted
                                    || e.staged
                                        == flint_core::git::status::FileStatusKind::Conflicted
                            })
                            .map(|e| e.path.clone())
                    });
                match conflicted {
                    Some(path) => {
                        this.open_merge_resolver(path, window, cx);
                    }
                    None => {
                        this.toast_stack.update(cx, |stack, cx| {
                            stack.push(
                                i18n::tr("No conflicted files", "当前没有冲突文件").to_string(),
                                ToastKind::Info,
                                cx,
                            );
                            cx.notify();
                        });
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleBlame, _window, cx| {
                let target = this.tab_host.update(cx, |host, cx| host.toggle_blame(cx));
                if let Some(path) = target {
                    let store_entity = this.repo_store.clone();
                    let handle = StoreHandle::from_store(store_entity.read(cx));
                    store_entity.update(cx, |_, cx| handle.load_blame(path, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &OpenFileHistory, window, cx| {
                let path = this
                    .tab_host
                    .read(cx)
                    .active_path()
                    .or_else(|| this.repo_store.read(cx).active_path.clone());
                match path {
                    Some(p) => {
                        let graph = this.ensure_graph_view(window, cx);
                        graph.update(cx, |view, cx| {
                            view.set_file_filter(Some(p.clone()));
                            cx.notify();
                        });
                        let store_entity = this.repo_store.clone();
                        let handle = StoreHandle::from_store(store_entity.read(cx));
                        store_entity.update(cx, |_, cx| {
                            handle.load_file_history(p, 0, HISTORY_PAGE_SIZE, false, cx);
                        });
                        this.show_bottom_graph(graph.clone(), window, cx);
                    }
                    None => {
                        this.toast_stack.update(cx, |stack, cx| {
                            stack.push(
                                i18n::tr("No file selected", "没有选中的文件").to_string(),
                                ToastKind::Warning,
                                cx,
                            );
                            cx.notify();
                        });
                    }
                }
            }))
            .on_action(cx.listener(|this, _: &CreateStash, window, cx| {
                // 「新建 Stash」隐含着要看到结果，所以这里连面板一起打开并切过去。
                let stash = this.ensure_stash_panel(window, cx);
                stash.update(cx, |panel, cx| {
                    panel.open_create(window, cx);
                });
                this.nav_rail_active = NavRailItem::Stash;
                this.show_left_panel(NavRailItem::Stash, stash.clone(), false, window, cx);
                let store_entity = this.repo_store.clone();
                let handle = StoreHandle::from_store(store_entity.read(cx));
                store_entity.update(cx, |_, cx| handle.refresh_stashes(cx));
            }))
            .on_action(cx.listener(|this, _: &ToggleStashPanel, window, cx| {
                // 切到 Stash 面板，并顺带刷新列表（可能被外部 git 命令改过）。
                let stash = this.ensure_stash_panel(window, cx);
                this.nav_rail_active = NavRailItem::Stash;
                this.show_left_panel(NavRailItem::Stash, stash.clone(), false, window, cx);
                let store_entity = this.repo_store.clone();
                let handle = StoreHandle::from_store(store_entity.read(cx));
                store_entity.update(cx, |_, cx| handle.refresh_stashes(cx));
            }))
            .child(
                // 主体列：初始化横幅（有才画）+ 主体行（52px NavRail +
                // DockArea 吃掉剩余宽度与高度），状态栏固定 24px 贴在底部。
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(top_bar)
                    .when_some(init_banner, |d, banner| d.child(banner))
                    .when_some(op_banner, |d, banner| d.child(banner))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_1()
                            .min_h_0()
                            .child(nav_rail)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .min_h_0()
                                    .child(self.dock_area.clone()),
                            ),
                    ),
            )
            .child(self.status_bar.clone());

        if let Some(menu) = project_menu {
            root = root.child(menu);
        }

        if qo_open {
            if let Some(qo) = self.quick_open.clone() {
                let qo_for_backdrop = qo.clone();
                root = root.child(
                    div()
                        .id("quick-open-overlay")
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .flex()
                        .items_start()
                        .justify_center()
                        .pt(px(64.))
                        .child(
                            overlay_backdrop(&colors)
                                .id("quick-open-backdrop")
                                .absolute()
                                .top_0()
                                .left_0()
                                .on_click(cx.listener(move |_, _, window, cx| {
                                    qo_for_backdrop.update(cx, |qo, cx| {
                                        qo.hide_and_restore(window, cx);
                                        cx.notify();
                                    });
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .focus_trap(
                                    "quick-open-trap",
                                    &window
                                        .use_keyed_state("quick-open-trap", cx, |_, cx| {
                                            cx.focus_handle()
                                        })
                                        .read(cx)
                                        .clone(),
                                )
                                .child(motion::pop_in("quick-open-pop", qo)),
                        ),
                );
            }
        }

        // P1 的三个弹窗。只在**已构造且处于打开态**时挂载：
        // 弹窗实体惰性构造，未构造时不可能打开，因此 `None` 直接等价于「不画」。
        //
        // 后挂的在后绘制，层级更高。三个弹窗互斥（打开一个会自己处理关闭），
        // 因此这里的顺序只影响极端情况下的叠放，不影响正常交互。
        for modal in [
            self.branch_popover
                .clone()
                .filter(|m| m.read(cx).open)
                .map(Modal::Branch),
            self.ai_review_modal
                .clone()
                .filter(|m| m.read(cx).open)
                .map(Modal::AiReview),
            self.branch_compare
                .clone()
                .filter(|m| m.read(cx).open)
                .map(Modal::BranchCompare),
            self.tag_dialog
                .clone()
                .filter(|m| m.read(cx).open)
                .map(Modal::Tag),
            self.push_dialog
                .clone()
                .filter(|m| m.read(cx).open)
                .map(Modal::Push),
            self.recent_files
                .clone()
                .filter(|m| m.read(cx).open)
                .map(Modal::RecentFiles),
            self.definition_picker
                .clone()
                .filter(|m| m.read(cx).open)
                .map(Modal::Definition),
            self.settings_modal
                .clone()
                .filter(|m| m.read(cx).open)
                .map(Modal::Settings),
            self.file_ops_dialog
                .clone()
                .filter(|m| m.read(cx).open)
                .map(Modal::FileOps),
            self.command_palette
                .clone()
                .filter(|m| m.read(cx).open)
                .map(Modal::CommandPalette),
            self.find_in_files
                .clone()
                .filter(|m| m.read(cx).open)
                .map(Modal::FindInFiles),
            self.conflict_dialog
                .clone()
                .filter(|m| m.read(cx).open)
                .map(Modal::Conflicts),
        ]
        .into_iter()
        .flatten()
        {
            root = root.child(modal.into_overlay(window, cx));
        }

        // 回滚确认框：窗口层居中模态（面板太窄放不下文件
        // 清单）。遮罩点击 = 取消，焦点陷阱与其它模态框同套；
        // Cancel 在打开时已获焦，回车落在安全侧。
        if let Some(request) = self.changes_panel.read(cx).pending_rollback.clone() {
            let dirty_open = request
                .files
                .iter()
                .map(|f| self.tab_host.read(cx).count_dirty_under(&f.path, cx))
                .sum::<usize>();
            let panel = self.changes_panel.clone();
            let panel_backdrop = panel.clone();
            let panel_backdrop_right = panel.clone();
            let backdrop = overlay_backdrop(&colors)
                .id("rollback-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .on_click(cx.listener(move |_, _, _, cx| {
                    panel_backdrop.update(cx, |panel, cx| panel.cancel_rollback(cx));
                    cx.notify();
                }))
                // 右键同样拦截：不拦的话确认框打开时右键面板行
                // 还能弹出上下文菜单，模态形同虚设。
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |_, _, _, cx| {
                        cx.stop_propagation();
                        panel_backdrop_right.update(cx, |panel, cx| panel.cancel_rollback(cx));
                        cx.notify();
                    }),
                );
            let trap_focus = window
                .use_keyed_state("rollback-dialog-trap", cx, |_, cx| cx.focus_handle())
                .read(cx)
                .clone();
            root = root.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(backdrop)
                    .child(div().focus_trap("rollback-dialog-trap", &trap_focus).child(
                        motion::pop_in(
                            "rollback-dialog-pop",
                            render_rollback_dialog(panel, &request, dirty_open, window, cx),
                        ),
                    )),
            );
        }

        // 事件通知浮层在最上层：模态打开时通知仍可见（操作结果
        // 往往正是模态关闭的原因），锚定右下角状态栏上方。
        if !self.toast_stack.read(cx).is_empty() {
            root = root.child(self.toast_stack.clone());
        }

        root
    }
}

/// 三个 P1 弹窗的统一包装。
///
/// 存在的理由：三者是三个不同的 `Entity<T>` 类型，无法直接放进同一个数组
/// 做统一挂载。用枚举把「类型差异」收敛到一个地方，`render` 里就不必为
/// 每个弹窗重复一遍 backdrop 的构造。
///
/// 多数弹窗沿用 QuickOpen 的 `pt(64.)` 顶部视觉基线；Settings 是
/// 确认式模态窗，内容高度固定，改为窗口内垂直居中，避免显得悬在上方。
enum Modal {
    Branch(Entity<BranchPopoverDialog>),
    AiReview(Entity<AiReviewModal>),
    BranchCompare(Entity<BranchCompareDialog>),
    Tag(Entity<TagDialogModal>),
    Push(Entity<PushDialogModal>),
    RecentFiles(Entity<RecentFilesModal>),
    Definition(Entity<crate::workbench::DefinitionPicker>),
    /// 设置模态窗（`⌘,` / 轨底 Settings 图标）。不是 Dock 面板。
    Settings(Entity<SettingsModal>),
    /// 文件操作弹窗（文件树右键新建 / 重命名）。
    FileOps(Entity<FileOpsDialog>),
    /// 命令面板（Cmd/Ctrl+Shift+P）。
    CommandPalette(Entity<CommandPaletteModal>),
    /// 全局搜索模态框（Cmd/Ctrl+Shift+F）。
    FindInFiles(Entity<FindInFilesPanel>),
    /// Pull 冲突文件列表弹窗。
    Conflicts(Entity<ConflictDialogModal>),
}

impl Modal {
    /// 点击遮罩关闭：与 Esc 相同地关闭并恢复焦点（确认态一并关闭，
    /// 点击外部即放弃整个弹窗）。
    fn dismiss(&self, window: &mut Window, cx: &mut App) {
        macro_rules! dismiss {
            ($entity:expr) => {
                $entity.update(cx, |m, cx| {
                    m.hide_and_restore(window, cx);
                    cx.notify();
                })
            };
        }
        match self {
            Modal::Branch(e) => dismiss!(e),
            Modal::AiReview(e) => dismiss!(e),
            Modal::BranchCompare(e) => dismiss!(e),
            Modal::Tag(e) => dismiss!(e),
            Modal::Push(e) => dismiss!(e),
            Modal::RecentFiles(e) => dismiss!(e),
            Modal::Definition(e) => dismiss!(e),
            Modal::Settings(e) => dismiss!(e),
            Modal::FileOps(e) => dismiss!(e),
            Modal::CommandPalette(e) => dismiss!(e),
            Modal::FindInFiles(e) => dismiss!(e),
            Modal::Conflicts(e) => dismiss!(e),
        }
    }

    fn into_overlay(self, window: &mut Window, cx: &mut Context<Workbench>) -> AnyElement {
        let (id, entity, centered): (&'static str, AnyElement, bool) = match &self {
            Modal::Branch(e) => (
                "branch-popover-backdrop",
                e.clone().into_any_element(),
                false,
            ),
            Modal::AiReview(e) => ("ai-review-backdrop", e.clone().into_any_element(), false),
            Modal::BranchCompare(e) => (
                "branch-compare-backdrop",
                e.clone().into_any_element(),
                false,
            ),
            Modal::Tag(e) => ("tag-dialog-backdrop", e.clone().into_any_element(), false),
            Modal::Push(e) => ("push-dialog-backdrop", e.clone().into_any_element(), false),
            Modal::RecentFiles(e) => ("recent-files-backdrop", e.clone().into_any_element(), false),
            Modal::Definition(e) => (
                "definition-picker-backdrop",
                e.clone().into_any_element(),
                false,
            ),
            Modal::Settings(e) => ("settings-backdrop", e.clone().into_any_element(), true),
            Modal::FileOps(e) => ("file-ops-backdrop", e.clone().into_any_element(), true),
            Modal::CommandPalette(e) => (
                "command-palette-backdrop",
                e.clone().into_any_element(),
                false,
            ),
            Modal::FindInFiles(e) => ("find-in-files-backdrop", e.clone().into_any_element(), true),
            Modal::Conflicts(e) => (
                "conflict-dialog-backdrop",
                e.clone().into_any_element(),
                true,
            ),
        };
        // 遮罩是卡片的兄弟节点而非父节点：卡片 `occlude` 后点击卡片
        // 不会命中遮罩，点击卡片之外才关闭。遮罩盖满窗口也阻断了
        // 点击穿透到编辑器（此前点遮罩会把焦点抢到编辑器，Esc 随之失效）。
        let colors = theme::colors(cx);
        let backdrop = overlay_backdrop(&colors)
            .id(id)
            .absolute()
            .top_0()
            .left_0()
            .on_click(cx.listener(move |wb, _, window, cx| {
                if matches!(&self, Modal::AiReview(_)) {
                    wb.cancel_ai_review();
                }
                self.dismiss(window, cx);
                cx.notify();
            }));
        let mut overlay = div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .justify_center();
        overlay = if centered {
            overlay.items_center()
        } else {
            overlay.items_start().pt(px(64.))
        };
        // 焦点陷阱：Tab / Shift+Tab 在卡片内循环，不逃到遮罩后的
        // 编辑器。容器句柄按浮层 id 存 keyed state，跨帧稳定；
        // 浮层关闭后元素移除，陷阱注册随句柄释放自动失效。
        let trap_focus = window
            .use_keyed_state(
                ElementId::Name(SharedString::from(format!("{id}-trap"))),
                cx,
                |_, cx| cx.focus_handle(),
            )
            .read(cx)
            .clone();
        overlay
            .child(backdrop)
            .child(
                div()
                    .focus_trap(
                        ElementId::Name(SharedString::from(format!("{id}-trap"))),
                        &trap_focus,
                    )
                    .child(motion::pop_in(
                        ElementId::Name(SharedString::from(format!("{id}-pop"))),
                        entity,
                    )),
            )
            .into_any_element()
    }
}

/// 外部拖放路径的分类结果。
#[derive(Debug, PartialEq, Eq)]
enum DroppedPath {
    /// 文件夹：按打开仓库处理。
    Directory(PathBuf),
    /// 文件：以 `root` 为根、`rel` 为相对路径打开。
    File { root: PathBuf, rel: String },
}

/// 分类拖入的路径。目录判定走文件系统；不存在的路径跳过。
/// 工作区内文件保留相对路径，工作区外文件以父目录为根、
/// 文件名为相对路径，与单文件打开路径保持一致。
fn classify_dropped_paths(
    paths: &[PathBuf],
    workspace_root: Option<&std::path::Path>,
) -> Vec<DroppedPath> {
    let mut out = Vec::new();
    for path in paths {
        if path.is_dir() {
            out.push(DroppedPath::Directory(path.clone()));
        } else if path.is_file() {
            if let Some(root) = workspace_root {
                if let Ok(rel) = path.strip_prefix(root) {
                    out.push(DroppedPath::File {
                        root: root.to_path_buf(),
                        rel: rel.to_string_lossy().replace('\\', "/"),
                    });
                    continue;
                }
            }
            if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
                out.push(DroppedPath::File {
                    root: parent.to_path_buf(),
                    rel: name.to_string_lossy().into_owned(),
                });
            }
        }
    }
    out
}

/// 将 `stash_show_diff` 返回的多文件 `FileDiff` 列表整理为只读 `EditableDiff` 预览数据。
fn build_stash_preview(
    diffs: &[flint_core::git::diff::FileDiff],
) -> (
    String,
    Vec<flint_core::git::align::AlignedDiffRow>,
    Option<Arc<flint_core::git::diff::FileDiff>>,
) {
    use flint_core::git::align::{align_file_diff, AlignedDiffRow, AlignedRowKind};

    fn display_path(fd: &flint_core::git::diff::FileDiff) -> &str {
        if !fd.new_path.is_empty() && fd.new_path != "/dev/null" {
            &fd.new_path
        } else {
            &fd.old_path
        }
    }

    if diffs.is_empty() {
        return (
            crate::i18n::tr("Stash preview (empty)", "Stash 预览（空）").to_string(),
            Vec::new(),
            None,
        );
    }
    if diffs.len() == 1 {
        let fd = &diffs[0];
        return (
            format!("stash: {}", display_path(fd)),
            align_file_diff(fd),
            Some(Arc::new(fd.clone())),
        );
    }

    let mut combined = Vec::new();
    for fd in diffs {
        combined.push(AlignedDiffRow {
            hunk_index: 0,
            kind: AlignedRowKind::HunkHeader,
            left: None,
            right: None,
            header_context: format!("=== {} ===", display_path(fd)),
        });
        combined.extend(align_file_diff(fd));
    }
    (
        if crate::i18n::is_zh() {
            format!("Stash 预览（{} 个文件）", diffs.len())
        } else {
            format!("Stash preview ({} files)", diffs.len())
        },
        combined,
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lazy_panel_counter_tracks_unbuilt_non_first_screen_panels() {
        assert_eq!(count_lazy_panels(false, false, false, false), 4);
        assert_eq!(count_lazy_panels(true, false, false, false), 3);
        assert_eq!(count_lazy_panels(true, true, true, true), 0);
    }

    /// 分支胶囊文案：有上游双计数都显示，无上游只显示分支名，
    /// 分支名为空不画。
    #[test]
    fn branch_pill_label_cases() {
        assert_eq!(
            branch_pill_label("main", Some("origin/main"), 2, 0, SyncArrowStyle::Arrows).as_deref(),
            Some("main ↑2 ↓0")
        );
        assert_eq!(
            branch_pill_label("main", Some("origin/main"), 0, 0, SyncArrowStyle::Arrows).as_deref(),
            Some("main ↑0 ↓0")
        );
        assert_eq!(
            branch_pill_label("feature/x", None, 0, 0, SyncArrowStyle::Arrows).as_deref(),
            Some("feature/x")
        );
        assert_eq!(
            branch_pill_label("", Some("origin/main"), 1, 1, SyncArrowStyle::Arrows),
            None
        );
        // 无上游但有同名远程跟踪分支时同样显示双计数。
        assert_eq!(
            branch_pill_label("main", Some("origin/main"), 0, 2, SyncArrowStyle::Arrows).as_deref(),
            Some("main ↑0 ↓2")
        );
    }

    #[test]
    fn sync_count_label_only_shows_nonzero() {
        use crate::workbench::sync_count_label;
        assert_eq!(
            sync_count_label("Pull", '↓', 0, SyncArrowStyle::Arrows),
            "Pull"
        );
        assert_eq!(
            sync_count_label("Pull", '↓', 2, SyncArrowStyle::Arrows),
            "Pull ↓2"
        );
        assert_eq!(
            sync_count_label("Push", '↑', 3, SyncArrowStyle::Arrows),
            "Push ↑3"
        );
        assert_eq!(
            sync_count_label("Pull", '↓', 2, SyncArrowStyle::Plain),
            "Pull 2"
        );
        assert_eq!(
            sync_count_label("Push", '↑', 3, SyncArrowStyle::Hidden),
            "Push"
        );
        assert_eq!(
            branch_pill_label("main", Some("origin/main"), 2, 1, SyncArrowStyle::Plain).as_deref(),
            Some("main +2 -1")
        );
        assert_eq!(
            branch_pill_label("main", Some("origin/main"), 2, 1, SyncArrowStyle::Hidden).as_deref(),
            Some("main")
        );
    }

    /// 项目切换器文案：有项目显示项目名，空状态显示打开动作，
    /// 不显示应用名。
    #[test]
    fn project_switcher_label_cases() {
        assert_eq!(project_switcher_label("FlintEdit"), "FlintEdit");
        assert_eq!(project_switcher_label(""), "Open Project…");
    }

    #[test]
    fn project_menu_left_aligns_with_project_switcher() {
        assert_eq!(project_menu_left(true, false), 114.0);
        assert_eq!(project_menu_left(true, true), 48.0);
        assert_eq!(project_menu_left(false, false), 48.0);
    }

    #[test]
    fn project_menu_entries_checks_current_dedupes_and_caps() {
        let recent = vec![
            "/work/alpha".to_string(),
            "/work/beta".to_string(),
            "/work/alpha".to_string(),
            String::new(),
            "/work/gamma".to_string(),
        ];
        // 当前不在最近列表：插最前打勾，其余去重保序。
        assert_eq!(
            project_menu_entries(&recent, Some("/work/current"), 12),
            vec![
                ("/work/current".to_string(), true),
                ("/work/alpha".to_string(), false),
                ("/work/beta".to_string(), false),
                ("/work/gamma".to_string(), false),
            ]
        );
        // 当前已在列表：不重复出现，仍打勾并置顶。
        assert_eq!(
            project_menu_entries(&recent, Some("/work/beta"), 2),
            vec![
                ("/work/beta".to_string(), true),
                ("/work/alpha".to_string(), false),
            ]
        );
        // 无当前项目：纯最近列表。
        assert_eq!(project_menu_entries(&recent, None, 12).len(), 3);
        assert!(project_menu_entries(&[], None, 12).is_empty());
    }

    #[test]
    fn project_parent_label_keeps_last_two_levels() {
        assert_eq!(project_parent_label("/a/b/c/proj"), "…/b/c");
        assert_eq!(project_parent_label("/a/proj"), "a");
        assert_eq!(project_parent_label("/proj"), "");
        assert_eq!(project_path_name("/a/b/proj"), "proj");
        assert_eq!(project_path_name("/"), "/");
    }

    /// 单面板组切换判定：同面板不重建，异面板重建，强制必重建。
    #[test]
    fn single_panel_rebuild_decision() {
        assert!(!needs_rebuild(
            NavRailItem::Files,
            NavRailItem::Files,
            false
        ));
        assert!(needs_rebuild(
            NavRailItem::Files,
            NavRailItem::Changes,
            false
        ));
        assert!(needs_rebuild(NavRailItem::Files, NavRailItem::Files, true));
        assert!(!needs_rebuild(
            CenterKind::Editor,
            CenterKind::Editor,
            false
        ));
        assert!(needs_rebuild(CenterKind::Editor, CenterKind::Merge, false));
    }

    /// Cmd/Ctrl+W 在中心特殊面板（合并解决器 / 全局搜索）时
    /// 先回编辑器，不误关文件 Tab；编辑器中心时正常关 Tab
    /// （Diff / 图片 / Markdown 等由 TabHost 内部判定）。
    #[test]
    fn close_tab_returns_to_editor_for_center_panels() {
        assert!(close_tab_returns_to_editor(CenterKind::Merge));
        assert!(!close_tab_returns_to_editor(CenterKind::Editor));
    }

    /// 从拓扑图切回编辑器时，GitLog 高亮回到左栏当前面板；
    /// 本来就在左栏面板上时不乱跳。
    #[test]
    fn nav_highlight_falls_back_from_git_log_to_left_panel() {
        assert_eq!(
            nav_active_after_show_editor(NavRailItem::GitLog, NavRailItem::Files),
            NavRailItem::Files
        );
        assert_eq!(
            nav_active_after_show_editor(NavRailItem::GitLog, NavRailItem::Changes),
            NavRailItem::Changes
        );
        assert_eq!(
            nav_active_after_show_editor(NavRailItem::Stash, NavRailItem::Files),
            NavRailItem::Stash
        );
    }

    /// 左栏面板标识往返：三项可恢复，Git 专属项非 Git 模式回退，
    /// 空串与未知值回退文件面板。
    #[test]
    fn left_panel_id_roundtrip_and_fallbacks() {
        for item in [NavRailItem::Files, NavRailItem::Changes, NavRailItem::Stash] {
            assert_eq!(parse_left_panel(left_panel_id(item), true), item);
        }
        assert_eq!(parse_left_panel("changes", false), NavRailItem::Files);
        assert_eq!(parse_left_panel("stash", false), NavRailItem::Files);
        assert_eq!(parse_left_panel("", true), NavRailItem::Files);
        assert_eq!(parse_left_panel("gitlog", true), NavRailItem::Files);
        assert_eq!(left_panel_id(NavRailItem::GitLog), "files");
        assert_eq!(left_panel_id(NavRailItem::Settings), "files");
    }

    /// 布局常量必须为正且落在合理区间——写反会导致 dock 尺寸为 0 直接不可见。
    #[test]
    fn dock_sizes_are_sane() {
        assert!(LEFT_DOCK_WIDTH > px(120.), "左栏不能窄到看不见文件名");
        assert!(LEFT_DOCK_WIDTH < px(600.), "左栏不能宽到挤掉主区");
        assert!(BOTTOM_DOCK_HEIGHT > px(80.), "底栏至少要能看几行日志");
    }

    /// 左栏钳制：下限 180、上限 480，小窗口按窗宽一半收紧，
    /// 极窄窗口上限不低于下限。
    #[test]
    fn left_dock_width_is_clamped() {
        let wide = px(1600.);
        assert_eq!(clamp_left_dock_width(px(100.), wide), LEFT_DOCK_MIN_WIDTH);
        assert_eq!(clamp_left_dock_width(px(900.), wide), LEFT_DOCK_MAX_WIDTH);
        assert_eq!(
            clamp_left_dock_width(LEFT_DOCK_WIDTH, wide),
            LEFT_DOCK_WIDTH
        );
        // 800px 窗口：上限收紧到窗宽一半 400。
        assert_eq!(clamp_left_dock_width(px(900.), px(800.)), px(400.));
        // 300px 窗口：上限不低于下限，区间非空。
        assert_eq!(
            clamp_left_dock_width(px(900.), px(300.)),
            LEFT_DOCK_MIN_WIDTH
        );
    }

    /// 目录选择器失败必须给出可操作的信息，不能是个「失败了」。
    #[test]
    fn path_picker_failure_names_the_missing_linux_dependency() {
        let msg = path_picker_failure_message("no portal");

        // 原始原因要原样带出，否则用户没法搜索。
        assert!(msg.contains("no portal"), "必须保留底层错误原文：{msg}");
        // 修复动作要能直接照做。
        assert!(
            msg.contains("xdg-desktop-portal"),
            "必须点名缺的组件：{msg}"
        );
        assert!(
            msg.contains("xdg-desktop-portal-gtk"),
            "必须给出一个具体可安装的后端包名：{msg}"
        );
    }

    #[test]
    fn build_stash_preview_formats_empty_single_and_multi() {
        use flint_core::git::align::AlignedRowKind;
        use flint_core::git::diff::FileDiff;

        let (p0, r0, f0) = build_stash_preview(&[]);
        assert!(p0.contains("empty"));
        assert!(r0.is_empty());
        assert!(f0.is_none());

        let fd = FileDiff {
            old_path: "a.rs".into(),
            new_path: "a.rs".into(),
            raw_headers: vec![],
            is_binary: false,
            hunks: vec![],
        };
        let (p1, _, f1) = build_stash_preview(std::slice::from_ref(&fd));
        assert_eq!(p1, "stash: a.rs");
        assert!(f1.is_some());

        let fd2 = FileDiff {
            old_path: "b.rs".into(),
            new_path: "b.rs".into(),
            raw_headers: vec![],
            is_binary: false,
            hunks: vec![],
        };
        let (pm, rm, fm) = build_stash_preview(&[fd, fd2]);
        assert!(pm.contains("2 files"));
        assert!(fm.is_none());
        assert_eq!(rm.len(), 2);
        assert!(rm.iter().all(|r| r.kind == AlignedRowKind::HunkHeader));
    }

    #[test]
    fn classify_dropped_paths_cases() {
        let base = std::env::temp_dir().join(format!("flint-drop-test-{}", std::process::id()));
        let root = base.join("ws");
        let sub = root.join("src");
        std::fs::create_dir_all(&sub).unwrap();
        let inside = sub.join("main.rs");
        std::fs::write(&inside, "fn main() {}").unwrap();
        let outside = base.join("note.md");
        std::fs::write(&outside, "hi").unwrap();
        let dir = base.join("other");
        std::fs::create_dir_all(&dir).unwrap();
        let missing = base.join("nope.txt");
        let got = classify_dropped_paths(
            &[inside, outside.clone(), dir.clone(), missing],
            Some(&root),
        );
        assert_eq!(
            got,
            vec![
                DroppedPath::File {
                    root: root.clone(),
                    rel: "src/main.rs".to_string()
                },
                DroppedPath::File {
                    root: base.clone(),
                    rel: "note.md".to_string()
                },
                DroppedPath::Directory(dir),
            ]
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 构造带指定进行中操作 / 来源 / 冲突数的状态，验证提示条模型。
    fn status_with_op(
        op: Option<flint_core::InProgressOp>,
        source: Option<&str>,
        conflicts: usize,
    ) -> flint_core::RepoStatus {
        let mut status = flint_core::RepoStatus {
            in_progress_op: op,
            in_progress_source: source.map(str::to_string),
            ..Default::default()
        };
        for i in 0..conflicts {
            status.entries.push(flint_core::FileStatusEntry {
                path: format!("conflict-{i}.txt"),
                orig_path: None,
                staged: flint_core::FileStatusKind::Conflicted,
                unstaged: flint_core::FileStatusKind::Conflicted,
                is_conflicted: true,
                intent_to_add: false,
            });
        }
        status
    }

    #[test]
    fn op_banner_hidden_when_idle_and_clean() {
        let status = status_with_op(None, None, 0);
        assert_eq!(op_banner_model(&status, true), None);
        assert_eq!(op_banner_model(&status, false), None);
    }

    #[test]
    fn op_banner_merge_conflict_names_source_branch() {
        use flint_core::InProgressOp;
        let status = status_with_op(Some(InProgressOp::Merge), Some("ohos"), 3);
        let zh = op_banner_model(&status, true).unwrap();
        assert_eq!(zh.label, "正在合并 ohos · 3 个文件冲突");
        assert!(zh.has_conflicts);
        assert_eq!(zh.dialog_source, "正在合并 ohos");
        let en = op_banner_model(&status, false).unwrap();
        assert_eq!(en.label, "Merging ohos — 3 conflicted file(s)");
        assert_eq!(en.dialog_source, "Merging ohos");
    }

    #[test]
    fn op_banner_merge_resolved_points_to_commit() {
        use flint_core::InProgressOp;
        let status = status_with_op(Some(InProgressOp::Merge), Some("ohos"), 0);
        let model = op_banner_model(&status, true).unwrap();
        assert!(!model.has_conflicts);
        assert_eq!(model.label, "正在合并 ohos · 冲突已解决，提交即可完成合并");
    }

    #[test]
    fn op_banner_other_ops_and_missing_source_fallbacks() {
        use flint_core::InProgressOp;
        // Rebase 无来源：只报操作名；已解决态指向变更面板。
        let status = status_with_op(Some(InProgressOp::Rebase), None, 0);
        let model = op_banner_model(&status, false).unwrap();
        assert_eq!(
            model.label,
            "Rebase in progress — conflicts resolved; continue or abort from the Changes panel"
        );
        // Cherry-pick 带短哈希来源 + 冲突。
        let status = status_with_op(Some(InProgressOp::CherryPick), Some("0123456"), 1);
        let model = op_banner_model(&status, true).unwrap();
        assert_eq!(model.label, "正在拣选 0123456 · 1 个文件冲突");
        // 无哨兵但有冲突（squash 合并等）：只报文件数。
        let status = status_with_op(None, None, 2);
        let model = op_banner_model(&status, true).unwrap();
        assert_eq!(model.label, "2 个文件存在未解决冲突");
        assert_eq!(model.dialog_source, "Git");
    }
}
