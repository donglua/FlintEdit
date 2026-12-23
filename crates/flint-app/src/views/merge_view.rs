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
//! 因此需要把 `MergeRegion` 序列**拍平成对齐行**：
//! - 区域内的最大行数是 `max(ours.len(), theirs.len(), base.len())`，
//!   不足的侧用空行补齐；
//! - 每个区域前插一行区域头（显示冲突序号与可用的操作）；
//! - Result 栏显示该区域「当前会输出什么」，未解决时显示占位提示。
//!
//! 逐块操作对齐 Android Studio：每侧分别决定，`»` / `«` 把该侧
//! 采纳进 Result，`×` 忽略该侧；冲突区两侧都处理完才算解决，
//! 只处理一侧是部分解决（Result 先预览、不能写回），两侧都忽略
//! 保留 Base。自动区只有改动侧有操作，忽略即撤销自动采纳。
//! 操作样式（箭头 / 文字）由 Settings → Git 配置。
//!
//! 二进制冲突没有行级结构，走独立的二选一横幅（`git checkout --ours/--theirs`
//! + `git add`），不做逐行选择——对二进制做行级 LCS 只会产出损坏的文件。

use crate::i18n::tr;
use crate::ui_kit::prelude::*;

use flint_core::git::merge::{
    ConflictResolution, MergeFile, MergeRegion, MergeRegionKind, MergeSide, SideDecision,
};

use crate::workbench::settings::{merge_accept_style, MergeAcceptStyle};

use crate::ui_kit::theme;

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
        /// 当前解决方式（区域头文案区分部分解决 / 已忽略）。
        resolution: ConflictResolution,
        /// 两侧决定状态（箭头 / 忽略按钮的激活态）。
        ours_decision: SideDecision,
        theirs_decision: SideDecision,
    },
    /// 内容行：三侧各自的文本。
    Content {
        region_index: usize,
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
}

impl EventEmitter<MergeViewEvent> for MergeView {}

/// 三方合并视图状态。
pub struct MergeView {
    pub(crate) focus: Option<FocusHandle>,
    /// 当前文件；`None` 表示没有打开任何冲突文件。
    pub file: Option<MergeFile>,
    /// 拍平后的对齐行（`load` 时重建一次，渲染只读）。
    pub rows: Vec<MergeRow>,
    /// 已解决到哪一处冲突（用于「下一处未解决」循环）。
    pub cursor: usize,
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
        self.file = Some(file);
        self.cursor = 0;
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

    /// 清空。
    pub fn clear(&mut self) {
        self.file = None;
        self.rows.clear();
        self.cursor = 0;
        self.editing_region = None;
        self.edit_input = None;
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
        self.editing_region = Some(region_index);
        self.edit_input = Some(input);
    }

    /// 应用当前手工编辑区的文本为 `ConflictResolution::Custom`。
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

    /// 未解决的冲突区域数。
    pub fn unresolved_count(&self) -> usize {
        self.file
            .as_ref()
            .map(|f| f.unresolved_count())
            .unwrap_or(0)
    }

    /// 是否是二进制冲突（走二选一横幅）。
    pub fn is_binary(&self) -> bool {
        self.file.as_ref().is_some_and(|f| f.is_binary)
    }

    /// 对某个区域设置解决方式。
    ///
    /// 返回 `true` 表示确实改变了状态（区域存在、且是冲突区）。
    /// 非冲突区只允许在「自动区」上翻转（`AutoOurs` 改选 Theirs 之类），
    /// `Common` 区一律拒绝——它的两侧内容相同，改它没有意义，
    /// 允许改只会掩盖调用方的逻辑错误。
    pub fn apply_region_resolution(
        &mut self,
        region_index: usize,
        resolution: ConflictResolution,
    ) -> bool {
        let Some(file) = self.file.as_mut() else {
            return false;
        };
        let Some(region) = file.regions.get_mut(region_index) else {
            return false;
        };
        if region.kind == MergeRegionKind::Common {
            return false;
        }
        // 重复设置成同一状态视为无变化，避免界面出现虚假的「已解决」跳动。
        if region.resolution == resolution {
            return false;
        }
        region.resolution = resolution;
        // 重建对齐行：Result 栏的内容随解决状态变化。
        self.rows = flatten_merge_regions(&file.regions);
        true
    }

    /// 逐侧决定某个区域：采纳或忽略一侧（见
    /// `MergeRegion::decide_side`）。返回是否改变了状态。
    pub fn decide_side(&mut self, region_index: usize, side: MergeSide, accept: bool) -> bool {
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
        true
    }

