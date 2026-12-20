//! AI 代码审查结果弹窗（Phase 1）。
//!
//! - 复用 `flint_core::ai_review` 的 `PreparedReviewDiff` / `ReviewResult` /
//!   `ReviewFinding` / `ReviewSeverity`。
//! - 使用 `dialog_shell` 保持与分支/标签/对比弹窗一致的遮罩、宽度与焦环语义。
//! - **永不硬阻断 Commit**：审查结果仅供人工参考，支持一键复制 Markdown 摘要，
//!   点击带文件路径的条目可跳转只读/变更 Diff 视图。
//! - `ReviewScope::BranchCompare` 预留给 Phase 2：后续只需从 `BranchCompareDialog`
//!   传入三点 diff 即可复用本弹窗，无需重复造 UI。

use crate::i18n::tr;
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme;
use crate::workbench::dialog_shell as shell;

use flint_core::ai_review::{PreparedReviewDiff, ReviewFinding, ReviewResult, ReviewSeverity};

/// 弹窗宽度：比通用列表弹窗略宽，便于展示 `file:line`、`summary` 与 `suggestion`。
const REVIEW_DIALOG_WIDTH: f32 = 660.0;

/// 审查来源范围。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewScope {
    /// 已暂存变更（默认优先）。
    Staged,
    /// 未暂存变更（无暂存时的回退）。
    Unstaged,
    /// Phase 2 预留：分支对比三点 diff。
    #[allow(dead_code)]
    BranchCompare { base: String, head: String },
}

impl ReviewScope {
    pub fn label(&self) -> String {
        match self {
            Self::Staged => tr("Staged changes", "已暂存变更").to_string(),
            Self::Unstaged => tr("Unstaged changes", "未暂存变更").to_string(),
            Self::BranchCompare { base, head } => format!("{base}...{head}"),
        }
    }

    pub fn is_staged(&self) -> bool {
        matches!(self, Self::Staged)
    }
}

/// 根据暂存与未暂存是否为空，选择本次审查的默认范围（staged 优先，回退 unstaged）。
pub fn choose_review_scope(has_staged: bool, has_unstaged: bool) -> Option<ReviewScope> {
    if has_staged {
        Some(ReviewScope::Staged)
    } else if has_unstaged {
        Some(ReviewScope::Unstaged)
    } else {
        None
    }
}

/// 严重度徽章短文案。
pub fn severity_badge(severity: ReviewSeverity) -> &'static str {
    match severity {
        ReviewSeverity::Bug => "Bug",
        ReviewSeverity::Risk => "Risk",
        ReviewSeverity::Nit => "Nit",
    }
}

/// 格式化 `file:line` 位置文本。
pub fn format_finding_location(file: &str, line: Option<usize>) -> String {
    let trimmed = file.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    match line {
        Some(n) if n > 0 => format!("{trimmed}:{n}"),
        _ => trimmed.to_string(),
    }
}

/// 将审查结果格式化为便于粘贴到 PR / IM 的 Markdown 摘要。
pub fn format_review_summary_markdown(
    scope: &ReviewScope,
    result: &ReviewResult,
    truncated: bool,
    skipped_files: usize,
    is_zh: bool,
) -> String {
    let mut out = String::new();
    if is_zh {
        out.push_str(&format!("### AI 代码审查（{}）\n", scope.label()));
        if truncated || skipped_files > 0 {
            out.push_str(&format!(
                "> 提示：已跳过 {skipped_files} 个噪声文件{}\n",
                if truncated {
                    "，且因字符预算已截断部分 diff"
                } else {
                    ""
                }
            ));
        }
        if result.findings.is_empty() {
            out.push_str("\n未发现需要关注的问题。\n");
            return out;
        }
        if result.used_fallback {
            out.push_str("> 注意：模型未返回标准 JSON，以下为纯文本摘要。\n");
        }
    } else {
        out.push_str(&format!("### AI Code Review ({})\n", scope.label()));
        if truncated || skipped_files > 0 {
            out.push_str(&format!(
                "> Note: skipped {skipped_files} noise file(s){}\n",
                if truncated {
                    ", diff truncated due to budget"
                } else {
                    ""
                }
            ));
        }
        if result.findings.is_empty() {
            out.push_str("\nNo issues found.\n");
            return out;
        }
        if result.used_fallback {
            out.push_str("> Note: model did not return valid JSON; showing plain-text summary.\n");
        }
    }

    out.push('\n');
    for f in &result.findings {
        let loc = format_finding_location(&f.file, f.line);
        if loc.is_empty() {
            out.push_str(&format!(
                "- **[{}]** {}\n",
                severity_badge(f.severity),
                f.summary
            ));
        } else {
            out.push_str(&format!(
                "- **[{}]** `{loc}` — {}\n",
                severity_badge(f.severity),
                f.summary
            ));
        }
        if let Some(sug) = f
            .suggestion
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let prefix = if is_zh { "建议" } else { "Suggestion" };
            out.push_str(&format!("  - {prefix}: {sug}\n"));
        }
    }
    out
}

