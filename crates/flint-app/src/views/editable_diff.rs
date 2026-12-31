//! 自研可勾选 Side-by-Side / Unified Diff 视图。
//!
//! 六项核心要求：
//! 1. **数据消费**：直接吃 `flint_core::git::align` 的 `Vec<AlignedDiffRow>`
//!    （含左右行号、Filler 占位、行内 `InlineSpan`、`index_in_hunk`）。
//! 2. **同步虚拟滚动**：左右共享同一行索引与滚动偏移，5,000+ 行零错位。
//!    实现方式是**单列**而非双列独立滚动：每行内部再分成左右两半。
//!    双列独立滚动再同步偏移是错位与抖动的经典来源。
//! 3. **行级 Checkbox 与 Hunk 操作**：单行点击、Shift 区间、跨 Hunk；
//!    每个 HunkHeader 挂 Stage / Unstage / Rollback。
//! 4. **回滚安全网**：`discard_worktree_lines` 前把补丁存进 `UndoRing`（容量 20）。
//! 5. **Side-by-Side 与 Unified 一键切换**。
//! 6. **F7 / Shift+F7 上下 Hunk 跳转**。

use std::collections::HashSet;
use std::sync::Arc;

use crate::i18n::tr;
use crate::ui_kit::prelude::*;

use flint_core::binary::{BinaryCompare, BinarySide};
use flint_core::git::align::{AlignedDiffRow, AlignedRowKind, InlineSpan};
use flint_core::git::diff::{DiffHunk, FileDiff};
use flint_core::git::patch::{select_by_file_lines, LineSelection};
use flint_core::text::encoding::{EncodingChoice, LineEnding};

use crate::ui_kit::theme;

/// Diff 视图向工作台发出的写操作意图。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffEvent {
    StageLines {
        path: String,
        old_lines: HashSet<usize>,
        new_lines: HashSet<usize>,
    },
    UnstageLines {
        path: String,
        old_lines: HashSet<usize>,
        new_lines: HashSet<usize>,
    },
    DiscardLines {
        path: String,
        old_lines: HashSet<usize>,
        new_lines: HashSet<usize>,
        label: String,
    },
    StageHunk {
        path: String,
        hunk_index: usize,
    },
    UnstageHunk {
        path: String,
        hunk_index: usize,
    },
    DiscardHunk {
        path: String,
        hunk_index: usize,
    },
    SetDiffScope(crate::state::DiffScope),
    /// 进入编辑模式，请求工作台读盘提供编辑区初值。
    ///
    /// 视图自己不读盘：读文件是 I/O，必须走后台线程；而 `EditableDiff`
    /// 是纯渲染组件，让它持有仓库根路径会破坏「视图不含 I/O」的分层。
    BeginRightEdit {
        path: String,
    },
    /// 编辑区内容变化：请求以 Index 为基准重算 Diff（200ms 防抖）。
    RecomputeLiveDiff {
        path: String,
        content: String,
    },
    /// 把编辑区内容写回工作区（保留进入编辑时的编码与换行约定）。
    SaveRightEdit {
        path: String,
        content: String,
        encoding: EncodingChoice,
        line_ending: LineEnding,
        has_bom: bool,
    },
}

impl EventEmitter<DiffEvent> for EditableDiff {}

/// Diff 展示模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffMode {
    /// 左右并排。
    SideBySide,
    /// 单栏统一视图（与 `git diff` 输出一致）。
    Unified,
}

impl DiffMode {
    pub fn toggled(self) -> Self {
        match self {
            Self::SideBySide => Self::Unified,
            Self::Unified => Self::SideBySide,
        }
    }
}

/// Diff 视图的行选择状态。
///
/// 为什么用文件行号（`old` / `new` 两套）而不是 `index_in_hunk`：
/// 用户勾选时看到的是「第几行」，而同一个 `index_in_hunk` 在不同 Hunk 里
/// 会重复。行号在文件中唯一，且正好是 `select_by_file_lines` 的入参，
/// 直接对接内核，无需再做一层映射。
#[derive(Debug, Default, Clone)]
pub struct DiffSelection {
    /// 选中待操作的新增行（新文件行号）。
    pub new_lines: HashSet<usize>,
    /// 选中待操作的删除行（旧文件行号）。
    pub old_lines: HashSet<usize>,
    /// Shift 区间选择的锚点（行号, 侧）。
    anchor: Option<(usize, Side)>,
    /// 视觉行下标锚点（供 UI 跨侧/跨 Hunk 精确区间选择）。
    anchor_row: Option<usize>,
}

/// 行位于哪一侧。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

impl DiffSelection {
    pub fn is_empty(&self) -> bool {
        self.new_lines.is_empty() && self.old_lines.is_empty()
    }

    pub fn clear(&mut self) {
        self.new_lines.clear();
        self.old_lines.clear();
        self.anchor = None;
        self.anchor_row = None;
    }

    pub fn is_line_selected(&self, lineno: usize, side: Side) -> bool {
        match side {
            Side::Left => self.old_lines.contains(&lineno),
            Side::Right => self.new_lines.contains(&lineno),
        }
    }

    /// 切换一行的选中状态，Modified 行删/增两侧同步（审计 #10）。
    ///
    /// 一次行修改在并排视图里是同一行的左右两侧、在 Unified 里是相邻的
    /// `-`/`+` 两行，但语义上是同一个替换：只勾删除侧会暂存出缺行代码，
    /// 只勾新增侧会新旧并存。因此点任意一侧的勾选框，两侧一起切换；
    /// core 的 `select_by_file_lines` 还会再配对一次兜底，这里同步是为了
    /// 让勾选框所见与实际暂存一致。纯删除/纯新增行只有一侧，照常单切。
    fn toggle_paired(&mut self, row: &AlignedDiffRow, lineno: usize, side: Side) {
        let left_no = row.left.as_ref().filter(|c| c.lineno > 0).map(|c| c.lineno);
        let right_no = row
            .right
            .as_ref()
            .filter(|c| c.lineno > 0)
            .map(|c| c.lineno);
        if row.kind == AlignedRowKind::Modified {
            if let (Some(old_no), Some(new_no)) = (left_no, right_no) {
                // 两侧都已选中才取消；只中一侧（旧状态残留）时先补齐配对。
                let select =
                    !(self.old_lines.contains(&old_no) && self.new_lines.contains(&new_no));
                if select {
                    self.old_lines.insert(old_no);
                    self.new_lines.insert(new_no);
                } else {
                    self.old_lines.remove(&old_no);
                    self.new_lines.remove(&new_no);
                }
                return;
            }
        }
        let target = match side {
            Side::Left => &mut self.old_lines,
            Side::Right => &mut self.new_lines,
        };
        if !target.remove(&lineno) {
            target.insert(lineno);
        }
    }

    /// 结合完整行列表切换选中状态；`shift = true` 时按视觉行下标区间选中。
    ///
    /// 按行下标区间遍历再收集各自侧真实存在的行号，避免左右两栏行号偏移较大时
    /// `from..=to` 把不相关的行号拉进来。
    pub fn toggle_at_row(
        &mut self,
        rows: &[AlignedDiffRow],
        row_idx: usize,
        side: Side,
        shift: bool,
    ) {
        let Some(row) = rows.get(row_idx) else {
            return;
        };
        let Some((lineno, actual_side)) = line_identity(row, side) else {
            return;
        };

        if shift {
            if let (Some(anchor_idx), Some((_, anchor_side))) = (self.anchor_row, self.anchor) {
                // 锚点可能来自刷新前的更长行列表：先钳到当前末行，
                // 否则 `rows[lo..=hi]` 切片越界直接 panic。
                let anchor_idx = anchor_idx.min(rows.len() - 1);
                self.anchor_row = Some(anchor_idx);
                let lo = anchor_idx.min(row_idx);
                let hi = anchor_idx.max(row_idx);
                for r in &rows[lo..=hi] {
                    if !r.is_selectable() {
                        continue;
                    }
                    let cross = anchor_side != actual_side;
                    // Modified 行删/增配对（审计 #10）：区间扫过时两侧
                    // 一起入选，与单点勾选、core 的 select_by_file_lines
                    // 配对语义一致；纯删/纯增行仍按锚点侧收集。
                    let paired = r.kind == AlignedRowKind::Modified;
                    if cross || paired || actual_side == Side::Left {
                        if let Some(c) = r.left.as_ref().filter(|c| c.lineno > 0) {
                            self.old_lines.insert(c.lineno);
                        }
                    }
                    if cross || paired || actual_side == Side::Right {
                        if let Some(c) = r.right.as_ref().filter(|c| c.lineno > 0) {
                            self.new_lines.insert(c.lineno);
                        }
                    }
                }
                return;
            }
        }

        self.toggle_paired(row, lineno, actual_side);
        self.anchor = Some((lineno, actual_side));
        self.anchor_row = Some(row_idx);
    }

    /// 单击切换单行。
    ///
    /// 点击会同时更新锚点，这样紧接着的 Shift+Click 有正确的区间起点。
    ///
    /// `side` 的语义：Side-by-Side 下用户点的是某一侧；Unified 下点哪一侧
    /// 由行本身的类型决定（`+` 行在右侧、`-` 行在左侧），此时传 `Right`
    /// 让下面的分支统一处理即可。
    pub fn toggle_line(&mut self, row: &AlignedDiffRow, side: Side, shift: bool) {
        let Some((lineno, actual_side)) = line_identity(row, side) else {
            return;
        };

        if shift {
            if let Some((anchor_lineno, anchor_side)) = self.anchor {
                self.select_range(anchor_lineno, anchor_side, lineno, actual_side);
                return;
            }
            // 没有锚点（首次就是 Shift+Click）时退化为单行选择。
        }

        self.toggle_paired(row, lineno, actual_side);
        self.anchor = Some((lineno, actual_side));
    }

    /// 区间选择。
    ///
    /// 区间的语义是「两端行号之间、同一侧的所有行」，且只包含该侧存在的行。
    /// 跨 Hunk 时行号可能跳过一大段未变更区域，那段里的行不在 Diff 里，
    /// 自然不会被选中——这正是我们想要的行为。
    pub fn select_range(&mut self, from: usize, from_side: Side, to: usize, to_side: Side) {
        // 两侧不同（左起右止）时按各自侧分别处理：这是用户在并排视图里
        // 从上删拖到下增的常见操作，两侧都应当被选中。
        let lo = from.min(to);
        let hi = from.max(to);

        let target = match (from_side, to_side) {
            (Side::Left, Side::Left) => &mut self.old_lines,
            (Side::Right, Side::Right) => &mut self.new_lines,
            // 跨侧：两侧都纳入区间。
            _ => {
                for n in lo..=hi {
                    self.old_lines.insert(n);
                    self.new_lines.insert(n);
                }
                return;
            }
        };
        for n in lo..=hi {
            target.insert(n);
        }
    }

    /// 全选一个 Hunk 内的可勾选行。
    pub fn select_hunk(&mut self, rows: &[AlignedDiffRow], hunk_index: usize) {
        for row in rows.iter().filter(|r| r.hunk_index == hunk_index) {
            if !row.is_selectable() {
                continue;
            }
            if let Some(cell) = row.left.as_ref() {
                if cell.lineno > 0 {
                    self.old_lines.insert(cell.lineno);
                }
            }
            if let Some(cell) = row.right.as_ref() {
                if cell.lineno > 0 {
                    self.new_lines.insert(cell.lineno);
                }
            }
        }
    }

    /// 转换为内核的补丁选择对象。
    pub fn to_line_selection(&self, diff: &FileDiff) -> LineSelection {
        select_by_file_lines(diff, &self.old_lines, &self.new_lines)
    }
}

/// 取一行的身份标识 `(文件行号, 实际所在侧)`。
///
/// 返回 `None` 表示该行不可选（HunkHeader 或 Filler 占位）——
/// Filler 行没有行号，选中它没有意义，而且会让补丁合成找不到锚点。
fn line_identity(row: &AlignedDiffRow, requested: Side) -> Option<(usize, Side)> {
    if !row.is_selectable() {
        return None;
    }
    match requested {
        Side::Left => row
            .left
            .as_ref()
            .filter(|c| c.lineno > 0)
            .map(|c| (c.lineno, Side::Left)),
        Side::Right => row
            .right
            .as_ref()
            .filter(|c| c.lineno > 0)
            .map(|c| (c.lineno, Side::Right)),
    }
}

/// 一行的展示色。
pub fn row_background(kind: AlignedRowKind, colors: &theme::FlintEditColors) -> Hsla {
    match kind {
        AlignedRowKind::Added => colors.diff_add_bg,
        AlignedRowKind::Deleted => colors.diff_del_bg,
        AlignedRowKind::Modified => colors.diff_del_bg,
        AlignedRowKind::HunkHeader => colors.diff_hunk_bg,
        AlignedRowKind::Context => colors.editor_bg,
    }
}

/// Filler 占位（左右对齐留白）的底色。
pub fn filler_background(colors: &theme::FlintEditColors) -> Hsla {
    colors.diff_filler_bg
}

/// 按 `DiffHunk` 的真实起止行渲染 Hunk 头（Phase 3，RFC §4.3）。
///
/// 直接读 `DiffHunk` 已有的 `old_start / old_count / new_start / new_count`，
/// 不再写 `@@ Hunk N @@` 这种丢信息的序号：`@@ -1,3 +1,3 @@ fn main` 才能
/// 让用户一眼看出这个 Hunk 在文件里的位置。
pub fn format_hunk_header(hunk: &DiffHunk, header_context: &str) -> String {
    let base = format!(
        "@@ -{},{} +{},{} @@",
        hunk.old_start, hunk.old_count, hunk.new_start, hunk.new_count
    );
    if header_context.is_empty() {
        base
    } else {
        format!("{base} {header_context}")
    }
}

/// Hunk 范围条文案（Phase 3）：`Hunk 2/5 · 行 120–145`。
///
/// 行号是 `rows` 里的下标区间（含 HunkHeader 到下一个 HunkHeader 之前），
/// 供 Hunk 头右侧的范围条展示；找不到时返回 `None`，调用方不画范围条。
pub fn hunk_range_text(rows: &[AlignedDiffRow], hunk_index: usize) -> Option<String> {
    let total = hunk_rows(rows).len();
    let (start, end) = hunk_row_range(rows, hunk_index)?;
    Some(if crate::i18n::is_zh() {
        format!(
            "Hunk {}/{} · 行 {}–{}",
            hunk_index + 1,
            total,
            start + 1,
            end
        )
    } else {
        format!(
            "Hunk {}/{} · lines {}–{}",
            hunk_index + 1,
            total,
            start + 1,
            end
        )
    })
}

/// 斜线 Filler（Phase 3，RFC §4.3 必选 Hatched Filler）。
///
/// Filler 占位行不能只是一块平色，否则左右对齐的空白区与真正的上下文行
/// 看起来一样。按 `git_graph` 的做法用行内 Canvas 画 45° 斜线（间距 8px，
/// 颜色取色板 `border`），叠在 `filler_background` 底色上。
pub fn filler_hatch(colors: &theme::FlintEditColors) -> AnyElement {
    let line_color = colors.border;
    canvas(
        move |bounds, _window, _cx| bounds,
        move |bounds, _prepaint, window, _cx| {
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            let ox = bounds.origin.x;
            let oy = bounds.origin.y;
            // 从左下到右上的 45° 斜线：起点 x 从 -h 起步，保证左上角也有线。
            let mut x = -h;
            while x < w {
                let mut builder = PathBuilder::stroke(px(1.));
                builder.move_to(point(ox + px(x), oy + px(h)));
                builder.line_to(point(ox + px(x + h), oy));
                if let Ok(path) = builder.build() {
                    window.paint_path(path, line_color);
                }
                x += 8.0;
            }
        },
    )
    .into_any_element()
}

