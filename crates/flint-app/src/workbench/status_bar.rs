//! 状态栏：分支、编码（Reopen / Convert）、EOL（LF / CRLF）。
//!
//! 单列一个模块而不是塞进 `dock.rs`，因为它是**唯一**一个
//! 跨"仓库 + 当前文件"两个维度展示状态的地方：左边是仓库级信息（分支、
//! ahead/behind），右边是文件级信息（编码、换行符、大文件降级）。
//!
//! 编码的两个动作要区分清楚，这是最容易混淆的地方：
//!
//! - **Reopen**：只改变解码方式重新读盘，不写盘。用于「文件其实是 GBK」。
//! - **Convert**：把当前内容按新编码写出磁盘。用于「我要把它变成 UTF-8」。
//!
//! 前者可撤销（重开就行），后者不可逆，所以 Convert 必须有二次确认。

use crate::ui_kit::prelude::*;

use flint_core::text::encoding::EncodingChoice;

use crate::state::{sync_summary, RepoStore};
use crate::ui_kit::theme;

/// 编码选择器里的可选项。
///
/// 只列真正有意义的四种：UTF-8（事实标准）、UTF-8 BOM（Windows 兼容）、
/// GBK（中文旧文件主力）、UTF-16 LE（Windows 记事本默认）。
/// 不列 Big5 / Shift-JIS 一类——那会需要一个带搜索的长列表，
/// 与「状态栏一点就切」的定位冲突；确实需要的用户可以用 `Reopen` 之外的
/// 外部工具处理。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EncodingOption {
    Utf8,
    Utf8Bom,
    Gbk,
    Utf16Le,
}

impl EncodingOption {
    pub const ALL: [Self; 4] = [Self::Utf8, Self::Utf8Bom, Self::Gbk, Self::Utf16Le];

    pub fn label(&self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf8Bom => "UTF-8 BOM",
            Self::Gbk => "GBK",
            Self::Utf16Le => "UTF-16 LE",
        }
    }

    /// 转成内核的编码选择。
    ///
    /// UTF-8 系用专用变体（内核据此决定是否写 BOM），其它走 `UserForced`
    /// —— 这是**用户显式指定**而不是探测结果，语义上必须是 `UserForced`，
    /// 否则状态栏会显示成「GBK（探测）」，误导用户以为是自动识别的。
    pub fn to_choice(&self) -> EncodingChoice {
        match self {
            Self::Utf8 => EncodingChoice::Utf8,
            Self::Utf8Bom => EncodingChoice::Utf8Bom,
            Self::Gbk => EncodingChoice::UserForced("gbk".to_string()),
            Self::Utf16Le => EncodingChoice::UserForced("utf-16le".to_string()),
        }
    }
}

/// 状态栏向工作台发出的点击事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusBarEvent {
    OpenBottomBar,
    UndoDiscard,
    ToggleLineEnding,
    /// Reopen：按指定编码重新解码当前文件，**不改磁盘**。
    ReopenEncoding(EncodingChoice),
    /// Convert：按指定编码转码并覆盖写盘（不可逆，已二次确认）。
    ConvertEncoding(EncodingChoice),
}

impl EventEmitter<StatusBarEvent> for StatusBar {}

/// 状态栏根视图。
pub struct StatusBar {
    repo_store: Entity<RepoStore>,
    /// 当前显示的分支（跨仓库保留最近一次），未打开仓库时为空。
    pub branch: String,
    pub encoding: String,
    pub line_ending: String,
    /// 大文件降级提示；`None` 表示正常。
    pub degrade_reason: Option<String>,
    /// 最近一条失败命令的摘要，点击可展开底栏。
    pub last_failure: Option<String>,
    /// 最近操作提示（Toast）。
    pub toast: Option<String>,
    /// 撤销栈是否非空（非空时在状态栏显示「撤销回滚」）。
    pub can_undo_discard: bool,
    /// 活动编辑器光标（1-based 行/列）；无活动编辑器时隐藏 Ln/Col。
    pub cursor: Option<(usize, usize)>,
    /// 是否正在加载状态。
    pub loading: bool,
    /// 编码选择器是否展开。
    pub encoding_menu_open: bool,
    /// Convert 已选编码、等待二次确认。
    ///
    /// 这个状态必须存在实体上而不是局部变量：确认按钮与取消按钮分布在
    /// 两次独立的 render 之间，没有它就无法表达「正在等用户确认」。
    pub pending_convert: Option<EncodingChoice>,
}

