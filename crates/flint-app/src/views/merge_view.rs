//! 三方合并冲突解决器视图。
//!
//! 布局与对齐策略是本文件最重要的设计决定：
//!
//! **三栏（Ours | Result | Theirs）渲染在同一个 `uniform_list` 里**，
//! 而不是三个独立列表 + 滚动同步。三份独立列表的同步滚动是这类界面
//! 最经典的缺陷来源：一侧多出一行 Filler、字体度量差 1px、或者滚动事件
//! 被其中一栏吞掉，三栏立刻错位，而且错位会累积。把它们放进同一行的
//! 三个子 `div` 里，垂直对齐由布局引擎保证，物理上不可能漂移。
//!
//! 使用对齐色块与列间箭头按钮，而不是跨栏弯曲 SVG 连线：在 GPUI 的
//! 虚拟化 `uniform_list` 中，每一行独立渲染且不知道视口外行的几何高度，
//! 跨行贝塞尔连线需要额外的全局覆盖层和滚动偏移重算；单列表色块在
//! 性能和对齐可靠性上更稳妥。
//!
//! 因此需要把 `MergeRegion` 序列**拍平成对齐行**：
//! - 区域内的最大行数是 `max(ours.len(), theirs.len(), base.len(), result.len())`，
//!   不足的侧用 Filler 补齐；
//! - 每个区域前插一行区域头（显示冲突序号与可用的操作）；
//! - 每行预计算三侧各自的 1-based 行号，避免渲染阶段重复扫描；
//! - Result 栏显示该区域「当前会输出什么」，未解决时留空，部分解决时显示预览。
//!
//! 逐块操作：每侧分别决定，`»` / `«` 把该侧采纳进 Result，`×` 忽略该侧；
//! 冲突区两侧都处理完才算解决，只处理一侧是部分解决（Result 先预览、
//! 不能写回），两侧都忽略保留 Base。自动区只有改动侧有操作，忽略即撤销
//! 自动采纳。操作样式（箭头 / 文字）由 Settings → Git 配置。
//!
//! 二进制冲突没有行级结构，走独立的二选一横幅，不做逐行选择。

use crate::i18n::tr;
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme;
use crate::workbench::settings::{merge_accept_style, MergeAcceptStyle};

use flint_core::git::merge::{
    ConflictResolution, MergeFile, MergeRegion, MergeRegionKind, MergeSide, SideDecision,
};

const MAX_UNDO_DEPTH: usize = 64;

/// 批量应用非冲突变更时的目标范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NonConflictingTarget {
    /// 仅应用左侧单边改动（`AutoOurs`）。
    Left,
    /// 仅应用右侧单边改动（`AutoTheirs`）。
    Right,
    /// 应用全部非冲突单边改动（`AutoOurs` + `AutoTheirs`）。
    All,
}

/// 撤销栈快照：记录全部区域的解决状态以及导航游标。
#[derive(Debug, Clone, PartialEq, Eq)]
struct UndoEntry {
    resolutions: Vec<ConflictResolution>,
    cursor: usize,
    active_region: Option<usize>,
}

/// 合并对话框本地键盘快捷键动作（不修改全局 `main.rs` 绑定）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeShortcutAction {
    NextUnresolved,
    PrevUnresolved,
    AcceptLeft,
    AcceptRight,
    IgnoreActive,
    Undo,
    Apply,
    Escape,
}

/// 纯逻辑快捷键分发 helper：内联 Result 编辑器激活时仅响应 `Escape`，
/// 避免 `Alt+Left/Right/X`、`Cmd/Ctrl+Z/S` 等快捷键劫持文本框输入与光标移动。
pub fn resolve_merge_shortcut(
    key: &str,
    cmd_or_ctrl: bool,
    alt: bool,
    shift: bool,
    inline_editing: bool,
) -> Option<MergeShortcutAction> {
    if key == "escape" {
        return Some(MergeShortcutAction::Escape);
    }
    if inline_editing {
        return None;
    }
    if key == "f7" && !cmd_or_ctrl && !alt {
        return Some(if shift {
            MergeShortcutAction::PrevUnresolved
        } else {
            MergeShortcutAction::NextUnresolved
        });
    }
    if alt && !cmd_or_ctrl && !shift {
        return match key {
            "up" => Some(MergeShortcutAction::PrevUnresolved),
            "down" => Some(MergeShortcutAction::NextUnresolved),
            "left" => Some(MergeShortcutAction::AcceptLeft),
            "right" => Some(MergeShortcutAction::AcceptRight),
            "x" => Some(MergeShortcutAction::IgnoreActive),
            _ => None,
        };
    }
    if cmd_or_ctrl && !alt && !shift {
        return match key {
            "z" => Some(MergeShortcutAction::Undo),
            "s" => Some(MergeShortcutAction::Apply),
            _ => None,
        };
    }
    None
}

/// 合并视图里的一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeRow {
    /// 区域头：`region_index` 指向 `regions`。
    RegionHeader {
        region_index: usize,
        kind: MergeRegionKind,
        /// 冲突在全部冲突中的序号（1-based）；非冲突区为 `None`。
        conflict_no: Option<usize>,
        resolved: bool,
        /// 当前解决方式（区域头文案区分部分解决 / 已忽略 / 自定义）。
        resolution: ConflictResolution,
        /// 两侧决定状态（箭头 / 忽略按钮的激活态）。
        ours_decision: SideDecision,
        theirs_decision: SideDecision,
    },
    /// 内容行：三侧各自的文本与 1-based 行号。
    Content {
        region_index: usize,
        /// Ours 侧 1-based 行号（Filler 为 `None`）。
        ours_line_no: Option<usize>,
        /// Result 侧 1-based 行号（未产出结果或 Filler 为 `None`）。
        result_line_no: Option<usize>,
        /// Theirs 侧 1-based 行号（Filler 为 `None`）。
        theirs_line_no: Option<usize>,
        /// Ours 侧文本；该侧本行不存在时为 `None`（画成 Filler）。
        ours: Option<String>,
        /// Theirs 侧文本。
        theirs: Option<String>,
        /// Result 栏文本；未解决时为 `None`，部分解决时为预览。
        result: Option<String>,
        kind: MergeRegionKind,
        /// 该区域是否已完全解决（部分解决的预览不画已解决底色）。
        resolved: bool,
    },
}

/// 合并视图向工作台发出的解决意图。
///
/// 视图自己不写盘也不跑 git：写回与 `git add` 都由 `StoreHandle` 在
/// `run_exclusive` 内完成，视图只负责产生「用户想做什么」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeViewEvent {
    /// 文本冲突全部解决后写回并暂存。
    Resolve { path: String, content: String },
    /// 二进制冲突整文件二选一。
    ResolveBinary { path: String, accept_ours: bool },
    /// 关闭合并对话框并回到编辑器。
    Close,
}

impl EventEmitter<MergeViewEvent> for MergeView {}

/// 三方合并视图状态。
pub struct MergeView {
    pub(crate) focus: Option<FocusHandle>,
    /// 当前文件；`None` 表示没有打开任何冲突文件。
    pub file: Option<MergeFile>,
    /// 拍平后的对齐行（`load` 与状态变更时重建，渲染只读，不重读磁盘）。
    pub rows: Vec<MergeRow>,
    /// 已解决/导航到哪一处冲突（用于上一处/下一处未解决循环）。
    pub cursor: usize,
    /// 当前高亮选中的区域下标。
    active_region: Option<usize>,
    /// 撤销栈（记录 accept / ignore / batch / custom / accept_all 操作）。
    undo_stack: Vec<UndoEntry>,
    /// 自载入后是否存在未写回的修改。
    dirty: bool,
    /// 真实分支/来源标签（仅当仓库状态提供时填入；缺失时回退为 `Ours` / `Theirs`）。
    ours_label: Option<String>,
    theirs_label: Option<String>,
    /// 是否正在展示「放弃未保存更改并关闭」确认条。
    confirm_close: bool,
    /// 滚动句柄。
    pub scroll_handle: UniformListScrollHandle,
    /// 正在写回。
    pub saving: bool,
    /// 错误信息。
    pub error: Option<String>,
    /// 正在手工编辑结果的区域下标。
    editing_region: Option<usize>,
    /// 手工编辑结果输入框。
    edit_input: Option<Entity<TextareaState>>,
}

impl MergeView {
    pub fn new() -> Self {
        Self {
            focus: None,
            file: None,
            rows: Vec::new(),
            cursor: 0,
            active_region: None,
            undo_stack: Vec::new(),
            ours_label: None,
            theirs_label: None,
            dirty: false,
            confirm_close: false,
            scroll_handle: UniformListScrollHandle::new(),
            saving: false,
            error: None,
            editing_region: None,
            edit_input: None,
        }
    }

    pub fn with_context(cx: &mut Context<Self>) -> Self {
        let mut this = Self::new();
        this.focus = Some(cx.focus_handle());
        this
    }

    /// 载入一个冲突文件，重建对齐行。
    pub fn load(&mut self, file: MergeFile) {
        self.rows = flatten_merge_regions(&file.regions);
        self.active_region = file
            .regions
            .iter()
            .position(|r| r.kind == MergeRegionKind::Conflict && !r.resolution.is_resolved());
        self.file = Some(file);
        // cursor 指向激活冲突的下一处：首按 F7/↓ 直接跳到下一处未解决，
        // 而不是停在已激活的当前冲突上无可见变化。
        self.cursor = self.active_region.map(|i| i + 1).unwrap_or(0);
        self.undo_stack.clear();
        self.dirty = false;
        self.confirm_close = false;
        self.error = None;
        self.saving = false;
        self.editing_region = None;
        self.edit_input = None;
    }

    /// 写回失败时解除保存锁并展示错误。
    pub fn fail_saving(&mut self, err: String) {
        self.saving = false;
        self.error = Some(err);
    }