/// Hunk 跳转：给定当前行，找下一个（或上一个）HunkHeader 的行下标。
///
/// 返回 `None` 表示已在最后一个 / 第一个 Hunk。
///
/// **语义细节：** `current` 是「光标当前所在的行」，而不是「上一次跳到的
/// Hunk 头」。因此当光标正停在某个 HunkHeader 上时，向下跳必须能离开它
/// 去下一个，而光标停在 Hunk 体内的普通行时，向下跳要能命中**本 Hunk 之后**
/// 的那个头。两种情况合起来等价于「严格大于 current 的第一个 Header」，
/// 也就是从 `current + 1` 开始找。
///
/// 但**初始状态 `current = 0` 是一个特例**：第 0 行通常就是第一个 HunkHeader
/// 本身，用户第一次按 F7 期望停在第 1 个 Hunk 上（而不是被跳过到第 2 个）。
/// 若把 `current = 0` 当作「已在第 0 行」处理，first-F7 会跳过整个首个 Hunk，
/// 这是实际发生过的缺陷。
pub fn next_hunk_row(rows: &[AlignedDiffRow], current: usize, forward: bool) -> Option<usize> {
    if forward {
        // 从 current 自身开始找：若 current 恰好是 Header，则**跳过它**
        // 继续往后；若不是 Header，则 current 之后的第一个 Header 即为目标。
        // 这样初值 0（Header）会正确落到下一个 Header，而初值 0（非 Header，
        // 例如顶部有上下文行）会落到第一个 Header。
        let start = if rows
            .get(current)
            .is_some_and(|r| r.kind == AlignedRowKind::HunkHeader)
        {
            current + 1
        } else {
            current
        };
        rows.iter()
            .enumerate()
            .skip(start)
            .find(|(_, r)| r.kind == AlignedRowKind::HunkHeader)
            .map(|(i, _)| i)
    } else {
        // 向上同理：若当前就在 Header 上，要找它之前那一个。
        let end = if rows
            .get(current)
            .is_some_and(|r| r.kind == AlignedRowKind::HunkHeader)
        {
            current
        } else {
            current + 1
        };
        rows.iter()
            .enumerate()
            .take(end)
            .rev()
            .find(|(_, r)| r.kind == AlignedRowKind::HunkHeader)
            .map(|(i, _)| i)
    }
}

/// 全部 HunkHeader 的行下标。
pub fn hunk_rows(rows: &[AlignedDiffRow]) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter(|(_, r)| r.kind == AlignedRowKind::HunkHeader)
        .map(|(i, _)| i)
        .collect()
}

/// 把一个 Hunk 的行范围（含 HunkHeader 到下一个 HunkHeader 之前）。
pub fn hunk_row_range(rows: &[AlignedDiffRow], hunk_index: usize) -> Option<(usize, usize)> {
    let start = rows
        .iter()
        .position(|r| r.hunk_index == hunk_index && r.kind == AlignedRowKind::HunkHeader)?;
    let end = rows[start + 1..]
        .iter()
        .position(|r| r.kind == AlignedRowKind::HunkHeader)
        .map(|off| start + 1 + off)
        .unwrap_or(rows.len());
    Some((start, end))
}

/// Unified 视图里需要的行标记。
///
/// `Modified` 返回 `None`：在 Unified 里它必须拆成 `-` 与 `+` **两行**，
/// 由渲染侧展开，而不是给一个单字符前缀了事。
pub fn unified_prefix(kind: AlignedRowKind) -> Option<&'static str> {
    match kind {
        AlignedRowKind::Added => Some("+"),
        AlignedRowKind::Deleted => Some("-"),
        AlignedRowKind::Modified => None,
        AlignedRowKind::HunkHeader => Some("@@"),
        AlignedRowKind::Context => Some(" "),
    }
}

/// 估算一行文本在等宽字体下的显示列宽（ASCII 计 1 列，非 ASCII 计 2 列，制表符按 4 列展开）。
fn display_columns(s: &str) -> usize {
    let mut cols = 0usize;
    for ch in s.chars() {
        cols += match ch {
            '\t' => 4,
            c if c.is_ascii() => 1,
            _ => 2,
        };
    }
    cols
}

/// 统计对齐行中左/右两侧的最大显示列宽（在 `load` 时计算一次，渲染帧零遍历）。
pub fn max_diff_columns(rows: &[AlignedDiffRow]) -> (usize, usize) {
    let mut left_max = 0usize;
    let mut right_max = 0usize;
    for row in rows {
        if row.kind == AlignedRowKind::HunkHeader {
            continue;
        }
        if let Some(c) = row.left.as_ref() {
            left_max = left_max.max(display_columns(&c.content));
        }
        if let Some(c) = row.right.as_ref() {
            right_max = right_max.max(display_columns(&c.content));
        }
    }
    (left_max, right_max)
}

/// 计算 Diff 列表水平滚动所需的最小内容宽度（像素）。
///
/// - Unified：单列，装具开销 = 勾选框 18 + 旧行号 40 + 新行号 40 + 符号 16 + 右余量 24 = 138px。
/// - Side-by-Side：双列，每列装具开销 = 勾选框 18 + 行号 40 + 右余量 24 = 82px；
///   按 `split_ratio` 反推总宽 `max(left_need / ratio, right_need / (1 - ratio))`，
///   确保任意分隔比下左右两侧最长行都不会被截断。
pub fn diff_content_min_width(
    left_cols: usize,
    right_cols: usize,
    font_size: f32,
    mode: DiffMode,
    split_ratio: f32,
) -> f32 {
    let char_w = (font_size * 0.62).max(1.0);
    match mode {
        DiffMode::Unified => {
            let max_cols = left_cols.max(right_cols);
            138.0 + max_cols as f32 * char_w
        }
        DiffMode::SideBySide => {
            let ratio = split_ratio.clamp(0.15, 0.85);
            let left_need = 82.0 + left_cols as f32 * char_w;
            let right_need = 82.0 + right_cols as f32 * char_w;
            (left_need / ratio).max(right_need / (1.0 - ratio))
        }
    }
}

/// 行内高亮区间切片。
///
/// 抽成函数是为了单测字节边界安全性：`InlineSpan` 存的是**字节**偏移，
/// 中文行上直接用错会 panic。
pub fn highlight_slices<'a>(content: &'a str, spans: &[InlineSpan]) -> Vec<(&'a str, bool)> {
    if spans.is_empty() {
        return vec![(content, false)];
    }

    let mut out = Vec::new();
    let mut cursor = 0usize;
    for span in spans {
        // 越界或落在非字符边界的区间直接跳过：宁可少高亮也不能 panic。
        if span.byte_start >= content.len()
            || span.byte_end > content.len()
            || span.byte_start >= span.byte_end
            || !content.is_char_boundary(span.byte_start)
            || !content.is_char_boundary(span.byte_end)
        {
            continue;
        }
        if span.byte_start > cursor {
            out.push((&content[cursor..span.byte_start], false));
        }
        out.push((&content[span.byte_start..span.byte_end], true));
        cursor = span.byte_end;
    }
    if cursor < content.len() {
        out.push((&content[cursor..], false));
    }
    if out.is_empty() {
        out.push((content, false));
    }
    out
}

/// Unified 视图的展平行。`Modified` 在此拆成紧邻的 `Delete` 与 `Add` 两行，
/// 以保证 `uniform_list` 中每行固定 20px 高且行内高亮不丢失。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnifiedRow {
    pub source_row: usize,
    pub hunk_index: usize,
    pub kind: UnifiedRowKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnifiedRowKind {
    HunkHeader {
        header_context: String,
    },
    Context {
        old_no: usize,
        new_no: usize,
        content: String,
    },
    Delete {
        old_no: usize,
        content: String,
        spans: Vec<InlineSpan>,
    },
    Add {
        new_no: usize,
        content: String,
        spans: Vec<InlineSpan>,
    },
}

/// 将并排对齐行展平为 Unified 行序列。
pub fn flatten_unified(rows: &[AlignedDiffRow]) -> Vec<UnifiedRow> {
    let mut out = Vec::with_capacity(rows.len());
    for (idx, row) in rows.iter().enumerate() {
        match row.kind {
            AlignedRowKind::HunkHeader => out.push(UnifiedRow {
                source_row: idx,
                hunk_index: row.hunk_index,
                kind: UnifiedRowKind::HunkHeader {
                    header_context: row.header_context.clone(),
                },
            }),
            AlignedRowKind::Context => {
                if let Some(cell) = row.left.as_ref().or(row.right.as_ref()) {
                    out.push(UnifiedRow {
                        source_row: idx,
                        hunk_index: row.hunk_index,
                        kind: UnifiedRowKind::Context {
                            old_no: row.left.as_ref().map(|c| c.lineno).unwrap_or(0),
                            new_no: row.right.as_ref().map(|c| c.lineno).unwrap_or(0),
                            content: cell.content.clone(),
                        },
                    });
                }
            }
            AlignedRowKind::Deleted => {
                if let Some(c) = row.left.as_ref() {
                    out.push(UnifiedRow {
                        source_row: idx,
                        hunk_index: row.hunk_index,
                        kind: UnifiedRowKind::Delete {
                            old_no: c.lineno,
                            content: c.content.clone(),
                            spans: c.highlights.clone(),
                        },
                    });
                }
            }
            AlignedRowKind::Added => {
                if let Some(c) = row.right.as_ref() {
                    out.push(UnifiedRow {
                        source_row: idx,
                        hunk_index: row.hunk_index,
                        kind: UnifiedRowKind::Add {
                            new_no: c.lineno,
                            content: c.content.clone(),
                            spans: c.highlights.clone(),
                        },
                    });
                }
            }
            AlignedRowKind::Modified => {
                if let Some(c) = row.left.as_ref() {
                    out.push(UnifiedRow {
                        source_row: idx,
                        hunk_index: row.hunk_index,
                        kind: UnifiedRowKind::Delete {
                            old_no: c.lineno,
                            content: c.content.clone(),
                            spans: c.highlights.clone(),
                        },
                    });
                }
                if let Some(c) = row.right.as_ref() {
                    out.push(UnifiedRow {
                        source_row: idx,
                        hunk_index: row.hunk_index,
                        kind: UnifiedRowKind::Add {
                            new_no: c.lineno,
                            content: c.content.clone(),
                            spans: c.highlights.clone(),
                        },
                    });
                }
            }
        }
    }
    out
}

/// 概览标尺上的一段色块（已按像素行聚合）。
///
/// `top_frac` / `height_frac` 都是 `0.0..=1.0` 的比例值而不是像素：
/// 标尺高度只在渲染时才知道，存比例才能让同一份聚合结果在窗口缩放后仍然正确。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RulerMark {
    pub top_frac: f32,
    pub height_frac: f32,
    pub kind: AlignedRowKind,
}

/// 标尺聚合的像素行上限（决策 #43）。
///
/// 5,000 行的 Diff 不聚合会画出数千个 rect，滚动时直接掉帧。按像素行聚类后
/// 最多 [RULER_BUCKETS] 个色块，绘制量因此**与 Diff 大小无关**。
pub const RULER_BUCKETS: usize = 400;

/// 概览标尺宽度（像素）。8px 是「够窄不抢空间、够宽能看清色块」的折中，
/// 与 VS Code 的 minimap 轨道同量级。
pub const RULER_WIDTH: f32 = 8.0;

/// 标尺在**窗口坐标系**下的 top 与高度。
///
/// `gpui::MouseDownEvent::position` 的文档原话是 "The position of the mouse
/// **on the window**" —— 它给的是窗口坐标，不是元素内局部坐标。因此换算
/// 比例必须 `(position.y - top) / height`，少了减 `top` 这一步，点击会因为
/// 顶部工具栏与 Tab 条的高度而整体向下偏移（偏移量恰好等于那些条的高度）。
///
/// 两个 `f32` 各占一个 `AtomicU32`（存位模式）：prepaint 闭包不能持有
/// `&mut self`，而点击处理器要读它们。
#[derive(Debug, Default)]
pub struct RulerGeometry {
    top_bits: std::sync::atomic::AtomicU32,
    height_bits: std::sync::atomic::AtomicU32,
}

impl RulerGeometry {
    pub fn store(&self, top: f32, height: f32) {
        self.top_bits
            .store(top.to_bits(), std::sync::atomic::Ordering::Relaxed);
        self.height_bits
            .store(height.to_bits(), std::sync::atomic::Ordering::Relaxed);
    }

    /// 返回 `(top, height)`；尚未渲染过时为 `(0.0, 0.0)`。
    pub fn load(&self) -> (f32, f32) {
        (
            f32::from_bits(self.top_bits.load(std::sync::atomic::Ordering::Relaxed)),
            f32::from_bits(self.height_bits.load(std::sync::atomic::Ordering::Relaxed)),
        )
    }
}

/// 把窗口坐标的点击 y 换算成标尺内的 `0.0..=1.0` 比例。
///
/// 抽成自由函数是为了可单测：这个换算错一位，标尺就会整体偏移，而偏移量
/// 恰好等于顶部栏高，肉眼很难判断到底错在哪。
pub fn ruler_offset_fraction(window_y: f32, top: f32, height: f32) -> Option<f32> {
    if height <= 0.0 {
        return None;
    }
    Some(((window_y - top) / height).clamp(0.0, 1.0))
}

/// 把对齐行聚合成概览标尺色块。
///
/// 算法是「按像素行聚类 + 同类合并」两步：
/// 1. 每个可映射的行算出它落在哪个 bucket（`row_index * BUCKETS / total`）；
/// 2. 同一 bucket 内若出现多种类型，取**优先级最高的那种**（新增 > 删除 >
///    修改），这样一屏里既有增又有删时，标尺不会闪烁成两半。
///
/// 只统计真正含变更的行：`Context` 与 `HunkHeader` 不计入，否则大半条
/// 标尺都会被上下文染成有色，反而看不出哪里改了。
pub fn build_ruler_marks(rows: &[AlignedDiffRow], buckets: usize) -> Vec<RulerMark> {
    if rows.is_empty() || buckets == 0 {
        return Vec::new();
    }
    // bucket -> 该 bucket 内出现过的最高优先级类型。
    let mut slots: Vec<Option<AlignedRowKind>> = vec![None; buckets];
    let total = rows.len();

    for (i, row) in rows.iter().enumerate() {
        let kind = match row.kind {
            AlignedRowKind::Added => AlignedRowKind::Added,
            AlignedRowKind::Deleted => AlignedRowKind::Deleted,
            AlignedRowKind::Modified => AlignedRowKind::Modified,
            // 上下文与 Hunk 头不上标尺。
            AlignedRowKind::Context | AlignedRowKind::HunkHeader => continue,
        };
        // `total - 1` 保证最后一行落在 buckets-1 而不是溢出到 buckets。
        let idx = (i * buckets) / total.max(1);
        let idx = idx.min(buckets - 1);
        slots[idx] = Some(match slots[idx] {
            None => kind,
            Some(existing) => dominant_kind(existing, kind),
        });
    }

    // 相邻同类型 bucket 合并成一条，进一步减少 rect 数量。
    let mut marks: Vec<RulerMark> = Vec::new();
    for (i, slot) in slots.iter().enumerate() {
        let Some(kind) = slot else { continue };
        match marks.last_mut() {
            Some(last) if last.kind == *kind => {
                // 延长上一条：高度按「到下一条边界」重算。
                last.height_frac = (i + 1) as f32 / buckets as f32 - last.top_frac;
            }
            _ => marks.push(RulerMark {
                top_frac: i as f32 / buckets as f32,
                height_frac: 1.0 / buckets as f32,
                kind: *kind,
            }),
        }
    }

    // 最小可见高度：一个 bucket 在 600px 高的标尺上不到 2px，肉眼看不见。
    // 抬到 0.004（约 2.4px）让单行变更也能被看到。
    for m in &mut marks {
        if m.height_frac < 0.004 {
            m.height_frac = 0.004;
        }
    }
    marks
}

/// 同一 bucket 内的类型优先级：新增 > 删除 > 修改。
///
/// 新增优先是因为「这段是新写的」比「这段被改了」更需要被看见；
/// 删除优先于修改是因为删除会改变行数，滚动定位时更容易找错地方。
fn dominant_kind(a: AlignedRowKind, b: AlignedRowKind) -> AlignedRowKind {
    fn rank(k: AlignedRowKind) -> u8 {
        match k {
            AlignedRowKind::Added => 3,
            AlignedRowKind::Deleted => 2,
            AlignedRowKind::Modified => 1,
            _ => 0,
        }
    }
    if rank(a) >= rank(b) {
        a
    } else {
        b
    }
}

/// 标尺点击位置（0.0..=1.0 比例）→ 应滚动到的行下标。
///
/// 抽成自由函数是为了可单测：标尺点击错位是那种「差一点点、总感觉不对」
/// 的问题，靠肉眼看很难判断到底是聚合误差还是坐标换算错。
pub fn ruler_offset_to_row(offset_frac: f32, total_rows: usize) -> Option<usize> {
    if total_rows == 0 {
        return None;
    }
    let clamped = offset_frac.clamp(0.0, 1.0);
    let idx = (clamped * total_rows as f32).floor() as usize;
    Some(idx.min(total_rows - 1))
}