    /// 全部冲突统一采纳某一侧。
    pub fn accept_all(&mut self, ours: bool) -> bool {
        let Some(file) = self.file.as_mut() else {
            return false;
        };
        let before: Vec<ConflictResolution> =
            file.regions.iter().map(|r| r.resolution.clone()).collect();
        file.accept_all(ours);
        let changed = file.regions.iter().map(|r| &r.resolution).ne(before.iter());
        self.rows = flatten_merge_regions(&file.regions);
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
        Some(target)
    }

    /// 最终合并结果（仍有未解决冲突时为 `None`）。
    pub fn rendered_result(&self) -> Option<String> {
        self.file.as_ref()?.render()
    }

    /// 全部冲突已解决且结果非空时，产出写回事件。
    ///
    /// 刻意要求 `rendered_result()` 非 `None`：`Some("")` 意味着用户把
    /// 整个文件的每一行都删掉了，这既可能是真实意图，也可能是误操作。
    /// 前者应当允许，因此这里只拦 `None`（未解决），不拦空串。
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

/// 把区域序列拍平成三栏对齐的行序列。
///
/// 这是「单列表三栏」方案的核心：一次拍平之后，渲染层的每一行都自带
/// 三侧内容，垂直对齐由布局保证，不需要任何滚动同步代码。
pub fn flatten_merge_regions(regions: &[MergeRegion]) -> Vec<MergeRow> {
    let mut rows = Vec::new();
    let mut conflict_no = 0usize;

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

        // Result 栏：已解决时逐行给出最终内容；未解决时整段留白。
        let result_lines: Option<Vec<String>> = region.resolved_lines();
        let result_len = result_lines.as_ref().map_or(0, Vec::len);
        let span = region
            .ours
            .len()
            .max(region.theirs.len())
            .max(region.base.len())
            .max(result_len);

        for line in 0..span {
            rows.push(MergeRow::Content {
                region_index: index,
                ours: region.ours.get(line).cloned(),
                theirs: region.theirs.get(line).cloned(),
                result: result_lines
                    .as_ref()
                    .and_then(|lines| lines.get(line).cloned()),
                kind: region.kind,
                resolved,
            });
        }
    }