    /// 设置左右列头的真实分支/来源名称；空字符串自动清除并回退为 `Ours` / `Theirs`。
    pub fn set_branch_labels(&mut self, ours: Option<String>, theirs: Option<String>) {
        self.ours_label = ours.filter(|v| !v.trim().is_empty());
        self.theirs_label = theirs.filter(|v| !v.trim().is_empty());
    }

    /// 忽略当前激活区域：冲突区整体保留 Base，自动区仅忽略改动侧。
    pub fn ignore_active_region(&mut self) -> bool {
        let Some(region_index) = self.active_region else {
            return false;
        };
        let Some(kind) = self
            .file
            .as_ref()
            .and_then(|f| f.regions.get(region_index))
            .map(|r| r.kind)
        else {
            return false;
        };
        match kind {
            MergeRegionKind::Common => false,
            MergeRegionKind::AutoOurs => self.decide_side(region_index, MergeSide::Ours, false),
            MergeRegionKind::AutoTheirs => self.decide_side(region_index, MergeSide::Theirs, false),
            MergeRegionKind::Conflict => {
                self.apply_region_resolution(region_index, ConflictResolution::Ignore)
            }
        }
    }

    /// 清空。
    pub fn clear(&mut self) {
        self.file = None;
        self.rows.clear();
        self.cursor = 0;
        self.active_region = None;
        self.undo_stack.clear();
        self.ours_label = None;
        self.theirs_label = None;
        self.dirty = false;
        self.confirm_close = false;
        self.editing_region = None;
        self.edit_input = None;
    }

    fn snapshot_undo(&self) -> Option<UndoEntry> {
        let file = self.file.as_ref()?;
        Some(UndoEntry {
            resolutions: file.regions.iter().map(|r| r.resolution.clone()).collect(),
            cursor: self.cursor,
            active_region: self.active_region,
        })
    }

    fn push_undo(&mut self, entry: UndoEntry) {
        if self.undo_stack.len() >= MAX_UNDO_DEPTH {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(entry);
    }

    /// 是否可以撤销上一次操作。
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// 撤销上一次 accept / ignore / batch / custom / accept_all 操作。
    pub fn undo(&mut self) -> bool {
        let Some(entry) = self.undo_stack.pop() else {
            return false;
        };
        let Some(file) = self.file.as_mut() else {
            return false;
        };
        for (region, prev) in file.regions.iter_mut().zip(entry.resolutions) {
            region.resolution = prev;
        }
        self.cursor = entry.cursor;
        self.active_region = entry.active_region;
        self.dirty = !self.undo_stack.is_empty();
        self.confirm_close = false;
        self.rows = flatten_merge_regions(&file.regions);
        true
    }

    /// 当前是否有未保存的合并决策修改。
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// 当前高亮选中的区域下标。
    pub fn active_region(&self) -> Option<usize> {
        self.active_region
    }

    /// 是否正在展示关闭确认提示。
    pub fn is_confirming_close(&self) -> bool {
        self.confirm_close
    }

    /// 请求关闭合并视图：若有未保存修改且尚未确认，则先进入确认态。
    pub fn request_close(&mut self) -> Option<MergeViewEvent> {
        if self.dirty && !self.confirm_close {
            self.confirm_close = true;
            return None;
        }
        self.confirm_close = false;
        Some(MergeViewEvent::Close)
    }

    /// 取消关闭确认并继续编辑。
    pub fn cancel_close(&mut self) {
        self.confirm_close = false;
    }

    /// 打开指定冲突区域的手工编辑区，默认预填既有自定义文本或「我方 → 对方」。
    pub fn begin_edit_region(
        &mut self,
        region_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(region) = self.file.as_ref().and_then(|f| f.regions.get(region_index)) else {
            return;
        };
        if region.kind == MergeRegionKind::Common {
            return;
        }
        let initial = match &region.resolution {
            ConflictResolution::Custom(text) => text.clone(),
            _ => region
                .resolved_lines()
                .map(|lines| lines.join("\n"))
                .unwrap_or_else(|| {
                    let mut combined = Vec::with_capacity(region.ours.len() + region.theirs.len());
                    combined.extend(region.ours.iter().cloned());
                    combined.extend(region.theirs.iter().cloned());
                    combined.join("\n")
                }),
        };
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(tr("Type a custom merge result…", "输入自定义合并结果…"))
        });
        input.update(cx, |state, cx| {
            state.set_value(initial, window, cx);
            state.set_selected_range(0..0, cx);
        });
        self.active_region = Some(region_index);
        self.editing_region = Some(region_index);
        self.edit_input = Some(input);
    }

    /// 应用当前手工编辑区的文本为 `ConflictResolution::Custom`（自动标记为已解决）。
    pub fn apply_custom_edit(&mut self, cx: &Context<Self>) -> bool {
        let Some(region_index) = self.editing_region else {
            return false;
        };
        let Some(input) = self.edit_input.as_ref() else {
            return false;
        };
        let text = input.read(cx).value().to_string();
        let changed = self.apply_region_resolution(region_index, ConflictResolution::Custom(text));
        self.editing_region = None;
        self.edit_input = None;
        changed
    }

    /// 取消手工编辑并关闭内联编辑框。
    pub fn cancel_edit_region(&mut self) {
        self.editing_region = None;
        self.edit_input = None;
    }

    /// 全部非 `Common` 区域数（`AutoOurs` + `AutoTheirs` + `Conflict`）。
    pub fn total_changes(&self) -> usize {
        self.file
            .as_ref()
            .map(|f| {
                f.regions
                    .iter()
                    .filter(|r| r.kind != MergeRegionKind::Common)
                    .count()
            })
            .unwrap_or(0)
    }

    /// 全部冲突区域数（无论是否已解决）。
    pub fn total_conflicts(&self) -> usize {
        self.file
            .as_ref()
            .map(|f| {
                f.regions
                    .iter()
                    .filter(|r| r.kind == MergeRegionKind::Conflict)
                    .count()
            })
            .unwrap_or(0)
    }

    /// 未解决的冲突区域数。
    pub fn unresolved_count(&self) -> usize {
        self.file
            .as_ref()
            .map(|f| f.unresolved_count())
            .unwrap_or(0)
    }

    /// 是否允许执行「应用更改」（非二进制、无未解决冲突且未在保存中）。
    pub fn can_apply(&self) -> bool {
        self.file.is_some() && !self.is_binary() && self.unresolved_count() == 0 && !self.saving
    }

    /// 是否是二进制冲突（走二选一横幅）。
    pub fn is_binary(&self) -> bool {
        self.file.as_ref().is_some_and(|f| f.is_binary)
    }

    /// 对某个区域设置解决方式。
    ///
    /// 返回 `true` 表示确实改变了状态（区域存在、且不是 `Common`）。
    pub fn apply_region_resolution(
        &mut self,
        region_index: usize,
        resolution: ConflictResolution,
    ) -> bool {
        let can_change = self
            .file
            .as_ref()
            .and_then(|f| f.regions.get(region_index))
            .is_some_and(|r| r.kind != MergeRegionKind::Common && r.resolution != resolution);
        if !can_change {
            return false;
        }
        if let Some(entry) = self.snapshot_undo() {
            self.push_undo(entry);
        }
        let Some(file) = self.file.as_mut() else {
            return false;
        };
        let Some(region) = file.regions.get_mut(region_index) else {
            return false;
        };
        region.resolution = resolution;
        self.active_region = Some(region_index);
        self.dirty = true;
        self.confirm_close = false;
        // 重建对齐行：Result 栏的内容与行号随解决状态变化，不重读磁盘。
        self.rows = flatten_merge_regions(&file.regions);
        true
    }

    /// 逐侧决定某个区域：采纳或忽略一侧（见 `MergeRegion::decide_side`）。
    /// 返回是否改变了状态。
    pub fn decide_side(&mut self, region_index: usize, side: MergeSide, accept: bool) -> bool {
        let snapshot = self.snapshot_undo();
        let Some(file) = self.file.as_mut() else {
            return false;
        };
        let Some(region) = file.regions.get_mut(region_index) else {
            return false;
        };
        if !region.decide_side(side, accept) {
            return false;
        }
        self.rows = flatten_merge_regions(&file.regions);
        if let Some(entry) = snapshot {
            self.push_undo(entry);
        }
        self.active_region = Some(region_index);
        self.dirty = true;
        self.confirm_close = false;
        true
    }

    /// 批量应用非冲突单边改动（`AutoOurs` / `AutoTheirs`），不改动 `Conflict` 区。
    ///
    /// - `Left`: 将所有 `AutoOurs` 显式设为 `AcceptOurs`（可把被忽略的自动区恢复采纳）。
    /// - `Right`: 将所有 `AutoTheirs` 显式设为 `AcceptTheirs`。
    /// - `All`: 同时应用 `AutoOurs` 与 `AutoTheirs`。
    pub fn apply_non_conflicting(&mut self, target: NonConflictingTarget) -> bool {
        let snapshot = self.snapshot_undo();
        let Some(file) = self.file.as_mut() else {
            return false;
        };
        let mut changed = false;
        for region in &mut file.regions {
            let desired = match (target, region.kind) {
                (
                    NonConflictingTarget::Left | NonConflictingTarget::All,
                    MergeRegionKind::AutoOurs,
                ) => Some(ConflictResolution::AcceptOurs),
                (
                    NonConflictingTarget::Right | NonConflictingTarget::All,
                    MergeRegionKind::AutoTheirs,
                ) => Some(ConflictResolution::AcceptTheirs),
                _ => None,
            };
            if let Some(resolution) = desired {
                if region.resolution != resolution {
                    region.resolution = resolution;
                    changed = true;
                }
            }
        }
        if !changed {
            return false;
        }
        self.rows = flatten_merge_regions(&file.regions);
        if let Some(entry) = snapshot {
            self.push_undo(entry);
        }
        self.dirty = true;
        self.confirm_close = false;
        true
    }

    /// 全部冲突统一采纳某一侧。
    pub fn accept_all(&mut self, ours: bool) -> bool {
        let snapshot = self.snapshot_undo();
        let Some(file) = self.file.as_mut() else {
            return false;
        };
        let before: Vec<ConflictResolution> =
            file.regions.iter().map(|r| r.resolution.clone()).collect();
        file.accept_all(ours);
        let changed = file.regions.iter().map(|r| &r.resolution).ne(before.iter());
        self.rows = flatten_merge_regions(&file.regions);
        if changed {
            if let Some(entry) = snapshot {
                self.push_undo(entry);
            }
            self.dirty = true;
            self.confirm_close = false;
        }
        changed
    }

    /// 跳到下一处未解决冲突，返回其 `region_index`。
    ///
    /// 从当前 `cursor` 起找，绕回开头。全部解决时返回 `None`。
    pub fn next_unresolved(&mut self) -> Option<usize> {
        let file = self.file.as_ref()?;
        let conflicts: Vec<usize> = file
            .regions
            .iter()
            .enumerate()
            .filter(|(_, r)| r.kind == MergeRegionKind::Conflict && !r.resolution.is_resolved())
            .map(|(i, _)| i)
            .collect();
        if conflicts.is_empty() {
            return None;
        }
        // 第一个 >= cursor 的；没有则绕回第一个。
        let target = conflicts
            .iter()
            .copied()
            .find(|i| *i >= self.cursor)
            .unwrap_or(conflicts[0]);
        self.cursor = target + 1;
        self.active_region = Some(target);
        Some(target)
    }

    /// 跳到上一处未解决冲突，返回其 `region_index`。
    ///
    /// 相对于当前激活冲突向前查找，到开头时绕回最后一处。全部解决时返回 `None`。
    pub fn prev_unresolved(&mut self) -> Option<usize> {
        let file = self.file.as_ref()?;
        let conflicts: Vec<usize> = file
            .regions
            .iter()
            .enumerate()
            .filter(|(_, r)| r.kind == MergeRegionKind::Conflict && !r.resolution.is_resolved())
            .map(|(i, _)| i)
            .collect();
        if conflicts.is_empty() {
            return None;
        }
        let anchor = self
            .active_region
            .unwrap_or_else(|| self.cursor.saturating_sub(1));
        let target = conflicts
            .iter()
            .rev()
            .copied()
            .find(|i| *i < anchor)
            .unwrap_or(*conflicts.last().unwrap());
        self.cursor = target + 1;
        self.active_region = Some(target);
        Some(target)
    }

    /// F7 / Shift+F7 入口：全局 NextHunk/PrevHunk action 在合并框显示时
    /// 由 dock 路由到这里（action 分发先于 on_key_down，单靠键位映射到不了）。
    /// 内联编辑 Result 时不跳，避免打断输入。
    pub fn jump_to_unresolved(&mut self, forward: bool) {
        if self.editing_region.is_some() {
            return;
        }
        let target = if forward {
            self.next_unresolved()
        } else {
            self.prev_unresolved()
        };
        if let Some(region) = target {
            self.scroll_to_region(region);
        }
    }

    /// 滚动到指定区域对应的区域头行。
    fn scroll_to_region(&self, region: usize) {
        if let Some(row_idx) = self.rows.iter().position(|r| {
            matches!(
                r,
                MergeRow::RegionHeader { region_index, .. } if *region_index == region
            )
        }) {
            self.scroll_handle
                .scroll_to_item(row_idx, ScrollStrategy::Top);
        }
    }

    /// 最终合并结果（仍有未解决冲突时为 `None`）。
    pub fn rendered_result(&self) -> Option<String> {
        self.file.as_ref()?.render()
    }

    /// 全部冲突已解决且结果非空时，产出写回事件。
    pub fn finish(&self) -> Option<MergeViewEvent> {
        let file = self.file.as_ref()?;
        if file.is_binary {
            return None;
        }
        if file.unresolved_count() > 0 {
            return None;
        }
        let content = file.render()?;
        Some(MergeViewEvent::Resolve {
            path: file.path.clone(),
            content,
        })
    }

    /// 二进制冲突的二选一事件。
    pub fn resolve_binary(&self, accept_ours: bool) -> Option<MergeViewEvent> {
        let file = self.file.as_ref()?;
        if !file.is_binary {
            return None;
        }
        Some(MergeViewEvent::ResolveBinary {
            path: file.path.clone(),
            accept_ours,
        })
    }

    /// 区域内各侧的行数（供 Filler 补齐计算复用）。
    pub fn region_span(&self, region_index: usize) -> Option<usize> {
        self.file
            .as_ref()?
            .regions
            .get(region_index)
            .map(|r| r.ours.len().max(r.theirs.len()).max(r.base.len()))
    }
}

