//! 工作台：Dock 装配、文件树、变更、Quick Open、状态栏、底栏、Tab 宿主。

pub mod bottom_bar;
pub mod branch_popover;
pub mod changes;
// 定义跳转候选面板（F12 / Cmd+Click 的多结果分支，决策 #39）。
pub mod definition_picker;
pub mod dialog_shell;
pub mod dock;
pub mod file_tree;
pub mod find_in_files;
pub mod push_dialog;
pub mod quick_open;
pub mod recent_files;
pub mod stash;
pub mod status_bar;
pub mod tag_dialog;
pub mod tabs;

pub use bottom_bar::BottomBar;
pub use changes::{ChangesPanel, ChangesViewMode};
pub use definition_picker::{DefinitionPicker, DefinitionPickerEvent};
pub use dialog_shell as dialog;
pub use dock::{Workbench, WorkbenchEvent};
pub use file_tree::FileTreePanel;
pub use find_in_files::{FindInFilesEvent, FindInFilesPanel};
pub use quick_open::QuickOpen;
pub use recent_files::{RecentFiles, RecentFilesEvent};
pub use stash::{StashEvent, StashPanel};
pub use status_bar::StatusBar;
pub use tabs::TabHost;
