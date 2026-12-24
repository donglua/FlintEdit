//! 仓库目录树，含 Git 状态着色。
//!
//! 与 Local Changes 的分工：文件树展示**整个仓库**（含未变更文件），
//! 用于浏览与打开；变更列表只展示有差异的文件，用于暂存与提交。
//! 两者共享同一份 `RepoStatus`，因此文件树上的着色是免费的。
//!
//! 目录展开状态与 Git 状态分离保存在两个结构里：前者是 UI 状态（用户点开哪些
//! 目录），后者是数据（哪些文件改了）。混在一起会导致每次状态刷新都把用户的
//! 展开状态冲掉。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crate::i18n::tr;
use crate::ui_kit::prelude::*;
use flint_core::git::status::FileStatusKind;

use crate::state::{build_change_tree, list_repo_dirs, list_tracked_files, RepoStore};
use crate::ui_kit::motion;
use crate::ui_kit::theme;

/// 目录树里的一个可见行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    /// 缩进层级（0 = 仓库根的直接子项）。
    pub depth: usize,
    /// 展示名（不带上级目录）。
    pub label: String,
    /// 仓库相对路径。
    pub path: String,
    /// 是否是目录。
    pub is_dir: bool,
    /// 目录是否已展开。
    pub expanded: bool,
    /// 该行对应的 Git 状态；未变更文件为 `Unmodified`。
    pub status: FileStatusKind,
    /// 该行涉及的文件数（目录才有意义）。
    pub file_count: usize,
}

/// 文件树向工作台发出的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileTreeEvent {
    OpenFile(String),
    /// 点了冲突文件：应打开三方合并视图而不是编辑器（与变更面板的
    /// `ChangesEvent::OpenMerge` 同一规则，见 `should_open_merge`）。
    /// 编辑器里只能看到带 `<<<<<<<` 标记的原文，无法逐块解决。
    OpenMerge(String),
    /// 右键菜单「新建文件 / 新建文件夹」：`parent` 为目标目录的仓库相对
    /// 路径（空串 = 仓库根）。面板只发意图，输入弹窗与落盘由
    /// `FileOpsDialog` 承担（它需要顶层 overlay，面板内画不下）。
    RequestCreate {
        parent: String,
        is_dir: bool,
    },
    /// 右键菜单「重命名」。
    RequestRename {
        path: String,
        is_dir: bool,
    },
    /// 右键菜单「删除」。确认弹窗与落盘同 `RequestCreate` 路径，
    /// 面板不直接删——误删不可恢复，必须先过确认。
    RequestDelete {
        path: String,
        is_dir: bool,
    },
    /// 面板头瞄准按钮「Select Opened File」：把编辑器当前文件
    /// 在树中定位。面板不知道当前 Tab 是谁，只发意图，
    /// 工作台拿激活文件路径回来调 `reveal_path`。
    SelectOpenedFile,
    /// 右键菜单「在文件管理器中显示」；空串表示仓库根目录本身。
    RevealInFileManager {
        path: String,
        is_dir: bool,
    },
}

/// 右键菜单的上下文：点在行上还是空白处。
///
/// 空白处没有「当前项」，重命名无目标，必须禁用而不是隐藏——
/// 菜单项位置稳定，用户才形成肌肉记忆；隐藏会让每次菜单高度不同。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeMenuTarget {
    /// 点在某一行：`path` 为该行仓库相对路径。
    Row { path: String, is_dir: bool },
    /// 点在空白处：新建落在仓库根。
    Root,
}

impl TreeMenuTarget {
    /// 新建操作的目标父目录：目录行内建、文件行同级建、空白处根目录建。
    pub fn create_parent(&self) -> String {
        match self {
            TreeMenuTarget::Row { path, is_dir: true } => path.clone(),
            TreeMenuTarget::Row {
                path,
                is_dir: false,
            } => parent_rel(path).to_string(),
            TreeMenuTarget::Root => String::new(),
        }
    }

    /// 重命名 / 删除是否可用（空白处无目标）。
    pub fn can_modify(&self) -> bool {
        matches!(self, TreeMenuTarget::Row { .. })
    }
}

/// 仓库相对路径的父目录（根下文件返回空串）。
pub fn parent_rel(path: &str) -> &str {
    match path.rsplit_once('/') {
        Some((dir, _)) => dir,
        None => "",
    }
}

/// 仓库相对路径的末段名。
pub fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// 把父目录与名称拼成仓库相对路径。
pub fn join_rel(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

/// 校验新建 / 重命名的单段名称，返回修剪后的名称。
///
/// 只接受单段名（不含路径分隔符）：新建嵌套路径、重命名顺带移动
/// 都是另一个功能，混进来会让「重名检查」的目标目录变得不确定。
/// `.git` 必须拒绝——在仓库根建出 `.git` 文件会直接破坏仓库，
/// 重命名成 `.git` 同理。
pub fn validate_entry_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(tr("Name cannot be empty", "名称不能为空").to_string());
    }
    if name == "." || name == ".." {
        return Err(tr("Name cannot be . or ..", "名称不能是 . 或 ..").to_string());
    }
    if name.contains('/') || name.contains('\\') || name.contains('\0') {
        return Err(tr(
            "Name cannot contain path separators",
            "名称不能包含路径分隔符",
        )
        .to_string());
    }
    if name == ".git" {
        return Err(tr(".git is reserved by Git", ".git 是 Git 保留名，不能使用").to_string());
    }
    Ok(name.to_string())
}

/// `path` 是否就是 `ancestor` 本身或位于其下。
///
/// 按段边界判定：`src2/x` 不在 `src` 下（裸 `starts_with` 会误判，
/// 重命名 `src` 时把 `src2` 的 Tab 一起改掉）。
pub fn is_at_or_under(path: &str, ancestor: &str) -> bool {
    path == ancestor
        || path
            .strip_prefix(ancestor)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// 目录（或文件）重命名后，旧路径前缀下的路径应映射到的新路径。
///
/// 不在 `from` 之下返回 `None`（调用方保持原样）。文件重命名时
/// `from` 是文件本身，只有完全相等才命中。
pub fn remap_prefix(path: &str, from: &str, to: &str) -> Option<String> {
    if path == from {
        return Some(to.to_string());
    }
    path.strip_prefix(from)
        .filter(|rest| rest.starts_with('/'))
        .map(|rest| format!("{to}{rest}"))
}

/// 冲突文件是否应进三方合并视图。
///
/// 判定只看行状态：`merge_status` 已把 `is_conflicted` 折叠成
/// `FileStatusKind::Conflicted`，这里不再读 `FileStatusEntry`。
pub fn should_open_merge(status: FileStatusKind) -> bool {
    status == FileStatusKind::Conflicted
}

/// 文件树键盘导航按键（面板获得焦点时生效）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TreeKey {
    Up,
    Down,
    Left,
    Right,
    Enter,
    Rename,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
}

/// 一次按键对文件树的结果。纯函数产出、面板执行，
/// 导航语义因此可以脱离 GPUI 单测。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TreeKeyOutcome {
    /// 选中第 `usize` 行。
    Select(usize),
    /// 展开该目录并保持选中。
    Expand(String),
    /// 收起该目录并保持选中。
    Collapse(String),
    /// 激活该行：目录切换展开，文件打开（冲突文件进合并视图）。
    Activate(usize),
    /// 请求重命名该行（走确认弹窗事件）。
    Rename(usize),
    /// 请求删除该行（走确认弹窗事件，面板不直接删）。
    Delete(usize),
    /// 无操作（到边界、文件上按右等）。
    None,
}

