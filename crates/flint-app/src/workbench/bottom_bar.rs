//! 底部只读 Git 命令执行日志面板。
//!
//! 设计要求：
//! - 环形缓冲保留最近 **500** 条记录（命令、耗时 ms、退出码、完整 stdout/stderr）。
//! - 任意写命令失败（pre-commit hook 拦截、SSH 鉴权失败）时自动高亮状态栏入口，
//!   并支持一键展开查看原始输出。
//!
//! 这个面板存在的意义是「用户能看到 git 到底说了什么」。因此有两处刻意的设计：
//! 1. **不截断 stderr**。钩子拦截的信息常常在最后几行，截断等于把线索删掉。
//! 2. **失败行整行高亮**而不是只放一个小红点。底栏是最后才被注意到的区域。

use crate::i18n::tr;
use crate::ui_kit::prelude::*;

use crate::state::GitLogStore;
use crate::ui_kit::motion;
use crate::ui_kit::theme;

/// 底栏面板。
///
/// 面板自身只持有日志；`GitLogStore` 由 `main.rs` 侧注入并在写命令完成后 `push`。
/// 之所以不把日志塞进 `RepoStore`：日志是跨仓库累积的（切仓库后
/// 用户仍想回看上一个仓库的失败命令），而 `RepoStore` 会在切仓库时整体替换。
pub struct BottomBar {
    /// 停靠面板必需的焦点句柄；`dock.rs` 里的 `Focusable` 实现要读它。
    pub(crate) focus: FocusHandle,
    pub log: GitLogStore,
    /// 当前滚动到的下标（0 = 最新）。
    pub scroll_offset: usize,
}

impl BottomBar {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            log: GitLogStore::new(),
            scroll_offset: 0,
        }
    }

    /// 面板标题（停靠 Tab 上显示）。
    pub fn panel_title(&self) -> &'static str {
        tr("Git Log", "Git 日志")
    }

    /// 记录一条命令结果并通知重绘。
    pub fn record(&mut self, outcome: flint_core::CommandOutcome, cx: &mut Context<Self>) {
        self.log.push(outcome);
        // 新记录总是插到最前，因此重新看最新一条。
        self.scroll_offset = 0;
        cx.notify();
    }

    /// 展开底栏时清掉未读失败标记。
    pub fn mark_seen(&mut self, cx: &mut Context<Self>) {
        self.log.mark_seen();
        cx.notify();
    }
}

/// 单条记录的一行摘要。
///
/// 三段的取舍：
/// - 时间是相对值（`12ms` / `1.2s`），绝对值对排查没意义。
/// - 命令原文保留，因为用户要复现时直接复制它。
/// - 退出码为 0 时不显示，减少噪声。
pub fn summary_line(outcome: &flint_core::CommandOutcome) -> String {
    let duration = if outcome.duration_ms < 1000 {
        format!("{}ms", outcome.duration_ms)
    } else {
        format!("{:.1}s", outcome.duration_ms as f64 / 1000.0)
    };

    let status = if outcome.success {
        duration
    } else {
        match outcome.exit_code {
            Some(code) => {
                if crate::i18n::is_zh() {
                    format!("{duration} · 退出码 {code}")
                } else {
                    format!("{duration} · exit code {code}")
                }
            }
            None => format!("{duration} · {}", tr("no exit code", "无退出码")),
        }
    };

    format!("{} · {}", outcome.command, status)
}

impl Render for BottomBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);
        let mono = theme::mono_font_family(cx);
        let entries = self.log.entries();

        let mut list = div()
            .id("bottom-bar-list")
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .overflow_y_scroll();

        if entries.is_empty() {
            list = list.child(empty_state(
                FlintIconName::Terminal,
                tr("No Git commands yet", "暂无 Git 命令记录"),
                tr(
                    "Stage, Commit, Pull and other operations will appear here.",
                    "执行 Stage / Commit / Pull 等操作后会显示在这里。",
                ),
                &colors,
            ));
        } else {
            // 最新在前。只渲染可视范围内的一小段：底栏高度有限，
            // 一次画 500 行会拖慢整个窗口的重绘（每帧都要走一遍布局）。
            const VISIBLE: usize = 40;
            for (idx, outcome) in entries
                .iter()
                .rev()
                .skip(self.scroll_offset)
                .take(VISIBLE)
                .enumerate()
            {
                let failed = !outcome.success;
                let color = if failed {
                    colors.danger
                } else {
                    colors.text_muted
                };
                let bg = if failed {
                    colors.log_error
                } else {
                    colors.editor_bg
                };

                let mut row = div()
                    .id(ElementId::Name(SharedString::from(format!(
                        "gitlog-{}-{}",
                        self.scroll_offset + idx,
                        outcome.duration_ms
                    ))))
                    .flex()
                    .flex_col()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .bg(bg)
                    .border_b_1()
                    .border_color(colors.border_hairline)
                    .child(
                        div()
                            .font_family(mono)
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(color)
                            .child(SharedString::from(summary_line(outcome))),
                    );

                // 失败时把完整 stderr 摊开——这正是用户需要的信息。
                if failed && !outcome.stderr.is_empty() {
                    row = row.child(
                        div()
                            .font_family(mono)
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.danger)
                            .child(SharedString::from(outcome.stderr.clone())),
                    );
                }

                list = list.child(row);
            }
        }

        motion::panel_in(
            "panel-bottom-in",
            div()
                .flex()
                .flex_col()
                .size_full()
                .bg(colors.editor_bg)
                .child(panel_header(
                    "GIT COMMANDS",
                    vec![pill(
                        if crate::i18n::is_zh() {
                            format!("{} 条", self.log.entries().len())
                        } else {
                            format!("{} entries", self.log.entries().len())
                        },
                        PillTone::Neutral,
                        &colors,
                    )
                    .into_any_element()],
                    &colors,
                ))
                .child(list),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flint_core::CommandOutcome;

    fn outcome(cmd: &str, success: bool, code: Option<i32>, duration_ms: u64) -> CommandOutcome {
        CommandOutcome {
            command: cmd.to_string(),
            success,
            exit_code: code,
            stdout: String::new(),
            stderr: String::new(),
            duration_ms,
        }
    }

    #[test]
    fn summary_line_formats_ms_and_seconds() {
        let fast = summary_line(&outcome("git status", true, Some(0), 42));
        assert_eq!(fast, "git status · 42ms");

        let slow = summary_line(&outcome("git push", true, Some(0), 1500));
        assert_eq!(slow, "git push · 1.5s");
    }

    #[test]
    fn summary_line_includes_exit_code_only_on_failure() {
        let ok = summary_line(&outcome("git commit", true, Some(0), 10));
        assert!(!ok.contains("exit code"));

        let err = summary_line(&outcome("git commit", false, Some(1), 10));
        assert!(err.contains("exit code 1"));

        let killed = summary_line(&outcome("git push", false, None, 10));
        assert!(killed.contains("no exit code"));
    }
}