    rows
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

/// 带解决方式的区域头文案：部分解决与已忽略必须和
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
        let unresolved = file.unresolved_count();
        let is_binary = file.is_binary;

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
            .child(
                div()
                    .text_size(px(crate::ui_kit::theme::ui_font_size()))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.text)
                    .child(SharedString::from(path.clone())),
            );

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
            toolbar = toolbar
                .child(pill(
                    if crate::i18n::is_zh() {
                        format!("未解决 {unresolved} 处")
                    } else {
                        format!("{unresolved} unresolved")
                    },
                    if unresolved == 0 {
                        PillTone::Added
                    } else {
                        PillTone::Conflict
                    },
                    &colors,
                ))
                .child(
                    FlintButton::new(tr("Accept All Ours", "全部采纳我方"))
                        .variant(ButtonVariant::Secondary)
                        .size(ButtonSize::Xs)
                        .render(&colors)
                        .id("merge-accept-ours-all")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.accept_all(true);
                            cx.notify();
                        })),
                )
                .child(
                    FlintButton::new(tr("Accept All Theirs", "全部采纳对方"))
                        .variant(ButtonVariant::Secondary)
                        .size(ButtonSize::Xs)
                        .render(&colors)
                        .id("merge-accept-theirs-all")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.accept_all(false);
                            cx.notify();
                        })),
                )
                .child(
                    FlintButton::new(tr("Next Unresolved", "下一处未解决"))
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .render(&colors)
                        .id("merge-next-conflict")
                        .text_color(colors.accent_text)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(region) = this.next_unresolved() {
                                // 滚到该区域头。`rows` 里区域头的下标需要现算：
                                // 拍平后的行数与区域内行数有关，不能直接用区域号。
                                if let Some(row_idx) = this.rows.iter().position(|r| {
                                    matches!(
                                        r,
                                        MergeRow::RegionHeader { region_index, .. }
                                            if *region_index == region
                                    )
                                }) {
                                    this.scroll_handle
                                        .scroll_to_item(row_idx, ScrollStrategy::Top);
                                }
                            }
                            cx.notify();
                        })),
                );
        }

        if !is_binary {
            toolbar = toolbar.child(
                div()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.text_muted)
                    .child(match merge_accept_style() {
                        MergeAcceptStyle::Arrows => tr(
                            "» / « accept a side · × ignore it",
                            "» / « 采纳该侧 · × 忽略该侧",
                        ),
                        MergeAcceptStyle::Text => tr(
                            "Accept or ignore each side per block",
                            "逐块采纳或忽略每一侧",
                        ),
                    }),
            );
        }

        // 「完成解决并暂存」在全部解决前禁用。
        let can_finish = !is_binary && unresolved == 0 && !self.saving;
        toolbar = toolbar.child(
            FlintButton::new(if self.saving {
                tr("Writing…", "写回中…")
            } else {
                tr("Finish and Stage", "完成解决并暂存")
            })
            .variant(ButtonVariant::Primary)
            .size(ButtonSize::Xs)
            .disabled(!can_finish)
            .render(&colors)
            .id("merge-finish")
            .when(can_finish, |d| {
                d.on_click(cx.listener(|this, _, _, cx| {
                    this.saving = true;
                    if let Some(ev) = this.finish() {
                        cx.emit(ev);
                    }
                    cx.notify();
                }))
            }),
        );

        // ---- 二进制：二选一横幅 ----
        if is_binary {
            let path_ours = path.clone();
            let path_theirs = path.clone();
            return div()
                .flex()
                .flex_col()
                .size_full()
                .bg(colors.editor_bg)
                .child(toolbar)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .p_4()
                        .child(
                            div()
                                .text_size(px(crate::ui_kit::theme::ui_font_size()))
                                .text_color(colors.text)
                                .child(tr(
                                    "This file cannot be merged line by line; choose which side to keep:",
                                    "这个文件的冲突无法按行解决，请选择保留哪一侧：",
                                )),
                        )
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
                );
        }

        // ---- 文本：单列表三栏 ----
        let header_row = div()
            .flex()
            .flex_row()
            .w_full()
            .px_2()
            .py_1()
            .bg(colors.chrome_bg)
            .border_b_1()
            .border_color(colors.border)
            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
            .text_color(colors.text_muted)
            .child(div().flex_1().child(tr("Ours", "Ours（我方）")))
            .child(div().flex_1().child(tr("Result", "Result（结果）")))
            .child(div().flex_1().child(tr("Theirs", "Theirs（对方）")));

        let list = uniform_list(
            "merge-rows",
            self.rows.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _window, cx| {
                let colors = theme::colors(cx);
                let mut out = Vec::with_capacity(range.len());
                for idx in range {
                    let Some(row) = this.rows.get(idx).cloned() else {
                        continue;
                    };
                    out.push(render_merge_row(row, &colors, cx));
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
                                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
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

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(colors.editor_bg)
            .child(toolbar)
            .when_some(custom_editor_bar, |d, bar| d.child(bar))
            .child(header_row)
            .child(div().flex_1().min_h_0().child(list))
            .when_some(self.error.clone(), |d, err| {
                d.child(
                    div()
                        .px_2()
                        .py_1()
                        .bg(colors.log_error)
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.danger)
                        .child(SharedString::from(err)),
                )
            })
    }
}