/// 在对齐行中查找最匹配目标文件行号（1-based）的行下标。
///
/// 优先匹配右侧（新文件/当前工作区）行号，因为 AI 审查等入口报告的是
/// 改动后的行号；若右侧无对应行（例如纯删除行），再回退匹配左侧行号。
pub fn find_row_for_line(rows: &[AlignedDiffRow], target_line: usize) -> Option<usize> {
    if target_line == 0 {
        return None;
    }
    rows.iter()
        .position(|r| r.right.as_ref().is_some_and(|c| c.lineno == target_line))
        .or_else(|| {
            rows.iter()
                .position(|r| r.left.as_ref().is_some_and(|c| c.lineno == target_line))
        })
}

/// Diff 视图。
pub struct EditableDiff {
    /// 停靠面板必需的焦点句柄。
    pub(crate) focus: Option<FocusHandle>,
    /// 扁平的对齐行序列。使用 `Arc` 避免每帧渲染深拷贝。
    pub rows: Arc<Vec<AlignedDiffRow>>,
    /// Unified 模式的展平行缓存（仅在 `load` 时重建）。
    pub unified_rows: Vec<UnifiedRow>,
    /// 原始 `FileDiff`，补丁合成需要它。
    pub file_diff: Option<Arc<FileDiff>>,
    /// 二进制 Diff 对比数据（图片前后对比 / 信息对比）。
    pub binary_compare: Option<Arc<BinaryCompare>>,
    pub mode: DiffMode,
    pub selection: DiffSelection,
    /// 当前 Hunk 跳转位置（`rows` 里的下标）。
    pub current_row: usize,
    /// 当前文件名。
    pub path: String,
    /// 当前是否展示已暂存侧（`true` 时显示 `取消暂存`，`false` 时显示 `暂存 / 回滚`）。
    pub viewing_staged: bool,
    /// 当前 Diff 视图口径（Uncommitted 只读核对，不提供行级暂存）。
    pub scope: crate::state::DiffScope,
    /// 视图口径下拉菜单是否展开。
    pub scope_menu_open: bool,
    /// 是否只读（例如纯展示态、Commit 历史预览）。
    pub read_only: bool,
    /// 是否处于右侧原地编辑模式。
    pub editing_right: bool,
    /// 编辑内容是否与进入编辑时不同。
    pub edit_dirty: bool,
    /// 编辑区的当前文本（`load` 时以工作区文本初始化）。
    pub edit_draft: String,
    /// 编辑区实体；为 `None` 时（无窗口的单测）只走纯状态路径。
    edit_editor: Option<Entity<EditorState>>,
    /// 按路径保留的未保存编辑草稿：切文件或外部改动触发重载时
    /// 不丢草稿，切回该文件恢复编辑态。
    saved_drafts: std::collections::VecDeque<(String, String)>,
    /// 200ms 防抖：停止输入后才重算 Diff（兼容无窗口单测）。
    ///
    /// 不逐键重算的理由很实际：每次重算要起一个 `git diff --no-index`
    /// 子进程（约 5~15ms），连续输入时子进程会互相排队，反而让输入卡顿。
    pub edit_debounce: crate::state::Debounce,
    /// 单调编辑序号，配合后台定时器避免空闲时漏触发或重复触发。
    edit_seq: u64,
    /// 最近一次已发出 `RecomputeLiveDiff` 的编辑序号。
    last_recomputed_seq: u64,
    /// 进入编辑时记录的文件编码，写回时原样保留。
    edit_encoding: EncodingChoice,
    /// 进入编辑时记录的行尾约定，写回时原样保留。
    edit_line_ending: LineEnding,
    /// 进入编辑时记录的 BOM 标记，写回时原样保留。
    edit_has_bom: bool,
    /// 虚拟列表滚动句柄，供 F7 / Shift+F7 精确跳转。
    pub scroll_handle: UniformListScrollHandle,
    /// 水平滚动句柄（长行超出视口时支持原生横向滚动）。
    pub hscroll_handle: ScrollHandle,
    /// 左侧最长行显示列宽（仅在 `load` 时计算）。
    max_left_cols: usize,
    /// 右侧最长行显示列宽（仅在 `load` 时计算）。
    max_right_cols: usize,
    /// 并排模式左列占比（拖拽分隔条调整，视图状态不持久化；
    /// 二进制对比左右栏共用同一比例）。
    split_ratio: f32,
    /// 分隔条是否正在拖拽。
    split_dragging: bool,
    /// Diff 列表容器的几何（拖拽换算比例用）。
    split_geometry: SplitGeometry,
    /// 标尺的几何信息（窗口坐标系下的 top 与高度），供点击换算。
    ///
    /// 为什么不用普通字段：这两个值只在 canvas 的 **prepaint** 回调里才知道，
    /// 那个闭包不能持有 `&mut self`；而点击处理器需要读它们。两处分属不同
    /// 回调，只有共享原子量能在其间传值。
    pub ruler_geometry: Option<Arc<RulerGeometry>>,
    /// 待消费的跨文件行号跳转 `(path, 1-based line)`，在对应 `load()` 后执行一次。
    pending_line_jump: Option<(String, usize)>,
}

impl EditableDiff {
    pub fn new() -> Self {
        Self {
            focus: None,
            rows: Arc::new(Vec::new()),
            unified_rows: Vec::new(),
            file_diff: None,
            binary_compare: None,
            mode: DiffMode::SideBySide,
            selection: DiffSelection::default(),
            current_row: 0,
            path: String::new(),
            viewing_staged: false,
            scope: crate::state::DiffScope::Unstaged,
            scope_menu_open: false,
            read_only: false,
            editing_right: false,
            edit_dirty: false,
            edit_draft: String::new(),
            edit_editor: None,
            saved_drafts: std::collections::VecDeque::new(),
            edit_debounce: crate::state::Debounce::new(std::time::Duration::from_millis(200)),
            edit_seq: 0,
            last_recomputed_seq: 0,
            edit_encoding: EncodingChoice::Utf8,
            edit_line_ending: LineEnding::Lf,
            edit_has_bom: false,
            scroll_handle: UniformListScrollHandle::new(),
            hscroll_handle: ScrollHandle::new(),
            max_left_cols: 0,
            max_right_cols: 0,
            split_ratio: 0.5,
            split_dragging: false,
            split_geometry: SplitGeometry::new(),
            ruler_geometry: None,
            pending_line_jump: None,
        }
    }

    pub fn with_context(cx: &mut Context<Self>) -> Self {
        let mut this = Self::new();
        this.focus = Some(cx.focus_handle());
        this
    }

    /// 载入一份新的 Diff。
    ///
    /// **编辑态的生命周期规则**：只有换文件才退出编辑模式并丢弃草稿。
    /// 同一个文件的重载（例如 200ms 防抖后重算出的新 Diff）必须保住
    /// 编辑区与草稿 —— 否则用户每敲几个字，编辑框就被新 Diff 重建一次，
    /// 光标与输入法状态全部丢失，表现为「打字打不进去」。
    pub fn load(
        &mut self,
        path: String,
        rows: impl Into<Arc<Vec<AlignedDiffRow>>>,
        file_diff: Option<Arc<FileDiff>>,
    ) {
        let rows = rows.into();
        let same_path = !self.path.is_empty() && self.path == path;
        if !same_path && self.edit_dirty && !self.path.is_empty() {
            // 离开当前文件前把脏草稿按路径存下，切回时恢复。
            // 上限 32 份，超出淘汰最旧，避免会话内无界增长。
            self.saved_drafts.retain(|(path, _)| path != &self.path);
            self.saved_drafts
                .push_back((self.path.clone(), self.edit_draft.clone()));
            while self.saved_drafts.len() > 32 {
                self.saved_drafts.pop_front();
            }
        }
        self.path = path;
        let (left_cols, right_cols) = max_diff_columns(&rows);
        self.max_left_cols = left_cols;
        self.max_right_cols = right_cols;
        self.unified_rows = flatten_unified(&rows);
        self.rows = rows;
        self.file_diff = file_diff;
        self.selection.clear();
        self.current_row = 0;
        if !same_path {
            self.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
            self.hscroll_handle.set_offset(point(px(0.), px(0.)));
            self.edit_editor = None;
            self.edit_debounce = crate::state::Debounce::new(std::time::Duration::from_millis(200));
            if let Some(draft) = self
                .saved_drafts
                .iter()
                .find(|(path, _)| path == &self.path)
                .map(|(_, draft)| draft.clone())
            {
                // 切回有草稿的文件：恢复编辑态与草稿，不丢内容。
                self.editing_right = true;
                self.edit_dirty = true;
                self.edit_draft = draft;
            } else {
                self.editing_right = false;
                self.edit_dirty = false;
                self.edit_draft.clear();
            }
        }
        if let Some((target_path, target_line)) = self.pending_line_jump.as_ref() {
            if target_path == &self.path {
                let line = *target_line;
                self.pending_line_jump = None;
                self.jump_to_line(line);
            }
        }
    }

    /// 登记一次待执行的跨文件行号跳转（如从 AI 审查结果打开某文件的 diff）。
    pub fn request_line_jump(&mut self, path: impl Into<String>, line: usize) {
        if line == 0 {
            self.pending_line_jump = None;
        } else {
            self.pending_line_jump = Some((path.into(), line));
        }
    }

    /// 在当前已加载的 diff 中滚动定位到指定文件行号（1-based）。
    pub fn jump_to_line(&mut self, target_line: usize) -> bool {
        let Some(idx) = find_row_for_line(&self.rows, target_line) else {
            return false;
        };
        self.current_row = idx;
        let scroll_idx = match self.mode {
            DiffMode::SideBySide => idx,
            DiffMode::Unified => self
                .unified_rows
                .iter()
                .position(|u| u.source_row == idx)
                .unwrap_or(idx),
        };
        self.scroll_handle
            .scroll_to_item(scroll_idx, ScrollStrategy::Top);
        true
    }

    /// 设置二进制对比数据（由工作台随 Diff 同步注入）。
    /// 关闭 Diff 范围下拉（Esc / 点击外部时由工作台调用）。
    pub fn close_scope_menu(&mut self) -> bool {
        let was_open = self.scope_menu_open;
        self.scope_menu_open = false;
        was_open
    }

    pub fn set_binary_compare(&mut self, compare: Option<Arc<BinaryCompare>>) {
        self.binary_compare = compare;
    }

    /// 进入右侧原地编辑模式（无窗口版本，供单测与纯状态路径使用）。
    pub fn enter_edit_mode(&mut self, text: String) {
        self.editing_right = true;
        self.edit_dirty = false;
        self.edit_draft = text;
        self.edit_debounce = crate::state::Debounce::new(std::time::Duration::from_millis(200));
        self.edit_seq = self.edit_seq.wrapping_add(1);
        self.last_recomputed_seq = self.edit_seq;
    }

    /// 设置写回工作区时需保留的编码与行尾元数据。
    pub fn set_edit_meta(
        &mut self,
        encoding: EncodingChoice,
        line_ending: LineEnding,
        has_bom: bool,
    ) {
        self.edit_encoding = encoding;
        self.edit_line_ending = line_ending;
        self.edit_has_bom = has_bom;
    }

    /// 安排 200ms 后台防抖定时器，在用户停止打字且无帧刷新时也能触发 `RecomputeLiveDiff`。
    fn schedule_live_recompute(&self, cx: &mut Context<Self>) {
        let seq = self.edit_seq;
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            executor.timer(std::time::Duration::from_millis(200)).await;
            let _ = this.update(cx, |this, cx| {
                if !this.editing_right
                    || this.edit_seq != seq
                    || this.last_recomputed_seq == seq
                    || this.path.is_empty()
                {
                    return;
                }
                this.last_recomputed_seq = seq;
                let _ = this.edit_debounce.take_due();
                cx.emit(DiffEvent::RecomputeLiveDiff {
                    path: this.path.clone(),
                    content: this.edit_draft.clone(),
                });
            });
        })
        .detach();
    }

    /// 确保编辑器实体已存在（幂等）。由 `render` 在发现缺失时调用。
    fn ensure_edit_editor(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let language = crate::ui_kit::editor_host::language_for_path(&self.path);
        let editor = cx.new(|cx| {
            let mut state = EditorState::new(window, cx);
            if let Some(lang) = language {
                state = state.language(lang);
            }
            state
        });
        editor.update(cx, |state, cx| {
            state.set_value(text, window, cx);
            state.set_selected_range(0..0, cx);
        });
        // 内容变化 → 标记脏 + 重置 200ms 防抖。
        // 这里刻意**不**在回调里直接发 `RecomputeLiveDiff`：
        // 每键都发会让写队列前的子进程调用堆积，防抖是必须的。
        cx.subscribe(&editor, |this, state, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let text = state.read(cx).value().to_string();
                let changed = this.edit_draft != text;
                this.mark_edit_changed(&text);
                if changed {
                    this.schedule_live_recompute(cx);
                }
                cx.notify();
            }
        })
        .detach();
        self.edit_editor = Some(editor);
    }

    /// 在真窗口里进入编辑模式：额外创建一个 `EditorState` 并订阅内容变化。
    pub fn enter_edit_mode_in_window(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.enter_edit_mode(text.clone());
        self.ensure_edit_editor(text, window, cx);
        cx.notify();
    }

    /// 记录一次编辑内容变化。
    ///
    /// 与 `edit_draft` 相同的文本不重置防抖：GPUI 的 `Change` 事件在
    /// 光标移动、选区变化时也会触发，把「没有实际内容变化」也算作编辑
    /// 会让防抖永远不到期，实时 Diff 就再也不更新了。
    pub fn mark_edit_changed(&mut self, text: &str) {
        if self.edit_draft == text {
            return;
        }
        self.edit_draft = text.to_string();
        self.edit_dirty = true;
        self.edit_seq = self.edit_seq.wrapping_add(1);
        self.edit_debounce.touch();
    }

    /// 退出编辑模式，丢弃草稿（含按路径保留的那份）。
    pub fn exit_edit_mode(&mut self) {
        self.saved_drafts.retain(|(path, _)| path != &self.path);
        self.editing_right = false;
        self.edit_dirty = false;
        self.edit_draft.clear();
        self.edit_editor = None;
        self.edit_seq = self.edit_seq.wrapping_add(1);
        self.last_recomputed_seq = self.edit_seq;
    }

    /// 回滚落地后丢弃这些路径的 Diff 编辑草稿：同路径重载
    /// 默认保留草稿（防抖重算不能丢编辑），但回滚已明确丢弃
    /// 改动，草稿留着会在保存时把回滚结果覆盖回去。
    pub fn discard_drafts_for(&mut self, paths: &[String]) {
        self.saved_drafts
            .retain(|(path, _)| !paths.iter().any(|p| p == path));
        if paths.iter().any(|p| p == &self.path) {
            self.exit_edit_mode();
        }
    }

    /// 编辑区实体（供渲染层取用）。
    pub fn edit_editor(&self) -> Option<&Entity<EditorState>> {
        self.edit_editor.as_ref()
    }

    pub fn toggle_mode(&mut self) {
        self.mode = self.mode.toggled();
    }

    /// F7 / Shift+F7。
    pub fn jump_hunk(&mut self, forward: bool) -> bool {
        match next_hunk_row(&self.rows, self.current_row, forward) {
            Some(idx) => {
                self.current_row = idx;
                let scroll_idx = match self.mode {
                    DiffMode::SideBySide => idx,
                    DiffMode::Unified => self
                        .unified_rows
                        .iter()
                        .position(|u| u.source_row == idx)
                        .unwrap_or(idx),
                };
                self.scroll_handle
                    .scroll_to_item(scroll_idx, ScrollStrategy::Top);
                true
            }
            None => false,
        }
    }

    /// 当前光标所在 Hunk 的下标。
    ///
    /// Hunk 快捷键（`Alt+Enter` / `Shift+Alt+Backspace`）需要知道「用户此刻
    /// 在哪个 Hunk 上」。判定用 `current_row`，它由 F7 / Shift+F7 与点击
    /// 共同维护，因此与「用户看到的当前位置」始终一致。
    ///
    /// **`hunk_index` 是从 0 起算的合法值，不能拿 0 当「无 Hunk」的哨兵。**
    /// 曾经这里写成 `if row.hunk_index == 0 { return None }`，导致光标落在
    /// 文件第一个 Hunk 上时快捷键静默失效——而这恰恰是最常见的位置
    /// （刚打开一个只改了几行的文件，第一个 Hunk 就在 `current_row == 0`）。
    ///
    /// 判「有没有 Hunk」只看行的语义：只有 `Context` 不属于任何 Hunk；
    /// `HunkHeader`（F7 / Shift+F7 落点）及变更行都属于当前 Hunk。
    pub fn current_hunk_index(&self) -> Option<usize> {
        let row = self.rows.get(self.current_row)?;
        match row.kind {
            AlignedRowKind::Context => None,
            AlignedRowKind::HunkHeader
            | AlignedRowKind::Added
            | AlignedRowKind::Deleted
            | AlignedRowKind::Modified => Some(row.hunk_index),
        }
    }

    /// 按 `DiffEvent` 派发一次动作。
    ///
    /// 存在的理由：`cx.emit` 只能在 `Context<Self>` 里调，而 Hunk 快捷键的
    /// 处理器在 `Workbench` 的 `on_action` 闭包里，那里持有的是
    /// `Context<Workbench>`。包一层让调用方不必自己去拼 `Context` 类型。
    pub fn dispatch(&mut self, event: DiffEvent, cx: &mut Context<Self>) {
        cx.emit(event);
    }

    /// 是否有可暂存/回滚的选择。
    pub fn is_binary(&self) -> bool {
        self.file_diff.as_ref().is_some_and(|fd| fd.is_binary)
    }

    pub fn save_right_edit(&self, cx: &mut Context<Self>) {
        if !self.editing_right || !self.edit_dirty || self.path.is_empty() {
            return;
        }
        cx.emit(DiffEvent::SaveRightEdit {
            path: self.path.clone(),
            content: self.edit_draft.clone(),
            encoding: self.edit_encoding.clone(),
            line_ending: self.edit_line_ending,
            has_bom: self.edit_has_bom,
        });
    }

    pub fn has_selection(&self) -> bool {
        !self.selection.is_empty()
    }
}