impl Default for MergeView {
    fn default() -> Self {
        Self::new()
    }
}

/// 把区域序列拍平成三栏对齐的行序列，并预计算三侧 1-based 行号。
pub fn flatten_merge_regions(regions: &[MergeRegion]) -> Vec<MergeRow> {
    let mut rows = Vec::new();
    let mut conflict_no = 0usize;
    let mut ours_line = 1usize;
    let mut result_line = 1usize;
    let mut theirs_line = 1usize;

    for (index, region) in regions.iter().enumerate() {
        let is_conflict = region.kind == MergeRegionKind::Conflict;
        if is_conflict {
            conflict_no += 1;
        }

        let resolved = region.resolution.is_resolved() || !is_conflict;
        rows.push(MergeRow::RegionHeader {
            region_index: index,
            kind: region.kind,
            conflict_no: is_conflict.then_some(conflict_no),
            resolved,
            resolution: region.resolution.clone(),
            ours_decision: region.side_decision(MergeSide::Ours),
            theirs_decision: region.side_decision(MergeSide::Theirs),
        });

        // Result 栏：已解决时逐行给出最终内容；未解决时整段留白；部分解决给出预览。
        let result_lines: Option<Vec<String>> = region.resolved_lines();
        let result_len = result_lines.as_ref().map_or(0, Vec::len);
        let span = region
            .ours
            .len()
            .max(region.theirs.len())
            .max(region.base.len())
            .max(result_len);

        for line in 0..span {
            let ours = region.ours.get(line).cloned();
            let theirs = region.theirs.get(line).cloned();
            let result = result_lines
                .as_ref()
                .and_then(|lines| lines.get(line).cloned());

            let ours_line_no = ours.as_ref().map(|_| {
                let n = ours_line;
                ours_line += 1;
                n
            });
            let result_line_no = result.as_ref().map(|_| {
                let n = result_line;
                result_line += 1;
                n
            });
            let theirs_line_no = theirs.as_ref().map(|_| {
                let n = theirs_line;
                theirs_line += 1;
                n
            });

            rows.push(MergeRow::Content {
                region_index: index,
                ours_line_no,
                result_line_no,
                theirs_line_no,
                ours,
                theirs,
                result,
                kind: region.kind,
                resolved,
            });
        }
    }

    rows
}