/// 审查弹窗状态数据。
#[derive(Debug, Clone)]
pub enum AiReviewModalState {
    Idle,
    Loading {
        scope: ReviewScope,
        profile_name: String,
    },
    Loaded {
        scope: ReviewScope,
        result: ReviewResult,
        included_files: usize,
        skipped_files: usize,
        omitted_files: usize,
        truncated: bool,
    },
    Error {
        scope: Option<ReviewScope>,
        message: String,
    },
}

/// 审查弹窗发出的事件。
#[derive(Debug, Clone)]
pub enum AiReviewModalEvent {
    Cancel,
    OpenFinding {
        file: String,
        line: Option<usize>,
        staged: bool,
    },
    Dismiss,
}

impl EventEmitter<AiReviewModalEvent> for AiReviewModal {}

/// AI 代码审查结果弹窗。
pub struct AiReviewModal {
    pub open: bool,
    pub state: AiReviewModalState,
    copied: bool,
    overlay_focus: OverlayFocus,
}

impl Default for AiReviewModal {
    fn default() -> Self {
        Self::new()
    }
}

impl AiReviewModal {
    pub fn new() -> Self {
        Self {
            open: false,
            state: AiReviewModalState::Idle,
            copied: false,
            overlay_focus: OverlayFocus::new(),
        }
    }

    pub fn with_window(_window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self::new()
    }

    pub fn show_loading(
        &mut self,
        scope: ReviewScope,
        profile_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.open {
            self.overlay_focus.capture_from(window, &*cx);
        }
        self.open = true;
        self.copied = false;
        self.state = AiReviewModalState::Loading {
            scope,
            profile_name,
        };
        cx.notify();
    }

    pub fn show_result(
        &mut self,
        scope: ReviewScope,
        prepared: &PreparedReviewDiff,
        result: ReviewResult,
        cx: &mut Context<Self>,
    ) {
        self.copied = false;
        self.state = AiReviewModalState::Loaded {
            scope,
            result,
            included_files: prepared.included_files,
            skipped_files: prepared.skipped_files,
            omitted_files: prepared.omitted_files,
            truncated: prepared.truncated,
        };
        cx.notify();
    }

    pub fn show_error(
        &mut self,
        scope: Option<ReviewScope>,
        message: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.open {
            self.overlay_focus.capture_from(window, &*cx);
        }
        self.open = true;
        self.copied = false;
        self.state = AiReviewModalState::Error { scope, message };
        cx.notify();
    }

    pub fn hide_and_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = false;
        self.copied = false;
        self.overlay_focus.restore_to(window, cx);
        cx.notify();
    }

    fn severity_color(severity: ReviewSeverity, colors: &theme::FlintEditColors) -> Hsla {
        match severity {
            ReviewSeverity::Bug => colors.danger,
            ReviewSeverity::Risk => colors.warning,
            ReviewSeverity::Nit => colors.text_muted,
        }
    }
}