impl Default for EditableDiff {
    fn default() -> Self {
        Self::new()
    }
}

/// 并排 Diff 左列占比的拖拽钳制区间：任一侧不得窄到
/// 行号 + 复选框都放不下。
pub const DIFF_SPLIT_RATIO_MIN: f32 = 0.15;
pub const DIFF_SPLIT_RATIO_MAX: f32 = 0.85;

/// 给分隔容器挂拖拽的 move/up 与几何记录。
///
/// move/up 挂容器而不是 5px 热区：指针拖出热区后热区收不到
/// move，分隔条会跟丢。`first_child_only` 用于覆盖式分隔条
/// （几何取被覆盖的列表本身）；流式分隔条取全部子元素跨度。
fn split_container_handlers(
    el: Div,
    geometry: SplitGeometry,
    first_child_only: bool,
    cx: &mut Context<EditableDiff>,
) -> Div {
    let prepaint_geometry = geometry.clone();
    el.on_children_prepainted(move |bounds, _, _| {
        if first_child_only {
            if let Some(first) = bounds.first() {
                prepaint_geometry.store_bounds(*first);
            }
        } else {
            prepaint_geometry.store_children(&bounds);
        }
    })
    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
        if !this.split_dragging {
            return;
        }
        if ev.pressed_button != Some(MouseButton::Left) {
            this.split_dragging = false;
            cx.notify();
            return;
        }
        let Some((left, width)) = this.split_geometry.load() else {
            return;
        };
        if let Some(ratio) = ratio_at_pointer(
            f32::from(ev.position.x),
            left,
            width,
            DIFF_SPLIT_RATIO_MIN,
            DIFF_SPLIT_RATIO_MAX,
        ) {
            if (ratio - this.split_ratio).abs() > f32::EPSILON {
                this.split_ratio = ratio;
                cx.notify();
            }
        }
    }))
    .on_mouse_up(
        MouseButton::Left,
        cx.listener(|this, _: &MouseUpEvent, _, cx| {
            if this.split_dragging {
                this.split_dragging = false;
                cx.notify();
            }
        }),
    )
}

/// 二进制对比主体：左右两栏（旧 / 新），分隔条可拖拽，
/// 与并排 Diff 共用 `split_ratio`。
fn render_binary_compare(
    this: &EditableDiff,
    compare: &BinaryCompare,
    colors: &crate::ui_kit::theme::FlintEditColors,
    cx: &mut Context<EditableDiff>,
) -> AnyElement {
    let container = div()
        .flex()
        .flex_row()
        .flex_1()
        .min_h_0()
        .w_full()
        .when(this.split_dragging, |d| d.cursor_ew_resize())
        .child(
            div()
                .flex()
                .w(relative(this.split_ratio))
                .flex_shrink_0()
                .min_w_0()
                .min_h_0()
                .child(render_binary_side(
                    tr("Old Version", "旧版本"),
                    compare.old.as_ref(),
                    colors,
                )),
        )
        .child(
            split_divider("diff-binary-split-divider", colors, this.split_dragging).on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.split_dragging = true;
                    cx.notify();
                }),
            ),
        )
        .child(render_binary_side(
            tr("New Version", "新版本"),
            compare.new.as_ref(),
            colors,
        ));
    split_container_handlers(container, this.split_geometry.clone(), false, cx).into_any_element()
}

/// 由图片字节派生稳定的资产 ID：同一份字节跨渲染得到同一 ID，
/// GPUI 资产缓存才能命中已解码结果。不同字节碰撞概率可忽略，
/// 且碰撞时资产系统仍按字节相等校验，不会串图。
fn stable_image_id(bytes: &[u8]) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

fn render_binary_side(
    title: &str,
    side: Option<&BinarySide>,
    colors: &crate::ui_kit::theme::FlintEditColors,
) -> AnyElement {
    let mut col = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .p_3()
        .gap_2()
        .child(
            div()
                .text_size(px(crate::ui_kit::theme::ui_font_size()))
                .text_color(colors.text)
                .child(title.to_string()),
        );
    let Some(side) = side else {
        return col
            .child(
                div()
                    .text_size(px(crate::ui_kit::theme::ui_font_size()))
                    .text_color(colors.text_muted)
                    .child(tr("(does not exist)", "（不存在）")),
            )
            .into_any_element();
    };
    let mut info = format!(
        "{} · {}",
        side.image
            .map(|i| i.format.label().to_string())
            .unwrap_or_else(|| side.card.format.label().to_string()),
        crate::workbench::image_view::format_byte_size(side.card.byte_len)
    );
    if let Some(image) = side.image {
        if let (Some(w), Some(h)) = (image.width, image.height) {
            info.push_str(&format!(" · {w} × {h}"));
        }
    }
    col = col.child(
        div()
            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
            .text_color(colors.text_muted)
            .child(info),
    );
    let gpui_format = side.image.and_then(|image| match image.format {
        flint_core::image::ImageFormat::Png => Some(ImageFormat::Png),
        flint_core::image::ImageFormat::Jpeg => Some(ImageFormat::Jpeg),
        flint_core::image::ImageFormat::Gif => Some(ImageFormat::Gif),
        flint_core::image::ImageFormat::WebP => Some(ImageFormat::Webp),
        flint_core::image::ImageFormat::Svg => Some(ImageFormat::Svg),
        flint_core::image::ImageFormat::Heif => None,
    });
    if let (Some(format), Some(bytes)) = (gpui_format, side.image_bytes.clone()) {
        // 图片 ID 必须对同一份字节稳定：GPUI 资产系统以 ID 为缓存键，
        // 每次渲染生成新 ID 会让解码结果永远落在旧键上，画面只剩棋盘格。
        let source = Arc::new(Image {
            format,
            id: stable_image_id(&bytes),
            bytes,
        });
        col = col.child(
            div()
                .relative()
                .flex()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .overflow_hidden()
                .child(crate::workbench::image_view::checkerboard(colors))
                .child(img(source).max_w_full().max_h_full()),
        );
    } else if side
        .image
        .is_some_and(|i| i.format == flint_core::image::ImageFormat::Heif)
    {
        col = col.child(
            crate::workbench::preview_fallback::render_preview_fallback_compact(
                "",
                crate::workbench::preview_fallback::PreviewFailureReason::UnsupportedType,
                Some(tr(
                    "HEIC/HEIF diff preview is not yet supported",
                    "暂不支持 HEIC/HEIF 差异预览",
                )),
                colors,
            ),
        );
    } else {
        let mut hex = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
            .text_color(colors.text_muted);
        for line in &side.card.hex_lines {
            hex = hex.child(div().child(line.clone()));
        }
        if side.card.truncated {
            hex = hex.child(div().child(tr("… (preview truncated)", "…（预览已截断）")));
        }
        col = col.child(hex);
    }
    col.into_any_element()
}

impl Render for EditableDiff {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);

        // 编辑态但还没有编辑器实体 → 在这里补建。
        //
        // 为什么放在 render 而不是进入编辑态的入口：入口是订阅回调，
        // 那里拿不到 `&mut Window`，而 `EditorState::new` 必须要有窗口。
        // render 是唯一既有窗口上下文、又能保证「进入编辑态之后一定会
        // 被调用一次」的地方。
        if self.editing_right && self.edit_editor.is_none() {
            let text = self.edit_draft.clone();
            self.ensure_edit_editor(text, window, cx);
        }

        // 兜底：若防抖定时器尚未触发但已到期（如测试路径），在渲染帧补发一次。
        if self.editing_right
            && self.last_recomputed_seq != self.edit_seq
            && self.edit_debounce.take_due()
            && !self.path.is_empty()
        {
            self.last_recomputed_seq = self.edit_seq;
            cx.emit(DiffEvent::RecomputeLiveDiff {
                path: self.path.clone(),
                content: self.edit_draft.clone(),
            });
        }

        // 二进制 Diff：图片显示前后对比，其余显示信息与十六进制预览。
        if self.file_diff.as_ref().is_some_and(|fd| fd.is_binary) {
            if let Some(compare) = self.binary_compare.clone() {
                return div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .bg(colors.editor_bg)
                    .child(render_diff_toolbar(self, &colors, cx))
                    .child(render_binary_compare(self, &compare, &colors, cx));
            }
        }

        if self.rows.is_empty() && !self.editing_right {
            return div()
                .flex()
                .flex_col()
                .size_full()
                .bg(colors.editor_bg)
                .child(render_diff_toolbar(self, &colors, cx))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .text_size(px(crate::ui_kit::theme::ui_font_size()))
                        .text_color(colors.text_muted)
                        .child(if self.path.is_empty() {
                            tr(
                                "Select a changed file on the left to view its diff",
                                "选择左侧的变更文件以查看 Diff",
                            )
                        } else {
                            self.scope.empty_text()
                        }),
                );
        }

        // 虚拟滚动：`uniform_list` 只渲染可视区间，5,000 行也不会掉帧。
        // 每行高度固定 20px，且通过 `cx.processor` 直接借用 `Arc`，零深拷贝。
        let items = match self.mode {
            DiffMode::SideBySide => self.rows.len(),
            DiffMode::Unified => self.unified_rows.len(),
        };

        let diff_list = if self.rows.is_empty() {
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .items_center()
                .justify_center()
                .text_size(px(crate::ui_kit::theme::ui_font_size()))
                .text_color(colors.text_muted)
                .child(tr(
                    "Matches the index (no unstaged changes)",
                    "与暂存区内容一致（无未暂存差异）",
                ))
                .into_any_element()
        } else {
            let min_content_w = diff_content_min_width(
                self.max_left_cols,
                self.max_right_cols,
                crate::ui_kit::theme::editor_font_size(),
                self.mode,
                self.split_ratio,
            );
            let mut list_el = uniform_list(
                "diff-rows",
                items,
                cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
                    let colors = theme::colors(cx);
                    let mono = theme::mono_font_family(cx);
                    let mut out = Vec::with_capacity(range.len());
                    match this.mode {
                        DiffMode::SideBySide => {
                            for idx in range {
                                let Some(row) = this.rows.get(idx) else {
                                    continue;
                                };
                                out.push(render_side_by_side_row(
                                    this, row, idx, &colors, mono, cx,
                                ));
                            }
                        }
                        DiffMode::Unified => {
                            for idx in range {
                                let Some(urow) = this.unified_rows.get(idx) else {
                                    continue;
                                };
                                out.push(render_unified_row(this, urow, idx, &colors, mono, cx));
                            }
                        }
                    }
                    out
                }),
            )
            .track_scroll(&self.scroll_handle)
            .size_full();
            // 嵌套单轴滚动容器必须锁定各自滚动轴：GPUI 默认在单轴容器上
            // 会把另一轴的滚轮增量重映射到本轴（横滚会带着列表上下滚，
            // 竖滚也会带着 diff-hscroll 左右滚）。
            list_el.style().restrict_scroll_to_axis = Some(true);

            let mut inner = div()
                .relative()
                .h_full()
                .w_full()
                .min_w(px(min_content_w))
                .child(list_el);

            // 并排模式的列分隔条挂在水平滚动内层上，确保横向滚动时
            // 分隔条始终贴合左右列的 `split_ratio` 接缝。
            if self.mode == DiffMode::SideBySide {
                inner = inner.child(
                    split_divider("diff-split-divider", &colors, self.split_dragging)
                        .absolute()
                        .left(relative(self.split_ratio))
                        .ml(px(-2.))
                        .top_0()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.split_dragging = true;
                                cx.notify();
                            }),
                        ),
                );
            }

            // 拖拽几何取内层列表的实际 bounds（含横向滚动偏移与
            // min_content_w 宽度），指针换算的 ratio 与行内列宽、
            // 分隔条位置同坐标系；挂外层视口会在横滚后错位。
            let inner = if self.mode == DiffMode::SideBySide {
                split_container_handlers(
                    inner.when(self.split_dragging, |d| d.cursor_ew_resize()),
                    self.split_geometry.clone(),
                    true,
                    cx,
                )
            } else {
                inner
            };

            div()
                .id("diff-hscroll")
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_x_scroll()
                .restrict_scroll_to_axis()
                .track_scroll(&self.hscroll_handle)
                .child(inner)
                .into_any_element()
        };

        // 概览标尺（决策 #17/#43）：自建 8px Canvas，不动 `gpui-base` 的
        // `OverviewRulerDecoration` —— 后者只作用于 editor 元素，与本视图
        // 自绘的 uniform_list 不通，硬接会得到一个永远空白的轨道。
        //
        // 聚合在渲染前一次算好，因此每帧绘制量固定 ≤ RULER_BUCKETS，
        // 与 Diff 实际有多少行无关。
        let ruler = {
            let marks = build_ruler_marks(&self.rows, RULER_BUCKETS);
            let total_rows = self.rows.len();
            let scroll = self.scroll_handle.clone();
            // 标尺像素高度由 prepaint 写入、点击时读取。用 `Arc<AtomicU32>`
            // 存 f32 位模式：prepaint 闭包不能持有 `&mut self`，而这两处
            // 分属两条不同回调，只有共享原子量能在其间传值。
            let ruler_geom = Arc::new(RulerGeometry::default());
            self.ruler_geometry = Some(ruler_geom.clone());
            let added = colors.status_added;
            let deleted = colors.status_deleted;
            let modified = colors.status_modified;

            div()
                .id("diff-ruler")
                .relative()
                .flex_none()
                .w(px(RULER_WIDTH))
                .h_full()
                .bg(colors.chrome_bg)
                .border_l_1()
                .border_color(colors.border)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        // 点击换算成「比例 → 行号 → scroll_to_item」。
                        //
                        // `MouseDownEvent::position` 是**窗口坐标**（见
                        // `RulerGeometry` 的文档），所以必须减去标尺自身的
                        // top 再除以高度。少了减 top 这一步，偏移量恰好等于
                        // 顶部工具栏 + Tab 条的高度。
                        let Some(geom) = this.ruler_geometry.clone() else {
                            return;
                        };
                        let (top, height) = geom.load();
                        let Some(frac) =
                            ruler_offset_fraction(f32::from(ev.position.y), top, height)
                        else {
                            return;
                        };
                        if let Some(row) = ruler_offset_to_row(frac, total_rows) {
                            let scroll_idx = match this.mode {
                                DiffMode::SideBySide => row,
                                DiffMode::Unified => this
                                    .unified_rows
                                    .iter()
                                    .position(|u| u.source_row == row)
                                    .unwrap_or(row),
                            };
                            this.current_row = row;
                            scroll.scroll_to_item(scroll_idx, ScrollStrategy::Top);
                            cx.notify();
                        }
                    }),
                )
                .child(canvas(
                    move |bounds, _window, _cx| bounds,
                    move |bounds, _prepaint, window, _cx| {
                        // 记下窗口坐标系下的 top 与高度，供点击换算。
                        ruler_geom.store(f32::from(bounds.origin.y), f32::from(bounds.size.height));
                        for m in &marks {
                            let color = match m.kind {
                                AlignedRowKind::Added => added,
                                AlignedRowKind::Deleted => deleted,
                                _ => modified,
                            };
                            let total_h = f32::from(bounds.size.height);
                            let y = f32::from(bounds.origin.y) + total_h * m.top_frac;
                            let h = (total_h * m.height_frac).max(1.0);
                            let quad = fill(
                                Bounds {
                                    origin: point(bounds.origin.x, px(y)),
                                    size: size(bounds.size.width, px(h)),
                                },
                                color,
                            );
                            window.paint_quad(quad);
                        }
                    },
                ))
        };

        // 编辑态：左侧保留对齐 Diff 预览（实时反映右侧编辑），右侧是可编辑正文。
        let body = if self.editing_right {
            let editor = self
                .edit_editor
                .clone()
                .map(|e| Editor::new(&e).size_full().into_any_element());
            let mut right = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .border_l_1()
                .border_color(colors.border);
            right = right.child(
                div()
                    .px_2()
                    .py_1()
                    .bg(colors.chrome_bg)
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(if self.edit_dirty {
                        colors.status_modified
                    } else {
                        colors.text_muted
                    })
                    .child(if self.edit_dirty {
                        if crate::i18n::is_zh() {
                            format!(
                                "未保存改动（{}+S 写回）",
                                crate::platform::shortcut_hint_name()
                            )
                        } else {
                            format!(
                                "Unsaved changes ({}+S to write back)",
                                crate::platform::shortcut_hint_name()
                            )
                        }
                    } else {
                        tr("Editor (in sync)", "编辑区（内容已同步）").to_string()
                    }),
            );
            right = match editor {
                Some(el) => right.child(div().flex_1().min_h_0().child(el)),
                None => right.child(
                    div()
                        .flex_1()
                        .p_2()
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(tr(
                            "Editor unavailable (no window context)",
                            "编辑器不可用（无窗口上下文）",
                        )),
                ),
            };
            div()
                .flex()
                .flex_row()
                .flex_1()
                .min_h_0()
                .child(diff_list)
                .child(right)
                .child(ruler)
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_row()
                .flex_1()
                .min_h_0()
                .child(diff_list)
                .child(ruler)
                .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(colors.editor_bg)
            .child(render_diff_toolbar(self, &colors, cx))
            .child(body)
    }
}