fn file_name_only(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// 区域头文案。
pub fn region_header_label(
    kind: MergeRegionKind,
    conflict_no: Option<usize>,
    resolved: bool,
) -> String {
    match kind {
        MergeRegionKind::Common => tr("Identical", "相同").to_string(),
        MergeRegionKind::AutoOurs => tr("Auto: only ours changed", "自动：仅我方改动").to_string(),
        MergeRegionKind::AutoTheirs => {
            tr("Auto: only theirs changed", "自动：仅对方改动").to_string()
        }
        MergeRegionKind::Conflict => {
            let no = conflict_no.unwrap_or(0);
            if crate::i18n::is_zh() {
                if resolved {
                    format!("冲突 #{no}（已解决）")
                } else {
                    format!("冲突 #{no}（未解决）")
                }
            } else if resolved {
                format!("Conflict #{no} (resolved)")
            } else {
                format!("Conflict #{no} (unresolved)")
            }
        }
    }
}

/// 带解决方式的区域头文案：部分解决、已忽略与自定义编辑必须和
/// 「已解决 / 未解决」区分开，用户据此判断还差哪一侧。
pub fn region_header_label_for(
    kind: MergeRegionKind,
    conflict_no: Option<usize>,
    resolution: &ConflictResolution,
) -> String {
    let zh = crate::i18n::is_zh();
    match (kind, resolution) {
        (MergeRegionKind::AutoOurs, ConflictResolution::Ignore) => tr(
            "Auto: only ours changed (ignored)",
            "自动：仅我方改动（已忽略）",
        )
        .to_string(),
        (MergeRegionKind::AutoTheirs, ConflictResolution::Ignore) => tr(
            "Auto: only theirs changed (ignored)",
            "自动：仅对方改动（已忽略）",
        )
        .to_string(),
        (MergeRegionKind::Conflict, ConflictResolution::Ignore) => {
            let no = conflict_no.unwrap_or(0);
            if zh {
                format!("冲突 #{no}（已忽略，保留原文）")
            } else {
                format!("Conflict #{no} (ignored, base kept)")
            }
        }
        (MergeRegionKind::Conflict, ConflictResolution::Custom(_)) => {
            let no = conflict_no.unwrap_or(0);
            if zh {
                format!("冲突 #{no}（已手工编辑）")
            } else {
                format!("Conflict #{no} (custom edit)")
            }
        }
        (MergeRegionKind::Conflict, ConflictResolution::Partial { ours, theirs }) => {
            let no = conflict_no.unwrap_or(0);
            let side = |decision: SideDecision, ours_side: bool| match (decision, zh) {
                (SideDecision::Accepted, true) => {
                    if ours_side {
                        "我方已采纳"
                    } else {
                        "对方已采纳"
                    }
                }
                (SideDecision::Accepted, false) => {
                    if ours_side {
                        "ours accepted"
                    } else {
                        "theirs accepted"
                    }
                }
                (SideDecision::Ignored, true) => {
                    if ours_side {
                        "我方已忽略"
                    } else {
                        "对方已忽略"
                    }
                }
                (SideDecision::Ignored, false) => {
                    if ours_side {
                        "ours ignored"
                    } else {
                        "theirs ignored"
                    }
                }
                (SideDecision::Pending, true) => {
                    if ours_side {
                        "我方待决定"
                    } else {
                        "对方待决定"
                    }
                }
                (SideDecision::Pending, false) => {
                    if ours_side {
                        "ours pending"
                    } else {
                        "theirs pending"
                    }
                }
            };
            if zh {
                format!(
                    "冲突 #{no}（部分解决：{}，{}）",
                    side(*ours, true),
                    side(*theirs, false)
                )
            } else {
                format!(
                    "Conflict #{no} (partial: {}, {})",
                    side(*ours, true),
                    side(*theirs, false)
                )
            }
        }
        _ => region_header_label(
            kind,
            conflict_no,
            resolution.is_resolved() || kind != MergeRegionKind::Conflict,
        ),
    }
}

/// 区域底色。
fn region_bg(kind: MergeRegionKind, resolved: bool, colors: &theme::FlintEditColors) -> Hsla {
    match kind {
        MergeRegionKind::Common => colors.editor_bg,
        MergeRegionKind::AutoOurs => colors.merge_ours_bg,
        MergeRegionKind::AutoTheirs => colors.merge_theirs_bg,
        MergeRegionKind::Conflict => {
            if resolved {
                colors.merge_resolved_bg
            } else {
                colors.merge_conflict_bg
            }
        }
    }
}

impl Render for MergeView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);

        let Some(file) = self.file.as_ref() else {
            return div()
                .flex()
                .flex_col()
                .size_full()
                .bg(colors.editor_bg)
                .child(empty_state(
                    FlintIconName::GitMerge,
                    tr("No conflicted file selected", "未选择冲突文件"),
                    tr(
                        "Open a conflicted file from the changes list to resolve it.",
                        "从变更列表打开一个冲突文件以解决冲突。",
                    ),
                    &colors,
                ));
        };

        let path = file.path.clone();
        let filename = file_name_only(&path).to_string();
        let total_changes = self.total_changes();
        let total_conflicts = self.total_conflicts();
        let unresolved = file.unresolved_count();
        let is_binary = file.is_binary;
        let can_undo = self.can_undo();
        let can_apply = self.can_apply();
        let title_text = if crate::i18n::is_zh() {
            format!("合并修订：{path}")
        } else {
            format!("Merge Revisions for {path}")
        };
        let counts_text = if crate::i18n::is_zh() {
            if unresolved == 0 {
                format!("{total_changes} 处变更，{total_conflicts} 处冲突（全部已解决）")
            } else {
                format!("{total_changes} 处变更，{unresolved} 处冲突未解决")
            }
        } else if unresolved == 0 {
            format!("{total_changes} changes, {total_conflicts} conflicts (all resolved)")
        } else {
            format!("{total_changes} changes, {unresolved} conflicts unresolved")
        };

        // ---- 标题栏 ----
        let title_bar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .min_h(px(34.))
            .px_3()
            .bg(colors.sidebar_bg)
            .border_b_1()
            .border_color(colors.border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(px(theme::ui_font_size()))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.text)
                    .child(SharedString::from(title_text)),
            )
            .child(
                FlintButton::icon_only(FlintIconName::X)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .tooltip(tr("Close (Esc)", "关闭（Esc）"))
                    .render(&colors)
                    .id("merge-close-title")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(ev) = this.request_close() {
                            cx.emit(ev);
                        }
                        cx.notify();
                    })),
            );

        // ---- 顶部工具栏 ----
        let mut toolbar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .min_h(px(36.))
            .px_3()
            .py_1()
            .bg(colors.chrome_bg)
            .border_b_1()
            .border_color(colors.border)
            .overflow_hidden();

        if is_binary {
            toolbar = toolbar.child(pill(
                tr(
                    "Binary conflict: choose one whole file",
                    "二进制冲突：只能整文件二选一",
                ),
                PillTone::Conflict,
                &colors,
            ));
        } else {
            let apply_hint = tr("Apply non-conflicting:", "应用非冲突改动：");
            toolbar = toolbar
                .child(
                    FlintButton::icon_only(FlintIconName::ChevronUp)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .disabled(unresolved == 0)
                        .tooltip(tr(
                            "Previous unresolved conflict (Alt+Up / Shift+F7)",
                            "上一处未解决冲突（Alt+Up / Shift+F7）",
                        ))
                        .render(&colors)
                        .id("merge-prev-conflict")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(region) = this.prev_unresolved() {
                                this.scroll_to_region(region);
                            }
                            cx.notify();
                        })),
                )
                .child(
                    FlintButton::icon_only(FlintIconName::ChevronDown)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .disabled(unresolved == 0)
                        .tooltip(tr(
                            "Next unresolved conflict (Alt+Down / F7)",
                            "下一处未解决冲突（Alt+Down / F7）",
                        ))
                        .render(&colors)
                        .id("merge-next-conflict")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(region) = this.next_unresolved() {
                                this.scroll_to_region(region);
                            }
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .text_size(px(theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .whitespace_nowrap()
                        .child(apply_hint),
                )
                .child(
                    FlintButton::new(tr("» Left", "» 左侧"))
                        .variant(ButtonVariant::Secondary)
                        .size(ButtonSize::Xs)
                        .tooltip(tr(
                            "Restore ignored non-conflicting changes from Ours (auto-accepted by default)",
                            "恢复所有被忽略的仅我方（左侧）非冲突改动（默认已自动采纳）",
                        ))
                        .render(&colors)
                        .id("merge-auto-left")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.apply_non_conflicting(NonConflictingTarget::Left);
                            cx.notify();
                        })),
                )
                .child(
                    FlintButton::new(tr("»« All", "»« 全部"))
                        .variant(ButtonVariant::Secondary)
                        .size(ButtonSize::Xs)
                        .tooltip(tr(
                            "Restore all ignored non-conflicting changes from both sides (auto-accepted by default)",
                            "恢复左右两侧全部被忽略的非冲突改动（默认已自动采纳）",
                        ))
                        .render(&colors)
                        .id("merge-auto-all")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.apply_non_conflicting(NonConflictingTarget::All);
                            cx.notify();
                        })),
                )
                .child(
                    FlintButton::new(tr("« Right", "« 右侧"))
                        .variant(ButtonVariant::Secondary)
                        .size(ButtonSize::Xs)
                        .tooltip(tr(
                            "Restore ignored non-conflicting changes from Theirs (auto-accepted by default)",
                            "恢复所有被忽略的仅对方（右侧）非冲突改动（默认已自动采纳）",
                        ))
                        .render(&colors)
                        .id("merge-auto-right")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.apply_non_conflicting(NonConflictingTarget::Right);
                            cx.notify();
                        })),
                )
                .child(
                    FlintButton::icon_only(FlintIconName::Undo2)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .disabled(!can_undo)
                        .tooltip(tr("Undo (Cmd/Ctrl+Z)", "撤销（Cmd/Ctrl+Z）"))
                        .render(&colors)
                        .id("merge-undo")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.undo();
                            cx.notify();
                        })),
                )
                .child(div().flex_1())
                .child(pill(
                    counts_text,
                    if unresolved == 0 {
                        PillTone::Added
                    } else {
                        PillTone::Conflict
                    },
                    &colors,
                ));
        }

        // ---- 关闭确认条 ----
        let confirm_bar = self.confirm_close.then(|| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                .px_3()
                .py_1()
                .bg(colors.merge_conflict_bg)
                .border_b_1()
                .border_color(colors.border)
                .child(
                    div()
                        .text_size(px(theme::ui_font_size_xs()))
                        .text_color(colors.text)
                        .child(SharedString::from(if crate::i18n::is_zh() {
                            if unresolved > 0 {
                                format!("仍有 {unresolved} 处冲突未解决；关闭将丢弃当前合并草稿。")
                            } else {
                                "当前有未应用的合并决策；关闭将丢弃此次修改。".to_string()
                            }
                        } else if unresolved > 0 {
                            format!(
                                "{unresolved} unresolved conflict(s) remain; closing will discard this draft."
                            )
                        } else {
                            "Unsaved merge decisions will be discarded if you close without applying."
                                .to_string()
                        })),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_1()
                        .child(
                            FlintButton::new(tr("Keep Editing", "继续编辑"))
                                .variant(ButtonVariant::Secondary)
                                .size(ButtonSize::Xs)
                                .render(&colors)
                                .id("merge-confirm-cancel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.cancel_close();
                                    cx.notify();
                                })),
                        )
                        .child(
                            FlintButton::new(tr("Discard & Close", "放弃并关闭"))
                                .variant(ButtonVariant::Primary)
                                .size(ButtonSize::Xs)
                                .render(&colors)
                                .id("merge-confirm-discard")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.confirm_close = false;
                                    this.dirty = false;
                                    cx.emit(MergeViewEvent::Close);
                                    cx.notify();
                                })),
                        ),
                )
        });

        // ---- 二进制：二选一横幅 ----
        if is_binary {
            let path_ours = path.clone();
            let path_theirs = path.clone();
            return div()
                .flex()
                .flex_col()
                .size_full()
                .bg(colors.editor_bg)
                .child(title_bar)
                .child(toolbar)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_4()
                        .child(
                            div()
                                .text_size(px(theme::ui_font_size()))
                                .text_color(colors.text)
                                .child(tr(
                                    "This file cannot be merged line by line; choose which side to keep:",
                                    "这个文件的冲突无法按行解决，请选择保留哪一侧：",
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap_2()
                                .child(
                                    FlintButton::new(tr("Keep Ours", "保留我方 (Ours)"))
                                        .variant(ButtonVariant::Secondary)
                                        .size(ButtonSize::Md)
                                        .render(&colors)
                                        .id("merge-binary-ours")
                                        .on_click(cx.listener(move |_, _, _, cx| {
                                            cx.emit(MergeViewEvent::ResolveBinary {
                                                path: path_ours.clone(),
                                                accept_ours: true,
                                            });
                                        })),
                                )
                                .child(
                                    FlintButton::new(tr("Use Theirs", "采用对方 (Theirs)"))
                                        .variant(ButtonVariant::Secondary)
                                        .size(ButtonSize::Md)
                                        .render(&colors)
                                        .id("merge-binary-theirs")
                                        .on_click(cx.listener(move |_, _, _, cx| {
                                            cx.emit(MergeViewEvent::ResolveBinary {
                                                path: path_theirs.clone(),
                                                accept_ours: false,
                                            });
                                        })),
                                ),
                        ),
                );
        }

        // ---- 文本：三栏列头（仅显示真实分支名，缺失时回退 Ours / Theirs）----
        let left_header = match self.ours_label.as_deref() {
            Some(branch) => {
                if crate::i18n::is_zh() {
                    format!("我方 · {branch}")
                } else {
                    format!("Ours · {branch}")
                }
            }
            None => tr("Ours", "Ours（我方）").to_string(),
        };
        let center_header = if crate::i18n::is_zh() {
            format!("Result（结果）· {filename}")
        } else {
            format!("Result · {filename}")
        };
        let right_header = match self.theirs_label.as_deref() {
            Some(branch) => {
                if crate::i18n::is_zh() {
                    format!("对方 · {branch}")
                } else {
                    format!("Theirs · {branch}")
                }
            }
            None => tr("Theirs", "Theirs（对方）").to_string(),
        };
        let header_row = div()
            .flex()
            .flex_row()
            .w_full()
            .bg(colors.chrome_bg)
            .border_b_1()
            .border_color(colors.border)
            .text_size(px(theme::ui_font_size_xs()))
            .font_weight(FontWeight::MEDIUM)
            .text_color(colors.text_muted)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(SharedString::from(left_header)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .border_l_1()
                    .border_r_1()
                    .border_color(colors.border)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_color(colors.text)
                    .child(SharedString::from(center_header)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(SharedString::from(right_header)),
            );

        let list = uniform_list(
            "merge-rows",
            self.rows.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
                let colors = theme::colors(cx);
                let active = this.active_region;
                let mut out = Vec::with_capacity(range.len());
                for idx in range {
                    let Some(row) = this.rows.get(idx).cloned() else {
                        continue;
                    };
                    out.push(render_merge_row(row, active, &colors, cx));
                }
                out
            }),
        )
        .track_scroll(&self.scroll_handle)
        .size_full();

        let custom_editor_bar =
            self.editing_region
                .zip(self.edit_input.as_ref())
                .map(|(region_idx, input)| {
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .p_2()
                        .bg(colors.sidebar_bg)
                        .border_b_1()
                        .border_color(colors.border)
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(theme::ui_font_size_xs()))
                                        .text_color(colors.text)
                                        .child(SharedString::from(if crate::i18n::is_zh() {
                                            format!("手工编辑区域 #{}", region_idx + 1)
                                        } else {
                                            format!("Editing region #{}", region_idx + 1)
                                        })),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap_1()
                                        .child(
                                            FlintButton::new(tr("Apply", "应用"))
                                                .variant(ButtonVariant::Primary)
                                                .size(ButtonSize::Xs)
                                                .render(&colors)
                                                .id("merge-custom-apply")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.apply_custom_edit(cx);
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            FlintButton::new(tr("Cancel", "取消"))
                                                .variant(ButtonVariant::Secondary)
                                                .size(ButtonSize::Xs)
                                                .render(&colors)
                                                .id("merge-custom-cancel")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.cancel_edit_region();
                                                    cx.notify();
                                                })),
                                        ),
                                ),
                        )
                        .child(Textarea::new(input).h(px(88.)))
                });

        // ---- 底部操作栏 ----
        let apply_tooltip = if can_apply {
            tr(
                "Apply resolved result to disk and stage (Cmd/Ctrl+S)",
                "把已解决的结果写回磁盘并暂存（Cmd/Ctrl+S）",
            )
            .to_string()
        } else if self.saving {
            tr("Writing resolved file…", "正在写回已解决文件…").to_string()
        } else if crate::i18n::is_zh() {
            format!("仍有 {unresolved} 处冲突未解决，无法应用更改")
        } else {
            format!("Resolve {unresolved} remaining conflict(s) before applying changes")
        };

        let bottom_bar = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_2()
            .min_h(px(40.))
            .px_3()
            .py_1()
            .bg(colors.chrome_bg)
            .border_t_1()
            .border_color(colors.border)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        FlintButton::new(tr("Accept Left", "全部采纳左侧"))
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::Xs)
                            .tooltip(tr(
                                "Accept Ours for the entire file (undoable)",
                                "整文件采纳我方（左侧），可撤销",
                            ))
                            .render(&colors)
                            .id("merge-accept-ours-all")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.accept_all(true);
                                cx.notify();
                            })),
                    )
                    .child(
                        FlintButton::new(tr("Accept Right", "全部采纳右侧"))
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::Xs)
                            .tooltip(tr(
                                "Accept Theirs for the entire file (undoable)",
                                "整文件采纳对方（右侧），可撤销",
                            ))
                            .render(&colors)
                            .id("merge-accept-theirs-all")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.accept_all(false);
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        FlintButton::new(tr("Close", "关闭"))
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::Xs)
                            .tooltip(if self.dirty {
                                tr(
                                    "Close without writing to disk (prompts before discarding unsaved draft)",
                                    "关闭且不写盘（有未保存草稿时先弹出确认）",
                                )
                            } else {
                                tr("Close merge dialog (Esc)", "关闭合并对话框（Esc）")
                            })
                            .render(&colors)
                            .id("merge-close-bottom")
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(ev) = this.request_close() {
                                    cx.emit(ev);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        FlintButton::new(if self.saving {
                            tr("Writing…", "写回中…")
                        } else {
                            tr("Apply Changes", "应用更改")
                        })
                        .variant(ButtonVariant::Primary)
                        .size(ButtonSize::Xs)
                        .disabled(!can_apply)
                        .tooltip(SharedString::from(apply_tooltip))
                        .render(&colors)
                        .id("merge-finish")
                        .when(can_apply, |d| {
                            d.on_click(cx.listener(|this, _, _, cx| {
                                this.saving = true;
                                if let Some(ev) = this.finish() {
                                    cx.emit(ev);
                                }
                                this.dirty = false;
                                cx.notify();
                            }))
                        }),
                    ),
            );

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(colors.editor_bg)
            .when_some(self.focus.clone(), |d, fh| d.track_focus(&fh))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let mods = &event.keystroke.modifiers;
                let Some(action) = resolve_merge_shortcut(
                    event.keystroke.key.as_str(),
                    mods.platform || mods.control,
                    mods.alt,
                    mods.shift,
                    this.editing_region.is_some(),
                ) else {
                    return;
                };
                match action {
                    MergeShortcutAction::NextUnresolved => {
                        if let Some(region) = this.next_unresolved() {
                            this.scroll_to_region(region);
                        }
                    }
                    MergeShortcutAction::PrevUnresolved => {
                        if let Some(region) = this.prev_unresolved() {
                            this.scroll_to_region(region);
                        }
                    }
                    MergeShortcutAction::AcceptLeft => {
                        if let Some(region) = this.active_region {
                            this.decide_side(region, MergeSide::Ours, true);
                        }
                    }
                    MergeShortcutAction::AcceptRight => {
                        if let Some(region) = this.active_region {
                            this.decide_side(region, MergeSide::Theirs, true);
                        }
                    }
                    MergeShortcutAction::IgnoreActive => {
                        this.ignore_active_region();
                    }
                    MergeShortcutAction::Undo => {
                        this.undo();
                    }
                    MergeShortcutAction::Apply => {
                        if this.can_apply() {
                            this.saving = true;
                            if let Some(ev) = this.finish() {
                                cx.emit(ev);
                            }
                            this.dirty = false;
                        }
                    }
                    MergeShortcutAction::Escape => {
                        if this.editing_region.is_some() {
                            this.cancel_edit_region();
                        } else if this.confirm_close {
                            this.cancel_close();
                        } else if let Some(ev) = this.request_close() {
                            cx.emit(ev);
                        }
                    }
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .child(title_bar)
            .child(toolbar)
            .when_some(confirm_bar, |d, bar| d.child(bar))
            .when_some(custom_editor_bar, |d, bar| d.child(bar))
            .child(header_row)
            .child(div().flex_1().min_h_0().child(list))
            .when_some(self.error.clone(), |d, err| {
                d.child(
                    div()
                        .px_3()
                        .py_1()
                        .bg(colors.log_error)
                        .text_size(px(theme::ui_font_size_xs()))
                        .text_color(colors.danger)
                        .child(SharedString::from(err)),
                )
            })
            .child(bottom_bar)
    }
}

