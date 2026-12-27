//! 工作台：Dock 装配、文件树、变更、Quick Open、状态栏、底栏、Tab 宿主。

pub mod ai_review_modal;
pub mod archive_view;
pub mod bottom_bar;
pub mod branch_compare;
pub mod branch_popover;
pub mod changes;
pub mod command_palette;
pub mod conflict_dialog;
// 定义跳转候选面板（F12 / Cmd+Click 的多结果分支，决策 #39）。
pub mod definition_picker;
pub mod dialog_shell;
pub mod dock;
pub mod file_ops_dialog;
pub mod file_tree;
pub mod find_in_files;
pub mod image_view;
pub mod large_text_view;
pub mod markdown_preview;
pub mod nav_rail;
pub mod preview_fallback;
pub mod push_dialog;
pub mod quick_open;
pub mod quicklook_view;
pub mod recent_files;
pub mod settings;
pub mod stash;
pub mod status_bar;
pub mod tabs;
pub mod tag_dialog;
pub mod terminal;
pub mod toast;

/// 同步按钮文案：有可 Pull / Push 的提交数时把计数带在按钮上
/// （箭头式 `Pull ↓2` / `Push ↑3`，纯数字 `Pull 2`），为 0 或
/// 样式为不显示时只显示动作名，避免常驻 `↓0` 噪音。分支胶囊
/// 的计数是总览，按钮计数是动作提示。
pub fn sync_count_label(
    base: &str,
    arrow: char,
    count: usize,
    style: settings::SyncArrowStyle,
) -> String {
    use settings::SyncArrowStyle;
    match style {
        SyncArrowStyle::Hidden => base.to_string(),
        _ if count == 0 => base.to_string(),
        SyncArrowStyle::Arrows => format!("{base} {arrow}{count}"),
        SyncArrowStyle::Plain => format!("{base} {count}"),
    }
}

pub use bottom_bar::BottomBar;
pub use changes::{ChangesPanel, ChangesViewMode};
pub use command_palette::{CommandId, CommandPalette, CommandPaletteEvent};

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
pub use find_in_files::{FindInFilesEvent, FindInFilesPanel, FindResultsEvent, FindResultsPanel};
pub use markdown_preview::MdMode;
pub use nav_rail::{NavRailItem, WorkspaceMode, NAV_RAIL_WIDTH_PX};
pub use quick_open::QuickOpen;
pub use recent_files::{RecentFiles, RecentFilesEvent};
pub use settings::{AppSettings, SettingsEvent, SettingsModal};
pub use stash::{StashEvent, StashPanel};
pub use status_bar::StatusBar;
pub use tabs::TabHost;
