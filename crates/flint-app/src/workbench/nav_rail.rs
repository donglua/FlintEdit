//! NavRail 模型（Phase 2，RFC-001 §4.3）。
//!
//! 只有顺序、标签、快捷键与可见性判定——纯数据，不碰 GPUI，可单测。
//! 渲染在 `workbench/dock.rs` 的 `Workbench::render_nav_rail`，点击与
//! 快捷键走同一条 `Workbench::select_nav_item`。
//!
//! 顺序（RFC 定死，不许凭感觉调换）：
//!
//! 顶部：`Files / Project (⌘1)`、`Changes / Commit (⌘0)`、`Stash (⌘2)`；
//! 底部：`Git Log (⌘9)`、`Settings (⌘,)`。
//!
//! 非 Git 模式（单文件 / 草稿 / 普通目录）下，Git 专属项
//! （`Changes`、`Stash`、`Git Log`）自动收起，只留 `Files` 与 `Settings`。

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

/// NavRail 宽度（RFC §4.3：48px，`surface_rail` 底）。
pub const NAV_RAIL_WIDTH_PX: f32 = 48.0;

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
    /// 设置（底部）。
    Settings,
}

impl NavRailItem {
    /// RFC 顺序：顶部 Files / Changes / Stash，底部 GitLog / Settings。
    pub const ALL: [Self; 5] = [
        Self::Files,
        Self::Changes,
        Self::Stash,
        Self::GitLog,
        Self::Settings,
    ];

    /// 轨上显示的短标签（图标未定稿前用文字，见 `docs` 的图标待办）。
    pub const fn label(self) -> &'static str {
        match self {
            Self::Files => "文件",
            Self::Changes => "变更",
            Self::Stash => "储藏",
            Self::GitLog => "日志",
            Self::Settings => "设置",
        }
    }

    /// 轨上显示的快捷键提示。
    pub const fn shortcut(self) -> &'static str {
        match self {
            Self::Files => "⌘1",
            Self::Changes => "⌘0",
            Self::Stash => "⌘2",
            Self::GitLog => "⌘9",
            Self::Settings => "⌘,",
        }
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
    fn rail_order_is_files_changes_stash_gitlog_settings() {
        assert_eq!(
            NavRailItem::ALL,
            [
                NavRailItem::Files,
                NavRailItem::Changes,
                NavRailItem::Stash,
                NavRailItem::GitLog,
                NavRailItem::Settings,
            ]
        );
    }

    #[test]
    fn git_mode_shows_all_items() {
        assert_eq!(
            NavRailItem::visible_items(WorkspaceMode::GitRepo).len(),
            5,
            "Git 模式下 5 项全显示"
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
                vec![NavRailItem::Files, NavRailItem::Settings],
                "{mode:?} 下只应留 Files 与 Settings"
            );
        }
    }

    #[test]
    fn shortcuts_match_rfc() {
        assert_eq!(NavRailItem::Files.shortcut(), "⌘1");
        assert_eq!(NavRailItem::Changes.shortcut(), "⌘0");
        assert_eq!(NavRailItem::Stash.shortcut(), "⌘2");
        assert_eq!(NavRailItem::GitLog.shortcut(), "⌘9");
        assert_eq!(NavRailItem::Settings.shortcut(), "⌘,");
    }

    #[test]
    fn mode_from_repo() {
        assert_eq!(
            WorkspaceMode::from_repo(true),
            WorkspaceMode::GitRepo
        );
        assert_eq!(
            WorkspaceMode::from_repo(false),
            WorkspaceMode::Directory
        );
        assert!(WorkspaceMode::GitRepo.is_git());
        assert!(!WorkspaceMode::Directory.is_git());
    }
}