impl StatusBar {
    pub fn new(repo_store: Entity<RepoStore>) -> Self {
        Self {
            repo_store,
            branch: String::new(),
            encoding: String::new(),
            line_ending: String::new(),
            degrade_reason: None,
            last_failure: None,
            toast: None,
            can_undo_discard: false,
            cursor: None,
            loading: false,
            encoding_menu_open: false,
            pending_convert: None,
        }
    }

    /// 从 `RepoStore` 同步一次展示状态。
    ///
    /// 每帧调用一次即可：状态栏字段全是廉价拷贝，没有 I/O。
    /// 之所以不在 `RepoStore` 变化时推送，是因为状态栏要读的数据分散在
    /// 状态、当前文件、日志三处，拉取式同步比分三处推送更不容易漏。
    pub fn sync_from(&mut self, cx: &App) {
        let store = self.repo_store.read(cx);
        self.branch = store.branch_name().to_string();
        self.encoding = store.active_encoding.clone().unwrap_or_default();
        self.line_ending = store.active_line_ending.unwrap_or("").to_string();
        self.loading = store.loading_status;
        self.can_undo_discard = !store.undo_ring.is_empty();
        self.degrade_reason = if store.large_file_mode {
            Some("大文件模式".to_string())
        } else {
            None
        };
    }
}

/// 状态栏右侧的编码标签。
///
/// 大文件降级时显示 `纯文本` 而不是猜测的编码——因为此时高亮已关闭，
/// 显示成 `UTF-8` 会让用户以为语法高亮「坏了」而不是「被有意关掉」。
pub fn encoding_label(encoding: &str, large_file: bool) -> String {
    if large_file {
        return "纯文本（大文件）".to_string();
    }
    if encoding.is_empty() {
        return String::new();
    }
    encoding.to_string()
}

/// 光标位置标签（1-based）。
pub fn cursor_label(cursor: Option<(usize, usize)>) -> Option<String> {
    cursor.map(|(line, col)| format!("Ln {line}, Col {col}"))
}

/// EOL 标签。`Mixed` 必须显式提示——混行是很多补丁冲突的根因。
pub fn eol_label(line_ending: &str) -> String {
    match line_ending {
        "LF" => "LF".to_string(),
        "CRLF" => "CRLF".to_string(),
        "Mixed" => "Mixed ⚠".to_string(),
        other => other.to_string(),
    }
}

