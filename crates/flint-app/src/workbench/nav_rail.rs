//! NavRail 模型（Phase 2，RFC-001 §4.3）。
//!
//! 只有顺序、标签、图标、快捷键与可见性判定——纯数据，不碰 GPUI，可单测。
//! 渲染在 `workbench/dock.rs` 的 `Workbench::render_nav_rail`，点击与
//! 快捷键走同一条 `Workbench::select_nav_item`。
//!
//! 顺序（RFC 定死，不许凭感觉调换）：
//!
//! 顶部：`Files / Project (⌘1)`、`Changes / Commit (⌘0)`、`Stash (⌘2)`；
//! 底部：`Git Log (⌘9)`、`Search (⌘⇧F)`、`Settings (⌘,)`。
//!
//! 非 Git 模式（单文件 / 草稿 / 普通目录）下，Git 专属项
//! （`Changes`、`Stash`、`Git Log`）自动收起，只留 `Files` 与 `Settings`。
//!
//! 图标：轨上只画 `FlintIcons` 图标（纯图标模式），名称与快捷键
//! 收进悬停 Tooltip，菜单标注与键位绑定不变。

use crate::ui_kit::icons::FlintIconName;

/// 工作区模式：决定 NavRail 显示哪些项、Git 控件是否出现。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceMode {
    /// `flint <file>`：只打开单个文件，没有工作区目录。
    SingleFile,
    /// `flint` 空跑：无标题草稿（`scratch:untitled-1`）。
    Scratchpad,
    /// 打开了普通目录（还不是 Git 仓库，或用户明确不把它当仓库用）。
    Directory,
    /// 打开了 Git 仓库：全部 Git 面板可用。
    GitRepo,
}

impl WorkspaceMode {
    /// 是否 Git 模式（Git 面板与分支/同步控件只在此时出现）。
    pub const fn is_git(self) -> bool {
        matches!(self, Self::GitRepo)
    }

    /// 只知道「有没有仓库」时的模式：有仓库就是 Git 模式，否则是普通目录。
    pub const fn from_repo(has_repo: bool) -> Self {
        if has_repo {
            Self::GitRepo
        } else {
            Self::Directory
        }
    }
}

/// NavRail 宽度（52px，`surface_rail` 底）。
pub const NAV_RAIL_WIDTH_PX: f32 = 52.0;

/// NavRail 上的一项。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavRailItem {
    /// 文件 / 项目（顶部首位）。
    Files,
    /// 变更 / 提交。
    Changes,
    /// Stash。
    Stash,
    /// Git Log（底部）。
    GitLog,
    /// 全局搜索（在文件中查找，底部，中心面板）。
    Search,
    /// 设置（底部）。
    Settings,
}

impl NavRailItem {
    /// RFC 顺序：顶部 Files / Changes / Stash，底部 GitLog / Settings。
    pub const ALL: [Self; 6] = [
        Self::Files,
        Self::Changes,
        Self::Stash,
        Self::GitLog,
        Self::Search,
        Self::Settings,
    ];