/// 某一侧的逐块操作：采纳（`»` / `«`）与忽略（`×`），
/// 或文字版「采纳 / 忽略」。箭头贴近 Result 栏：我方
/// 顺序 `[×][»]`、对方 `[«][×]`。
/// 已决定的按钮呈激活态，再点另一动作可改决定。
fn side_actions(
    region_index: usize,
    side: MergeSide,
    decision: SideDecision,
    style: MergeAcceptStyle,
    colors: &theme::FlintEditColors,
    cx: &mut Context<MergeView>,
) -> Div {
    let (accept_id, ignore_id, accept_tip, ignore_tip, accept_icon) = match side {
        MergeSide::Ours => (
            format!("merge-ours-{region_index}"),
            format!("merge-ignore-ours-{region_index}"),
            tr(
                "Accept ours into result (Alt+Left)",
                "把我方采纳进结果（Alt+Left）",
            ),
            tr(
                "Ignore ours (keep base for this block, Alt+X)",
                "忽略我方（本块保留原文，Alt+X）",
            ),
            FlintIconName::ChevronsRight,
        ),
        MergeSide::Theirs => (
            format!("merge-theirs-{region_index}"),
            format!("merge-ignore-theirs-{region_index}"),
            tr(
                "Accept theirs into result (Alt+Right)",
                "把对方采纳进结果（Alt+Right）",
            ),
            tr(
                "Ignore theirs (keep base for this block, Alt+X)",
                "忽略对方（本块保留原文，Alt+X）",
            ),
            FlintIconName::ChevronsLeft,
        ),
    };
    let accept_button = match style {
        MergeAcceptStyle::Arrows => FlintButton::icon_only(accept_icon),
        MergeAcceptStyle::Text => FlintButton::new(tr("Accept", "采纳")),
    }
    .variant(ButtonVariant::Secondary)
    .size(ButtonSize::Xs)
    .active(decision == SideDecision::Accepted)
    .tooltip(accept_tip)
    .render(colors)
    .id(ElementId::Name(SharedString::from(accept_id)))
    .on_click(cx.listener(move |this, _, _, cx| {
        this.decide_side(region_index, side, true);
        cx.notify();
    }));
    let ignore_button = match style {
        MergeAcceptStyle::Arrows => FlintButton::icon_only(FlintIconName::X),
        MergeAcceptStyle::Text => FlintButton::new(tr("Ignore", "忽略")),
    }
    .variant(ButtonVariant::Ghost)
    .size(ButtonSize::Xs)
    .active(decision == SideDecision::Ignored)
    .tooltip(ignore_tip)
    .render(colors)
    .id(ElementId::Name(SharedString::from(ignore_id)))
    .on_click(cx.listener(move |this, _, _, cx| {
        this.decide_side(region_index, side, false);
        cx.notify();
    }));
    let row = div()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .flex_shrink_0();
    match side {
        MergeSide::Ours => row.child(ignore_button).child(accept_button),
        MergeSide::Theirs => row.child(accept_button).child(ignore_button),
    }
}