impl Render for AiReviewModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.open {
            return div().into_any_element();
        }
        let colors = theme::colors(cx);
        let is_zh = crate::i18n::is_zh();

        let title = tr("AI Code Review", "AI 代码审查");
        let hint = tr(
            "Advisory only · Esc to close",
            "仅供参考（不阻断提交）· Esc 关闭",
        );

        let body: AnyElement = match &self.state {
            AiReviewModalState::Idle => div().into_any_element(),
            AiReviewModalState::Loading {
                scope,
                profile_name,
            } => div()
                .py_6()
                .flex()
                .flex_col()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .text_size(px(theme::ui_font_size()))
                        .text_color(colors.text)
                        .child(if is_zh {
                            format!("正在用 {profile_name} 审查{}…", scope.label())
                        } else {
                            format!("Reviewing {} with {profile_name}…", scope.label())
                        }),
                )
                .child(
                    div()
                        .text_size(px(theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(tr(
                            "Diff will be sent to the configured AI endpoint",
                            "Diff 将发送到所配置的 AI 端点",
                        )),
                )
                .into_any_element(),
            AiReviewModalState::Error { scope, message } => div()
                .p_3()
                .rounded(px(theme::RADIUS_MD))
                .bg(colors.surface_hover)
                .flex()
                .flex_col()
                .gap_1()
                .when_some(scope.clone(), |d, s| {
                    d.child(
                        div()
                            .text_size(px(theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(s.label()),
                    )
                })
                .child(shell::error_text(message.clone(), cx))
                .into_any_element(),
            AiReviewModalState::Loaded {
                scope,
                result,
                included_files,
                skipped_files,
                omitted_files,
                truncated,
            } => {
                let mut notices: Vec<String> = Vec::new();
                if *truncated {
                    notices.push(if is_zh {
                        format!("Diff 超出字符预算，已截断并省略 {omitted_files} 个文件")
                    } else {
                        format!("Diff truncated due to budget ({omitted_files} file(s) omitted)")
                    });
                }
                if *skipped_files > 0 {
                    notices.push(if is_zh {
                        format!("已自动跳过 {skipped_files} 个噪声/二进制文件")
                    } else {
                        format!("Skipped {skipped_files} noise/binary file(s)")
                    });
                }
                if result.used_fallback {
                    notices.push(
                        tr(
                            "Model did not return valid JSON; showing plain-text summary.",
                            "模型未返回合法 JSON，已降级为纯文本摘要展示。",
                        )
                        .to_string(),
                    );
                }

                let meta_line = if is_zh {
                    format!(
                        "{} · 已审查 {} 个文件 · {} 条发现",
                        scope.label(),
                        included_files,
                        result.findings.len()
                    )
                } else {
                    format!(
                        "{} · {} file(s) reviewed · {} finding(s)",
                        scope.label(),
                        included_files,
                        result.findings.len()
                    )
                };

                let mut section = div().flex().flex_col().gap_2().child(
                    div()
                        .text_size(px(theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(meta_line),
                );

                for notice in notices {
                    section = section.child(
                        div()
                            .px_2()
                            .py_1()
                            .rounded(px(theme::RADIUS_MD))
                            .bg(colors.surface_hover)
                            .text_size(px(theme::ui_font_size_xs()))
                            .text_color(colors.warning)
                            .child(notice),
                    );
                }

                if result.findings.is_empty() {
                    section = section.child(
                        div()
                            .py_6()
                            .flex()
                            .justify_center()
                            .text_size(px(theme::ui_font_size()))
                            .text_color(colors.text_secondary)
                            .child(tr("No issues found.", "未发现需要关注的问题。")),
                    );
                } else {
                    let mut list = div()
                        .id("ai-review-findings-list")
                        .max_h(px(shell::DIALOG_LIST_MAX_H))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap_1();
                    let staged = scope.is_staged();
                    for (idx, finding) in result.findings.iter().enumerate() {
                        list = list.child(render_finding_row(idx, finding, staged, &colors, cx));
                    }
                    section = section.child(list);
                }

                section.into_any_element()
            }
        };

        let mut footer = div().flex().flex_row().items_center().justify_end().gap_2();
        match &self.state {
            AiReviewModalState::Loading { .. } => {
                footer = footer.child(
                    shell::dialog_button(
                        "ai-review-cancel-button",
                        tr("Cancel", "取消"),
                        ButtonVariant::Secondary,
                        window,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.hide_and_restore(window, cx);
                        cx.emit(AiReviewModalEvent::Cancel);
                    })),
                );
            }
            AiReviewModalState::Loaded {
                scope,
                result,
                truncated,
                skipped_files,
                ..
            } => {
                let md = format_review_summary_markdown(
                    scope,
                    result,
                    *truncated,
                    *skipped_files,
                    is_zh,
                );
                let copy_label = if self.copied {
                    tr("Copied", "已复制")
                } else {
                    tr("Copy Summary", "复制摘要")
                };
                footer = footer
                    .child(
                        shell::dialog_button(
                            "ai-review-copy-button",
                            copy_label,
                            ButtonVariant::Secondary,
                            window,
                            cx,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(md.clone()));
                            this.copied = true;
                            cx.notify();
                        })),
                    )
                    .child(
                        shell::dialog_button(
                            "ai-review-close-button",
                            tr("Close", "关闭"),
                            ButtonVariant::Primary,
                            window,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.hide_and_restore(window, cx);
                            cx.emit(AiReviewModalEvent::Dismiss);
                        })),
                    );
            }
            _ => {
                footer = footer.child(
                    shell::dialog_button(
                        "ai-review-close-button",
                        tr("Close", "关闭"),
                        ButtonVariant::Secondary,
                        window,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.hide_and_restore(window, cx);
                        cx.emit(AiReviewModalEvent::Dismiss);
                    })),
                );
            }
        }

        shell::card("ai-review-card", REVIEW_DIALOG_WIDTH, cx)
            .child(shell::header(title, hint, cx))
            .child(body)
            .child(footer)
            .into_any_element()
    }
}

