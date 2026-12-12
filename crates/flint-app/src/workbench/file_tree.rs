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

use flint_core::git::status::FileStatusKind;
use crate::ui_kit::prelude::*;

use crate::state::{build_change_tree, list_tracked_files, RepoStore};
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
}

/// 冲突文件是否应进三方合并视图。
///
/// 判定只看行状态：`merge_status` 已把 `is_conflicted` 折叠成
/// `FileStatusKind::Conflicted`，这里不再读 `FileStatusEntry`。
pub fn should_open_merge(status: FileStatusKind) -> bool {
    status == FileStatusKind::Conflicted
}

impl EventEmitter<FileTreeEvent> for FileTreePanel {}

/// 文件树虚拟列表的行高（Phase 3：`uniform_list` 要求固定行高）。
pub const TREE_ROW_HEIGHT_PX: f32 = 20.0;

/// 渲染一行文件树（Phase 3：供 `uniform_list` 的 processor 回调逐行调用，
/// 只渲染可视区间，万级文件树也不全量建元素）。
fn render_tree_row(
    row: &TreeRow,
    colors: &theme::FlintEditColors,
    cx: &mut Context<FileTreePanel>,
) -> AnyElement {
    let status_color = theme::status_color(colors, super::ui_file_status(row.status));
    let glyph = theme::status_glyph(super::ui_file_status(row.status));
    let indent = px(8. + row.depth as f32 * 12.);
    let is_dir = row.is_dir;
    let row_path = row.path.clone();
    let is_conflicted = should_open_merge(row.status);

    let mut line = div()
        .id(ElementId::Name(SharedString::from(format!(
            "tree-{}",
            row.path
        ))))
        .flex()
        .flex_row()
        .items_center()
        .w_full()
        .h(px(TREE_ROW_HEIGHT_PX))
        .pl(indent)
        .pr_2()
        .gap_1()
        .cursor_pointer()
        .hover(|s| s.bg(colors.diff_hunk_bg))
        .on_click(cx.listener(move |this, _ev, _window, cx| {
            if is_dir {
                this.toggle(&row_path);
                cx.notify();
            } else if is_conflicted
                // 行状态是渲染快照：外部合并后字形可能滞后，点按时再以
                // store 的最新状态复核一次（见 `RepoStore::is_path_conflicted`）。
                || this.repo_store.read(cx).is_path_conflicted(&row_path)
            {
                cx.emit(FileTreeEvent::OpenMerge(row_path.clone()));
            } else {
                cx.emit(FileTreeEvent::OpenFile(row_path.clone()));
            }
        }));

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

    line
        .child(
            div()
                .flex_1()
                .overflow_hidden()
                .text_sm()
                .text_color(if is_dir { colors.text } else { colors.text_muted })
                .child(SharedString::from(row.label.clone())),
        )
        .child(
            div()
                .w(px(10.))
                .text_xs()
                .text_color(status_color)
                .child(SharedString::from(glyph)),
        )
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
    /// 文件 → Git 状态，来自 `RepoStatus`。
    pub statuses: HashMap<String, FileStatusKind>,
    /// 是否已加载过一次文件列表。
    pub loaded: bool,
    /// 是否正在后台扫描文件树（避免渲染帧重复 spawn）。
    loading_files: bool,
    /// 上一次同步的 `RepoStore.status_generation`，避免重复重建且确保清空生效。
    last_status_gen: Option<u64>,
    /// 上一次加载的仓库根路径（切仓时自动重扫）。
    loaded_root: Option<PathBuf>,
    /// 最近一次摊平的可见行（Phase 3：`uniform_list` 的 processor 从实体
    /// 状态读行，而不是从 `render` 的局部变量借用）。
    visible_rows: Vec<TreeRow>,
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
            statuses: HashMap::new(),
            loaded: false,
            loading_files: false,
            last_status_gen: None,
            loaded_root: None,
            visible_rows: Vec::new(),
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
        self.loaded = true;
        self.loaded_root = Some(root.to_path_buf());
    }

    /// 在后台线程扫描仓库文件树，绝不阻塞 GPUI 渲染线程。
    pub fn load_files_async(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        if self.loading_files {
            return;
        }
        self.loading_files = true;
        let root_for_check = root.clone();
        cx.spawn(async move |this, cx| {
            let files = cx
                .background_executor()
                .spawn(async move {
                    const LIMIT: usize = 20_000;
                    list_tracked_files(&root, LIMIT)
                })
                .await;
            this.update(cx, |panel, cx| {
                panel.loading_files = false;
                panel.all_files = files;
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
        "文件"
    }

    /// 展开 / 收起一个目录。
    pub fn toggle(&mut self, path: &str) {
        if !self.expanded.remove(path) {
            self.expanded.insert(path.to_string());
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
    for candidate in [K::Conflicted, K::Deleted, K::Renamed, K::TypeChanged, K::Added, K::Modified, K::Copied, K::Untracked] {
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
    // 先按目录聚合，再逐层展开。
    let mut dirs: HashMap<String, (Vec<String>, Vec<String>)> = HashMap::new();
    dirs.insert(String::new(), (Vec::new(), Vec::new()));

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
            dirs.entry(key.clone()).or_insert_with(|| (Vec::new(), Vec::new()));
            let parent_entry = dirs.entry(parent).or_insert_with(|| (Vec::new(), Vec::new()));
            if !parent_entry.1.contains(&key) {
                parent_entry.1.push(key);
            }
        }
        let key = acc.join("/");
        dirs.entry(key).or_insert_with(|| (Vec::new(), Vec::new())).0.push(name);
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
            status: statuses.get(&path).copied().unwrap_or(FileStatusKind::Unmodified),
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
        found.push(statuses.get(&path).copied().unwrap_or(FileStatusKind::Unmodified));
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
pub fn changed_paths(
    entries: &[flint_core::git::status::FileStatusEntry],
) -> Vec<String> {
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);

        // 仅当 status_generation 变化时才重建状态映射；
        // 即使 entries 为空（工作区全部提交干净）也要重建，避免残留旧着色。
        let (status_gen, root_opt) = {
            let store = self.repo_store.read(cx);
            (store.status_generation, store.root().map(|p| p.to_path_buf()))
        };
        if self.last_status_gen != Some(status_gen) {
            let entries: Vec<flint_core::git::status::FileStatusEntry> =
                self.repo_store.read(cx).entries().to_vec();
            self.rebuild_statuses(&entries);
            self.last_status_gen = Some(status_gen);
        }

        if let Some(root) = root_opt {
            if (!self.loaded || self.loaded_root.as_ref() != Some(&root)) && !self.loading_files {
                self.load_files_async(root, cx);
            }
        }

        let rows = flatten_tree(&self.all_files, &self.expanded, &self.statuses);
        // 存进实体状态：`uniform_list` 的 processor 在布局期才回调，
        // 只能从 `this.visible_rows` 读，不能借 `render` 的局部变量。
        self.visible_rows = rows;
        let row_count = self.visible_rows.len();

        // Phase 3 虚拟滚动：`uniform_list` 只渲染可视区间，万级文件树
        // 也不全量建元素；每行固定 `TREE_ROW_HEIGHT_PX`（20px），与
        // `render_tree_row` 的行高一致。
        let list: AnyElement = if row_count == 0 {
            div()
                .p_2()
                .text_sm()
                .text_color(colors.text_muted)
                .child(if self.loading_files {
                    "正在扫描仓库文件…"
                } else if self.repo_store.read(cx).has_repo() {
                    "仓库为空或尚未加载文件"
                } else {
                    "尚未打开仓库"
                })
                .into_any_element()
        } else {
            uniform_list(
                "file-tree-rows",
                row_count,
                cx.processor(
                    |this, range: std::ops::Range<usize>, _window, cx| {
                        let colors = theme::colors(cx);
                        let mut out = Vec::with_capacity(range.len());
                        for idx in range {
                            let Some(row) = this.visible_rows.get(idx) else {
                                continue;
                            };
                            out.push(render_tree_row(row, &colors, cx));
                        }
                        out
                    },
                ),
            )
            .track_scroll(&self.scroll_handle)
            .size_full()
            .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(colors.sidebar_bg)
            // 面板头（效果图 `FILES · PROJECT`）：Dock 分组条已消掉，
            // 面板标题由这里承担。列表包一层 flex_1 容器拿到剩余高度，
            // 否则 uniform_list 的可见区间会塌陷（上一轮空白的根因）。
            .child(panel_header("FILES · PROJECT", vec![], &colors))
            .child(div().flex_1().min_h_0().child(list))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn statuses(pairs: &[(&str, FileStatusKind)]) -> HashMap<String, FileStatusKind> {
        pairs
            .iter()
            .map(|(p, s)| (p.to_string(), *s))
            .collect()
    }

    #[test]
    fn tree_row_height_is_20() {
        // `uniform_list` 要求固定行高：常量与 `render_tree_row` 的
        // `h(px(TREE_ROW_HEIGHT_PX))` 必须是同一个值。
        assert_eq!(TREE_ROW_HEIGHT_PX, 20.0);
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

    fn entry(staged: FileStatusKind, unstaged: FileStatusKind, conflicted: bool) -> flint_core::git::status::FileStatusEntry {
        flint_core::git::status::FileStatusEntry {
            path: "x".into(),
            orig_path: None,
            staged,
            unstaged,
            is_conflicted: conflicted,
        }
    }

    #[test]
    fn merge_status_prioritizes_conflict() {
        assert_eq!(
            merge_status(&entry(FileStatusKind::Modified, FileStatusKind::Modified, true)),
            FileStatusKind::Conflicted
        );
    }

    #[test]
    fn merge_status_prioritizes_deletion_over_modification() {
        // 一半暂存了删除、工作区还有修改：删除更需要提醒。
        assert_eq!(
            merge_status(&entry(FileStatusKind::Deleted, FileStatusKind::Modified, false)),
            FileStatusKind::Deleted
        );
    }

    #[test]
    fn merge_status_handles_untracked() {
        assert_eq!(
            merge_status(&entry(FileStatusKind::Unmodified, FileStatusKind::Untracked, false)),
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
            assert!(
                !should_open_merge(status),
                "{status:?} 不应进合并视图"
            );
        }
    }

    #[test]
    fn conflicted_entry_merges_to_merge_target() {
        // `is_conflicted` 折叠后的行状态必须仍指向合并视图：
        // 变更面板与文件树共用这一折叠结果，任一侧丢了冲突标记，
        // 另一侧的入口也会跟着失效。
        let entry = entry(
            FileStatusKind::Conflicted,
            FileStatusKind::Conflicted,
            true,
        );
        assert!(should_open_merge(merge_status(&entry)));
    }

    #[test]
    fn merge_status_clean_file_is_unmodified() {
        assert_eq!(
            merge_status(&entry(FileStatusKind::Unmodified, FileStatusKind::Unmodified, false)),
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

    #[test]
    fn changed_paths_lists_all_entries() {
        let entries = vec![
            entry(FileStatusKind::Modified, FileStatusKind::Unmodified, false),
            entry(FileStatusKind::Unmodified, FileStatusKind::Untracked, false),
        ];
        assert_eq!(changed_paths(&entries).len(), 2);
    }
}