/// 某一侧的逐块操作：采纳（`»` / `«`）与忽略（`×`），
/// 或文字版「采纳 / 忽略」。箭头贴近 Result 栏：我方
/// 顺序 `[×][»]`、对方 `[«][×]`，与 Android Studio 一致。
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
            tr("Accept ours into result", "把我方采纳进结果"),
            tr(
                "Ignore ours (keep base for this block)",
                "忽略我方（本块保留原文）",
            ),
            FlintIconName::ChevronsRight,
        ),
        MergeSide::Theirs => (
            format!("merge-theirs-{region_index}"),
            format!("merge-ignore-theirs-{region_index}"),
            tr("Accept theirs into result", "把对方采纳进结果"),
            tr(
                "Ignore theirs (keep base for this block)",
                "忽略对方（本块保留原文）",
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
    colors: &theme::FlintEditColors,
    cx: &mut Context<MergeView>,
) -> AnyElement {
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
            // 区域头与内容行同为三段：左段尾部是我方操作、
            // 右段头部是对方操作，箭头都贴近中间 Result 栏；
            // 中段放「两边都留 / 编辑结果」。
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
                .h(px(crate::ui_kit::theme::editor_line_height().max(24.0)))
                .bg(region_bg(kind, resolved, colors))
                .border_t_1()
                .border_color(colors.border)
                .text_size(px(crate::ui_kit::theme::editor_font_size()))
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
            ours,
            theirs,
            result,
            kind,
            resolved,
            ..
        } => {
            let has_result = result.is_some();
            // 部分解决有 Result 预览，但底色仍按未解决画，
            // 避免误以为该块已经处理完。
            let bg = region_bg(kind, resolved, colors);
            let result_fg = if has_result {
                colors.text
            } else {
                colors.text_muted
            };
            let mono = theme::mono_font_family(cx);
            let cell = |content: Option<String>, fg: Hsla, bg_override: Option<Hsla>| -> Div {
                let mut c = div()
                    .flex_1()
                    .min_w_0()
                    .px_1()
                    .overflow_hidden()
                    .font_family(mono)
                    .text_size(px(crate::ui_kit::theme::editor_font_size()))
                    .text_color(fg)
                    .bg(bg_override.unwrap_or(bg));
                c = match content {
                    Some(text) => c.child(SharedString::from(text)),
                    // 该侧本行不存在：画成 Filler 底色，与 Diff 视图同一语义。
                    None => c.bg(colors.diff_filler_bg),
                };
                c
            };

            let result_bg = (kind == MergeRegionKind::Conflict && resolved && has_result)
                .then_some(colors.merge_resolved_bg);
            div()
                .flex()
                .flex_row()
                .w_full()
                .h(px(crate::ui_kit::theme::editor_line_height().max(24.0)))
                .child(cell(ours, colors.text, None))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .border_l_1()
                        .border_r_1()
                        .border_color(colors.border)
                        .child(cell(result, result_fg, result_bg)),
                )
                .child(cell(theirs, colors.text, None))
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
        // 区域 0：1 行；区域 1：ours 1 行、theirs 2 行 → 该区占 2 行。
        let regions = vec![common(&["a"]), conflict(&["o"], &["t1", "t2"])];
        let rows = flatten_merge_regions(&regions);
        // 2 个区域头 + 1 + 2 = 5 行。
        assert_eq!(rows.len(), 5);

        // 区域 1 的第二行：theirs 有值，ours 应为 None（Filler）。
        let last = rows.last().unwrap();
        match last {
            MergeRow::Content { ours, theirs, .. } => {
                assert!(ours.is_none(), "ours 侧不足时应为 None");
                assert_eq!(theirs.as_deref(), Some("t2"));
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
            if let MergeRow::Content { result, .. } = row {
                assert!(result.is_none(), "未解决区域不应产出 Result 内容");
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
        assert!(
            view.finish().is_none(),
            "仍有未解决冲突时不得产出 Resolve 事件"
        );
        view.apply_region_resolution(1, ConflictResolution::AcceptTheirs);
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

    /// 「下一处未解决」必须跳过已解决项，并在末尾绕回。
    #[test]
    fn next_unresolved_wraps_around() {
        let mut view = MergeView::new();
        view.load(MergeFile {
            path: "f.rs".into(),
            is_binary: false,
            regions: vec![conflict(&["a"], &["b"]), conflict(&["c"], &["d"])],
            ..MergeFile::default()
        });
        assert_eq!(view.next_unresolved(), Some(0));
        assert_eq!(view.next_unresolved(), Some(1));
        // 绕回第一处仍未解决的那条。
        assert_eq!(view.next_unresolved(), Some(0));

        view.apply_region_resolution(0, ConflictResolution::AcceptOurs);
        // 现在只剩 1 未解决，任意起点都会指向它。
        assert_eq!(view.next_unresolved(), Some(1));
    }

    /// 全部解决后没有「下一处」。
    #[test]
    fn next_unresolved_returns_none_when_all_resolved() {
        let mut view = MergeView::new();
        view.load(sample());
        view.accept_all(true);
        assert_eq!(view.next_unresolved(), None);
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
        // 该文件只有一个区域，下标为 0。
        assert!(
            view.apply_region_resolution(0, ConflictResolution::AcceptBoth { ours_first: false })
        );
        assert_eq!(view.rendered_result().as_deref(), Some("theirs\nours\n"));
    }

    #[test]
    fn empty_view_has_no_state() {
        let view = MergeView::new();
        assert_eq!(view.unresolved_count(), 0);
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
        assert!(view.finish().is_none(), "部分解决不得写回");
        // Result 预览已采纳侧，但行标记未解决。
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
        let auto = MergeRegion {
            kind: MergeRegionKind::AutoOurs,
            base: vec!["b".into()],
            ours: vec!["x".into()],
            theirs: vec!["b".into()],
            resolution: ConflictResolution::Unresolved,
        };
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
        // 已全部解决时 Accept All 仍应报告变化（翻转忽略）。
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
}