/// 渲染一行（区域头或内容行）。
fn render_merge_row(
    row: MergeRow,
    active_region: Option<usize>,
    colors: &theme::FlintEditColors,
    cx: &mut Context<MergeView>,
) -> AnyElement {
    let row_h = px(theme::editor_line_height().max(24.0));
    match row {
        MergeRow::RegionHeader {
            region_index,
            kind,
            conflict_no,
            resolved,
            resolution,
            ours_decision,
            theirs_decision,
        } => {
            let is_active = active_region == Some(region_index);
            let label = region_header_label_for(kind, conflict_no, &resolution);
            let style = merge_accept_style();
            let show_ours = matches!(kind, MergeRegionKind::Conflict | MergeRegionKind::AutoOurs);
            let show_theirs = matches!(
                kind,
                MergeRegionKind::Conflict | MergeRegionKind::AutoTheirs
            );

            let mut left = div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .pl_2()
                        .child(SharedString::from(label)),
                );
            if show_ours {
                left = left.child(side_actions(
                    region_index,
                    MergeSide::Ours,
                    ours_decision,
                    style,
                    colors,
                    cx,
                ));
            }

            let mut center = div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap_1()
                .border_l_1()
                .border_r_1()
                .border_color(colors.border);
            if kind == MergeRegionKind::Conflict {
                center = center
                    .child(
                        FlintButton::new(tr("Keep Both", "两边都留"))
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Xs)
                            .active(matches!(
                                resolution,
                                ConflictResolution::AcceptBoth { .. }
                            ))
                            .tooltip(tr(
                                "Keep both sides, ours first (accept theirs first for the other order)",
                                "两边都留、我方在前（先采纳对方可换顺序）",
                            ))
                            .render(colors)
                            .id(ElementId::Name(SharedString::from(format!(
                                "merge-both-{region_index}"
                            ))))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.apply_region_resolution(
                                    region_index,
                                    ConflictResolution::AcceptBoth { ours_first: true },
                                );
                                cx.notify();
                            })),
                    )
                    .child(
                        FlintButton::new(tr("Edit Result", "编辑结果"))
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Xs)
                            .active(matches!(resolution, ConflictResolution::Custom(_)))
                            .render(colors)
                            .id(ElementId::Name(SharedString::from(format!(
                                "merge-edit-{region_index}"
                            ))))
                            .text_color(colors.accent_text)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.begin_edit_region(region_index, window, cx);
                                cx.notify();
                            })),
                    );
            }

            let mut right = div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_row()
                .items_center()
                .gap_1();
            if show_theirs {
                right = right.child(side_actions(
                    region_index,
                    MergeSide::Theirs,
                    theirs_decision,
                    style,
                    colors,
                    cx,
                ));
            }

            div()
                .flex()
                .flex_row()
                .w_full()
                .h(row_h)
                .bg(region_bg(kind, resolved, colors))
                .border_t_1()
                .border_color(if is_active {
                    colors.accent_text
                } else {
                    colors.border
                })
                .when(is_active, |d| d.border_l_2())
                .text_size(px(theme::editor_font_size()))
                .text_color(if kind == MergeRegionKind::Conflict && !resolved {
                    colors.status_conflicted
                } else {
                    colors.text_muted
                })
                .child(left)
                .child(center)
                .child(right)
                .into_any_element()
        }
        MergeRow::Content {
            region_index,
            ours_line_no,
            result_line_no,
            theirs_line_no,
            ours,
            theirs,
            result,
            kind,
            resolved,
        } => {
            let is_active = active_region == Some(region_index);
            let has_result = result.is_some();
            // 部分解决有 Result 预览，但底色仍按未解决画，避免误以为该块已经处理完。
            let bg = region_bg(kind, resolved, colors);
            let result_fg = if has_result {
                colors.text
            } else {
                colors.text_muted
            };
            let mono = theme::mono_font_family(cx);
            let cell = |line_no: Option<usize>,
                        content: Option<String>,
                        fg: Hsla,
                        bg_override: Option<Hsla>|
             -> Div {
                let row_bg = match content {
                    Some(_) => bg_override.unwrap_or(bg),
                    None => colors.diff_filler_bg,
                };
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .h_full()
                    .overflow_hidden()
                    .bg(row_bg)
                    .font_family(mono)
                    .text_size(px(theme::editor_font_size()))
                    .child(
                        div()
                            .min_w(px(34.))
                            .pr_2()
                            .flex_shrink_0()
                            .text_right()
                            .text_color(colors.text_muted)
                            .child(SharedString::from(
                                line_no.map(|n| n.to_string()).unwrap_or_default(),
                            )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_1()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_color(fg)
                            .child(SharedString::from(content.unwrap_or_default())),
                    )
            };

            let result_bg = (kind == MergeRegionKind::Conflict && resolved && has_result)
                .then_some(colors.merge_resolved_bg);
            div()
                .flex()
                .flex_row()
                .w_full()
                .h(row_h)
                .when(is_active, |d| {
                    d.border_l_2().border_color(colors.accent_text)
                })
                .child(cell(ours_line_no, ours, colors.text, None))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .border_l_1()
                        .border_r_1()
                        .border_color(colors.border)
                        .child(cell(result_line_no, result, result_fg, result_bg)),
                )
                .child(cell(theirs_line_no, theirs, colors.text, None))
                .into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn common(lines: &[&str]) -> MergeRegion {
        let v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
        MergeRegion {
            kind: MergeRegionKind::Common,
            base: v.clone(),
            ours: v.clone(),
            theirs: v,
            resolution: ConflictResolution::Unresolved,
        }
    }

    fn auto_ours(base: &[&str], ours: &[&str]) -> MergeRegion {
        let b: Vec<String> = base.iter().map(|s| s.to_string()).collect();
        MergeRegion {
            kind: MergeRegionKind::AutoOurs,
            base: b.clone(),
            ours: ours.iter().map(|s| s.to_string()).collect(),
            theirs: b,
            resolution: ConflictResolution::Unresolved,
        }
    }

    fn auto_theirs(base: &[&str], theirs: &[&str]) -> MergeRegion {
        let b: Vec<String> = base.iter().map(|s| s.to_string()).collect();
        MergeRegion {
            kind: MergeRegionKind::AutoTheirs,
            base: b.clone(),
            ours: b,
            theirs: theirs.iter().map(|s| s.to_string()).collect(),
            resolution: ConflictResolution::Unresolved,
        }
    }

    fn conflict(ours: &[&str], theirs: &[&str]) -> MergeRegion {
        MergeRegion {
            kind: MergeRegionKind::Conflict,
            base: vec!["x".into()],
            ours: ours.iter().map(|s| s.to_string()).collect(),
            theirs: theirs.iter().map(|s| s.to_string()).collect(),
            resolution: ConflictResolution::Unresolved,
        }
    }

    fn sample() -> MergeFile {
        MergeFile {
            path: "a.rs".into(),
            is_binary: false,
            regions: vec![common(&["a"]), conflict(&["ours"], &["theirs"])],
            ..MergeFile::default()
        }
    }

    #[test]
    fn unresolved_conflict_navigation_jumps_between_conflicts() {
        let mf = MergeFile {
            path: "a.rs".into(),
            is_binary: false,
            regions: vec![
                MergeRegion {
                    kind: MergeRegionKind::Common,
                    base: vec!["a".into()],
                    ours: vec!["a".into()],
                    theirs: vec!["a".into()],
                    resolution: ConflictResolution::AcceptOurs,
                },
                MergeRegion {
                    kind: MergeRegionKind::Conflict,
                    base: vec!["x".into()],
                    ours: vec!["ours".into()],
                    theirs: vec!["theirs".into()],
                    resolution: ConflictResolution::Unresolved,
                },
            ],
            ..MergeFile::default()
        };
        let mut view = MergeView::new();
        view.load(mf);
        assert_eq!(view.unresolved_count(), 1);
        assert!(view.apply_region_resolution(1, ConflictResolution::AcceptOurs));
        assert_eq!(view.unresolved_count(), 0);
        assert_eq!(view.rendered_result().as_deref(), Some("a\nours\n"));
    }

    /// 拍平后的行数必须等于「区域头 + 每区最大侧行数」之和。
    #[test]
    fn flatten_counts_headers_and_pads_shorter_sides() {
        let regions = vec![common(&["a"]), conflict(&["o"], &["t1", "t2"])];
        let rows = flatten_merge_regions(&regions);
        assert_eq!(rows.len(), 5);

        let last = rows.last().unwrap();
        match last {
            MergeRow::Content {
                ours,
                theirs,
                ours_line_no,
                theirs_line_no,
                ..
            } => {
                assert!(ours.is_none(), "ours 侧不足时应为 None");
                assert!(ours_line_no.is_none(), "Filler 不占行号");
                assert_eq!(theirs.as_deref(), Some("t2"));
                assert_eq!(*theirs_line_no, Some(3));
            }
            other => panic!("最后一行应是内容行，实际 {other:?}"),
        }
    }

    /// 未解决的冲突区，Result 栏必须整段为 `None`（不泄露半份结果）。
    #[test]
    fn unresolved_region_has_no_result_rows() {
        let regions = vec![conflict(&["o1", "o2"], &["t1"])];
        let rows = flatten_merge_regions(&regions);
        for row in &rows {
            if let MergeRow::Content {
                result,
                result_line_no,
                ..
            } = row
            {
                assert!(result.is_none(), "未解决区域不应产出 Result 内容");
                assert!(result_line_no.is_none(), "未解决区域不应占用 Result 行号");
            }
        }
    }

    /// 冲突序号必须只对冲突区递增，常见区不占号。
    #[test]
    fn conflict_numbering_skips_common_regions() {
        let regions = vec![
            common(&["a"]),
            conflict(&["o1"], &["t1"]),
            common(&["b"]),
            conflict(&["o2"], &["t2"]),
        ];
        let rows = flatten_merge_regions(&regions);
        let numbers: Vec<Option<usize>> = rows
            .iter()
            .filter_map(|r| match r {
                MergeRow::RegionHeader { conflict_no, .. } => Some(*conflict_no),
                _ => None,
            })
            .collect();
        assert_eq!(numbers, vec![None, Some(1), None, Some(2)]);
    }

    /// 全部采纳我方 / 对方。
    #[test]
    fn accept_all_resolves_every_conflict() {
        let mut view = MergeView::new();
        view.load(MergeFile {
            path: "f.rs".into(),
            is_binary: false,
            regions: vec![conflict(&["o1"], &["t1"]), conflict(&["o2"], &["t2"])],
            ..MergeFile::default()
        });
        assert_eq!(view.unresolved_count(), 2);
        assert!(view.accept_all(false));
        assert_eq!(view.unresolved_count(), 0);
        assert_eq!(view.rendered_result().as_deref(), Some("t1\nt2\n"));
    }

    /// 未全部解决时不能产出写回事件——这是防止半成品落盘的关键闸门。
    #[test]
    fn finish_is_blocked_while_conflicts_remain() {
        let mut view = MergeView::new();
        view.load(sample());
        assert!(!view.can_apply());
        assert!(
            view.finish().is_none(),
            "仍有未解决冲突时不得产出 Resolve 事件"
        );
        view.apply_region_resolution(1, ConflictResolution::AcceptTheirs);
        assert!(view.can_apply());
        assert!(view.finish().is_some(), "全部解决后应可写回");
    }

    /// Common 区不可被「解决」，避免调用方误用。
    #[test]
    fn common_region_rejects_resolution() {
        let mut view = MergeView::new();
        view.load(sample());
        assert!(!view.apply_region_resolution(0, ConflictResolution::AcceptTheirs));
    }

    /// 越界区域号不 panic。
    #[test]
    fn out_of_range_region_is_ignored() {
        let mut view = MergeView::new();
        view.load(sample());
        assert!(!view.apply_region_resolution(99, ConflictResolution::AcceptOurs));
    }

    /// 二进制冲突：只能整文件二选一，且 `finish()` 不适用。
    #[test]
    fn binary_conflict_uses_two_way_choice() {
        let mut view = MergeView::new();
        view.load(MergeFile {
            path: "logo.png".into(),
            is_binary: true,
            regions: vec![],
            ..MergeFile::default()
        });
        assert!(view.is_binary());
        assert!(!view.can_apply());
        assert!(view.finish().is_none(), "二进制不应走文本写回路径");
        match view.resolve_binary(true) {
            Some(MergeViewEvent::ResolveBinary { path, accept_ours }) => {
                assert_eq!(path, "logo.png");
                assert!(accept_ours);
            }
            other => panic!("应产出 ResolveBinary，实际 {other:?}"),
        }
    }

    /// 非二进制文件不能误用二选一。
    #[test]
    fn binary_resolution_rejected_for_text_file() {
        let mut view = MergeView::new();
        view.load(sample());
        assert!(view.resolve_binary(true).is_none());
    }

    /// 「下一处 / 上一处未解决」必须跳过已解决项，并在两端绕回。
    #[test]
    fn next_and_prev_unresolved_wrap_around() {
        let mut view = MergeView::new();
        view.load(MergeFile {
            path: "f.rs".into(),
            is_binary: false,
            regions: vec![conflict(&["a"], &["b"]), conflict(&["c"], &["d"])],
            ..MergeFile::default()
        });
        // load 后激活首处冲突，首按「下一处」直达第二处，不停在当前处。
        assert_eq!(view.next_unresolved(), Some(1));
        assert_eq!(view.next_unresolved(), Some(0));
        // 从 0 向前绕回 1。
        assert_eq!(view.prev_unresolved(), Some(1));
        assert_eq!(view.prev_unresolved(), Some(0));

        view.apply_region_resolution(0, ConflictResolution::AcceptOurs);
        assert_eq!(view.next_unresolved(), Some(1));
        assert_eq!(view.prev_unresolved(), Some(1));
    }

    /// 全部解决后没有「下一处 / 上一处」。
    #[test]
    fn navigation_returns_none_when_all_resolved() {
        let mut view = MergeView::new();
        view.load(sample());
        view.accept_all(true);
        assert_eq!(view.next_unresolved(), None);
        assert_eq!(view.prev_unresolved(), None);
    }

    /// 重复设置同一解决方式不算变化（避免界面无效重绘）。
    #[test]
    fn repeated_resolution_reports_no_change() {
        let mut view = MergeView::new();
        view.load(sample());
        assert!(view.apply_region_resolution(1, ConflictResolution::AcceptOurs));
        assert!(!view.apply_region_resolution(1, ConflictResolution::AcceptOurs));
    }

    /// 「两边都留」的顺序必须可控。
    #[test]
    fn accept_both_orders_are_respected() {
        let mut view = MergeView::new();
        view.load(MergeFile {
            path: "f.rs".into(),
            is_binary: false,
            regions: vec![conflict(&["ours"], &["theirs"])],
            ..MergeFile::default()
        });
        assert!(
            view.apply_region_resolution(0, ConflictResolution::AcceptBoth { ours_first: false })
        );
        assert_eq!(view.rendered_result().as_deref(), Some("theirs\nours\n"));
    }

    #[test]
    fn empty_view_has_no_state() {
        let view = MergeView::new();
        assert_eq!(view.unresolved_count(), 0);
        assert_eq!(view.total_changes(), 0);
        assert_eq!(view.total_conflicts(), 0);
        assert!(!view.can_apply());
        assert!(!view.can_undo());
        assert!(view.rendered_result().is_none());
        assert!(view.finish().is_none());
        assert!(!view.is_binary());
    }

    /// 区域头文案必须把「未解决」明确写出来——这是用户判断能否提交的依据。
    #[test]
    fn region_header_labels_distinguish_states() {
        assert!(
            region_header_label(MergeRegionKind::Conflict, Some(3), false).contains("unresolved")
        );
        assert!(
            region_header_label(MergeRegionKind::Conflict, Some(3), true).contains("(resolved)")
        );
        assert!(!region_header_label(MergeRegionKind::AutoOurs, None, true).contains("Conflict"));
        assert!(region_header_label_for(
            MergeRegionKind::Conflict,
            Some(2),
            &ConflictResolution::Custom("edited".into())
        )
        .contains("custom"));
    }

    #[test]
    fn fail_saving_clears_saving_and_records_error() {
        let mut view = MergeView::new();
        view.load(sample());
        view.saving = true;
        view.fail_saving("写入失败".to_string());
        assert!(!view.saving);
        assert_eq!(view.error.as_deref(), Some("写入失败"));
    }

    /// 逐侧决定：采纳一侧只是部分解决、不能写回；
    /// 忽略另一侧后才解决。区域头须标明部分解决。
    #[test]
    fn decide_side_partial_blocks_finish_until_both_sides_decided() {
        let mut view = MergeView::new();
        view.load(sample());
        assert!(view.decide_side(1, MergeSide::Ours, true));
        assert_eq!(view.unresolved_count(), 1);
        assert!(!view.can_apply());
        assert!(view.finish().is_none(), "部分解决不得写回");
        let content = view
            .rows
            .iter()
            .find_map(|r| match r {
                MergeRow::Content {
                    region_index: 1,
                    result,
                    resolved,
                    ..
                } => Some((result.clone(), *resolved)),
                _ => None,
            })
            .expect("应有冲突内容行");
        assert_eq!(content, (Some("ours".to_string()), false));
        let header_label = view
            .rows
            .iter()
            .find_map(|r| match r {
                MergeRow::RegionHeader {
                    kind,
                    conflict_no,
                    resolution,
                    ..
                } if *kind == MergeRegionKind::Conflict => {
                    Some(region_header_label_for(*kind, *conflict_no, resolution))
                }
                _ => None,
            })
            .expect("应有冲突区域头");
        assert!(header_label.contains("partial"), "{header_label}");
        assert!(view.decide_side(1, MergeSide::Theirs, false));
        assert_eq!(view.unresolved_count(), 0);
        assert_eq!(view.rendered_result().as_deref(), Some("a\nours\n"));
        assert!(view.finish().is_some());
    }

    /// 两侧都忽略保留 Base；先采纳对方再采纳我方则对方在前。
    #[test]
    fn ignore_both_sides_keeps_base_and_click_order_orders_both() {
        let mut view = MergeView::new();
        view.load(sample());
        assert!(view.decide_side(1, MergeSide::Ours, false));
        assert!(view.finish().is_none());
        assert!(view.decide_side(1, MergeSide::Theirs, false));
        assert_eq!(view.rendered_result().as_deref(), Some("a\nx\n"));

        let mut view = MergeView::new();
        view.load(sample());
        assert!(view.decide_side(1, MergeSide::Theirs, true));
        assert!(view.decide_side(1, MergeSide::Ours, true));
        assert_eq!(view.rendered_result().as_deref(), Some("a\ntheirs\nours\n"));
    }

    /// 自动区忽略改动侧保留 Base；全部采纳能翻转已忽略的冲突。
    #[test]
    fn ignore_auto_region_and_accept_all_flips_ignored() {
        let auto = auto_ours(&["b"], &["x"]);
        let mut view = MergeView::new();
        view.load(MergeFile {
            path: "f.rs".into(),
            is_binary: false,
            regions: vec![auto, conflict(&["ours"], &["theirs"])],
            ..MergeFile::default()
        });
        assert!(!view.decide_side(0, MergeSide::Theirs, true));
        assert!(view.decide_side(0, MergeSide::Ours, false));
        assert!(view.decide_side(1, MergeSide::Ours, false));
        assert!(view.decide_side(1, MergeSide::Theirs, false));
        assert_eq!(view.rendered_result().as_deref(), Some("b\nx\n"));
        assert!(view.accept_all(true));
        assert_eq!(view.rendered_result().as_deref(), Some("b\nours\n"));
    }

    #[test]
    fn accept_both_preserves_all_resolved_result_lines_without_truncation() {
        let mut view = MergeView::new();
        view.load(MergeFile {
            path: "f.rs".into(),
            is_binary: false,
            regions: vec![conflict(&["o1", "o2"], &["t1", "t2", "t3"])],
            ..MergeFile::default()
        });
        assert!(
            view.apply_region_resolution(0, ConflictResolution::AcceptBoth { ours_first: true })
        );
        let result_rows: Vec<String> = view
            .rows
            .iter()
            .filter_map(|r| match r {
                MergeRow::Content {
                    result: Some(s), ..
                } => Some(s.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(result_rows, vec!["o1", "o2", "t1", "t2", "t3"]);
    }

    /// 批量应用非冲突单边改动（Left / Right / All）不碰冲突区且支持撤销。
    #[test]
    fn apply_non_conflicting_left_right_all_and_undo() {
        let mut view = MergeView::new();
        view.load(MergeFile {
            path: "f.rs".into(),
            is_binary: false,
            regions: vec![
                common(&["ctx"]),
                auto_ours(&["b1"], &["left1"]),
                auto_theirs(&["b2"], &["right1"]),
                conflict(&["o"], &["t"]),
            ],
            ..MergeFile::default()
        });
        assert_eq!(view.total_changes(), 3);
        assert_eq!(view.total_conflicts(), 1);
        assert_eq!(view.unresolved_count(), 1);

        // 先忽略两个自动区，验证 Left / Right / All 能按范围恢复采纳。
        assert!(view.decide_side(1, MergeSide::Ours, false));
        assert!(view.decide_side(2, MergeSide::Theirs, false));

        assert!(view.apply_non_conflicting(NonConflictingTarget::Left));
        assert_eq!(
            view.file.as_ref().unwrap().regions[1].resolution,
            ConflictResolution::AcceptOurs
        );
        assert_eq!(
            view.file.as_ref().unwrap().regions[2].resolution,
            ConflictResolution::Ignore
        );
        assert_eq!(view.unresolved_count(), 1);

        assert!(view.apply_non_conflicting(NonConflictingTarget::Right));
        assert_eq!(
            view.file.as_ref().unwrap().regions[2].resolution,
            ConflictResolution::AcceptTheirs
        );
        assert_eq!(view.unresolved_count(), 1);

        // 撤销 Right 后恢复 Ignore。
        assert!(view.undo());
        assert_eq!(
            view.file.as_ref().unwrap().regions[2].resolution,
            ConflictResolution::Ignore
        );

        // All 应用剩余自动区，冲突区仍保持未解决。
        assert!(view.apply_non_conflicting(NonConflictingTarget::All));
        assert_eq!(
            view.file.as_ref().unwrap().regions[2].resolution,
            ConflictResolution::AcceptTheirs
        );
        assert_eq!(view.unresolved_count(), 1);
    }

    /// 逐块 accept / ignore / switch / undo 状态机与脏状态关闭确认。
    #[test]
    fn per_block_switch_undo_and_close_confirmation() {
        let mut view = MergeView::new();
        view.load(sample());
        assert!(!view.is_dirty());
        assert_eq!(view.request_close(), Some(MergeViewEvent::Close));

        // 采纳左侧 -> 忽略左侧（切换）-> 撤销回采纳左侧 -> 撤销回未解决。
        assert!(view.decide_side(1, MergeSide::Ours, true));
        assert!(view.is_dirty());
        assert!(view.can_undo());
        assert_eq!(view.request_close(), None);
        assert!(view.is_confirming_close());
        view.cancel_close();
        assert!(!view.is_confirming_close());

        assert!(view.decide_side(1, MergeSide::Ours, false));
        assert!(view.undo());
        assert_eq!(
            view.file.as_ref().unwrap().regions[1].side_decision(MergeSide::Ours),
            SideDecision::Accepted
        );
        assert!(view.undo());
        assert_eq!(
            view.file.as_ref().unwrap().regions[1].resolution,
            ConflictResolution::Unresolved
        );
        assert!(!view.can_undo());
        assert!(!view.is_dirty());
    }

    /// 手工自定义 Result 编辑直接将冲突标记为已解决并可写回。
    #[test]
    fn custom_resolution_marks_conflict_resolved() {
        let mut view = MergeView::new();
        view.load(sample());
        assert!(!view.can_apply());
        assert!(view.apply_region_resolution(1, ConflictResolution::Custom("merged".into())));
        assert_eq!(view.unresolved_count(), 0);
        assert!(view.can_apply());
        assert_eq!(view.rendered_result().as_deref(), Some("a\nmerged\n"));
        assert!(view.undo());
        assert_eq!(view.unresolved_count(), 1);
        assert!(!view.can_apply());
    }

    /// 整文件 Accept Left 必须压入撤销栈，撤销后恢复先前状态。
    #[test]
    fn accept_all_is_undoable() {
        let mut view = MergeView::new();
        view.load(MergeFile {
            path: "f.rs".into(),
            is_binary: false,
            regions: vec![conflict(&["o1"], &["t1"]), conflict(&["o2"], &["t2"])],
            ..MergeFile::default()
        });
        assert_eq!(view.unresolved_count(), 2);
        assert!(view.accept_all(true));
        assert_eq!(view.unresolved_count(), 0);
        assert!(view.can_undo());
        assert_eq!(
            view.rendered_result().as_deref(),
            Some(
                "o1
o2
"
            )
        );

        assert!(view.undo());
        assert_eq!(view.unresolved_count(), 2);
        assert!(!view.can_apply());
        assert!(view.rendered_result().is_none());
    }

    /// 纯逻辑快捷键分发：内联编辑激活时除 Escape 外全部抑制。
    #[test]
    fn resolve_merge_shortcut_dispatches_and_respects_inline_editing() {
        assert_eq!(
            resolve_merge_shortcut("left", false, true, false, false),
            Some(MergeShortcutAction::AcceptLeft)
        );
        assert_eq!(
            resolve_merge_shortcut("right", false, true, false, false),
            Some(MergeShortcutAction::AcceptRight)
        );
        assert_eq!(
            resolve_merge_shortcut("x", false, true, false, false),
            Some(MergeShortcutAction::IgnoreActive)
        );
        assert_eq!(
            resolve_merge_shortcut("up", false, true, false, false),
            Some(MergeShortcutAction::PrevUnresolved)
        );
        assert_eq!(
            resolve_merge_shortcut("down", false, true, false, false),
            Some(MergeShortcutAction::NextUnresolved)
        );
        assert_eq!(
            resolve_merge_shortcut("f7", false, false, false, false),
            Some(MergeShortcutAction::NextUnresolved)
        );
        assert_eq!(
            resolve_merge_shortcut("f7", false, false, true, false),
            Some(MergeShortcutAction::PrevUnresolved)
        );
        assert_eq!(
            resolve_merge_shortcut("z", true, false, false, false),
            Some(MergeShortcutAction::Undo)
        );
        assert_eq!(
            resolve_merge_shortcut("s", true, false, false, false),
            Some(MergeShortcutAction::Apply)
        );
        // Inline editing suppresses all shortcuts except Escape.
        assert_eq!(
            resolve_merge_shortcut("left", false, true, false, true),
            None
        );
        assert_eq!(
            resolve_merge_shortcut("right", false, true, false, true),
            None
        );
        assert_eq!(resolve_merge_shortcut("x", false, true, false, true), None);
        assert_eq!(resolve_merge_shortcut("z", true, false, false, true), None);
        assert_eq!(resolve_merge_shortcut("s", true, false, false, true), None);
        assert_eq!(
            resolve_merge_shortcut("escape", false, false, false, true),
            Some(MergeShortcutAction::Escape)
        );
    }

    /// 存在未解决冲突时 Apply 禁用；脏草稿关闭进入丢弃确认态。
    #[test]
    fn close_confirmation_and_apply_gating_with_unresolved_draft() {
        let mut view = MergeView::new();
        view.load(sample());
        assert!(!view.can_apply());
        assert!(view.decide_side(1, MergeSide::Ours, true));
        assert_eq!(view.unresolved_count(), 1);
        assert!(!view.can_apply());
        assert_eq!(view.request_close(), None);
        assert!(view.is_confirming_close());
        // 再次确认后才发出 Close。
        assert_eq!(view.request_close(), Some(MergeViewEvent::Close));
        assert!(!view.is_confirming_close());
    }
}
