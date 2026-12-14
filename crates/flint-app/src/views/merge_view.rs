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
//! 二进制冲突没有行级结构，走独立的二选一横幅（`git checkout --ours/--theirs`
//! + `git add`），不做逐行选择——对二进制做行级 LCS 只会产出损坏的文件。

use crate::ui_kit::prelude::*;

use flint_core::git::merge::{ConflictResolution, MergeFile, MergeRegion, MergeRegionKind};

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
    },
    /// 内容行：三侧各自的文本。
    Content {
        region_index: usize,
        /// Ours 侧文本；该侧本行不存在时为 `None`（画成 Filler）。
        ours: Option<String>,
        /// Theirs 侧文本。
        theirs: Option<String>,
        /// Result 栏文本；未解决时为 `None`。
        result: Option<String>,
        kind: MergeRegionKind,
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
        let input = cx.new(|cx| TextareaState::new(window, cx).placeholder("输入自定义合并结果…"));
        input.update(cx, |state, cx| {
            state.set_value(initial, window, cx);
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

    /// 全部冲突统一采纳某一侧。
    pub fn accept_all(&mut self, ours: bool) -> bool {
        let Some(file) = self.file.as_mut() else {
            return false;
        };
        let before = file.unresolved_count();
        file.accept_all(ours);
        let changed = file.unresolved_count() != before;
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

        rows.push(MergeRow::RegionHeader {
            region_index: index,
            kind: region.kind,
            conflict_no: is_conflict.then_some(conflict_no),
            resolved: region.resolution.is_resolved() || !is_conflict,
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
        MergeRegionKind::Common => "相同".to_string(),
        MergeRegionKind::AutoOurs => "自动：仅我方改动".to_string(),
        MergeRegionKind::AutoTheirs => "自动：仅对方改动".to_string(),
        MergeRegionKind::Conflict => {
            let no = conflict_no.unwrap_or(0);
            if resolved {
                format!("冲突 #{no}（已解决）")
            } else {
                format!("冲突 #{no}（未解决）")
            }
        }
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
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .text_size(px(crate::ui_kit::theme::ui_font_size()))
                        .text_color(colors.text_muted)
                        .child("从变更列表打开一个冲突文件以解决冲突"),
                );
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
            .px_2()
            .py_1()
            .bg(colors.chrome_bg)
            .border_b_1()
            .border_color(colors.border)
            .child(
                div()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.text)
                    .child(SharedString::from(path.clone())),
            );

        if is_binary {
            toolbar = toolbar.child(
                div()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.warning)
                    .child("二进制冲突：只能整文件二选一"),
            );
        } else {
            toolbar = toolbar
                .child(
                    div()
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(if unresolved == 0 {
                            colors.success
                        } else {
                            colors.status_conflicted
                        })
                        .child(SharedString::from(format!("未解决 {unresolved} 处"))),
                )
                .child(
                    div()
                        .id("merge-accept-ours-all")
                        .px_2()
                        .py_0p5()
                        .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                        .cursor_pointer()
                        .bg(colors.diff_hunk_bg)
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.text)
                        .child("全部采纳我方")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.accept_all(true);
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id("merge-accept-theirs-all")
                        .px_2()
                        .py_0p5()
                        .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                        .cursor_pointer()
                        .bg(colors.diff_hunk_bg)
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.text)
                        .child("全部采纳对方")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.accept_all(false);
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .id("merge-next-conflict")
                        .px_2()
                        .py_0p5()
                        .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                        .cursor_pointer()
                        .bg(colors.diff_hunk_bg)
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.accent_text)
                        .child("下一处未解决")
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

        // 「完成解决并暂存」在全部解决前禁用。
        let can_finish = !is_binary && unresolved == 0 && !self.saving;
        toolbar = toolbar.child(
            div()
                .id("merge-finish")
                .px_2()
                .py_0p5()
                .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                .when(can_finish, |d| d.cursor_pointer().bg(colors.accent))
                .when(!can_finish, |d| d.bg(colors.diff_hunk_bg))
                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                .text_color(if can_finish {
                    colors.accent_fg
                } else {
                    colors.text_muted
                })
                .child(if self.saving {
                    "写回中…"
                } else {
                    "完成解决并暂存"
                })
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
                                .child("这个文件的冲突无法按行解决，请选择保留哪一侧："),
                        )
                        .child(
                            div()
                                .id("merge-binary-ours")
                                .px_3()
                                .py_1()
                                .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                                .cursor_pointer()
                                .bg(colors.merge_ours_bg)
                                .text_size(px(crate::ui_kit::theme::ui_font_size()))
                                .text_color(colors.text)
                                .child("保留我方 (Ours)")
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(MergeViewEvent::ResolveBinary {
                                        path: path_ours.clone(),
                                        accept_ours: true,
                                    });
                                })),
                        )
                        .child(
                            div()
                                .id("merge-binary-theirs")
                                .px_3()
                                .py_1()
                                .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                                .cursor_pointer()
                                .bg(colors.merge_theirs_bg)
                                .text_size(px(crate::ui_kit::theme::ui_font_size()))
                                .text_color(colors.text)
                                .child("采用对方 (Theirs)")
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
            .child(div().flex_1().child("Ours（我方）"))
            .child(div().flex_1().child("Result（结果）"))
            .child(div().flex_1().child("Theirs（对方）"));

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
                                        .child(SharedString::from(format!(
                                            "手工编辑区域 #{}",
                                            region_idx + 1
                                        ))),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .gap_1()
                                        .child(
                                            div()
                                                .id("merge-custom-apply")
                                                .px_2()
                                                .py_0p5()
                                                .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                                                .cursor_pointer()
                                                .bg(colors.accent)
                                                .text_size(px(
                                                    crate::ui_kit::theme::ui_font_size_xs(),
                                                ))
                                                .text_color(colors.accent_fg)
                                                .child("应用")
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.apply_custom_edit(cx);
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            div()
                                                .id("merge-custom-cancel")
                                                .px_2()
                                                .py_0p5()
                                                .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                                                .cursor_pointer()
                                                .bg(colors.diff_hunk_bg)
                                                .text_size(px(
                                                    crate::ui_kit::theme::ui_font_size_xs(),
                                                ))
                                                .text_color(colors.text_muted)
                                                .child("取消")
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
        } => {
            let label = region_header_label(kind, conflict_no, resolved);
            let mut bar = div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .w_full()
                .h(px(crate::ui_kit::theme::editor_line_height().max(24.0)))
                .px_2()
                .bg(region_bg(kind, resolved, colors))
                .border_t_1()
                .border_color(colors.border)
                .text_size(px(crate::ui_kit::theme::editor_font_size()))
                .text_color(if kind == MergeRegionKind::Conflict && !resolved {
                    colors.status_conflicted
                } else {
                    colors.text_muted
                })
                .child(SharedString::from(label));

            // 只有冲突区与自动区需要操作按钮；Common 区无操作。
            if kind != MergeRegionKind::Common {
                let mut actions = div().flex().flex_row().items_center().gap_1();

                // `on_click` 只存在于 `StatefulInteractiveElement`（要求元素先
                // 有稳定 `id`），因此每个 pill 都必须带 id —— 这里用
                // `region_index + 动作` 拼出唯一 id，重复 id 会让点击命中错误元素。
                actions = actions.child(
                    div()
                        .id(ElementId::Name(SharedString::from(format!(
                            "merge-ours-{region_index}"
                        ))))
                        .px_1()
                        .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                        .cursor_pointer()
                        .bg(colors.merge_ours_bg)
                        .text_size(px(crate::ui_kit::theme::editor_font_size()))
                        .text_color(colors.text)
                        .child("采用我方")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.apply_region_resolution(
                                region_index,
                                ConflictResolution::AcceptOurs,
                            );
                            cx.notify();
                        })),
                );
                actions = actions.child(
                    div()
                        .id(ElementId::Name(SharedString::from(format!(
                            "merge-theirs-{region_index}"
                        ))))
                        .px_1()
                        .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                        .cursor_pointer()
                        .bg(colors.merge_theirs_bg)
                        .text_size(px(crate::ui_kit::theme::editor_font_size()))
                        .text_color(colors.text)
                        .child("采用对方")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.apply_region_resolution(
                                region_index,
                                ConflictResolution::AcceptTheirs,
                            );
                            cx.notify();
                        })),
                );

                if kind == MergeRegionKind::Conflict {
                    actions = actions.child(
                        div()
                            .id(ElementId::Name(SharedString::from(format!(
                                "merge-both-{region_index}"
                            ))))
                            .px_1()
                            .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                            .cursor_pointer()
                            .bg(colors.diff_hunk_bg)
                            .text_size(px(crate::ui_kit::theme::editor_font_size()))
                            .text_color(colors.text)
                            .child("两边都留")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.apply_region_resolution(
                                    region_index,
                                    ConflictResolution::AcceptBoth { ours_first: true },
                                );
                                cx.notify();
                            })),
                    );
                    // 「编辑结果」：打开内联手工编辑器，生成 `ConflictResolution::Custom`。
                    actions = actions.child(
                        div()
                            .id(ElementId::Name(SharedString::from(format!(
                                "merge-edit-{region_index}"
                            ))))
                            .px_1()
                            .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                            .cursor_pointer()
                            .bg(colors.diff_hunk_bg)
                            .text_size(px(crate::ui_kit::theme::editor_font_size()))
                            .text_color(colors.accent_text)
                            .child("编辑结果")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.begin_edit_region(region_index, window, cx);
                                cx.notify();
                            })),
                    );
                }

                bar = bar.child(actions);
            }
            bar.into_any_element()
        }
        MergeRow::Content {
            ours,
            theirs,
            result,
            kind,
            ..
        } => {
            let has_result = result.is_some();
            let bg = region_bg(kind, has_result, colors);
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

            let result_bg = (kind == MergeRegionKind::Conflict && has_result)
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
        assert!(region_header_label(MergeRegionKind::Conflict, Some(3), false).contains("未解决"));
        assert!(region_header_label(MergeRegionKind::Conflict, Some(3), true).contains("已解决"));
        assert!(!region_header_label(MergeRegionKind::AutoOurs, None, true).contains("冲突"));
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

    #[test]
    fn accept_both_preserves_all_resolved_result_lines_without_truncation() {
        let mut view = MergeView::new();
        view.load(MergeFile {
            path: "f.rs".into(),
            is_binary: false,
            regions: vec![conflict(&["o1", "o2"], &["t1", "t2", "t3"])],
        });
        assert!(
            view.apply_region_resolution(0, ConflictResolution::AcceptBoth { ours_first: true })
        );
        let result_rows: Vec<String> = view
            .rows
            .iter()
            .filter_map(|r| match r {
                MergeRow::Content { result: Some(s), .. } => Some(s.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(result_rows, vec!["o1", "o2", "t1", "t2", "t3"]);
    }
}