/// 文件树键盘导航的纯判定。
///
/// 语义与常见文件管理器一致：上下移动不循环（到头停住，
/// 循环会让长按方向键时位置不可预测）；右键展开收起的目录、
/// 已展开时进入第一个子项；左键收起展开的目录、否则回到
/// 父目录；回车激活；`F2` 重命名；`Delete` 删除。
/// 无选中时上下/回车先选中第一行，给键盘一个确定起点。
pub fn tree_key_outcome(rows: &[TreeRow], selected: Option<usize>, key: TreeKey) -> TreeKeyOutcome {
    if rows.is_empty() {
        return TreeKeyOutcome::None;
    }
    let last = rows.len() - 1;
    let Some(idx) = selected.filter(|idx| *idx <= last) else {
        return match key {
            TreeKey::Up | TreeKey::Down | TreeKey::Enter | TreeKey::Home => {
                TreeKeyOutcome::Select(0)
            }
            TreeKey::End => TreeKeyOutcome::Select(last),
            _ => TreeKeyOutcome::None,
        };
    };
    let row = &rows[idx];
    match key {
        TreeKey::Up => TreeKeyOutcome::Select(idx.saturating_sub(1)),
        TreeKey::Down => TreeKeyOutcome::Select((idx + 1).min(last)),
        TreeKey::Home => TreeKeyOutcome::Select(0),
        TreeKey::End => TreeKeyOutcome::Select(last),
        TreeKey::PageUp => TreeKeyOutcome::Select(idx.saturating_sub(10)),
        TreeKey::PageDown => TreeKeyOutcome::Select((idx + 10).min(last)),
        TreeKey::Enter => TreeKeyOutcome::Activate(idx),
        TreeKey::Rename => TreeKeyOutcome::Rename(idx),
        TreeKey::Delete => TreeKeyOutcome::Delete(idx),
        TreeKey::Right => {
            if !row.is_dir {
                TreeKeyOutcome::None
            } else if !row.expanded {
                TreeKeyOutcome::Expand(row.path.clone())
            } else if idx < last && rows[idx + 1].depth > row.depth {
                TreeKeyOutcome::Select(idx + 1)
            } else {
                TreeKeyOutcome::None
            }
        }
        TreeKey::Left => {
            if row.is_dir && row.expanded {
                TreeKeyOutcome::Collapse(row.path.clone())
            } else if row.depth == 0 {
                TreeKeyOutcome::None
            } else {
                // 父目录是上方最近的、深度小一层的行。
                match (0..idx).rev().find(|i| rows[*i].depth + 1 == row.depth) {
                    Some(parent) => TreeKeyOutcome::Select(parent),
                    None => TreeKeyOutcome::None,
                }
            }
        }
    }
}

/// 折叠全部后选中应落到的路径：当前选中的顶层祖先
///（深层行折叠后不可见，选中必须回到可见行）。
pub fn selection_after_collapse(selected: Option<&str>) -> Option<String> {
    selected.map(|path| path.split('/').next().unwrap_or(path).to_string())
}

/// 缩进参考线的横坐标（px，相对行左缘）：每个祖先层级一根，
/// 对齐该层目录的展开箭头中心。行左内边距为
/// `6 + depth * 14`，箭头宽 12，中心即 `12 + depth * 14`。
pub fn indent_guide_xs(depth: usize) -> Vec<f32> {
    (0..depth).map(|level| 12. + level as f32 * 14.).collect()
}

impl EventEmitter<FileTreeEvent> for FileTreePanel {}

/// 构造文件树右键菜单（行上与空白处共用，差别只在目标与禁用态）。
///
/// `PopupMenuItem::on_click` 拿到的是 `&mut App`，没有 `emit`；
/// 与 GitGraph 右键菜单同一解法：捕获面板的 `WeakEntity`，
/// 回调里 `update` 回 `Context<Self>` 再发事件。
/// `has_root` 为假（尚未打开仓库）时新建也禁用——没有落盘目标。
fn tree_context_menu(
    weak: WeakEntity<FileTreePanel>,
    target: TreeMenuTarget,
    has_root: bool,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu {
    move |menu, _window, _app| {
        let parent = target.create_parent();
        let (rename_path, rename_is_dir, can_modify) = match &target {
            TreeMenuTarget::Row { path, is_dir } => (path.clone(), *is_dir, true),
            TreeMenuTarget::Root => (String::new(), true, false),
        };
        let (reveal_path, reveal_is_dir) = match &target {
            TreeMenuTarget::Row { path, is_dir } => (path.clone(), *is_dir),
            TreeMenuTarget::Root => (String::new(), true),
        };

        let item = |label: &'static str, event: FileTreeEvent, disabled: bool| {
            let weak = weak.clone();
            PopupMenuItem::new(label)
                .disabled(disabled)
                .on_click(move |_, _, app| {
                    if let Some(panel) = weak.upgrade() {
                        panel.update(app, |_, cx| {
                            cx.emit(event.clone());
                            cx.notify();
                        });
                    }
                })
        };

        menu.item(item(
            tr("New File…", "新建文件…"),
            FileTreeEvent::RequestCreate {
                parent: parent.clone(),
                is_dir: false,
            },
            !has_root,
        ))
        .item(item(
            tr("New Folder…", "新建文件夹…"),
            FileTreeEvent::RequestCreate {
                parent,
                is_dir: true,
            },
            !has_root,
        ))
        .separator()
        .item(item(
            tr("Rename…", "重命名…"),
            FileTreeEvent::RequestRename {
                path: rename_path.clone(),
                is_dir: rename_is_dir,
            },
            !can_modify,
        ))
        .item({
            // 删除是破坏性操作：danger 红字，且只发请求——
            // 真正删除前还要过确认弹窗（FileOpsDialog::Delete）。
            let weak = weak.clone();
            let event = FileTreeEvent::RequestDelete {
                path: rename_path,
                is_dir: rename_is_dir,
            };
            PopupMenuItem::new(tr("Delete…", "删除…"))
                .danger()
                .disabled(!can_modify)
                .on_click(move |_, _, app| {
                    if let Some(panel) = weak.upgrade() {
                        panel.update(app, |_, cx| {
                            cx.emit(event.clone());
                            cx.notify();
                        });
                    }
                })
        })
        .separator()
        .item(item(
            tr("Reveal in File Manager", "在文件管理器中显示"),
            FileTreeEvent::RevealInFileManager {
                path: reveal_path,
                is_dir: reveal_is_dir,
            },
            !has_root,
        ))
    }
}

/// 文件树虚拟列表的行高（Phase 3：`uniform_list` 要求固定行高）。
pub const TREE_ROW_HEIGHT_PX: f32 = 26.0;

