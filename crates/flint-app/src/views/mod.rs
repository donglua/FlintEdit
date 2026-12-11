//! 自研视图。
//!
//! 三个彼此独立的视图：
//! - `editable_diff`：可勾选 Side-by-Side / Unified Diff（工作区、暂存区与
//!   Commit 预览共用）。
//! - `git_graph`：Commit 拓扑图（Canvas 泳道 + 虚拟滚动 + 搜索）。
//! - `merge_view`：三方合并冲突解决器。

pub mod editable_diff;
pub mod git_graph;
pub mod merge_view;

pub use editable_diff::{DiffEvent, DiffMode, DiffSelection, EditableDiff, Side};
pub use git_graph::{filter_graph_rows, lane_x, GitGraphEvent, GitGraphView};
pub use merge_view::{MergeView, MergeViewEvent};