impl Render for StatusBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_from(cx);
        let colors = theme::colors(cx);
        // 失焦态弱化（Phase 4）：分支徽标的强调色退为次要文字色；
        // 失败入口保持危险色不变——报错不该随失焦一起变淡。
        let focused = window.is_window_active();

        let mut left = div().flex().flex_row().items_center().gap_3();

        left = left.child(
            div()
                .text_xs()
                .text_color(colors.text_muted)
                .child(if self.loading { "读取中…" } else { "就绪" }),
        );

        if !self.branch.is_empty() {
            // 分支 + ahead/behind 合并成一个徽标，节省横向空间。
            let sync = self
                .repo_store
                .read(cx)
                .status
                .as_ref()
                .map(|s| sync_summary(s))
                .unwrap_or_default();
            let label = if sync.is_empty() {
                self.branch.clone()
            } else {
                format!("{} {}", self.branch, sync)
            };
            left = left.child(
                div()
                    .px_2()
                    .rounded_sm()
                    .bg(colors.chrome_bg)
                    .text_xs()
                    .text_color(if focused { colors.accent } else { colors.text_muted })
                    .child(SharedString::from(label)),
            );
        }

        if let Some(reason) = self.degrade_reason.clone() {
            left = left.child(
                div()
                    .px_2()
                    .rounded_sm()
                    .bg(colors.diff_hunk_bg)
                    .text_xs()
                    .text_color(colors.warning)
                    .child(SharedString::from(reason)),
            );
        }

        if let Some(failure) = self.last_failure.clone() {
            // 失败入口：高亮提醒 + 点击展开底栏。
            left = left.child(
                div()
                    .id("statusbar-failure")
                    .px_2()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(colors.log_error)
                    .text_xs()
                    .text_color(colors.danger)
                    .child(SharedString::from(failure))
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(StatusBarEvent::OpenBottomBar);
                    })),
            );
        }

        if let Some(toast) = self.toast.clone() {
            left = left.child(
                div()
                    .px_2()
                    .rounded_sm()
                    .bg(colors.selection_bg)
                    .text_xs()
                    .text_color(colors.text)
                    .child(SharedString::from(toast)),
            );
        }

        if self.can_undo_discard {
            left = left.child(
                div()
                    .id("statusbar-undo-discard")
                    .px_2()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(colors.diff_hunk_bg)
                    .text_xs()
                    .text_color(colors.accent)
                    .child(format!(
                        "撤销回滚 ({}+Z)",
                        crate::platform::shortcut_hint_name()
                    ))
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(StatusBarEvent::UndoDiscard);
                    })),
            );
        }

        let mut right = div().flex().flex_row().items_center().gap_3();

        if let Some(label) = cursor_label(self.cursor) {
            right = right.child(
                div()
                    .px_2()
                    .rounded_sm()
                    .bg(colors.chrome_bg)
                    .text_xs()
                    .text_color(colors.text_muted)
                    .child(SharedString::from(label)),
            );
        }

        let enc = encoding_label(&self.encoding, self.degrade_reason.is_some());
        if !enc.is_empty() {
            // 点击编码标签展开「Reopen / Convert」二选一，再选目标编码。
            //
            // 为什么一定要把两个动作分开展示：它们对用户文件的影响完全
            // 不同 —— Reopen 只换读法（可撤销），Convert 会改写磁盘字节
            //（不可逆）。把两者合成一个「切换编码」按钮，迟早会有人以为
            // 自己只是换了个显示方式，实际把文件转码了。
            right = right.child(
                div()
                    .id("statusbar-encoding")
                    .px_2()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(if self.encoding_menu_open {
                        colors.selection_bg
                    } else {
                        colors.chrome_bg
                    })
                    .text_xs()
                    .text_color(colors.text_muted)
                    .child(SharedString::from(enc))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.encoding_menu_open = !this.encoding_menu_open;
                        this.pending_convert = None;
                        cx.notify();
                    })),
            );
        }

        // 展开的编码选择器（绝对定位悬浮在状态栏上方，避免被 h(24px) 裁剪或挤压右侧布局）。
        let mut encoding_panel = None;
        if self.encoding_menu_open {
            let mut panel = div()
                .absolute()
                .bottom(px(28.))
                .right_2()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .bg(colors.sidebar_bg)
                .border_1()
                .border_color(colors.border)
                .rounded_md();

            panel = panel.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_color(colors.text_muted)
                            .child("Reopen = 只改解码不改盘；Convert = 转码覆盖写盘"),
                    )
                    .child(
                        div()
                            .id("encoding-menu-close")
                            .px_1()
                            .rounded_sm()
                            .cursor_pointer()
                            .bg(colors.diff_hunk_bg)
                            .text_xs()
                            .text_color(colors.text_muted)
                            .child("关闭")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.encoding_menu_open = false;
                                this.pending_convert = None;
                                cx.notify();
                            })),
                    ),
            );

            for (i, option) in EncodingOption::ALL.iter().enumerate() {
                let label = option.label();
                let reopen_choice = option.to_choice();
                let convert_choice = option.to_choice();
                let pending_choice = option.to_choice();
                let is_pending = self.pending_convert.as_ref() == Some(&pending_choice);

                let mut row = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .w(px(84.))
                            .text_xs()
                            .text_color(colors.text)
                            .child(SharedString::from(label)),
                    )
                    .child(
                        div()
                            .id(ElementId::Name(SharedString::from(format!(
                                "encoding-reopen-{i}"
                            ))))
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .cursor_pointer()
                            .bg(colors.diff_hunk_bg)
                            .text_xs()
                            .text_color(colors.accent)
                            .child("Reopen")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.encoding_menu_open = false;
                                this.pending_convert = None;
                                cx.emit(StatusBarEvent::ReopenEncoding(reopen_choice.clone()));
                                cx.notify();
                            })),
                    );

                if is_pending {
                    // 二次确认态：把 Convert 换成「确认转码 / 取消」，
                    // 且**默认焦点不落在确认上**（用户可能正在敲回车）。
                    row = row
                        .child(
                            div()
                                .id(ElementId::Name(SharedString::from(format!(
                                    "encoding-convert-confirm-{i}"
                                ))))
                                .px_2()
                                .py_0p5()
                                .rounded_sm()
                                .cursor_pointer()
                                .bg(colors.danger)
                                .text_xs()
                                .text_color(colors.accent_fg)
                                .child("确认转码")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let Some(choice) = this.pending_convert.clone() else {
                                        return;
                                    };
                                    this.encoding_menu_open = false;
                                    this.pending_convert = None;
                                    cx.emit(StatusBarEvent::ConvertEncoding(choice));
                                    cx.notify();
                                })),
                        )
                        .child(
                            div()
                                .id(ElementId::Name(SharedString::from(format!(
                                    "encoding-convert-cancel-{i}"
                                ))))
                                .px_2()
                                .py_0p5()
                                .rounded_sm()
                                .cursor_pointer()
                                .bg(colors.diff_hunk_bg)
                                .text_xs()
                                .text_color(colors.text_muted)
                                .child("取消")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.pending_convert = None;
                                    cx.notify();
                                })),
                        );
                } else {
                    row = row.child(
                        div()
                            .id(ElementId::Name(SharedString::from(format!(
                                "encoding-convert-{i}"
                            ))))
                            .px_2()
                            .py_0p5()
                            .rounded_sm()
                            .cursor_pointer()
                            .bg(colors.diff_hunk_bg)
                            .text_xs()
                            .text_color(colors.warning)
                            .child("Convert")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.pending_convert = Some(convert_choice.clone());
                                cx.notify();
                            })),
                    );
                }

                panel = panel.child(row);
            }

            encoding_panel = Some(panel);
        }

        let eol = eol_label(&self.line_ending);
        if !eol.is_empty() {
            let eol_color = if self.line_ending == "Mixed" {
                colors.warning
            } else {
                colors.text_muted
            };
            right = right.child(
                div()
                    .id("statusbar-eol")
                    .px_2()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(colors.chrome_bg)
                    .text_xs()
                    .text_color(eol_color)
                    .child(SharedString::from(eol))
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(StatusBarEvent::ToggleLineEnding);
                    })),
            );
        }

        div()
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .w_full()
            .h(px(24.))
            .px_2()
            .bg(colors.chrome_bg)
            .border_t_1()
            .border_color(colors.border)
            .child(left)
            .child(right)
            .when_some(encoding_panel, |d, panel| d.child(panel))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoding_label_hides_when_unknown() {
        assert_eq!(encoding_label("", false), "");
    }

    #[test]
    fn encoding_label_reports_plain_text_in_large_file_mode() {
        // 关键：大文件模式下必须显示"纯文本"，否则用户会以为高亮坏了。
        assert_eq!(encoding_label("UTF-8", true), "纯文本（大文件）");
    }

    #[test]
    fn cursor_label_is_one_based_and_hidden_without_editor() {
        assert_eq!(cursor_label(Some((3, 7))).as_deref(), Some("Ln 3, Col 7"));
        assert_eq!(cursor_label(None), None);
    }

    #[test]
    fn eol_label_marks_mixed_with_warning() {
        assert_eq!(eol_label("LF"), "LF");
        assert_eq!(eol_label("CRLF"), "CRLF");
        assert!(eol_label("Mixed").contains("⚠"), "混行必须显式警告");
    }

    #[test]
    fn eol_label_passes_through_unknown() {
        assert_eq!(eol_label(""), "");
        assert_eq!(eol_label("X"), "X");
    }
}