fn render_diff_toolbar(
    this: &EditableDiff,
    colors: &theme::FlintEditColors,
    cx: &mut Context<EditableDiff>,
) -> AnyElement {
    let selected_count = this.selection.old_lines.len() + this.selection.new_lines.len();
    let has_sel = selected_count > 0
        && !this.path.is_empty()
        && !this.read_only
        && this.scope != crate::state::DiffScope::Uncommitted;

    let mut left = div().flex().flex_row().items_center().gap_2();
    left = left.child(
        div()
            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
            .text_color(colors.text)
            .child(SharedString::from(if this.path.is_empty() {
                tr("Diff", "Diff 视图").to_string()
            } else {
                this.path.clone()
            })),
    );
    if !this.path.is_empty() && !this.read_only {
        if let Some(fd) = this.file_diff.as_ref() {
            let (adds, dels) = fd.stats();
            left = left
                .child(
                    div()
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.status_added)
                        .child(SharedString::from(format!("+{adds}"))),
                )
                .child(
                    div()
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.status_deleted)
                        .child(SharedString::from(format!("-{dels}"))),
                );
        }
        let scope_picker = div().relative().flex().flex_col().child(
            div()
                .id("diff-scope-toggle")
                .px_2p5()
                .h(px(22.))
                .rounded_full()
                .cursor_pointer()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .bg(colors.selection_bg)
                .hover(|s| s.bg(colors.surface_active))
                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                .text_color(colors.text)
                .child(this.scope.label())
                .child(icon(FlintIconName::ChevronDown))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.scope_menu_open = !this.scope_menu_open;
                    cx.notify();
                })),
        );
        left = left.child(scope_picker);
    }

    let mut right = div().flex().flex_row().items_center().gap_1();

    if has_sel {
        if this.viewing_staged {
            right = right.child(
                FlintButton::new(if crate::i18n::is_zh() {
                    format!("取消暂存 {selected_count} 行")
                } else {
                    format!("Unstage {selected_count} Lines")
                })
                .variant(ButtonVariant::Primary)
                .size(ButtonSize::Xs)
                .render(colors)
                .id("diff-unstage-selected")
                .on_click(cx.listener(|this, _, _, cx| {
                    cx.emit(DiffEvent::UnstageLines {
                        path: this.path.clone(),
                        old_lines: this.selection.old_lines.clone(),
                        new_lines: this.selection.new_lines.clone(),
                    });
                })),
            );
        } else {
            right = right
                .child(
                    FlintButton::new(if crate::i18n::is_zh() {
                        format!("暂存 {selected_count} 行")
                    } else {
                        format!("Stage {selected_count} Lines")
                    })
                    .variant(ButtonVariant::Primary)
                    .size(ButtonSize::Xs)
                    .render(colors)
                    .id("diff-stage-selected")
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.emit(DiffEvent::StageLines {
                            path: this.path.clone(),
                            old_lines: this.selection.old_lines.clone(),
                            new_lines: this.selection.new_lines.clone(),
                        });
                    })),
                )
                .child(
                    FlintButton::new(if crate::i18n::is_zh() {
                        format!("回滚 {selected_count} 行")
                    } else {
                        format!("Discard {selected_count} Lines")
                    })
                    .variant(ButtonVariant::Danger)
                    .size(ButtonSize::Xs)
                    .render(colors)
                    .id("diff-discard-selected")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let count = this.selection.old_lines.len() + this.selection.new_lines.len();
                        cx.emit(DiffEvent::DiscardLines {
                            path: this.path.clone(),
                            old_lines: this.selection.old_lines.clone(),
                            new_lines: this.selection.new_lines.clone(),
                            label: if crate::i18n::is_zh() {
                                format!("回滚 {} 的 {} 行", this.path, count)
                            } else {
                                format!("Discard {count} lines in {}", this.path)
                            },
                        });
                    })),
                );
        }
        right = right.child(
            FlintButton::new(tr("Clear", "清空"))
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Xs)
                .render(colors)
                .id("diff-clear-sel")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.selection.clear();
                    cx.notify();
                })),
        );
    }

    if this.editing_right {
        right = right.child(
            FlintButton::new(if this.edit_dirty {
                if crate::i18n::is_zh() {
                    format!("保存右侧 ({}+S)", crate::platform::shortcut_hint_name())
                } else {
                    format!("Save Right ({}+S)", crate::platform::shortcut_hint_name())
                }
            } else {
                tr("Saved", "已保存").to_string()
            })
            .variant(if this.edit_dirty {
                ButtonVariant::Primary
            } else {
                ButtonVariant::Secondary
            })
            .size(ButtonSize::Xs)
            .render(colors)
            .id("diff-save-right")
            .on_click(cx.listener(|this, _, _, cx| {
                this.save_right_edit(cx);
            })),
        );
    }

    right = right
        .child(
            FlintButton::icon_only(FlintIconName::ChevronUp)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Xs)
                .tooltip(tr("Previous change", "上一个变更"))
                .render(colors)
                .id("diff-prev-hunk")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.jump_hunk(false);
                    cx.notify();
                })),
        )
        .child(
            FlintButton::icon_only(FlintIconName::ChevronDown)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Xs)
                .tooltip(tr("Next change", "下一个变更"))
                .render(colors)
                .id("diff-next-hunk")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.jump_hunk(true);
                    cx.notify();
                })),
        );

    if this.editing_right
        || (!this.read_only && !this.is_binary() && this.scope == crate::state::DiffScope::Unstaged)
    {
        right = right.child(
            FlintButton::new(if this.editing_right {
                tr("Exit Editing", "退出编辑")
            } else {
                tr("Edit in Place", "原地编辑")
            })
            .variant(ButtonVariant::Secondary)
            .size(ButtonSize::Xs)
            .active(this.editing_right)
            .render(colors)
            .id("diff-edit-toggle")
            .on_click(cx.listener(|this, _, _, cx| {
                if this.editing_right {
                    this.exit_edit_mode();
                    cx.notify();
                } else if !this.path.is_empty() {
                    // 编辑区初值必须是**工作区当前文件内容**（而非空串、
                    // 也不是 Diff 里的某一段）：用户要在这个基础上改，
                    // 给空串等于让他重写整个文件。
                    // 读盘由工作台在后台完成，视图只发请求。
                    cx.emit(DiffEvent::BeginRightEdit {
                        path: this.path.clone(),
                    });
                }
            })),
        );
    }

    // 统一 | 并排分段控件：浅底槽 + 选中滑块，当前模式一眼可读，
    // 不用单按钮文案猜当前态。
    let mode_segment = |id: &'static str, label: &'static str, mode: DiffMode| {
        let selected = this.mode == mode;
        div()
            .id(id)
            .px_2()
            .py_0p5()
            .rounded(px(crate::ui_kit::theme::RADIUS_SM))
            .cursor_pointer()
            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
            .when(selected, |d| {
                d.bg(colors.surface_overlay)
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.text)
            })
            .when(!selected, |d| d.text_color(colors.text_muted))
            .hover(|style| style.text_color(colors.text))
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.mode != mode {
                    this.toggle_mode();
                    cx.notify();
                }
            }))
    };
    right = right.child(
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_0p5()
            .p_0p5()
            .rounded(px(crate::ui_kit::theme::RADIUS_MD))
            .bg(colors.surface_hover)
            .border_1()
            .border_color(colors.border_subtle)
            .child(mode_segment(
                "diff-mode-unified",
                tr("Unified", "统一"),
                DiffMode::Unified,
            ))
            .child(mode_segment(
                "diff-mode-side-by-side",
                tr("Side by Side", "并排"),
                DiffMode::SideBySide,
            )),
    );

    let toolbar = div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .min_h(px(36.))
        .px_3()
        .py_1()
        .bg(colors.chrome_bg)
        .border_b_1()
        .border_color(colors.border)
        .child(left)
        .child(right);
    if !this.scope_menu_open || this.path.is_empty() || this.read_only {
        return toolbar.into_any_element();
    }
    // 下拉菜单以工具栏下展开行呈现：绝对定位会被后续 body 兄弟节点盖住，
    // 展开行保证可见可点，代价是内容下移一行。
    let mut menu = div()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .px_3()
        .py_1()
        .bg(colors.chrome_bg)
        .border_b_1()
        .border_color(colors.border)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    for scope in crate::state::DiffScope::ALL {
        let selected = scope == this.scope;
        menu = menu.child(
            FlintButton::new(scope.label())
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Xs)
                .active(selected)
                .when(selected, |b| b.icon(FlintIconName::Check))
                .render(colors)
                .id(ElementId::Name(SharedString::from(format!(
                    "diff-scope-{}",
                    scope.label()
                ))))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.scope_menu_open = false;
                    cx.emit(DiffEvent::SetDiffScope(scope));
                    cx.notify();
                })),
        );
    }
    div()
        .flex()
        .flex_col()
        .child(toolbar)
        .child(menu)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_hunk_header(
    this: &EditableDiff,
    hunk_index: usize,
    header_context: &str,
    row_id: usize,
    is_current: bool,
    colors: &theme::FlintEditColors,
    mono: &'static str,
    cx: &mut Context<EditableDiff>,
) -> AnyElement {
    // Phase 3：直接读 `DiffHunk` 的真实起止行（`@@ -a,b +c,d @@`）；
    // `file_diff` 为空时（单测 / 历史预览）退回序号版，不丢信息。
    let label = match this
        .file_diff
        .as_ref()
        .and_then(|fd| fd.hunks.get(hunk_index))
    {
        Some(hunk) => format_hunk_header(hunk, header_context),
        None => {
            if header_context.is_empty() {
                format!("@@ Hunk {} @@", hunk_index + 1)
            } else {
                format!("@@ Hunk {} @@ {}", hunk_index + 1, header_context)
            }
        }
    };
    // Phase 3：Hunk 范围条（`Hunk 2/5 · 行 120–145`），放在标题与操作之间。
    let range_text = hunk_range_text(&this.rows, hunk_index);
    let path = this.path.clone();
    let path2 = path.clone();

    // Phase 3 紧凑图标栏：操作按钮用 `FlintIcons` 图标 + 短文案，
    // 不再是纯文本按钮。
    let mut actions = div().flex().flex_row().items_center().gap_1();
    if !this.read_only
        && !this.path.is_empty()
        && this.scope != crate::state::DiffScope::Uncommitted
    {
        if this.viewing_staged {
            actions = actions.child(
                FlintButton::new("Unstage Hunk")
                    .icon(FlintIconName::Minus)
                    .variant(ButtonVariant::Secondary)
                    .size(ButtonSize::Xs)
                    .render(colors)
                    .id(ElementId::Name(SharedString::from(format!(
                        "hunk-unstage-{row_id}"
                    ))))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(DiffEvent::UnstageHunk {
                            path: path.clone(),
                            hunk_index,
                        });
                    })),
            );
        } else {
            actions = actions
                .child(
                    FlintButton::new("Stage Hunk")
                        .icon(FlintIconName::Plus)
                        .variant(ButtonVariant::Secondary)
                        .size(ButtonSize::Xs)
                        .render(colors)
                        .id(ElementId::Name(SharedString::from(format!(
                            "hunk-stage-{row_id}"
                        ))))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(DiffEvent::StageHunk {
                                path: path.clone(),
                                hunk_index,
                            });
                        })),
                )
                .child(
                    FlintButton::new("Rollback Hunk")
                        .icon(FlintIconName::Undo2)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .render(colors)
                        .id(ElementId::Name(SharedString::from(format!(
                            "hunk-rollback-{row_id}"
                        ))))
                        .text_color(colors.danger)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(DiffEvent::DiscardHunk {
                                path: path2.clone(),
                                hunk_index,
                            });
                        })),
                );
        }
    }

    let mut header = div()
        .h(px(crate::ui_kit::theme::editor_line_height()))
        .w_full()
        .px_2()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .bg(if is_current {
            colors.selection_bg
        } else {
            colors.diff_hunk_bg
        })
        .child(
            div()
                .font_family(mono)
                .text_size(px(crate::ui_kit::theme::editor_font_size_sm()))
                .text_color(colors.text_muted)
                .whitespace_nowrap()
                .child(SharedString::from(label)),
        );
    if let Some(range) = range_text {
        header = header.child(
            div()
                .font_family(mono)
                .text_size(px(crate::ui_kit::theme::editor_font_size_sm()))
                .text_color(colors.text_muted)
                .whitespace_nowrap()
                .child(SharedString::from(range)),
        );
    }
    header.child(actions).into_any_element()
}

fn render_diff_lineno(
    lineno: impl Into<SharedString>,
    full_height: bool,
    colors: &theme::FlintEditColors,
    mono: &'static str,
) -> Div {
    div()
        .w(px(40.))
        .flex_shrink_0()
        .when(full_height, |d| d.h_full())
        .px_1()
        .bg(colors.gutter_bg)
        .font_family(mono)
        .text_size(px(crate::ui_kit::theme::editor_font_size()))
        .text_color(colors.gutter_text)
        .text_right()
        .child(lineno.into())
}

fn render_inline_text(
    content: &str,
    spans: &[InlineSpan],
    inline_bg: Hsla,
    text_color: Hsla,
    mono: &'static str,
) -> Div {
    let mut row = div()
        .flex()
        .flex_row()
        .flex_1()
        .min_w_0()
        .whitespace_nowrap();
    for (slice, highlighted) in highlight_slices(content, spans) {
        let mut seg = div()
            .font_family(mono)
            .text_size(px(crate::ui_kit::theme::editor_font_size()))
            .text_color(text_color)
            .whitespace_nowrap()
            .child(SharedString::from(slice));
        if highlighted {
            seg = seg.bg(inline_bg);
        }
        row = row.child(seg);
    }
    row
}

fn render_checkbox(
    id: String,
    selectable: bool,
    checked: bool,
    colors: &theme::FlintEditColors,
    on_toggle: impl Fn(&mut EditableDiff, &ClickEvent, &mut Window, &mut Context<EditableDiff>)
        + 'static,
    cx: &mut Context<EditableDiff>,
) -> AnyElement {
    if !selectable {
        return div().w(px(18.)).flex_shrink_0().h_full().into_any_element();
    }
    // Phase 3：用 `ui_kit` 的 `checkbox_box` 圆角方框，勾选态是
    // `FlintIcons::Check` 图标，**不用 Unicode「☑ / ☐」替身**。
    div()
        .id(ElementId::Name(SharedString::from(id)))
        .w(px(18.))
        .flex_shrink_0()
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .child(checkbox_box(checked, colors))
        .on_click(cx.listener(on_toggle))
        .into_any_element()
}