/// 渲染一行文件树（Phase 3：供 `uniform_list` 的 processor 回调逐行调用，
/// 只渲染可视区间，万级文件树也不全量建元素）。
fn render_tree_row(
    row: &TreeRow,
    selected: bool,
    panel_focused: bool,
    colors: &theme::FlintEditColors,
    cx: &mut Context<FileTreePanel>,
) -> AnyElement {
    let status_color = theme::status_color(colors, super::ui_file_status(row.status));
    let glyph = theme::status_glyph(super::ui_file_status(row.status));
    let indent = px(6. + row.depth as f32 * 14.);
    let is_dir = row.is_dir;
    let row_path = row.path.clone();
    let is_conflicted = should_open_merge(row.status);
    let weak_for_menu = cx.weak_entity();
    let menu_target = TreeMenuTarget::Row {
        path: row.path.clone(),
        is_dir,
    };

    // 选中高亮分两档：面板有焦点时用选中底色，失焦时退到
    // 按下态底色——用户一眼能看出键盘现在归谁管（list_row 原语）。
    let mut line = apply_list_row_state(
        div()
            .id(ElementId::Name(SharedString::from(format!(
                "tree-{}",
                row.path
            ))))
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .mx(px(4.))
            .h(px(TREE_ROW_HEIGHT_PX))
            .pl(indent)
            .pr_2()
            .gap_1(),
        ListRowState {
            selected,
            panel_focused,
        },
        colors,
    )
    .on_click(cx.listener(move |this, _ev, window, cx| {
        // 点击即把键盘焦点送进面板，后续方向键 / F2 / Delete
        // 直接作用于刚点的这一行。
        this.focus.focus(window, cx);
        this.selected_path = Some(row_path.clone());
        if is_dir {
            this.toggle(&row_path);
            cx.notify();
        } else if is_conflicted
                // 行状态是渲染快照：外部合并后字形可能滞后，点按时再以
                // store 的最新状态复核一次（见 `RepoStore::is_path_conflicted`）。
                || this.repo_store.read(cx).is_path_conflicted(&row_path)
        {
            cx.notify();
            cx.emit(FileTreeEvent::OpenMerge(row_path.clone()));
        } else {
            cx.notify();
            cx.emit(FileTreeEvent::OpenFile(row_path.clone()));
        }
    }))
    // 右键菜单：新建 / 重命名 / 在文件管理器中显示。
    // 只发意图事件，弹窗与落盘在 Workbench 侧（见 FileTreeEvent）。
    .context_menu(tree_context_menu(weak_for_menu, menu_target, true));

    // 缩进参考线：每个祖先层级一根竖线，深层目录的归属
    // 不用数缩进。最内一根（直接父级）加深一档。
    let guide_xs = indent_guide_xs(row.depth);
    for x in guide_xs {
        line = line.child(
            div()
                .absolute()
                .left(px(x))
                .top_0()
                .bottom_0()
                .w(px(1.))
                .bg(colors.border_hairline),
        );
    }
    // 目录展开箭头 / 文件占位，保持左右对齐。
    // 展开箭头用 `FlintIcons` 的 Chevron 图标（Phase 3：消灭 Unicode 替身）。
    line = line.child(
        div()
            .w(px(12.))
            .h(px(12.))
            .flex()
            .items_center()
            .justify_center()
            .text_color(colors.text_muted)
            .opacity(0.75)
            .child(if is_dir {
                if row.expanded {
                    icon(FlintIconName::ChevronDown).into_any_element()
                } else {
                    icon(FlintIconName::ChevronRight).into_any_element()
                }
            } else {
                // 文件占位：空元素保持与目录箭头同宽对齐。
                div().w(px(12.)).h(px(12.)).into_any_element()
            }),
    );

    // 类型图标：目录用文件夹图标，文件用与 Tab 同色板的扩展名徽标
    // （未知扩展名回落通用文件图标），与编辑器 Tab 视觉一致。
    line = line.child(if is_dir {
        div()
            .w(px(16.))
            .h(px(16.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .text_color(colors.text_muted)
            .child(icon(if row.expanded {
                FlintIconName::FolderOpen
            } else {
                FlintIconName::Folder
            }))
            .into_any_element()
    } else {
        let ext = row.label.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
        let (badge, fg) = theme::file_badge(ext);
        let mut bg = fg;
        bg.a = 0.16;
        if badge.is_empty() {
            div()
                .w(px(16.))
                .h(px(16.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .text_color(colors.text_muted)
                .child(icon(FlintIconName::File))
                .into_any_element()
        } else {
            div()
                .w(px(16.))
                .h(px(16.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(theme::RADIUS_SM))
                .bg(bg)
                .text_size(px(8.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(fg)
                .child(SharedString::from(badge))
                .into_any_element()
        }
    });

    let is_hidden = row.label.starts_with('.');
    // 删除状态文件（暂存删除后同名重建等场景下仍可能出现在树里）
    // 与变更列表一致：灰字 + 删除线。
    let is_deleted = !is_dir && row.status == FileStatusKind::Deleted;
    // 源码目录与文件名用正文色（目录半粗），点文件 / 隐藏项降权
    // 为 text_muted，让业务层级一眼清晰。
    let label_color = if is_deleted || (is_hidden && !selected) {
        colors.text_muted
    } else {
        colors.text
    };
    line.child(
        div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .text_size(px(crate::ui_kit::theme::ui_font_size()))
            .font_weight(if is_dir && !is_hidden {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            })
            .text_color(label_color)
            .when(is_deleted, |d| d.line_through())
            .child(SharedString::from(row.label.clone())),
    )
    .child(if glyph.trim().is_empty() {
        // 未变更项保留与徽标同宽的空白占位，维持文件名右端对齐。
        div().w(px(18.)).h(px(18.)).flex_shrink_0()
    } else {
        // 与 Changes 面板一致的 MD3 VCS 状态徽标。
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
            .child(SharedString::from(glyph))
    })
    .into_any_element()
}

/// 文件树面板。
pub struct FileTreePanel {
    repo_store: Entity<RepoStore>,
    /// 停靠面板必需的焦点句柄；`dock.rs` 里的 `Focusable` 实现要读它。
    pub(crate) focus: FocusHandle,
    /// 已展开的目录（仓库相对路径）。
    pub expanded: HashSet<String>,
    /// 仓库内所有文件（已过滤噪声目录），Quick Open 也复用它。
    pub all_files: Vec<String>,
    /// 仓库内所有目录（含空目录）。只靠文件列表推导目录时，
    /// 新建的空文件夹在树上不存在——用户刚建完就「消失」。
    pub all_dirs: Vec<String>,
    /// 文件 → Git 状态，来自 `RepoStatus`。
    pub statuses: HashMap<String, FileStatusKind>,
    /// 是否已加载过一次文件列表。
    pub loaded: bool,
    /// 是否正在后台扫描文件树（避免渲染帧重复 spawn）。
    loading_files: bool,
    /// 扫描世代：切仓后旧扫描结果作废，不写进新仓库文件树。
    scan_generation: u64,
    /// 正在扫描的根（同根重复请求直接返回，异根取代旧扫描）。
    scanning_root: Option<PathBuf>,
    /// 上一次同步的 `RepoStore.status_generation`，避免重复重建且确保清空生效。
    last_status_gen: Option<u64>,
    /// 上一次加载的仓库根路径（切仓时自动重扫）。
    loaded_root: Option<PathBuf>,
    /// 最近一次摊平的可见行（Phase 3：`uniform_list` 的 processor 从实体
    /// 状态读行，而不是从 `render` 的局部变量借用）。
    visible_rows: Vec<TreeRow>,
    /// 当前选中文件（仓库相对路径），树行以 `selection_bg` 高亮。
    selected_path: Option<String>,
    /// 虚拟列表滚动句柄（Phase 3）。
    pub scroll_handle: UniformListScrollHandle,
}

impl FileTreePanel {
    pub fn new(repo_store: Entity<RepoStore>, cx: &mut Context<Self>) -> Self {
        Self {
            repo_store,
            focus: cx.focus_handle(),
            expanded: HashSet::new(),
            all_files: Vec::new(),
            all_dirs: Vec::new(),
            statuses: HashMap::new(),
            loaded: false,
            loading_files: false,
            scan_generation: 0,
            scanning_root: None,
            last_status_gen: None,
            loaded_root: None,
            visible_rows: Vec::new(),
            selected_path: None,
            scroll_handle: UniformListScrollHandle::new(),
        }
    }

    /// 从仓库状态重建「文件 → 状态」映射。
    ///
    /// 一个文件可能同时有暂存与未暂存改动，取「更需要提醒」的那个：
    /// 冲突 > 删除 > 修改 > 新增。这样树上不会出现「明明冲突了却显示 M」。
    pub fn rebuild_statuses(&mut self, entries: &[flint_core::git::status::FileStatusEntry]) {
        self.statuses.clear();
        for entry in entries {
            let merged = merge_status(entry);
            self.statuses.insert(entry.path.clone(), merged);
        }
    }

    /// 同步加载仓库文件列表（供测试与显式同步路径调用）。
    pub fn load_files(&mut self, root: &std::path::Path) {
        const LIMIT: usize = 20_000;
        self.all_files = list_tracked_files(root, LIMIT);
        self.all_dirs = list_repo_dirs(root, LIMIT);
        self.loaded = true;
        self.loaded_root = Some(root.to_path_buf());
    }

    /// 在后台线程扫描仓库文件树，绝不阻塞 GPUI 渲染线程。
    pub fn load_files_async(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        if self.loading_files && self.scanning_root.as_ref() == Some(&root) {
            return;
        }
        self.loading_files = true;
        self.scanning_root = Some(root.clone());
        self.scan_generation = self.scan_generation.wrapping_add(1);
        let generation = self.scan_generation;
        let root_for_check = root.clone();
        cx.spawn(async move |this, cx| {
            let (files, dirs) = cx
                .background_executor()
                .spawn(async move {
                    const LIMIT: usize = 20_000;
                    (
                        list_tracked_files(&root, LIMIT),
                        list_repo_dirs(&root, LIMIT),
                    )
                })
                .await;
            this.update(cx, |panel, cx| {
                if panel.scan_generation != generation {
                    return;
                }
                panel.loading_files = false;
                panel.scanning_root = None;
                panel.all_files = files;
                panel.all_dirs = dirs;
                panel.loaded = true;
                panel.loaded_root = Some(root_for_check);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 面板标题（停靠 Tab 上显示）。
    pub fn panel_title(&self) -> &'static str {
        tr("Files", "文件")
    }

    /// 展开 / 收起一个目录。
    pub fn toggle(&mut self, path: &str) {
        if !self.expanded.remove(path) {
            self.expanded.insert(path.to_string());
        }
    }

    /// 文件操作（新建 / 重命名 / 删除）后重扫文件树。
    ///
    /// 展开状态保留：重扫只换 `all_files` / `all_dirs`，
    /// 用户点开的目录不会因为建了个文件就全部收起。
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if let Some(root) = self.loaded_root.clone() {
            self.load_files_async(root, cx);
        }
    }

    /// 展开某目录及其全部祖先（新建后让新条目立刻可见）。
    pub fn expand_to(&mut self, dir: &str) {
        let mut cur = dir;
        while !cur.is_empty() {
            self.expanded.insert(cur.to_string());
            cur = parent_rel(cur);
        }
    }

    /// 目录重命名后，把展开记录里的旧前缀换成新前缀，
    /// 否则重扫回来目录会以收起状态出现，像是内容丢了。
    /// 删除后清掉展开记录里已不存在的目录，避免重扫后
    /// 同名新建目录莫名处于展开态。
    pub fn prune_expanded(&mut self, deleted: &str) {
        self.expanded.retain(|p| !is_at_or_under(p, deleted));
    }

    pub fn remap_expanded(&mut self, from: &str, to: &str) {
        self.expanded = self
            .expanded
            .drain()
            .map(|p| remap_prefix(&p, from, to).unwrap_or(p))
            .collect();
    }

    /// 当前选中行在可见行中的下标（键盘导航的起点）。
    fn selected_index(&self) -> Option<usize> {
        let selected = self.selected_path.as_deref()?;
        self.visible_rows
            .iter()
            .position(|row| row.path == selected)
    }

    /// 选中一行并把它滚进可见区（最小滚动，已可见时不动）。
    fn select_index(&mut self, idx: usize) {
        if let Some(row) = self.visible_rows.get(idx) {
            self.selected_path = Some(row.path.clone());
            self.scroll_handle
                .scroll_to_item(idx, ScrollStrategy::Nearest);
        }
    }

    /// 面板头「新建」目标父目录：选中目录内建、选中文件同级建、
    /// 无选中时仓库根。与右键菜单同一规则（`TreeMenuTarget`）。
    pub fn create_parent_for_selection(&self) -> String {
        match self
            .selected_path
            .as_deref()
            .and_then(|path| self.visible_rows.iter().find(|row| row.path == path))
        {
            Some(row) => TreeMenuTarget::Row {
                path: row.path.clone(),
                is_dir: row.is_dir,
            }
            .create_parent(),
            None => String::new(),
        }
    }

    /// 折叠全部目录；选中回到其顶层祖先，保证仍在可见行上。
    pub fn collapse_all(&mut self) {
        self.expanded.clear();
        self.selected_path = selection_after_collapse(self.selected_path.as_deref());
    }

    /// Tab 切换同步：高亮激活文件并展开其祖先目录、滚进可见区。
    ///
    /// 只动选中与展开，不抢键盘焦点、不发打开事件——用户正在
    /// 编辑器里打字时切换 Tab，文件树只是跟随指示位置。
    /// 路径不在树中（草稿、仓库外文件）时保持原选中不变，
    /// 避免高亮无故消失。
    /// 返回是否定位成功；手动入口（Select Opened File）据此
    /// 决定要不要提示「不在项目内」，Tab 自动同步忽略返回值。
    pub fn reveal_path(&mut self, path: &str) -> bool {
        if path.is_empty() || path.starts_with("scratch:") {
            return false;
        }
        let known = self.all_files.iter().any(|file| file == path)
            || self.all_dirs.iter().any(|dir| dir == path);
        if !known && !self.all_files.is_empty() {
            return false;
        }
        self.expand_to(parent_rel(path));
        self.selected_path = Some(path.to_string());
        // 可见行要等下一帧 render 才重摊；这里先按当前展开状态
        // 算一遍下标供滚动，摊平是纯函数，代价可接受且只在
        // Tab 切换时发生。
        let rows = flatten_tree_with_dirs(
            &self.all_files,
            &self.all_dirs,
            &self.expanded,
            &self.statuses,
        );
        if let Some(idx) = rows.iter().position(|row| row.path == path) {
            self.scroll_handle
                .scroll_to_item(idx, ScrollStrategy::Nearest);
            true
        } else {
            false
        }
    }

    /// 执行一次键盘导航（判定在 [`tree_key_outcome`] 纯函数里）。
    fn handle_tree_key(&mut self, key: TreeKey, cx: &mut Context<Self>) {
        let outcome = tree_key_outcome(&self.visible_rows, self.selected_index(), key);
        match outcome {
            TreeKeyOutcome::None => {}
            TreeKeyOutcome::Select(idx) => {
                self.select_index(idx);
                cx.notify();
            }
            TreeKeyOutcome::Expand(path) => {
                self.expanded.insert(path);
                cx.notify();
            }
            TreeKeyOutcome::Collapse(path) => {
                self.expanded.remove(&path);
                cx.notify();
            }
            TreeKeyOutcome::Activate(idx) => {
                let Some(row) = self.visible_rows.get(idx).cloned() else {
                    return;
                };
                self.selected_path = Some(row.path.clone());
                if row.is_dir {
                    self.toggle(&row.path);
                    cx.notify();
                } else if should_open_merge(row.status)
                    || self.repo_store.read(cx).is_path_conflicted(&row.path)
                {
                    cx.notify();
                    cx.emit(FileTreeEvent::OpenMerge(row.path));
                } else {
                    cx.notify();
                    cx.emit(FileTreeEvent::OpenFile(row.path));
                }
            }
            TreeKeyOutcome::Rename(idx) => {
                if let Some(row) = self.visible_rows.get(idx) {
                    cx.emit(FileTreeEvent::RequestRename {
                        path: row.path.clone(),
                        is_dir: row.is_dir,
                    });
                }
            }
            TreeKeyOutcome::Delete(idx) => {
                if let Some(row) = self.visible_rows.get(idx) {
                    cx.emit(FileTreeEvent::RequestDelete {
                        path: row.path.clone(),
                        is_dir: row.is_dir,
                    });
                }
            }
        }
    }
}

/// 合并单文件在 Index / Worktree 两侧的状态，取最需要提醒的那个。
///
/// 顺序刻意如此：冲突最优先（否则用户看不到真正的阻塞问题），
/// 其次是删除（不可恢复的操作，需要显眼），再到修改与新增。
pub fn merge_status(entry: &flint_core::git::status::FileStatusEntry) -> FileStatusKind {
    use FileStatusKind as K;
    if entry.is_conflicted {
        return K::Conflicted;
    }
    let sides = [entry.staged, entry.unstaged];
    for candidate in [
        K::Conflicted,
        K::Deleted,
        K::Renamed,
        K::TypeChanged,
        K::Added,
        K::Modified,
        K::Copied,
        K::Untracked,
    ] {
        if sides.contains(&candidate) {
            return candidate;
        }
    }
    K::Unmodified
}

/// 把「文件列表 + 展开状态」摊平成可渲染的行序列。
///
/// 单独抽成纯函数而不是在 `render` 里就地算，有两个理由：
/// 1. 可以单测（树折叠逻辑是最容易写错的地方）。
/// 2. `render` 每帧都会调，纯函数版本便于将来加缓存。
pub fn flatten_tree(
    files: &[String],
    expanded: &HashSet<String>,
    statuses: &HashMap<String, FileStatusKind>,
) -> Vec<TreeRow> {
    flatten_tree_with_dirs(files, &[], expanded, statuses)
}

/// 同 [`flatten_tree`]，但额外传入磁盘上的全部目录（含空目录）。
///
/// 空目录在文件列表里没有痕迹，不显式传入就永远不出现在树上——
/// 「新建文件夹」建完立刻消失正是这个原因。
pub fn flatten_tree_with_dirs(
    files: &[String],
    all_dirs: &[String],
    expanded: &HashSet<String>,
    statuses: &HashMap<String, FileStatusKind>,
) -> Vec<TreeRow> {
    // 先按目录聚合，再逐层展开。
    let mut dirs: HashMap<String, (Vec<String>, Vec<String>)> = HashMap::new();
    dirs.insert(String::new(), (Vec::new(), Vec::new()));

    // 先登记全部目录（含空目录），再登记文件。
    for dir_path in all_dirs {
        let mut acc: Vec<&str> = Vec::new();
        for seg in dir_path.split('/') {
            let parent = acc.join("/");
            acc.push(seg);
            let key = acc.join("/");
            dirs.entry(key.clone())
                .or_insert_with(|| (Vec::new(), Vec::new()));
            let parent_entry = dirs
                .entry(parent)
                .or_insert_with(|| (Vec::new(), Vec::new()));
            if !parent_entry.1.contains(&key) {
                parent_entry.1.push(key);
            }
        }
    }

    for path in files {
        let parts: Vec<&str> = path.split('/').collect();
        let (name, dir_parts) = match parts.split_last() {
            Some((n, d)) => (n.to_string(), d),
            None => continue,
        };
        let mut acc: Vec<&str> = Vec::new();
        for seg in dir_parts {
            let parent = acc.join("/");
            acc.push(seg);
            let key = acc.join("/");
            dirs.entry(key.clone())
                .or_insert_with(|| (Vec::new(), Vec::new()));
            let parent_entry = dirs
                .entry(parent)
                .or_insert_with(|| (Vec::new(), Vec::new()));
            if !parent_entry.1.contains(&key) {
                parent_entry.1.push(key);
            }
        }
        let key = acc.join("/");
        dirs.entry(key)
            .or_insert_with(|| (Vec::new(), Vec::new()))
            .0
            .push(name);
    }

    let mut rows = Vec::new();
    walk_dir("", 0, &dirs, expanded, statuses, &mut rows);
    rows
}

fn walk_dir(
    dir: &str,
    depth: usize,
    dirs: &HashMap<String, (Vec<String>, Vec<String>)>,
    expanded: &HashSet<String>,
    statuses: &HashMap<String, FileStatusKind>,
    rows: &mut Vec<TreeRow>,
) {
    let Some((files, children)) = dirs.get(dir) else {
        return;
    };

    let mut child_dirs = children.clone();
    child_dirs.sort();
    let mut file_names = files.clone();
    file_names.sort();

    // 目录在前、文件在后——与所有文件管理器一致。
    for child in &child_dirs {
        let label = child.rsplit('/').next().unwrap_or(child).to_string();
        let count = count_files_under(child, dirs);
        let is_expanded = expanded.contains(child);
        rows.push(TreeRow {
            depth,
            label,
            path: child.clone(),
            is_dir: true,
            expanded: is_expanded,
            // 目录自身没有状态，用「内部最高优先级状态」着色更直观。
            status: highest_status_under(child, dirs, statuses),
            file_count: count,
        });
        if is_expanded {
            walk_dir(child, depth + 1, dirs, expanded, statuses, rows);
        }
    }

    for name in &file_names {
        let path = if dir.is_empty() {
            name.clone()
        } else {
            format!("{dir}/{name}")
        };
        rows.push(TreeRow {
            depth,
            label: name.clone(),
            path: path.clone(),
            is_dir: false,
            expanded: false,
            status: statuses
                .get(&path)
                .copied()
                .unwrap_or(FileStatusKind::Unmodified),
            file_count: 0,
        });
    }
}

fn count_files_under(dir: &str, dirs: &HashMap<String, (Vec<String>, Vec<String>)>) -> usize {
    let Some((files, children)) = dirs.get(dir) else {
        return 0;
    };
    let mut total = files.len();
    for child in children {
        total += count_files_under(child, dirs);
    }
    total
}

/// 目录着色：取内部所有文件里「最需要提醒」的状态。
fn highest_status_under(
    dir: &str,
    dirs: &HashMap<String, (Vec<String>, Vec<String>)>,
    statuses: &HashMap<String, FileStatusKind>,
) -> FileStatusKind {
    let Some((files, children)) = dirs.get(dir) else {
        return FileStatusKind::Unmodified;
    };

    let mut found: Vec<FileStatusKind> = Vec::new();
    for name in files {
        let path = format!("{dir}/{name}");
        found.push(
            statuses
                .get(&path)
                .copied()
                .unwrap_or(FileStatusKind::Unmodified),
        );
    }
    for child in children {
        found.push(highest_status_under(child, dirs, statuses));
    }

    // 冲突 > 删除 > 重命名 > 类型变更 > 新增 > 修改 > 其它
    for candidate in [
        FileStatusKind::Conflicted,
        FileStatusKind::Deleted,
        FileStatusKind::Renamed,
        FileStatusKind::TypeChanged,
        FileStatusKind::Added,
        FileStatusKind::Modified,
        FileStatusKind::Copied,
        FileStatusKind::Untracked,
    ] {
        if found.contains(&candidate) {
            return candidate;
        }
    }
    FileStatusKind::Unmodified
}

/// 文件树也可用变更树来回答「这个仓库改了哪些文件」，供 Local Changes 复用。
pub fn changed_paths(entries: &[flint_core::git::status::FileStatusEntry]) -> Vec<String> {
    entries.iter().map(|e| e.path.clone()).collect()
}

/// 供 `changes.rs` 复用的目录聚合入口。
pub fn change_tree(paths: &[String]) -> (Vec<crate::state::DirNode>, Vec<String>) {
    build_change_tree(paths)
}

/// 仓库根路径的展示名（窗口标题、面包屑用）。
pub fn repo_display_name(root: &std::path::Path) -> String {
    root.file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| root.to_string_lossy().into_owned())
}

/// 路径的完整 `PathBuf`（相对仓库根）。
pub fn full_path(root: &std::path::Path, rel: &str) -> PathBuf {
    root.join(rel)
}

impl Render for FileTreePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);

        // 仅当 status_generation 变化时才重建状态映射；
        // 即使 entries 为空（工作区全部提交干净）也要重建，避免残留旧着色。
        let (status_gen, root_opt) = {
            let store = self.repo_store.read(cx);
            (
                store.status_generation,
                store.root().map(|p| p.to_path_buf()),
            )
        };
        if self.last_status_gen != Some(status_gen) {
            let entries: Vec<flint_core::git::status::FileStatusEntry> =
                self.repo_store.read(cx).entries().to_vec();
            self.rebuild_statuses(&entries);
            self.last_status_gen = Some(status_gen);
        }

        if let Some(root) = root_opt {
            if (!self.loaded || self.loaded_root.as_ref() != Some(&root))
                && !(self.loading_files && self.scanning_root.as_ref() == Some(&root))
            {
                self.load_files_async(root, cx);
            }
        }

        let rows = flatten_tree_with_dirs(
            &self.all_files,
            &self.all_dirs,
            &self.expanded,
            &self.statuses,
        );
        // 存进实体状态：`uniform_list` 的 processor 在布局期才回调，
        // 只能从 `this.visible_rows` 读，不能借 `render` 的局部变量。
        self.visible_rows = rows;
        let row_count = self.visible_rows.len();

        // Phase 3 虚拟滚动：`uniform_list` 只渲染可视区间，万级文件树
        // 也不全量建元素；每行固定 `TREE_ROW_HEIGHT_PX`（26px），与
        // `render_tree_row` 的行高一致。
        let list: AnyElement = if row_count == 0 {
            div()
                .p_2()
                .text_size(px(crate::ui_kit::theme::ui_font_size()))
                .text_color(colors.text_muted)
                .child(if self.loading_files {
                    tr("Scanning repository files…", "正在扫描仓库文件…")
                } else if self.repo_store.read(cx).has_repo() {
                    tr(
                        "Repository is empty or files are not loaded yet",
                        "仓库为空或尚未加载文件",
                    )
                } else {
                    tr("No repository open", "尚未打开仓库")
                })
                .into_any_element()
        } else {
            uniform_list(
                "file-tree-rows",
                row_count,
                cx.processor(|this, range: std::ops::Range<usize>, window, cx| {
                    let colors = theme::colors(cx);
                    let panel_focused = this.focus.is_focused(window);
                    let mut out = Vec::with_capacity(range.len());
                    for idx in range {
                        let Some(row) = this.visible_rows.get(idx) else {
                            continue;
                        };
                        let selected = this.selected_path.as_deref() == Some(row.path.as_str());
                        out.push(render_tree_row(row, selected, panel_focused, &colors, cx));
                    }
                    out
                }),
            )
            .track_scroll(&self.scroll_handle)
            .size_full()
            .into_any_element()
        };

        let has_root = self.repo_store.read(cx).root().is_some();
        // 面板头快捷图标：新建文件 / 新建目录 / 折叠全部 / 刷新。
        // 无仓库时新建与刷新禁用（没有落盘与扫描目标），
        // 折叠全部只动展开状态，始终可用。
        let header_action =
            |id: &'static str,
             icon_name: FlintIconName,
             tooltip: &'static str,
             disabled: bool,
             cx: &mut Context<Self>,
             on_click: fn(&mut Self, &mut Context<Self>)| {
                FlintButton::icon_only(icon_name)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Sm)
                    .muted(true)
                    .tooltip(tooltip)
                    .disabled(disabled)
                    .render(&colors)
                    .id(id)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !disabled {
                            on_click(this, cx);
                        }
                    }))
                    .into_any_element()
            };
        let header_actions = vec![
            header_action(
                "tree-new-file",
                FlintIconName::FilePlus,
                tr("New File", "新建文件"),
                !has_root,
                cx,
                |this, cx| {
                    let parent = this.create_parent_for_selection();
                    cx.emit(FileTreeEvent::RequestCreate {
                        parent,
                        is_dir: false,
                    });
                },
            ),
            header_action(
                "tree-new-folder",
                FlintIconName::FolderPlus,
                tr("New Folder", "新建目录"),
                !has_root,
                cx,
                |this, cx| {
                    let parent = this.create_parent_for_selection();
                    cx.emit(FileTreeEvent::RequestCreate {
                        parent,
                        is_dir: true,
                    });
                },
            ),
            header_action(
                "tree-select-opened-file",
                FlintIconName::Crosshair,
                if cfg!(target_os = "macos") {
                    tr("Select Opened File (⌥F1, 1)", "定位当前文件 (⌥F1, 1)")
                } else {
                    tr("Select Opened File (Alt+F1, 1)", "定位当前文件 (Alt+F1, 1)")
                },
                !has_root,
                cx,
                |_this, cx| {
                    cx.emit(FileTreeEvent::SelectOpenedFile);
                },
            ),
            header_action(
                "tree-collapse-all",
                FlintIconName::ChevronsUpDown,
                tr("Collapse All", "折叠全部"),
                false,
                cx,
                |this, cx| {
                    this.collapse_all();
                    cx.notify();
                },
            ),
            header_action(
                "tree-refresh",
                FlintIconName::RefreshCw,
                tr("Refresh", "刷新"),
                !has_root,
                cx,
                |this, cx| {
                    this.reload(cx);
                    cx.notify();
                },
            ),
        ];
        motion::panel_in(
            "panel-files-in",
            div()
                .flex()
                .flex_col()
                .size_full()
                .bg(colors.sidebar_bg)
                // 键盘导航入口：面板 track_focus 后 on_key_down 才收得到
                // 事件；点击行或空白处都会把焦点送进来（见行 on_click）。
                .track_focus(&self.focus)
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _window, cx| {
                    // 带主修饰键的组合是全局快捷键（快速打开、保存等），
                    // 不在这里截胡；Shift 允许（Shift+Delete 同 Delete）。
                    if ev.keystroke.modifiers.platform
                        || ev.keystroke.modifiers.control
                        || ev.keystroke.modifiers.alt
                    {
                        return;
                    }
                    let key = match ev.keystroke.key.as_str() {
                        "up" => TreeKey::Up,
                        "down" => TreeKey::Down,
                        "left" => TreeKey::Left,
                        "right" => TreeKey::Right,
                        "enter" => TreeKey::Enter,
                        "f2" => TreeKey::Rename,
                        "delete" => TreeKey::Delete,
                        "home" => TreeKey::Home,
                        "end" => TreeKey::End,
                        "pageup" => TreeKey::PageUp,
                        "pagedown" => TreeKey::PageDown,
                        _ => return,
                    };
                    cx.stop_propagation();
                    this.handle_tree_key(key, cx);
                }))
                // 面板头（效果图 `FILES · PROJECT`）：Dock 分组条已消掉，
                // 面板标题由这里承担。列表包一层 flex_1 容器拿到剩余高度，
                // 否则 uniform_list 的可见区间会塌陷（上一轮空白的根因）。
                .child(panel_header(
                    tr("FILES · PROJECT", "文件 · 项目"),
                    header_actions,
                    &colors,
                ))
                .child(
                    div()
                        .id("file-tree-blank")
                        .flex_1()
                        .min_h_0()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, window, cx| {
                                this.focus.focus(window, cx);
                            }),
                        )
                        // 空白处右键：新建落在仓库根，重命名无目标而禁用。
                        // 行上的右键由行自己的 context_menu 处理（内层优先）。
                        .context_menu(tree_context_menu(
                            cx.weak_entity(),
                            TreeMenuTarget::Root,
                            has_root,
                        ))
                        .child(list),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn statuses(pairs: &[(&str, FileStatusKind)]) -> HashMap<String, FileStatusKind> {
        pairs.iter().map(|(p, s)| (p.to_string(), *s)).collect()
    }

    #[test]
    fn tree_row_height_is_26() {
        // `uniform_list` 要求固定行高：常量与 `render_tree_row` 的
        // `h(px(TREE_ROW_HEIGHT_PX))` 必须是同一个值。
        assert_eq!(TREE_ROW_HEIGHT_PX, 26.0);
    }

    #[test]
    fn flatten_handles_10k_files() {
        // 万级文件树：摊平本身是纯函数，不依赖渲染；虚拟滚动的意义
        // 在于渲染侧只建可视行，这里只断言摊平结果正确且不丢文件。
        let files: Vec<String> = (0..10_000)
            .map(|i| format!("src/mod_{i:04}/file.rs"))
            .collect();
        // 只展开顶层 src：其下 10_000 个子目录仍收起，文件行不出现。
        // src 若不展开，按折叠语义只会看到 src 一行（见
        // `collapsed_dir_hides_children`），子目录不会被摊出来。
        let expanded = HashSet::from(["src".to_string()]);
        let rows = flatten_tree(&files, &expanded, &HashMap::new());
        // 顶层 src（展开）+ 10_000 个子目录（收起）：目录行即全部可见行。
        assert_eq!(rows.len(), 10_001);
        assert!(rows.iter().all(|r| r.is_dir));
    }

    #[test]
    fn flatten_shows_root_files_and_collapsed_dirs() {
        let files = vec!["README.md".to_string(), "src/main.rs".to_string()];
        let rows = flatten_tree(&files, &HashSet::new(), &HashMap::new());

        // src 目录（收起）在前，README.md 在后。
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].label, "src");
        assert!(rows[0].is_dir);
        assert!(!rows[0].expanded);
        assert_eq!(rows[0].file_count, 1);
        assert_eq!(rows[1].label, "README.md");
        assert!(!rows[1].is_dir);
    }

    #[test]
    fn flatten_expands_nested_dirs() {
        let files = vec!["src/git/diff.rs".to_string()];
        let mut expanded = HashSet::new();
        expanded.insert("src".to_string());
        expanded.insert("src/git".to_string());

        let rows = flatten_tree(&files, &expanded, &HashMap::new());
        let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, vec!["src", "git", "diff.rs"]);
        assert_eq!(rows[0].depth, 0);
        assert_eq!(rows[1].depth, 1);
        assert_eq!(rows[2].depth, 2);
    }

    #[test]
    fn collapsed_dir_hides_children() {
        let files = vec!["src/git/diff.rs".to_string()];
        let rows = flatten_tree(&files, &HashSet::new(), &HashMap::new());
        assert_eq!(rows.len(), 1, "只应看到顶层 src");
        assert_eq!(rows[0].label, "src");
    }

    #[test]
    fn dirs_sort_before_files_and_alphabetically() {
        let files = vec![
            "zzz.txt".to_string(),
            "aaa.txt".to_string(),
            "b_dir/x.rs".to_string(),
            "a_dir/y.rs".to_string(),
        ];
        let rows = flatten_tree(&files, &HashSet::new(), &HashMap::new());
        let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, vec!["a_dir", "b_dir", "aaa.txt", "zzz.txt"]);
    }

    #[test]
    fn file_status_is_carried_onto_rows() {
        let files = vec!["src/main.rs".to_string()];
        let mut expanded = HashSet::new();
        expanded.insert("src".to_string());
        let st = statuses(&[("src/main.rs", FileStatusKind::Modified)]);

        let rows = flatten_tree(&files, &expanded, &st);
        let file_row = rows.iter().find(|r| !r.is_dir).unwrap();
        assert_eq!(file_row.status, FileStatusKind::Modified);

        // 目录应继承内部最严重的状态。
        let dir_row = rows.iter().find(|r| r.is_dir).unwrap();
        assert_eq!(dir_row.status, FileStatusKind::Modified);
    }

    #[test]
    fn directory_takes_highest_priority_status() {
        let files = vec!["src/a.rs".to_string(), "src/b.rs".to_string()];
        let st = statuses(&[
            ("src/a.rs", FileStatusKind::Modified),
            ("src/b.rs", FileStatusKind::Conflicted),
        ]);
        let rows = flatten_tree(&files, &HashSet::new(), &st);
        assert_eq!(
            rows[0].status,
            FileStatusKind::Conflicted,
            "目录应显示冲突而不是普通修改"
        );
    }

    #[test]
    fn unmodified_files_stay_uncolored() {
        let files = vec!["src/main.rs".to_string()];
        let rows = flatten_tree(&files, &HashSet::new(), &HashMap::new());
        assert_eq!(rows[0].status, FileStatusKind::Unmodified);
        assert_eq!(
            theme::status_glyph(crate::workbench::ui_file_status(rows[0].status)),
            " "
        );
    }

    // ---- 状态合并 ----

    fn entry(
        staged: FileStatusKind,
        unstaged: FileStatusKind,
        conflicted: bool,
    ) -> flint_core::git::status::FileStatusEntry {
        flint_core::git::status::FileStatusEntry {
            path: "x".into(),
            orig_path: None,
            staged,
            unstaged,
            is_conflicted: conflicted,
            intent_to_add: false,
        }
    }

    #[test]
    fn merge_status_prioritizes_conflict() {
        assert_eq!(
            merge_status(&entry(
                FileStatusKind::Modified,
                FileStatusKind::Modified,
                true
            )),
            FileStatusKind::Conflicted
        );
    }

    #[test]
    fn merge_status_prioritizes_deletion_over_modification() {
        // 一半暂存了删除、工作区还有修改：删除更需要提醒。
        assert_eq!(
            merge_status(&entry(
                FileStatusKind::Deleted,
                FileStatusKind::Modified,
                false
            )),
            FileStatusKind::Deleted
        );
    }

    #[test]
    fn merge_status_handles_untracked() {
        assert_eq!(
            merge_status(&entry(
                FileStatusKind::Unmodified,
                FileStatusKind::Untracked,
                false
            )),
            FileStatusKind::Untracked
        );
    }

    // ---- 合并解决器入口 ----

    #[test]
    fn conflicted_row_opens_merge_view() {
        assert!(should_open_merge(FileStatusKind::Conflicted));
    }

    #[test]
    fn non_conflicted_rows_open_editor() {
        for status in [
            FileStatusKind::Unmodified,
            FileStatusKind::Modified,
            FileStatusKind::Added,
            FileStatusKind::Deleted,
            FileStatusKind::Untracked,
        ] {
            assert!(!should_open_merge(status), "{status:?} 不应进合并视图");
        }
    }

    #[test]
    fn conflicted_entry_merges_to_merge_target() {
        // `is_conflicted` 折叠后的行状态必须仍指向合并视图：
        // 变更面板与文件树共用这一折叠结果，任一侧丢了冲突标记，
        // 另一侧的入口也会跟着失效。
        let entry = entry(FileStatusKind::Conflicted, FileStatusKind::Conflicted, true);
        assert!(should_open_merge(merge_status(&entry)));
    }

    #[test]
    fn merge_status_clean_file_is_unmodified() {
        assert_eq!(
            merge_status(&entry(
                FileStatusKind::Unmodified,
                FileStatusKind::Unmodified,
                false
            )),
            FileStatusKind::Unmodified
        );
    }

    // ---- 工具函数 ----

    #[test]
    fn repo_display_name_takes_last_segment() {
        assert_eq!(
            repo_display_name(std::path::Path::new("/work/my-project")),
            "my-project"
        );
    }

    #[test]
    fn full_path_joins_relative() {
        let p = full_path(std::path::Path::new("/repo"), "src/main.rs");
        assert_eq!(p, std::path::PathBuf::from("/repo/src/main.rs"));
    }

    // ---- 文件管理：菜单目标与名称校验 ----

    #[test]
    fn menu_create_parent_by_target() {
        // 目录行：在目录内建；文件行：同级建；空白处：根目录建。
        assert_eq!(
            TreeMenuTarget::Row {
                path: "src/git".into(),
                is_dir: true
            }
            .create_parent(),
            "src/git"
        );
        assert_eq!(
            TreeMenuTarget::Row {
                path: "src/main.rs".into(),
                is_dir: false
            }
            .create_parent(),
            "src"
        );
        assert_eq!(
            TreeMenuTarget::Row {
                path: "README.md".into(),
                is_dir: false
            }
            .create_parent(),
            ""
        );
        assert_eq!(TreeMenuTarget::Root.create_parent(), "");
    }

    #[test]
    fn menu_rename_delete_disabled_on_blank() {
        assert!(!TreeMenuTarget::Root.can_modify());
        assert!(TreeMenuTarget::Row {
            path: "a.txt".into(),
            is_dir: false
        }
        .can_modify());
    }

    #[test]
    fn validate_entry_name_accepts_normal_names() {
        assert_eq!(validate_entry_name("main.rs").unwrap(), "main.rs");
        assert_eq!(validate_entry_name("  notes.md  ").unwrap(), "notes.md");
        assert_eq!(validate_entry_name(".gitignore").unwrap(), ".gitignore");
        assert_eq!(validate_entry_name("新文件.txt").unwrap(), "新文件.txt");
    }

    #[test]
    fn validate_entry_name_rejects_illegal() {
        for raw in ["", "   ", ".", "..", "a/b.txt", "a\\b.txt", ".git"] {
            assert!(validate_entry_name(raw).is_err(), "{raw:?} 应被拒绝");
        }
    }

    #[test]
    fn join_and_parent_rel() {
        assert_eq!(join_rel("", "a.txt"), "a.txt");
        assert_eq!(join_rel("src", "a.txt"), "src/a.txt");
        assert_eq!(parent_rel("src/git/diff.rs"), "src/git");
        assert_eq!(parent_rel("README.md"), "");
        assert_eq!(base_name("src/main.rs"), "main.rs");
    }

    #[test]
    fn remap_prefix_respects_segment_boundary() {
        assert_eq!(
            remap_prefix("src/main.rs", "src", "lib").as_deref(),
            Some("lib/main.rs")
        );
        assert_eq!(remap_prefix("src", "src", "lib").as_deref(), Some("lib"));
        // src2 不在 src 之下，不能被误改。
        assert_eq!(remap_prefix("src2/main.rs", "src", "lib"), None);
        assert_eq!(remap_prefix("README.md", "src", "lib"), None);
        assert!(is_at_or_under("src/a.rs", "src"));
        assert!(!is_at_or_under("src2/a.rs", "src"));
    }

    #[test]
    fn flatten_shows_empty_dirs() {
        // 空目录只出现在 all_dirs 里，文件列表无痕迹。
        let files = vec!["README.md".to_string()];
        let dirs = vec![
            "empty".to_string(),
            "nested/inner".to_string(),
            "nested".to_string(),
        ];
        let rows = flatten_tree_with_dirs(&files, &dirs, &HashSet::new(), &HashMap::new());
        let labels: Vec<&str> = rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, vec!["empty", "nested", "README.md"]);
        assert!(rows[0].is_dir && rows[0].file_count == 0);
    }

    #[test]
    fn changed_paths_lists_all_entries() {
        let entries = vec![
            entry(FileStatusKind::Modified, FileStatusKind::Unmodified, false),
            entry(FileStatusKind::Unmodified, FileStatusKind::Untracked, false),
        ];
        assert_eq!(changed_paths(&entries).len(), 2);
    }

    // ---- 键盘导航 ----

    fn row(path: &str, depth: usize, is_dir: bool, expanded: bool) -> TreeRow {
        TreeRow {
            depth,
            label: base_name(path).to_string(),
            path: path.to_string(),
            is_dir,
            expanded,
            status: FileStatusKind::Unmodified,
            file_count: 0,
        }
    }

    fn sample_rows() -> Vec<TreeRow> {
        vec![
            row("src", 0, true, true),
            row("src/git", 1, true, false),
            row("src/main.rs", 1, false, false),
            row("README.md", 0, false, false),
        ]
    }

    #[test]
    fn tree_key_up_down_clamp_without_wrapping() {
        let rows = sample_rows();
        assert_eq!(
            tree_key_outcome(&rows, Some(0), TreeKey::Up),
            TreeKeyOutcome::Select(0)
        );
        assert_eq!(
            tree_key_outcome(&rows, Some(3), TreeKey::Down),
            TreeKeyOutcome::Select(3)
        );
        assert_eq!(
            tree_key_outcome(&rows, Some(1), TreeKey::Down),
            TreeKeyOutcome::Select(2)
        );
        assert_eq!(
            tree_key_outcome(&rows, None, TreeKey::Down),
            TreeKeyOutcome::Select(0)
        );
        assert_eq!(
            tree_key_outcome(&[], None, TreeKey::Down),
            TreeKeyOutcome::None
        );
    }

    #[test]
    fn tree_key_right_expands_then_enters_left_collapses_then_exits() {
        let rows = sample_rows();
        assert_eq!(
            tree_key_outcome(&rows, Some(1), TreeKey::Right),
            TreeKeyOutcome::Expand("src/git".to_string())
        );
        assert_eq!(
            tree_key_outcome(&rows, Some(0), TreeKey::Right),
            TreeKeyOutcome::Select(1)
        );
        assert_eq!(
            tree_key_outcome(&rows, Some(2), TreeKey::Right),
            TreeKeyOutcome::None
        );
        assert_eq!(
            tree_key_outcome(&rows, Some(0), TreeKey::Left),
            TreeKeyOutcome::Collapse("src".to_string())
        );
        assert_eq!(
            tree_key_outcome(&rows, Some(2), TreeKey::Left),
            TreeKeyOutcome::Select(0)
        );
        assert_eq!(
            tree_key_outcome(&rows, Some(3), TreeKey::Left),
            TreeKeyOutcome::None
        );
    }

    #[test]
    fn tree_key_enter_rename_delete_and_paging() {
        let rows = sample_rows();
        assert_eq!(
            tree_key_outcome(&rows, Some(2), TreeKey::Enter),
            TreeKeyOutcome::Activate(2)
        );
        assert_eq!(
            tree_key_outcome(&rows, Some(2), TreeKey::Rename),
            TreeKeyOutcome::Rename(2)
        );
        assert_eq!(
            tree_key_outcome(&rows, Some(2), TreeKey::Delete),
            TreeKeyOutcome::Delete(2)
        );
        assert_eq!(
            tree_key_outcome(&rows, Some(0), TreeKey::End),
            TreeKeyOutcome::Select(3)
        );
        assert_eq!(
            tree_key_outcome(&rows, Some(3), TreeKey::PageUp),
            TreeKeyOutcome::Select(0)
        );
        assert_eq!(
            tree_key_outcome(&rows, Some(0), TreeKey::PageDown),
            TreeKeyOutcome::Select(3)
        );
    }

    #[test]
    fn collapse_selection_and_indent_guides() {
        assert_eq!(
            selection_after_collapse(Some("src/git/diff.rs")).as_deref(),
            Some("src")
        );
        assert_eq!(
            selection_after_collapse(Some("README.md")).as_deref(),
            Some("README.md")
        );
        assert_eq!(selection_after_collapse(None), None);
        assert!(indent_guide_xs(0).is_empty());
        assert_eq!(indent_guide_xs(2), vec![12.0, 26.0]);
    }
}