fn render_finding_row(
    idx: usize,
    finding: &ReviewFinding,
    staged: bool,
    colors: &theme::FlintEditColors,
    cx: &mut Context<AiReviewModal>,
) -> Stateful<Div> {
    let badge = severity_badge(finding.severity);
    let badge_color = AiReviewModal::severity_color(finding.severity, colors);
    let loc = format_finding_location(&finding.file, finding.line);
    let clickable = !finding.file.trim().is_empty();
    let file_clone = finding.file.clone();
    let line = finding.line;

    let mut row = shell::list_row(format!("ai-review-finding-{idx}"), false, cx)
        .flex()
        .flex_col()
        .gap_1()
        .flex_shrink_0()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .min_w_0()
                .child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py_0p5()
                        .rounded(px(theme::RADIUS_SM))
                        .bg(colors.surface_hover)
                        .text_size(px(theme::ui_font_size_xs()))
                        .text_color(badge_color)
                        .child(SharedString::from(badge)),
                )
                .when(!loc.is_empty(), |d| {
                    d.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme::ui_font_size_xs()))
                            .text_color(colors.accent)
                            .child(loc),
                    )
                }),
        )
        .child(
            div()
                .text_size(px(theme::ui_font_size()))
                .text_color(colors.text)
                .child(finding.summary.clone()),
        );

    if let Some(sug) = finding
        .suggestion
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        row = row.child(
            div()
                .text_size(px(theme::ui_font_size_xs()))
                .text_color(colors.text_secondary)
                .child(if crate::i18n::is_zh() {
                    format!("建议：{sug}")
                } else {
                    format!("Suggestion: {sug}")
                }),
        );
    }

    if clickable {
        row = row.on_click(cx.listener(move |this, _, window, cx| {
            this.hide_and_restore(window, cx);
            cx.emit(AiReviewModalEvent::OpenFinding {
                file: file_clone.clone(),
                line,
                staged,
            });
        }));
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choose_review_scope_prefers_staged_then_unstaged() {
        assert_eq!(choose_review_scope(true, true), Some(ReviewScope::Staged));
        assert_eq!(
            choose_review_scope(false, true),
            Some(ReviewScope::Unstaged)
        );
        assert_eq!(choose_review_scope(false, false), None);
    }

    #[test]
    fn severity_badge_maps_all_variants() {
        assert_eq!(severity_badge(ReviewSeverity::Bug), "Bug");
        assert_eq!(severity_badge(ReviewSeverity::Risk), "Risk");
        assert_eq!(severity_badge(ReviewSeverity::Nit), "Nit");
    }

    #[test]
    fn format_finding_location_with_and_without_line() {
        assert_eq!(format_finding_location("src/a.rs", Some(42)), "src/a.rs:42");
        assert_eq!(format_finding_location("src/a.rs", None), "src/a.rs");
        assert_eq!(format_finding_location("", Some(3)), "");
    }

    #[test]
    fn format_review_summary_includes_scope_and_findings() {
        let result = ReviewResult {
            findings: vec![ReviewFinding {
                severity: ReviewSeverity::Bug,
                file: "src/lib.rs".to_string(),
                line: Some(10),
                summary: "Possible unwrap panic".to_string(),
                suggestion: Some("Return Option instead".to_string()),
            }],
            used_fallback: false,
        };
        let md = format_review_summary_markdown(&ReviewScope::Staged, &result, true, 2, false);
        assert!(md.contains("Staged changes"));
        assert!(md.contains("skipped 2 noise file(s)"));
        assert!(md.contains("truncated"));
        assert!(md.contains("**[Bug]** `src/lib.rs:10`"));
        assert!(md.contains("Suggestion: Return Option instead"));
    }
}