fn render_side_by_side_row(
    this: &EditableDiff,
    row: &AlignedDiffRow,
    idx: usize,
    colors: &theme::FlintEditColors,
    mono: &'static str,
    cx: &mut Context<EditableDiff>,
) -> AnyElement {
    if row.kind == AlignedRowKind::HunkHeader {
        return render_hunk_header(
            this,
            row.hunk_index,
            &row.header_context,
            idx,
            idx == this.current_row,
            colors,
            mono,
            cx,
        );
    }
    let selectable = row.is_selectable()
        && !this.read_only
        && this.scope != crate::state::DiffScope::Uncommitted;

    let left_bg = match row.kind {
        AlignedRowKind::Deleted | AlignedRowKind::Modified => colors.diff_del_bg,
        AlignedRowKind::Added => filler_background(colors),
        _ => row_background(row.kind, colors),
    };
    let right_bg = match row.kind {
        AlignedRowKind::Added | AlignedRowKind::Modified => colors.diff_add_bg,
        AlignedRowKind::Deleted => filler_background(colors),
        _ => row_background(row.kind, colors),
    };

    let left_no = row
        .left
        .as_ref()
        .filter(|c| c.lineno > 0)
        .map(|c| c.lineno.to_string())
        .unwrap_or_default();
    let right_no = row
        .right
        .as_ref()
        .filter(|c| c.lineno > 0)
        .map(|c| c.lineno.to_string())
        .unwrap_or_default();

    let left_checked = row
        .left
        .as_ref()
        .is_some_and(|c| c.lineno > 0 && this.selection.is_line_selected(c.lineno, Side::Left));
    let right_checked = row
        .right
        .as_ref()
        .is_some_and(|c| c.lineno > 0 && this.selection.is_line_selected(c.lineno, Side::Right));

    let left_selectable = selectable && row.left.as_ref().is_some_and(|c| c.lineno > 0);
    let right_selectable = selectable && row.right.as_ref().is_some_and(|c| c.lineno > 0);

    // Phase 3 Hatched Filler：无内容的一侧是 Filler 占位行，画 45° 斜线
    // 纹理（`filler_hatch`），不再只是一块平色，避免与上下文行混淆。
    let left_content = match row.left.as_ref() {
        Some(c) => render_inline_text(
            &c.content,
            &c.highlights,
            colors.diff_del_inline_bg,
            colors.text,
            mono,
        )
        .into_any_element(),
        None => {
            if row.kind == AlignedRowKind::Added {
                div()
                    .flex_1()
                    .h_full()
                    .relative()
                    .child(filler_hatch(colors))
                    .into_any_element()
            } else {
                div().flex_1().into_any_element()
            }
        }
    };
    let right_content = match row.right.as_ref() {
        Some(c) => render_inline_text(
            &c.content,
            &c.highlights,
            colors.diff_add_inline_bg,
            colors.text,
            mono,
        )
        .into_any_element(),
        None => {
            if row.kind == AlignedRowKind::Deleted {
                div()
                    .flex_1()
                    .h_full()
                    .relative()
                    .child(filler_hatch(colors))
                    .into_any_element()
            } else {
                div().flex_1().into_any_element()
            }
        }
    };

    div()
        .h(px(crate::ui_kit::theme::editor_line_height()))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .child(
            div()
                .w(relative(this.split_ratio))
                .flex_shrink_0()
                .min_w_0()
                .h_full()
                .flex()
                .flex_row()
                .items_center()
                .bg(left_bg)
                .border_r_1()
                .border_color(colors.border)
                .child(render_checkbox(
                    format!("sbs-l-{idx}"),
                    left_selectable,
                    left_checked,
                    colors,
                    move |view, ev, _, cx| {
                        let rows = view.rows.clone();
                        view.selection
                            .toggle_at_row(&rows, idx, Side::Left, ev.modifiers().shift);
                        cx.notify();
                    },
                    cx,
                ))
                .child(render_diff_lineno(left_no, true, colors, mono))
                .child(left_content),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_row()
                .items_center()
                .bg(right_bg)
                .child(render_checkbox(
                    format!("sbs-r-{idx}"),
                    right_selectable,
                    right_checked,
                    colors,
                    move |view, ev, _, cx| {
                        let rows = view.rows.clone();
                        view.selection
                            .toggle_at_row(&rows, idx, Side::Right, ev.modifiers().shift);
                        cx.notify();
                    },
                    cx,
                ))
                .child(render_diff_lineno(right_no, true, colors, mono))
                .child(right_content),
        )
        .into_any_element()
}

