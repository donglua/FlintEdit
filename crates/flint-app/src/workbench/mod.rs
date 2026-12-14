//! 工作台：Dock 装配、文件树、变更、Quick Open、状态栏、底栏、Tab 宿主。

pub mod archive_view;
pub mod bottom_bar;
pub mod branch_popover;
pub mod changes;
// 定义跳转候选面板（F12 / Cmd+Click 的多结果分支，决策 #39）。
pub mod definition_picker;
pub mod dialog_shell;
pub mod dock;
pub mod file_ops_dialog;
pub mod file_tree;
pub mod find_in_files;
pub mod image_view;
pub mod markdown_preview;
pub mod nav_rail;
pub mod push_dialog;
pub mod quick_open;
pub mod recent_files;
pub mod settings;
pub mod stash;
pub mod status_bar;
pub mod tag_dialog;
pub mod tabs;

pub use bottom_bar::BottomBar;
pub use changes::{ChangesPanel, ChangesViewMode};

/// 把内核的 `FileStatusKind` 换成 `ui_kit` 本地枚举（[`theme::UiFileStatus`]）。
///
/// 转换只能落在这里（`workbench` 可 `use flint-core`，`ui_kit` 不可），
/// 且必须是穷尽匹配：内核新增状态时这里先编译失败，逼调用方显式决定
/// 它在 UI 上的颜色与字形，而不是静默落到某个默认分支。
pub fn ui_file_status(
    kind: flint_core::git::status::FileStatusKind,
) -> crate::ui_kit::theme::UiFileStatus {
    use crate::ui_kit::theme::UiFileStatus as U;
    use flint_core::git::status::FileStatusKind as K;
    match kind {
        K::Unmodified => U::Unmodified,
        K::Modified => U::Modified,
        K::Added => U::Added,
        K::Deleted => U::Deleted,
        K::Renamed => U::Renamed,
        K::Copied => U::Copied,
        K::TypeChanged => U::TypeChanged,
        K::Untracked => U::Untracked,
        K::Conflicted => U::Conflicted,
    }
}
pub use definition_picker::{DefinitionPicker, DefinitionPickerEvent};
pub use dialog_shell as dialog;
pub use dock::{Workbench, WorkbenchEvent};
pub use file_tree::FileTreePanel;
pub use nav_rail::{NavRailItem, WorkspaceMode, NAV_RAIL_WIDTH_PX};
pub use settings::{AppSettings, SettingsEvent, SettingsModal};
pub use find_in_files::{FindInFilesEvent, FindInFilesPanel};
pub use quick_open::QuickOpen;
pub use recent_files::{RecentFiles, RecentFilesEvent};
pub use stash::{StashEvent, StashPanel};
pub use status_bar::StatusBar;
pub use markdown_preview::MdMode;
pub use tabs::TabHost;