    /// Tooltip 中的名称（随当前界面语言）。
    pub fn label(self) -> &'static str {
        match self {
            Self::Files => crate::i18n::tr("Files", "文件"),
            Self::Changes => crate::i18n::tr("Commit", "提交"),
            Self::Stash => "Stash",
            Self::Search => crate::i18n::tr("Find in Files", "在文件中查找"),
            Self::GitLog => crate::i18n::tr("Log", "日志"),
            Self::Settings => crate::i18n::tr("Settings", "设置"),
        }
    }

    /// 轨上画的 `FlintIcons` 图标（Phase 4，图标已定稿）。
    ///
    /// 映射只用已选的 47 个图标，不新增：Files 用 `Folder`（项目目录），
    /// Changes 用 `GitBranch`（Git 工作区），Stash 用 `Clock`（带时间戳
    /// 的快照——与 Git Log 的 `ClockArrowUp` 区分开），Git Log 用
    /// `ClockArrowUp`（提交历史），Settings 用 `Settings`。
    pub const fn icon(self) -> FlintIconName {
        match self {
            Self::Files => FlintIconName::Folder,
            Self::Changes => FlintIconName::GitBranch,
            Self::Stash => FlintIconName::Clock,
            Self::Search => FlintIconName::Search,
            Self::GitLog => FlintIconName::ClockArrowUp,
            Self::Settings => FlintIconName::Settings,
        }
    }

    /// 该项的快捷键提示文本（菜单标注用，轨上不显示）。
    ///
    /// 前缀走 [`crate::platform::PrimaryModifier::label`]：macOS 显示
    /// `⌘1`，Linux/Windows 显示 `Ctrl+1`，与 `main.rs::bind_keys` 的
    /// 实际绑定（macOS `cmd-`、其它平台 `ctrl-`）一致。
    pub fn shortcut(self) -> String {
        if self == Self::Search {
            return crate::platform::shortcut_label(true, false, "F");
        }
        let key = match self {
            Self::Files => "1",
            Self::Changes => "0",
            Self::Stash => "2",
            Self::Search => "f",
            Self::GitLog => "9",
            Self::Settings => ",",
        };
        format!(
            "{}{key}",
            crate::platform::PrimaryModifier::current().label()
        )
    }

    /// 是否只在 Git 模式下出现（非 Git 时自动收起）。
    pub const fn git_only(self) -> bool {
        matches!(self, Self::Changes | Self::Stash | Self::GitLog)
    }

    /// 该模式下可见的项（保持 [`Self::ALL`] 的顺序）。
    pub fn visible_items(mode: WorkspaceMode) -> Vec<Self> {
        Self::ALL
            .iter()
            .copied()
            .filter(|item| mode.is_git() || !item.git_only())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rail_order_is_files_changes_stash_gitlog_search_settings() {
        assert_eq!(
            NavRailItem::ALL,
            [
                NavRailItem::Files,
                NavRailItem::Changes,
                NavRailItem::Stash,
                NavRailItem::GitLog,
                NavRailItem::Search,
                NavRailItem::Settings,
            ]
        );
    }

    #[test]
    fn git_mode_shows_all_items() {
        assert_eq!(
            NavRailItem::visible_items(WorkspaceMode::GitRepo).len(),
            6,
            "Git 模式下 6 项全显示"
        );
    }

    #[test]
    fn non_git_modes_hide_git_only_items() {
        for mode in [
            WorkspaceMode::SingleFile,
            WorkspaceMode::Scratchpad,
            WorkspaceMode::Directory,
        ] {
            assert_eq!(
                NavRailItem::visible_items(mode),
                vec![
                    NavRailItem::Files,
                    NavRailItem::Search,
                    NavRailItem::Settings
                ],
                "{mode:?} 下只应留 Files、Search 与 Settings"
            );
        }
    }

    #[test]
    fn labels_match_mockup() {
        assert_eq!(NavRailItem::Files.label(), "Files");
        assert_eq!(NavRailItem::Changes.label(), "Commit");
        assert_eq!(NavRailItem::Stash.label(), "Stash");
        assert_eq!(NavRailItem::Search.label(), "Find in Files");
        assert_eq!(NavRailItem::GitLog.label(), "Log");
        assert_eq!(NavRailItem::Settings.label(), "Settings");
    }

    #[test]
    fn shortcuts_match_rfc() {
        // 键位本身按 RFC；前缀按平台：macOS `⌘`、其它平台 `Ctrl+`，
        // 与实际绑定一致（Linux 上不能再显示 `⌘`）。
        let prefix = if cfg!(target_os = "macos") {
            "⌘"
        } else {
            "Ctrl+"
        };
        assert_eq!(NavRailItem::Files.shortcut(), format!("{prefix}1"));
        assert_eq!(NavRailItem::Changes.shortcut(), format!("{prefix}0"));
        assert_eq!(NavRailItem::Stash.shortcut(), format!("{prefix}2"));
        assert_eq!(NavRailItem::GitLog.shortcut(), format!("{prefix}9"));
        assert_eq!(NavRailItem::Settings.shortcut(), format!("{prefix},"));
        assert_eq!(
            NavRailItem::Search.shortcut(),
            crate::platform::shortcut_label(true, false, "F")
        );
    }

    #[test]
    fn icons_match_final_icon_set() {
        // 只用本仓库测试已验证过的 `IconName::path()`（见 `icons.rs`）：
        // 路径形如 `icons/folder.svg`，不假定上游的派生实现。
        let path = |item: NavRailItem| item.icon().path();
        assert!(
            path(NavRailItem::Files).contains("folder"),
            "Files 应为 Folder"
        );
        assert!(
            path(NavRailItem::Changes).contains("git-branch"),
            "Changes 应为 GitBranch"
        );
        assert!(
            path(NavRailItem::Stash).contains("clock"),
            "Stash 应为 Clock"
        );
        assert!(
            path(NavRailItem::Search).contains("search"),
            "Search 应为 Search"
        );
        assert!(
            path(NavRailItem::GitLog).contains("clock-arrow-up"),
            "GitLog 应为 ClockArrowUp"
        );
        assert!(
            path(NavRailItem::Settings).contains("settings"),
            "Settings 应为 Settings"
        );
        // 六项图标互不相同，否则轨上两项长得一样、无法区分。
        let icons: Vec<FlintIconName> = NavRailItem::ALL.iter().map(|item| item.icon()).collect();
        for i in 0..icons.len() {
            for j in (i + 1)..icons.len() {
                assert_ne!(
                    std::mem::discriminant(&icons[i]),
                    std::mem::discriminant(&icons[j]),
                    "NavRail 第 {i} 与 {j} 项图标相同"
                );
            }
        }
    }

    #[test]
    fn mode_from_repo() {
        assert_eq!(WorkspaceMode::from_repo(true), WorkspaceMode::GitRepo);
        assert_eq!(WorkspaceMode::from_repo(false), WorkspaceMode::Directory);
        assert!(WorkspaceMode::GitRepo.is_git());
        assert!(!WorkspaceMode::Directory.is_git());
    }
}