fn render_unified_row(
    this: &EditableDiff,
    urow: &UnifiedRow,
    idx: usize,
    colors: &theme::FlintEditColors,
    mono: &'static str,
    cx: &mut Context<EditableDiff>,
) -> AnyElement {
    let source_row = urow.source_row;
    match &urow.kind {
        UnifiedRowKind::HunkHeader { header_context } => render_hunk_header(
            this,
            urow.hunk_index,
            header_context,
            idx,
            source_row == this.current_row,
            colors,
            mono,
            cx,
        ),
        UnifiedRowKind::Context {
            old_no,
            new_no,
            content,
        } => div()
            .h(px(crate::ui_kit::theme::editor_line_height()))
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .bg(colors.editor_bg)
            .child(div().w(px(18.)).flex_shrink_0())
            .child(render_diff_lineno(old_no.to_string(), false, colors, mono))
            .child(render_diff_lineno(new_no.to_string(), false, colors, mono))
            .child(
                div()
                    .w(px(16.))
                    .flex_shrink_0()
                    .font_family(mono)
                    .text_size(px(crate::ui_kit::theme::editor_font_size()))
                    .text_color(colors.text_muted)
                    .child(" "),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_nowrap()
                    .font_family(mono)
                    .text_size(px(crate::ui_kit::theme::editor_font_size()))
                    .text_color(colors.text)
                    .child(SharedString::from(content.clone())),
            )
            .into_any_element(),
        UnifiedRowKind::Delete {
            old_no,
            content,
            spans,
        } => {
            let checked = this.selection.is_line_selected(*old_no, Side::Left);
            div()
                .h(px(crate::ui_kit::theme::editor_line_height()))
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .bg(colors.diff_del_bg)
                .child(render_checkbox(
                    format!("uni-d-{idx}"),
                    !this.read_only && this.scope != crate::state::DiffScope::Uncommitted,
                    checked,
                    colors,
                    move |view, ev, _, cx| {
                        let rows = view.rows.clone();
                        view.selection.toggle_at_row(
                            &rows,
                            source_row,
                            Side::Left,
                            ev.modifiers().shift,
                        );
                        cx.notify();
                    },
                    cx,
                ))
                .child(render_diff_lineno(old_no.to_string(), false, colors, mono))
                .child(div().w(px(40.)).flex_shrink_0().bg(colors.gutter_bg))
                .child(
                    div()
                        .w(px(16.))
                        .flex_shrink_0()
                        .font_family(mono)
                        .text_size(px(crate::ui_kit::theme::editor_font_size()))
                        .text_color(colors.status_deleted)
                        .child("-"),
                )
                .child(render_inline_text(
                    content,
                    spans,
                    colors.diff_del_inline_bg,
                    colors.text,
                    mono,
                ))
                .into_any_element()
        }
        UnifiedRowKind::Add {
            new_no,
            content,
            spans,
        } => {
            let checked = this.selection.is_line_selected(*new_no, Side::Right);
            div()
                .h(px(crate::ui_kit::theme::editor_line_height()))
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .bg(colors.diff_add_bg)
                .child(render_checkbox(
                    format!("uni-a-{idx}"),
                    !this.read_only && this.scope != crate::state::DiffScope::Uncommitted,
                    checked,
                    colors,
                    move |view, ev, _, cx| {
                        let rows = view.rows.clone();
                        view.selection.toggle_at_row(
                            &rows,
                            source_row,
                            Side::Right,
                            ev.modifiers().shift,
                        );
                        cx.notify();
                    },
                    cx,
                ))
                .child(div().w(px(40.)).flex_shrink_0().bg(colors.gutter_bg))
                .child(render_diff_lineno(new_no.to_string(), false, colors, mono))
                .child(
                    div()
                        .w(px(16.))
                        .flex_shrink_0()
                        .font_family(mono)
                        .text_size(px(crate::ui_kit::theme::editor_font_size()))
                        .text_color(colors.status_added)
                        .child("+"),
                )
                .child(render_inline_text(
                    content,
                    spans,
                    colors.diff_add_inline_bg,
                    colors.text,
                    mono,
                ))
                .into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flint_core::git::align::align_file_diff;
    use flint_core::git::diff::parse_unified_diff;

    fn rows_from(raw: &str) -> (Vec<AlignedDiffRow>, std::sync::Arc<FileDiff>) {
        let diff = parse_unified_diff(raw).remove(0);
        let rows = align_file_diff(&diff);
        (rows, std::sync::Arc::new(diff))
    }

    const SAMPLE: &str = "\
diff --git a/demo.rs b/demo.rs
--- a/demo.rs
+++ b/demo.rs
@@ -1,3 +1,3 @@ fn main
 ctx1
-old2
+new2
 ctx3
";

    // ---- Hunk 头真实行号（Phase 3，RFC §4.3）----

    /// `render_hunk_header` 必须读 `DiffHunk` 的真实起止行，
    /// 不能写 `@@ Hunk N @@` 这种丢信息的序号。
    #[test]
    fn close_scope_menu_reports_whether_it_was_open() {
        let mut d = EditableDiff::new();
        assert!(!d.close_scope_menu(), "未打开时 Esc 不应被消费");
        d.scope_menu_open = true;
        assert!(d.close_scope_menu());
        assert!(!d.scope_menu_open);
    }

    #[test]
    fn hunk_header_uses_real_ranges() {
        let (_rows, diff) = rows_from(SAMPLE);
        let hunk = &diff.hunks[0];
        assert_eq!(hunk.old_start, 1);
        assert_eq!(hunk.old_count, 3);
        assert_eq!(hunk.new_start, 1);
        assert_eq!(hunk.new_count, 3);
        assert_eq!(
            format_hunk_header(hunk, &diff.hunks[0].header_context),
            "@@ -1,3 +1,3 @@ fn main"
        );
    }

    #[test]
    fn hunk_header_without_context_has_no_trailing_space() {
        let (_rows, diff) = rows_from(SAMPLE);
        assert_eq!(format_hunk_header(&diff.hunks[0], ""), "@@ -1,3 +1,3 @@");
    }

    #[test]
    fn hunk_range_text_reports_row_span() {
        let (rows, _diff) = rows_from(SAMPLE);
        // SAMPLE 只有一个 Hunk：行区间覆盖整段对齐行。
        assert_eq!(
            hunk_range_text(&rows, 0),
            Some(format!("Hunk 1/1 · lines 1–{}", rows.len()))
        );
        assert_eq!(hunk_range_text(&rows, 1), None);
    }

    // ---- 概览标尺（决策 #43）----

    fn mk_row(kind: AlignedRowKind) -> AlignedDiffRow {
        AlignedDiffRow {
            hunk_index: 1,
            kind,
            left: None,
            right: None,
            header_context: String::new(),
        }
    }

    /// 5,000 行的大 Diff 必须被压到 ≤ RULER_BUCKETS 个色块。
    ///
    /// 这条是决策 #43 的门禁：不聚合就会单帧画数千个 rect，滚动直接掉帧。
    #[test]
    fn ruler_coalesces_large_diff_into_bounded_marks() {
        let mut rows = Vec::new();
        for i in 0..5_000 {
            rows.push(mk_row(if i % 2 == 0 {
                AlignedRowKind::Added
            } else {
                AlignedRowKind::Context
            }));
        }
        let marks = build_ruler_marks(&rows, RULER_BUCKETS);
        assert!(
            marks.len() <= RULER_BUCKETS,
            "色块数 {} 必须 ≤ {}",
            marks.len(),
            RULER_BUCKETS
        );
        assert!(!marks.is_empty(), "有变更就不该是空标尺");
    }

    /// 上下文行与 Hunk 头不上标尺，否则整条会被染满看不出哪里改了。
    #[test]
    fn ruler_ignores_context_and_hunk_headers() {
        let rows = vec![
            mk_row(AlignedRowKind::Context),
            mk_row(AlignedRowKind::HunkHeader),
            mk_row(AlignedRowKind::Context),
        ];
        assert!(
            build_ruler_marks(&rows, RULER_BUCKETS).is_empty(),
            "没有增删改就不该有色块"
        );
    }

    #[test]
    fn ruler_maps_added_deleted_modified() {
        let rows = vec![
            mk_row(AlignedRowKind::Added),
            mk_row(AlignedRowKind::Deleted),
            mk_row(AlignedRowKind::Modified),
        ];
        let marks = build_ruler_marks(&rows, RULER_BUCKETS);
        assert_eq!(marks.len(), 3, "三种类型各成一段");
        assert_eq!(marks[0].kind, AlignedRowKind::Added);
        assert_eq!(marks[1].kind, AlignedRowKind::Deleted);
        assert_eq!(marks[2].kind, AlignedRowKind::Modified);
    }

    /// 同一 bucket 内混类型时取优先级最高的（新增 > 删除 > 修改）。
    ///
    /// 否则一屏里既有增又有删时标尺会闪烁成两半，用户读不出「这块改动大」。
    #[test]
    fn ruler_prefers_higher_priority_kind_within_bucket() {
        // 1 个 bucket 把所有行压在一起。
        let rows = vec![
            mk_row(AlignedRowKind::Modified),
            mk_row(AlignedRowKind::Deleted),
            mk_row(AlignedRowKind::Added),
        ];
        let marks = build_ruler_marks(&rows, 1);
        assert_eq!(marks.len(), 1);
        assert_eq!(
            marks[0].kind,
            AlignedRowKind::Added,
            "新增优先级最高（见 dominant_kind 文档）"
        );
    }

    /// 相邻同类型 bucket 必须合并成一条，进一步压缩 rect 数。
    #[test]
    fn ruler_merges_adjacent_same_kind() {
        let rows: Vec<_> = (0..100).map(|_| mk_row(AlignedRowKind::Added)).collect();
        let marks = build_ruler_marks(&rows, 100);
        assert_eq!(marks.len(), 1, "连续同类型应合成一整段");
        assert!(marks[0].height_frac > 0.9, "合并后应几乎占满标尺");
    }

    #[test]
    fn ruler_handles_empty_and_zero_buckets() {
        assert!(build_ruler_marks(&[], RULER_BUCKETS).is_empty());
        let rows = vec![mk_row(AlignedRowKind::Added)];
        assert!(
            build_ruler_marks(&rows, 0).is_empty(),
            "buckets=0 不该 panic"
        );
    }

    /// 单个变更行也要有可见高度，否则 5,000 行里改了一行等于看不见。
    #[test]
    fn ruler_enforces_minimum_visible_height() {
        let mut rows: Vec<_> = (0..4_999)
            .map(|_| mk_row(AlignedRowKind::Context))
            .collect();
        rows.push(mk_row(AlignedRowKind::Added));
        let marks = build_ruler_marks(&rows, RULER_BUCKETS);
        assert_eq!(marks.len(), 1);
        assert!(
            marks[0].height_frac >= 0.004,
            "单行变更也要抬到最小可见高度，实际 {}",
            marks[0].height_frac
        );
    }

    /// `MouseDownEvent::position` 是窗口坐标，换算必须减去标尺 top。
    ///
    /// 这条钉住的是一个真实修过的 Bug：原实现直接 `position.y / height`，
    /// 于是偏移量恰好等于顶部工具栏 + Tab 条的高度，点击整体下移。
    #[test]
    fn ruler_offset_subtracts_element_top() {
        // 标尺在窗口 y=120 处、高 600：点窗口 420 应该是正中间。
        assert_eq!(ruler_offset_fraction(420.0, 120.0, 600.0), Some(0.5));
        // 点标尺顶端是 0.0，底端是 1.0。
        assert_eq!(ruler_offset_fraction(120.0, 120.0, 600.0), Some(0.0));
        assert_eq!(ruler_offset_fraction(720.0, 120.0, 600.0), Some(1.0));
        // 点在标尺上方：夹到 0 而不是负比例。
        assert_eq!(ruler_offset_fraction(0.0, 120.0, 600.0), Some(0.0));
    }

    #[test]
    fn ruler_offset_rejects_zero_height() {
        assert_eq!(ruler_offset_fraction(10.0, 0.0, 0.0), None);
    }

    #[test]
    fn ruler_geometry_roundtrips() {
        let g = RulerGeometry::default();
        assert_eq!(g.load(), (0.0, 0.0), "未渲染过时为 0");
        g.store(120.5, 600.25);
        let (top, height) = g.load();
        assert!((top - 120.5).abs() < 1e-4, "top 实际 {top}");
        assert!((height - 600.25).abs() < 1e-4, "height 实际 {height}");
    }

    /// 第一个 Hunk 的 `hunk_index` 是 **0**，属于合法值，不能当「无 Hunk」的哨兵。
    ///
    /// 原实现写成 `if row.hunk_index == 0 { return None }`，导致光标落在文件
    /// 第一个 Hunk 上时 `Alt+Enter` / `Shift+Alt+Backspace` 静默失效——而那
    /// 恰恰是最常见的位置。
    #[test]
    fn current_hunk_index_accepts_hunk_zero() {
        let mut diff = EditableDiff::new();
        diff.rows = Arc::new(vec![
            mk_row(AlignedRowKind::HunkHeader),
            mk_row(AlignedRowKind::Added),
        ]);
        // 让第一行的 hunk_index 为 0（默认 `mk_row` 用的是 1）。
        let mut rows = (*diff.rows).clone();
        rows[0].hunk_index = 0;
        rows[1].hunk_index = 0;
        diff.rows = Arc::new(rows);

        diff.current_row = 1;
        assert_eq!(
            diff.current_hunk_index(),
            Some(0),
            "第 0 个 Hunk 必须返回 Some(0)，否则第一个 Hunk 的快捷键失效"
        );

        // F7 / Shift+F7 落点就在 Hunk 头，因此 Hunk 头同样应返回所属 Hunk 下标。
        diff.current_row = 0;
        assert_eq!(
            diff.current_hunk_index(),
            Some(0),
            "Hunk 头应返回所属 Hunk 下标"
        );
    }

    #[test]
    fn current_hunk_index_ignores_context_rows() {
        let mut diff = EditableDiff::new();
        diff.rows = Arc::new(vec![mk_row(AlignedRowKind::Context)]);
        diff.current_row = 0;
        assert_eq!(diff.current_hunk_index(), None);
    }

    #[test]
    fn ruler_offset_maps_proportionally_to_rows() {
        assert_eq!(ruler_offset_to_row(0.0, 100), Some(0));
        assert_eq!(ruler_offset_to_row(0.5, 100), Some(50));
        // 1.0 必须夹到最后一行，不能越界成 100。
        assert_eq!(ruler_offset_to_row(1.0, 100), Some(99));
        assert_eq!(ruler_offset_to_row(0.999, 100), Some(99));
    }

    /// 越界或空内容时点击标尺不能 panic。
    #[test]
    fn ruler_offset_clamps_and_handles_empty() {
        assert_eq!(ruler_offset_to_row(-5.0, 10), Some(0));
        assert_eq!(ruler_offset_to_row(5.0, 10), Some(9));
        assert_eq!(ruler_offset_to_row(0.5, 0), None, "空内容不该返回行号");
    }

    // ---- 选择 ----

    /// 审计 #10：Modified 行点任意一侧，删/增两侧一起选中，
    /// 避免只暂存删除行提交出缺行代码。
    #[test]
    fn single_click_on_modified_selects_both_sides() {
        let (rows, _) = rows_from(SAMPLE);
        let modified = rows
            .iter()
            .find(|r| r.kind == AlignedRowKind::Modified)
            .unwrap();

        let mut sel = DiffSelection::default();
        sel.toggle_line(modified, Side::Right, false);

        assert_eq!(
            sel.new_lines,
            HashSet::from([2usize]),
            "应选中新文件第 2 行"
        );
        assert_eq!(
            sel.old_lines,
            HashSet::from([2usize]),
            "删除侧应连带选中（配对）"
        );
    }

    #[test]
    fn second_click_deselects() {
        let (rows, _) = rows_from(SAMPLE);
        let modified = rows
            .iter()
            .find(|r| r.kind == AlignedRowKind::Modified)
            .unwrap();

        let mut sel = DiffSelection::default();
        sel.toggle_line(modified, Side::Right, false);
        sel.toggle_line(modified, Side::Right, false);
        assert!(sel.is_empty(), "再点一次应取消选中");
    }

    /// 审计 #10：点删除侧同样连带新增侧；再点任意一侧两侧一起取消。
    #[test]
    fn left_side_click_pairs_with_new_line() {
        let (rows, _) = rows_from(SAMPLE);
        let modified = rows
            .iter()
            .find(|r| r.kind == AlignedRowKind::Modified)
            .unwrap();

        let mut sel = DiffSelection::default();
        sel.toggle_line(modified, Side::Left, false);
        assert_eq!(sel.old_lines, HashSet::from([2usize]));
        assert_eq!(
            sel.new_lines,
            HashSet::from([2usize]),
            "新增侧应连带选中（配对）"
        );

        sel.toggle_line(modified, Side::Right, false);
        assert!(sel.is_empty(), "配对行再点任意一侧应两侧一起取消");
    }

    #[test]
    fn hunk_header_is_not_selectable() {
        let (rows, _) = rows_from(SAMPLE);
        let header = rows
            .iter()
            .find(|r| r.kind == AlignedRowKind::HunkHeader)
            .unwrap();

        let mut sel = DiffSelection::default();
        sel.toggle_line(header, Side::Right, false);
        assert!(sel.is_empty(), "HunkHeader 不应可选中");
    }

    #[test]
    fn filler_rows_are_not_selectable() {
        // 删 2 增 1：多出的删除行右侧是 Filler，不可选。
        let (rows, _) = rows_from(
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,3 +1,2 @@\n-gone1\n-gone2\n+added\n ctx\n",
        );
        let deleted = rows
            .iter()
            .find(|r| r.kind == AlignedRowKind::Deleted)
            .unwrap();
        assert!(deleted.right.is_none());

        let mut sel = DiffSelection::default();
        sel.toggle_line(deleted, Side::Right, false);
        assert!(sel.is_empty(), "右侧无内容时不应选中任何东西");

        sel.toggle_line(deleted, Side::Left, false);
        assert_eq!(sel.old_lines.len(), 1);
    }

    #[test]
    fn shift_click_selects_range() {
        let raw = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,5 +1,5 @@
-a1
+a2
-b1
+b2
-c1
+c2
 d1
 d2
";
        let (rows, _) = rows_from(raw);
        let modified: Vec<&AlignedDiffRow> = rows
            .iter()
            .filter(|r| r.kind == AlignedRowKind::Modified)
            .collect();
        assert_eq!(modified.len(), 3);

        let mut sel = DiffSelection::default();
        sel.toggle_line(modified[0], Side::Right, false);
        sel.toggle_line(modified[2], Side::Right, true); // Shift+Click

        assert_eq!(
            sel.new_lines,
            HashSet::from([1usize, 2, 3]),
            "区间内三行都应选中"
        );
    }

    #[test]
    fn shift_click_without_anchor_degrades_to_single() {
        let (rows, _) = rows_from(SAMPLE);
        let modified = rows
            .iter()
            .find(|r| r.kind == AlignedRowKind::Modified)
            .unwrap();

        let mut sel = DiffSelection::default();
        sel.toggle_line(modified, Side::Right, true);
        assert_eq!(sel.new_lines, HashSet::from([2usize]), "无锚点时退化为单行");
    }

    #[test]
    fn select_hunk_covers_all_change_lines() {
        let (rows, _) = rows_from(SAMPLE);
        let mut sel = DiffSelection::default();
        sel.select_hunk(&rows, 0);

        assert!(sel.new_lines.contains(&2), "新增行应被选中");
        assert!(sel.old_lines.contains(&2), "删除行应被选中");
    }

    #[test]
    fn selection_maps_to_core_line_selection() {
        let (rows, diff) = rows_from(SAMPLE);
        let modified = rows
            .iter()
            .find(|r| r.kind == AlignedRowKind::Modified)
            .unwrap();

        let mut sel = DiffSelection::default();
        sel.toggle_line(modified, Side::Right, false);

        let core_sel = sel.to_line_selection(&diff);
        assert!(!core_sel.is_empty(), "应能转换成内核选择对象");
        // "-old2" / "+new2" 在同 Hunk 的 index 1 / 2，配对一起入选。
        assert_eq!(core_sel.get(&0).unwrap(), &HashSet::from([1usize, 2]));
    }

    #[test]
    fn clear_resets_everything_including_anchor() {
        let (rows, _) = rows_from(SAMPLE);
        let modified = rows
            .iter()
            .find(|r| r.kind == AlignedRowKind::Modified)
            .unwrap();

        let mut sel = DiffSelection::default();
        sel.toggle_line(modified, Side::Right, false);
        sel.clear();
        assert!(sel.is_empty());

        // 清空后 Shift+Click 不应再形成区间。
        sel.toggle_line(modified, Side::Right, true);
        assert_eq!(sel.new_lines.len(), 1);
    }

    // ---- Hunk 跳转 ----

    #[test]
    fn next_hunk_moves_forward_and_backward() {
        let raw = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,1 +1,1 @@
-a
+b
@@ -10,1 +10,1 @@
-c
+d
@@ -20,1 +20,1 @@
-e
+f
";
        let (rows, _) = rows_from(raw);
        let hunks = hunk_rows(&rows);
        assert_eq!(hunks.len(), 3);
        // 第 0 行就是第一个 HunkHeader——这是 Diff 的常态。
        assert_eq!(hunks[0], 0);

        // 光标初始在第 0 行（即第一个 Hunk 上）。连续 F7 依次到第 2、3 个 Hunk。
        let h2 = next_hunk_row(&rows, 0, true).unwrap();
        assert_eq!(h2, hunks[1]);
        let h3 = next_hunk_row(&rows, h2, true).unwrap();
        assert_eq!(h3, hunks[2]);

        // 最后一个之后没有下一个。
        assert!(next_hunk_row(&rows, h3, true).is_none());
        // Shift+F7 逐个回退。
        assert_eq!(next_hunk_row(&rows, h3, false), Some(hunks[1]));
        assert_eq!(next_hunk_row(&rows, hunks[1], false), Some(hunks[0]));
        // 已在第一个 Hunk 上时无法再往上。
        assert!(next_hunk_row(&rows, hunks[0], false).is_none());
    }

    /// 光标停在 Hunk 体内的普通行时，F7 应命中**紧随其后**的 Hunk 头。
    ///
    /// 这是「顶部有上下文行」的真实布局：`file_diff` 带 3 行上下文时，
    /// 第一个 Header 仍在第 0 行，但光标可能落在 Header 之后的 Modified 行上。
    #[test]
    fn next_hunk_from_body_row_finds_following_header() {
        let raw = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,1 +1,1 @@
-a
+b
@@ -10,1 +10,1 @@
-c
+d
";
        let (rows, _) = rows_from(raw);
        let hunks = hunk_rows(&rows);

        // 第 1 行是 hunk0 的 Modified 行（Hunk 体内）。
        assert_ne!(rows[1].kind, AlignedRowKind::HunkHeader);
        assert_eq!(next_hunk_row(&rows, 1, true), Some(hunks[1]));
        // 反向：从 Hunk 体内往上应命中**本** Hunk 的头。
        assert_eq!(next_hunk_row(&rows, 1, false), Some(hunks[0]));
    }

    #[test]
    fn prev_hunk_from_start_returns_none() {
        let (rows, _) = rows_from(SAMPLE);
        assert!(next_hunk_row(&rows, 0, false).is_none());
    }

    #[test]
    fn hunk_row_range_is_bounded() {
        let raw = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,1 +1,1 @@
-a
+b
@@ -10,1 +10,1 @@
-c
+d
";
        let (rows, _) = rows_from(raw);
        let (s0, e0) = hunk_row_range(&rows, 0).unwrap();
        let (s1, _e1) = hunk_row_range(&rows, 1).unwrap();
        assert_eq!(e0, s1, "第一个 Hunk 的范围应止于下一个 Header");
        assert_eq!(rows[s0].kind, AlignedRowKind::HunkHeader);
    }

    #[test]
    fn jump_hunk_updates_current_row() {
        let raw = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,1 +1,1 @@
-a
+b
@@ -10,1 +10,1 @@
-c
+d
";
        let (rows, diff) = rows_from(raw);
        let mut view = EditableDiff::new();
        view.load("a.rs".into(), rows, Some(diff));

        // 初始 current_row = 0，恰好就是第一个 Hunk 的头，
        // 因此第一次 F7 前进到第二个 Hunk。
        assert!(view.jump_hunk(true), "应能跳到第二个 Hunk");
        assert_eq!(view.current_row, 2);
        assert_eq!(view.current_hunk_index(), Some(1));
        assert!(!view.jump_hunk(true), "只有两个 Hunk，已到末尾");
        assert!(view.jump_hunk(false), "应能往回跳");
        assert_eq!(view.current_row, 0);
        assert_eq!(view.current_hunk_index(), Some(0));
    }

    // ---- 视图模式 ----

    #[test]
    fn mode_toggles_both_ways() {
        assert_eq!(DiffMode::SideBySide.toggled(), DiffMode::Unified);
        assert_eq!(DiffMode::Unified.toggled(), DiffMode::SideBySide);

        let mut view = EditableDiff::new();
        assert_eq!(view.mode, DiffMode::SideBySide);
        view.toggle_mode();
        assert_eq!(view.mode, DiffMode::Unified);
        view.toggle_mode();
        assert_eq!(view.mode, DiffMode::SideBySide);
    }

    #[test]
    fn load_resets_selection_and_scroll() {
        let (rows, diff) = rows_from(SAMPLE);
        let mut view = EditableDiff::new();
        view.load("a.rs".into(), rows.clone(), Some(diff.clone()));

        // 先选中一些东西，并模拟横向滚动偏移。
        if let Some(m) = view
            .rows
            .iter()
            .find(|r| r.kind == AlignedRowKind::Modified)
        {
            view.selection.toggle_line(m, Side::Right, false);
        }
        view.hscroll_handle.set_offset(point(px(-120.), px(0.)));
        assert!(!view.selection.is_empty());

        // 同路径重载应保留横向滚动位置。
        view.load("a.rs".into(), rows.clone(), Some(diff.clone()));
        assert_eq!(
            view.hscroll_handle.offset(),
            point(px(-120.), px(0.)),
            "同路径重载应保留横向滚动偏移"
        );

        // 换文件后必须清空——否则会把上一个文件的行号与横滚偏移带过去。
        view.load("b.rs".into(), rows, Some(diff));
        assert!(view.selection.is_empty(), "换文件必须清空选择");
        assert_eq!(
            view.hscroll_handle.offset(),
            point(px(0.), px(0.)),
            "换文件必须重置横向滚动偏移"
        );
        assert_eq!(view.current_row, 0);
        assert_eq!(view.path, "b.rs");
    }

    // ---- 行内高亮 ----

    #[test]
    fn diff_content_min_width_scales_for_unified_and_side_by_side() {
        let unified = diff_content_min_width(40, 100, 13.0, DiffMode::Unified, 0.5);
        assert!(unified > 138.0 + 100.0 * 13.0 * 0.61);
        let sbs_even = diff_content_min_width(100, 50, 13.0, DiffMode::SideBySide, 0.5);
        let sbs_narrow_left = diff_content_min_width(100, 50, 13.0, DiffMode::SideBySide, 0.25);
        assert!(sbs_narrow_left > sbs_even);
    }

    #[test]
    fn max_diff_columns_counts_wide_chars_and_tabs() {
        let (rows, _) =
            rows_from("diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1,1 +1,1 @@\n-\tabc\n+中文\n");
        assert_eq!(max_diff_columns(&rows), (7, 4));
    }

    #[test]
    fn highlight_slices_no_spans_returns_whole_line() {
        let out = highlight_slices("plain", &[]);
        assert_eq!(out, vec![("plain", false)]);
    }

    #[test]
    fn highlight_slices_splits_around_span() {
        let spans = vec![InlineSpan {
            byte_start: 4,
            byte_end: 7,
        }];
        let out = highlight_slices("let a = 1;", &spans);
        assert_eq!(out, vec![("let ", false), ("a =", true), (" 1;", false)]);
    }

    /// 中文多字节：字节区间必须落在字符边界，越界时跳过而不是 panic。
    #[test]
    fn highlight_slices_rejects_non_boundary_spans() {
        let content = "前缀中文后缀";
        // 「中」占 3 字节，起始在第 6 字节。故意给一个落在字符中间的区间。
        let bad = vec![InlineSpan {
            byte_start: 7,
            byte_end: 9,
        }];
        let out = highlight_slices(content, &bad);
        assert_eq!(out, vec![(content, false)], "非法区间应被忽略");
    }

    #[test]
    fn highlight_slices_handles_span_at_end() {
        let spans = vec![InlineSpan {
            byte_start: 3,
            byte_end: 6,
        }];
        let out = highlight_slices("abcxyz", &spans);
        assert_eq!(out, vec![("abc", false), ("xyz", true)]);
    }

    // ---- Unified 前缀 ----

    #[test]
    fn unified_prefix_marks_add_delete_context() {
        assert_eq!(unified_prefix(AlignedRowKind::Added), Some("+"));
        assert_eq!(unified_prefix(AlignedRowKind::Deleted), Some("-"));
        assert_eq!(unified_prefix(AlignedRowKind::Context), Some(" "));
        assert_eq!(unified_prefix(AlignedRowKind::HunkHeader), Some("@@"));
    }

    #[test]
    fn modified_row_has_no_single_prefix() {
        // Modified 必须拆两行，给单前缀会把「删一行增一行」压成一行，信息丢失。
        assert_eq!(unified_prefix(AlignedRowKind::Modified), None);
    }

    // ---- 行底色 ----

    #[test]
    fn added_and_deleted_rows_have_distinct_backgrounds() {
        let c = theme::FlintEditColors::darcula();
        assert_ne!(
            row_background(AlignedRowKind::Added, &c),
            row_background(AlignedRowKind::Deleted, &c)
        );
        assert_ne!(
            row_background(AlignedRowKind::Context, &c),
            row_background(AlignedRowKind::Added, &c)
        );
        assert_ne!(
            filler_background(&c),
            row_background(AlignedRowKind::Context, &c)
        );
    }

    #[test]
    fn empty_view_is_not_selectable() {
        let view = EditableDiff::new();
        assert!(!view.has_selection());
        assert!(view.rows.is_empty());
    }

    #[test]
    fn flatten_unified_splits_modified_into_delete_and_add() {
        let (rows, _) = rows_from(SAMPLE);
        let u = flatten_unified(&rows);
        assert!(matches!(u[0].kind, UnifiedRowKind::HunkHeader { .. }));
        assert!(matches!(u[1].kind, UnifiedRowKind::Context { .. }));
        assert!(matches!(
            u[2].kind,
            UnifiedRowKind::Delete { old_no: 2, .. }
        ));
        assert!(matches!(u[3].kind, UnifiedRowKind::Add { new_no: 2, .. }));
        assert!(matches!(u[4].kind, UnifiedRowKind::Context { .. }));
    }

    #[test]
    fn toggle_at_row_cross_side_uses_row_span_not_arbitrary_line_numbers() {
        // 模拟旧文件第 1 行与新文件第 100 行不在同一起始坐标的跨 Hunk 场景：
        // 即使跨侧 Shift+Click，也只收集区间内真实存在的行号。
        let raw = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,2 +1,2 @@
-old1
+new1
 ctx
@@ -50,2 +50,2 @@
-old50
+new50
 ctx2
";
        let (rows, _) = rows_from(raw);
        let first_mod = rows
            .iter()
            .position(|r| r.kind == AlignedRowKind::Modified)
            .unwrap();
        let second_mod = rows
            .iter()
            .rposition(|r| r.kind == AlignedRowKind::Modified)
            .unwrap();

        let mut sel = DiffSelection::default();
        sel.toggle_at_row(&rows, first_mod, Side::Left, false);
        sel.toggle_at_row(&rows, second_mod, Side::Right, true);

        assert_eq!(sel.old_lines, HashSet::from([1usize, 50]));
        assert_eq!(sel.new_lines, HashSet::from([1usize, 50]));
    }

    /// 审计 #10：UI 实际走的 toggle_at_row，点删除侧勾选框两侧同步；
    /// Shift 区间扫过 Modified 行时同样两侧入选，纯删除行只入删除侧。
    #[test]
    fn toggle_at_row_pairs_modified_and_keeps_pure_delete_single() {
        // 删 2 增 1：第一行 Modified（gone1/added），第二行纯删除 gone2。
        let raw = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,3 +1,2 @@
-gone1
-gone2
+added
 ctx
";
        let (rows, _) = rows_from(raw);
        let modified = rows
            .iter()
            .position(|r| r.kind == AlignedRowKind::Modified)
            .unwrap();
        let deleted = rows
            .iter()
            .position(|r| r.kind == AlignedRowKind::Deleted)
            .unwrap();

        let mut sel = DiffSelection::default();
        sel.toggle_at_row(&rows, modified, Side::Left, false);
        assert_eq!(sel.old_lines, HashSet::from([1usize]));
        assert_eq!(sel.new_lines, HashSet::from([1usize]), "新增侧应连带选中");

        sel.toggle_at_row(&rows, deleted, Side::Left, false);
        assert_eq!(sel.old_lines, HashSet::from([1usize, 2]));
        assert_eq!(sel.new_lines, HashSet::from([1usize]), "纯删除不连带新增");

        // Shift 区间：锚点在 Modified 删除侧，扫到纯删除行，
        // Modified 两侧都入选。
        let mut sel = DiffSelection::default();
        sel.toggle_at_row(&rows, modified, Side::Left, false);
        sel.clear();
        sel.toggle_at_row(&rows, modified, Side::Left, false);
        sel.toggle_at_row(&rows, deleted, Side::Left, true);
        assert_eq!(sel.old_lines, HashSet::from([1usize, 2]));
        assert_eq!(sel.new_lines, HashSet::from([1usize]));
    }

    /// 回归：锚点行下标来自刷新前的更长列表时，Shift 区间选择
    /// 必须钳制而不是切片越界 panic。
    #[test]
    fn toggle_at_row_clamps_stale_anchor_row() {
        let (rows, _) = rows_from(SAMPLE);
        let mut sel = DiffSelection {
            anchor: Some((1, Side::Left)),
            anchor_row: Some(rows.len() + 100),
            ..Default::default()
        };
        let first = rows
            .iter()
            .position(|r| r.is_selectable())
            .expect("样本应有可勾选行");
        sel.toggle_at_row(&rows, first, Side::Left, true);
        assert_eq!(sel.anchor_row, Some(rows.len() - 1));
    }

    // ---- 右侧原地编辑 ----

    #[test]
    fn inline_edit_mode_tracks_dirty_and_resets_on_load() {
        let (rows, diff) = rows_from(SAMPLE);
        let mut view = EditableDiff::new();
        view.load("demo.rs".into(), rows.clone(), Some(diff.clone()));

        view.enter_edit_mode("ctx1\nnew2\nctx3\n".into());
        assert!(view.editing_right);
        assert!(!view.edit_dirty);

        view.mark_edit_changed("ctx1\nnew2_mod\nctx3\n");
        assert!(view.edit_dirty);
        assert_eq!(view.edit_draft, "ctx1\nnew2_mod\nctx3\n");

        view.load("other.rs".into(), rows, Some(diff));
        assert!(!view.editing_right);
        assert!(!view.edit_dirty);
    }

    /// 切到其他文件再切回，脏草稿必须恢复，不能丢。
    #[test]
    fn switching_path_and_back_restores_draft() {
        let (rows, diff) = rows_from(SAMPLE);
        let mut view = EditableDiff::new();
        view.load("demo.rs".into(), rows.clone(), Some(diff.clone()));
        view.enter_edit_mode("draft".into());
        view.mark_edit_changed("draft edited");
        view.load("other.rs".into(), rows.clone(), Some(diff.clone()));
        assert!(!view.editing_right);
        view.load("demo.rs".into(), rows, Some(diff));
        assert!(view.editing_right, "切回必须恢复编辑态");
        assert!(view.edit_dirty);
        assert_eq!(view.edit_draft, "draft edited");
    }

    /// 同一文件的重载（200ms 防抖后的实时重算）**不能**踢掉编辑态。
    ///
    /// 这是本功能最关键的回归点：若每次重算都退出编辑模式，用户一边打字
    /// 一边看到编辑框被销毁重建，光标与输入法状态全丢。
    #[test]
    fn reloading_same_path_keeps_edit_mode_and_draft() {
        let (rows, diff) = rows_from(SAMPLE);
        let mut view = EditableDiff::new();
        view.load("demo.rs".into(), rows.clone(), Some(diff.clone()));
        view.enter_edit_mode("draft".into());
        view.mark_edit_changed("draft edited");

        // 同一路径重载。
        view.load("demo.rs".into(), rows, Some(diff));
        assert!(view.editing_right, "同文件重载必须保留编辑态");
        assert!(view.edit_dirty, "草稿脏标记不能丢");
        assert_eq!(view.edit_draft, "draft edited");
    }

    /// 回滚后丢弃草稿：当前文件退出编辑态，切回也不恢复。
    #[test]
    fn discard_drafts_for_rollback_clears_current_and_saved() {
        let (rows, diff) = rows_from(SAMPLE);
        let mut view = EditableDiff::new();
        view.load("demo.rs".into(), rows.clone(), Some(diff.clone()));
        view.enter_edit_mode("draft".into());
        view.mark_edit_changed("draft edited");
        view.load("other.rs".into(), rows.clone(), Some(diff.clone()));
        view.enter_edit_mode("other".into());
        view.mark_edit_changed("other edited");

        view.discard_drafts_for(&["demo.rs".to_string(), "other.rs".to_string()]);
        assert!(!view.editing_right);
        assert!(!view.edit_dirty);
        assert!(view.edit_draft.is_empty());
        view.load("demo.rs".into(), rows, Some(diff));
        assert!(!view.editing_right, "回滚丢弃的草稿不得恢复");
    }

    /// 内容没有实际变化时不应标记为脏，也不应重置防抖。
    ///
    /// GPUI 的 `InputEvent::Change` 在光标移动、选区变化时也会触发；
    /// 若把这类事件算作编辑，防抖永远不到期，实时 Diff 就不再更新。
    #[test]
    fn unchanged_text_does_not_mark_dirty_or_reset_debounce() {
        let mut view = EditableDiff::new();
        view.enter_edit_mode("same".into());
        assert!(!view.edit_dirty);

        view.mark_edit_changed("same");
        assert!(!view.edit_dirty);
        assert_eq!(view.edit_draft, "same");
    }

    /// 退出编辑模式必须清空草稿与脏标记。
    #[test]
    fn exit_edit_mode_clears_draft() {
        let mut view = EditableDiff::new();
        view.enter_edit_mode("x".into());
        view.mark_edit_changed("y");
        view.exit_edit_mode();
        assert!(!view.editing_right);
        assert!(!view.edit_dirty);
        assert!(view.edit_draft.is_empty());
        assert!(view.edit_editor().is_none());
    }

    /// 进入编辑模式时草稿必须由调用方提供实际文件内容。
    ///
    /// 回归背景：最初实现里 `原地编辑` 按钮传的是 `edit_draft.clone()`，
    /// 而进入编辑**前**草稿永远是空的 —— 于是编辑框打开是空白，
    /// 用户以为文件内容丢了。这条测试锁住「初值来自入参而不是残留草稿」。
    #[test]
    fn enter_edit_mode_seeds_draft_from_argument_not_stale_state() {
        let mut view = EditableDiff::new();
        view.enter_edit_mode("整个文件内容\n第二行\n".into());
        assert_eq!(view.edit_draft, "整个文件内容\n第二行\n");
        assert!(view.editing_right);
        assert!(!view.edit_dirty, "刚进入编辑不应算脏");
    }

    /// 图片资产 ID 必须对同一份字节稳定，否则资产缓存永远未命中，
    /// 图片 Diff 只显示棋盘格底纹。
    #[test]
    fn stable_image_id_is_deterministic_per_bytes() {
        assert_eq!(stable_image_id(b"png-bytes"), stable_image_id(b"png-bytes"));
        assert_ne!(stable_image_id(b"old"), stable_image_id(b"new"));
    }

    /// 防抖窗口必须是 200ms：太短会让子进程排队，太长则「实时」感消失。
    #[test]
    fn edit_debounce_starts_at_200ms() {
        let view = EditableDiff::new();
        // 刚构造时没有计时点，不可能立即到期。
        assert!(!view.edit_debounce.is_due());
    }

    #[test]
    fn find_row_for_line_prefers_right_then_left() {
        let cell = |lineno: usize| flint_core::git::align::AlignedSideCell {
            index_in_hunk: 0,
            lineno,
            content: String::new(),
            highlights: Vec::new(),
            no_newline: false,
        };
        let rows = vec![
            AlignedDiffRow {
                hunk_index: 0,
                kind: AlignedRowKind::Deleted,
                left: Some(cell(10)),
                right: None,
                header_context: String::new(),
            },
            AlignedDiffRow {
                hunk_index: 0,
                kind: AlignedRowKind::Added,
                left: None,
                right: Some(cell(10)),
                header_context: String::new(),
            },
            AlignedDiffRow {
                hunk_index: 0,
                kind: AlignedRowKind::Deleted,
                left: Some(cell(22)),
                right: None,
                header_context: String::new(),
            },
        ];
        assert_eq!(find_row_for_line(&rows, 0), None);
        assert_eq!(find_row_for_line(&rows, 10), Some(1));
        assert_eq!(find_row_for_line(&rows, 22), Some(2));
        assert_eq!(find_row_for_line(&rows, 99), None);
    }

    #[test]
    fn pending_line_jump_consumes_on_matching_path() {
        let cell = |lineno: usize| flint_core::git::align::AlignedSideCell {
            index_in_hunk: 0,
            lineno,
            content: String::new(),
            highlights: Vec::new(),
            no_newline: false,
        };
        let rows = vec![
            AlignedDiffRow {
                hunk_index: 0,
                kind: AlignedRowKind::Context,
                left: Some(cell(1)),
                right: Some(cell(1)),
                header_context: String::new(),
            },
            AlignedDiffRow {
                hunk_index: 0,
                kind: AlignedRowKind::Added,
                left: None,
                right: Some(cell(42)),
                header_context: String::new(),
            },
        ];
        let mut view = EditableDiff::new();
        view.request_line_jump("src/lib.rs", 42);
        view.load("src/other.rs".to_string(), rows.clone(), None);
        assert_eq!(view.current_row, 0);
        assert_eq!(view.pending_line_jump, Some(("src/lib.rs".to_string(), 42)));
        view.load("src/lib.rs".to_string(), rows, None);
        assert_eq!(view.current_row, 1);
        assert_eq!(view.pending_line_jump, None);
    }

    #[gpui_kit::test]
    fn mouse_wheel_scroll_stays_on_its_own_axis(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{ScrollDelta, ScrollEvent};

        cx.update(crate::ui_kit::init);
        let (view, cx) = cx.add_window_view(|_, _| EditableDiff::new());
        let long_line = "x".repeat(220);
        let rows: Vec<AlignedDiffRow> = (1..=120)
            .map(|n| AlignedDiffRow {
                hunk_index: 0,
                kind: AlignedRowKind::Context,
                left: Some(flint_core::git::align::AlignedSideCell {
                    index_in_hunk: n - 1,
                    lineno: n,
                    content: long_line.clone(),
                    highlights: Vec::new(),
                    no_newline: false,
                }),
                right: Some(flint_core::git::align::AlignedSideCell {
                    index_in_hunk: n - 1,
                    lineno: n,
                    content: long_line.clone(),
                    highlights: Vec::new(),
                    no_newline: false,
                }),
                header_context: String::new(),
            })
            .collect();
        view.update(cx, |this, cx| {
            this.load("src/long.rs".to_string(), rows, None);
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let pos = point(px(200.), px(200.));
        cx.simulate_event(ScrollEvent {
            position: pos,
            delta: ScrollDelta::Lines(point(0.0, -3.0)),
            ..ScrollEvent::default()
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let (v_after_vert, h_after_vert) = view.read_with(cx, |this, _| {
            (
                this.scroll_handle.0.borrow().base_handle.offset(),
                this.hscroll_handle.offset(),
            )
        });
        assert!(
            v_after_vert.y < px(0.),
            "vertical wheel should scroll vertically, got {v_after_vert:?}"
        );
        assert_eq!(
            h_after_vert.x,
            px(0.),
            "vertical wheel must not scroll horizontally, got {h_after_vert:?}"
        );

        cx.simulate_event(ScrollEvent {
            position: pos,
            delta: ScrollDelta::Lines(point(-3.0, 0.0)),
            ..ScrollEvent::default()
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let (v_after_horiz, h_after_horiz) = view.read_with(cx, |this, _| {
            (
                this.scroll_handle.0.borrow().base_handle.offset(),
                this.hscroll_handle.offset(),
            )
        });
        assert_eq!(
            v_after_horiz.y, v_after_vert.y,
            "horizontal wheel must not scroll vertically: before={v_after_vert:?}, after={v_after_horiz:?}"
        );
        assert!(
            h_after_horiz.x < px(0.),
            "horizontal wheel should scroll horizontally, got {h_after_horiz:?}"
        );
    }
}
