//! 状态栏：就绪状态、编码（Reopen / Convert）、EOL（LF / CRLF）。
//!
//! 左边放工作区路径、就绪 / 失败 / 撤销等操作状态，右边统一收口
//! 编辑器与仓库元信息（光标、编码、换行符、Git 分支、大文件降级）。
//!
//! 编码的两个动作要区分清楚，这是最容易混淆的地方：
//!
//! - **Reopen**：只改变解码方式重新读盘，不写盘。用于「文件其实是 GBK」。
//! - **Convert**：把当前内容按新编码写出磁盘。用于「我要把它变成 UTF-8」。
//!
//! 前者可撤销（重开就行），后者不可逆，所以 Convert 必须有二次确认。

use crate::i18n::tr;
use crate::ui_kit::prelude::*;

use flint_core::text::encoding::EncodingChoice;

use crate::state::RepoStore;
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
    /// 开关底部终端抽屉（状态栏终端图标按钮）。
    ToggleTerminal,
    UndoDiscard,
    ToggleLineEnding,
    /// Reopen：按指定编码重新解码当前文件，**不改磁盘**。
    ReopenEncoding(EncodingChoice),
    /// Convert：按指定编码转码并覆盖写盘（不可逆，已二次确认）。
    ConvertEncoding(EncodingChoice),
}

impl EventEmitter<StatusBarEvent> for StatusBar {}

/// Toast 语义类别：决定通知浮层的语义色与自动消失时长。
///
/// 此前所有 Toast 同一种选中蓝底，成功、警告与失败长得一样，
/// 用户只能读文字区分。类别由发出方显式给出（见
/// `RepoEvent::toast_success` 等构造器），不在渲染时按文案猜。
/// 事件通知只走右下角浮层（`workbench::toast`），状态栏只留常驻状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToastKind {
    /// 中性信息（字号变化、模式提示）。
    #[default]
    Info,
    /// 操作成功完成。
    Success,
    /// 可恢复的阻断（未打开仓库、面板不可用、重复触发）。
    Warning,
    /// 操作失败。
    Error,
}

impl ToastKind {
    /// （底色，语义圆点色）。正文一律用 `text`：四种底色都是
    /// 已过 WCAG AA 的表面色（`selection_bg` / `diff_add_bg` /
    /// `diff_hunk_bg` / `log_error`），语义只靠底色倾向 + 圆点
    /// 表达，不拿语义色当正文色赌对比度。
    pub fn style(self, colors: &theme::FlintEditColors) -> (Hsla, Hsla) {
        match self {
            ToastKind::Info => (colors.selection_bg, colors.accent),
            ToastKind::Success => (colors.diff_add_bg, colors.success),
            ToastKind::Warning => (colors.diff_hunk_bg, colors.warning),
            ToastKind::Error => (colors.log_error, colors.danger),
        }
    }
}

/// 状态栏固定高度（逻辑像素，与 `docs/DESIGN.md` §5 一致）。
pub const STATUS_BAR_HEIGHT: f32 = 24.;

/// 状态栏根视图。
pub struct StatusBar {
    repo_store: Entity<RepoStore>,
    pub encoding: String,
    pub line_ending: String,
    /// 大文件降级提示；`None` 表示正常。
    pub degrade_reason: Option<String>,
    /// 最近一条失败命令的摘要，点击可展开底栏。
    pub last_failure: Option<String>,
    /// 撤销栈是否非空（非空时在状态栏显示「撤销回滚」）。
    pub can_undo_discard: bool,
    /// 活动编辑器光标（1-based 行/列 + 选区数量）；无活动编辑器
    /// 时隐藏 Ln/Col，选区多于一个时附带多光标计数。
    pub cursor: Option<(usize, usize, usize)>,
    /// 是否正在加载状态。
    pub loading: bool,
    /// 仓库状态读取错误（可见展示，不得只赋值不渲染）。
    pub status_error: Option<String>,
    /// 进行中的写操作数（>0 时状态栏显示忙碌，挡重复操作判定）。
    pub pending_writes: usize,
    /// 当前分支名（状态栏右侧 `Git: <branch>`）；无仓库时为空。
    pub branch: String,
    /// 活动编辑器文件（相对路径）。
    pub active_file: Option<String>,
    /// 编码选择器是否展开。
    pub encoding_menu_open: bool,
    /// Convert 已选编码、等待二次确认。
    ///
    /// 这个状态必须存在实体上而不是局部变量：确认按钮与取消按钮分布在
    /// 两次独立的 render 之间，没有它就无法表达「正在等用户确认」。
    pub pending_convert: Option<EncodingChoice>,
    /// 终端抽屉是否展开（由工作台每帧同步，驱动图标激活态）。
    pub terminal_open: bool,
}

impl StatusBar {
    pub fn new(repo_store: Entity<RepoStore>) -> Self {
        Self {
            repo_store,
            encoding: String::new(),
            line_ending: String::new(),
            degrade_reason: None,
            last_failure: None,
            can_undo_discard: false,
            cursor: None,
            loading: false,
            status_error: None,
            pending_writes: 0,
            branch: String::new(),
            active_file: None,
            encoding_menu_open: false,
            pending_convert: None,
            terminal_open: false,
        }
    }

    /// 关闭编码菜单（Esc / 点击外部时由工作台调用）。
    /// 返回是否原本打开，供调用方判断 Esc 是否已被消费。
    pub fn close_encoding_menu(&mut self) -> bool {
        let was_open = self.encoding_menu_open;
        self.encoding_menu_open = false;
        self.pending_convert = None;
        was_open
    }

    /// 从 `RepoStore` 同步一次展示状态。
    ///
    /// 每帧调用一次即可：状态栏字段全是廉价拷贝，没有 I/O。
    /// 之所以不在 `RepoStore` 变化时推送，是因为状态栏要读的数据分散在
    /// 状态、当前文件、日志三处，拉取式同步比分三处推送更不容易漏。
    pub fn sync_from(&mut self, cx: &App) {
        let store = self.repo_store.read(cx);
        self.encoding = store.active_encoding.clone().unwrap_or_default();
        self.line_ending = store.active_line_ending.unwrap_or("").to_string();
        self.loading = store.loading_status;
        self.status_error = store.status_error.clone();
        self.pending_writes = store.pending_writes;
        self.branch = store.branch_name().to_string();
        self.can_undo_discard = !store.undo_ring.is_empty();
        self.degrade_reason = if store.large_file_mode {
            Some(tr("Large file mode", "大文件模式").to_string())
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
        return tr("Plain text (large file)", "纯文本（大文件）").to_string();
    }
    if encoding.is_empty() {
        return String::new();
    }
    encoding.to_string()
}

/// 面包屑最多直显的段数。超过则中间段折叠为 `…`：深层路径在
/// 状态栏里全展开会挤掉右侧编码/光标信息，而定位真正需要的
/// 只有项目、父目录与文件名。
pub const BREADCRUMB_MAX_SEGMENTS: usize = 4;

/// 面包屑标签：`项目 › 目录 › 文件`；无活动文件时只显示项目名，
/// 两者皆无时为空串（状态栏不画）。段数超过
/// [`BREADCRUMB_MAX_SEGMENTS`] 时折叠为 `项目 › … › 父目录 › 文件`，
/// 完整路径由渲染侧的 Tooltip 提供（见 `breadcrumb_full`）。
pub fn breadcrumb_label(project: Option<&str>, active_path: Option<&str>) -> String {
    let parts = breadcrumb_parts(project, active_path);
    if parts.len() <= BREADCRUMB_MAX_SEGMENTS {
        return parts.join(" › ");
    }
    let mut shown: Vec<&str> = vec![parts[0], "…"];
    shown.extend(&parts[parts.len() - 2..]);
    shown.join(" › ")
}

/// 未折叠的完整面包屑（Tooltip 用）。
pub fn breadcrumb_full(project: Option<&str>, active_path: Option<&str>) -> String {
    breadcrumb_parts(project, active_path).join(" › ")
}

fn breadcrumb_parts<'a>(project: Option<&'a str>, active_path: Option<&'a str>) -> Vec<&'a str> {
    let mut parts: Vec<&str> = Vec::new();
    if let Some(project) = project.filter(|p| !p.is_empty()) {
        parts.push(project);
    }
    if let Some(path) = active_path.filter(|p| !p.is_empty()) {
        parts.extend(path.split('/').filter(|seg| !seg.is_empty()));
    }
    parts
}

/// 光标位置标签（1-based）；多光标时附带选区数量。
pub fn cursor_label(cursor: Option<(usize, usize, usize)>) -> Option<String> {
    cursor.map(|(line, col, selections)| {
        if selections > 1 {
            format!("Ln {line}, Col {col} · {selections} cursors")
        } else {
            format!("Ln {line}, Col {col}")
        }
    })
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_from(cx);
        let colors = theme::colors(cx);

        let mut left = div()
            .flex()
            .flex_row()
            .items_center()
            .min_w_0()
            .overflow_hidden()
            .gap_3();

        left = left.child(
            div()
                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                .text_color(colors.text_muted)
                .child(if self.loading {
                    tr("Loading…", "读取中…")
                } else if self.pending_writes > 0 {
                    tr("Working…", "处理中…")
                } else {
                    tr("Ready", "就绪")
                }),
        );

        if let Some(reason) = self.degrade_reason.clone() {
            left = left.child(
                div()
                    .px_2()
                    .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                    .bg(colors.diff_hunk_bg)
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.warning)
                    .child(SharedString::from(reason)),
            );
        }

        if let Some(err) = self.status_error.clone() {
            left = left.child(
                div()
                    .px_2()
                    .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                    .bg(colors.log_error)
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.danger)
                    .child(SharedString::from(err)),
            );
        }

        if let Some(failure) = self.last_failure.clone() {
            // 失败入口：高亮提醒 + 点击展开底栏。
            left = left.child(
                div()
                    .id("statusbar-failure")
                    .px_2()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                    .cursor_pointer()
                    .bg(colors.log_error)
                    .hover(|s| s.bg(colors.surface_hover))
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.danger)
                    .child(SharedString::from(failure))
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(StatusBarEvent::OpenBottomBar);
                    })),
            );
        }

        if self.can_undo_discard {
            left = left.child(
                div()
                    .id("statusbar-undo-discard")
                    .px_2()
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                    .cursor_pointer()
                    .bg(colors.diff_hunk_bg)
                    .hover(|s| s.bg(colors.surface_hover))
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.accent_text)
                    .child(format!(
                        "{} ({})",
                        tr("Undo discard", "撤销回滚"),
                        crate::platform::undo_discard_shortcut_hint()
                    ))
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(StatusBarEvent::UndoDiscard);
                    })),
            );
        }

        let mut right = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_shrink_0()
            .gap_3();

        // 终端入口：图标+文字胶囊按钮开关底部终端抽屉，与 View
        // 菜单项、Ctrl+` 共用同一动作。纯图标太容易被漏看，故常显
        // 「Terminal」文字并带描边底色；展开时激活底色，Tooltip
        // 带快捷键。
        right = right.child(
            attach_tooltip(
                div().id("statusbar-terminal"),
                tooltip_label(tr("Terminal", "终端"), Some("Ctrl+`")),
            )
            .px_2()
            .py(px(2.))
            .rounded(px(crate::ui_kit::theme::RADIUS_SM))
            .border_1()
            .border_color(if self.terminal_open {
                colors.accent
            } else {
                colors.border
            })
            .cursor_pointer()
            .flex()
            .flex_row()
            .items_center()
            .justify_center()
            .gap_1p5()
            .bg(if self.terminal_open {
                colors.selection_bg
            } else {
                colors.surface_card
            })
            .hover(|style| style.bg(colors.surface_hover))
            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
            .text_color(if self.terminal_open {
                colors.accent_text
            } else {
                colors.text
            })
            .child(
                div()
                    .w(px(14.))
                    .h(px(14.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon(FlintIconName::Terminal)),
            )
            .child(SharedString::from(tr("Terminal", "终端")))
            .on_click(cx.listener(|_, _, _, cx| {
                cx.emit(StatusBarEvent::ToggleTerminal);
            })),
        );

        if let Some(label) = cursor_label(self.cursor) {
            right = right.child(
                div()
                    .px_2()
                    .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                    .bg(colors.chrome_bg)
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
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
                    .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                    .cursor_pointer()
                    .whitespace_nowrap()
                    .bg(if self.encoding_menu_open {
                        colors.selection_bg
                    } else {
                        colors.chrome_bg
                    })
                    .hover(|s| s.bg(colors.surface_hover).text_color(colors.text))
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.text_muted)
                    .child(SharedString::from(enc))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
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
            let mut panel =
                overlay_card_with_radius(vec![], &colors, crate::ui_kit::theme::RADIUS_LG)
                    .absolute()
                    .bottom(px(28.))
                    .right_2()
                    .gap_1p5()
                    .p_3()
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

            panel = panel.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(tr(
                                "Reopen = decode only, no write; Convert = re-encode and overwrite",
                                "Reopen = 只改解码不改盘；Convert = 转码覆盖写盘",
                            )),
                    )
                    .child(
                        FlintButton::new(tr("Close", "关闭"))
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Xs)
                            .render(&colors)
                            .id("encoding-menu-close")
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
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text)
                            .child(SharedString::from(label)),
                    )
                    .child(
                        FlintButton::new("Reopen")
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::Xs)
                            .render(&colors)
                            .id(ElementId::Name(SharedString::from(format!(
                                "encoding-reopen-{i}"
                            ))))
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
                            FlintButton::new(tr("Confirm convert", "确认转码"))
                                .variant(ButtonVariant::Danger)
                                .size(ButtonSize::Xs)
                                .render(&colors)
                                .id(ElementId::Name(SharedString::from(format!(
                                    "encoding-convert-confirm-{i}"
                                ))))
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
                            FlintButton::new(tr("Cancel", "取消"))
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Xs)
                                .render(&colors)
                                .id(ElementId::Name(SharedString::from(format!(
                                    "encoding-convert-cancel-{i}"
                                ))))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.pending_convert = None;
                                    cx.notify();
                                })),
                        );
                } else {
                    row = row.child(
                        FlintButton::new("Convert")
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Xs)
                            .render(&colors)
                            .id(ElementId::Name(SharedString::from(format!(
                                "encoding-convert-{i}"
                            ))))
                            .text_color(colors.warning)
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
                    .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                    .cursor_pointer()
                    .whitespace_nowrap()
                    .bg(colors.chrome_bg)
                    .hover(|s| s.bg(colors.surface_hover).text_color(colors.text))
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(eol_color)
                    .child(SharedString::from(eol))
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(StatusBarEvent::ToggleLineEnding);
                    })),
            );
        }

        if !self.branch.is_empty() {
            right = right.child(
                div()
                    .min_w_0()
                    .max_w(px(160.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .px_2()
                    .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.text_muted)
                    .child(SharedString::from(format!("Git: {}", self.branch))),
            );
        }

        div()
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .w_full()
            .h(px(STATUS_BAR_HEIGHT))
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
        assert_eq!(encoding_label("UTF-8", true), "Plain text (large file)");
    }

    #[test]
    fn breadcrumb_joins_project_dirs_and_file() {
        assert_eq!(
            breadcrumb_label(Some("proj"), Some("src/main.rs")),
            "proj › src › main.rs"
        );
        assert_eq!(breadcrumb_label(Some("proj"), None), "proj");
        assert_eq!(breadcrumb_label(None, Some("a.txt")), "a.txt");
        assert_eq!(breadcrumb_label(None, None), "");
    }

    #[test]
    fn breadcrumb_collapses_deep_paths_with_ellipsis() {
        // 4 段以内直显；超过折叠中间段，保留项目/父目录/文件。
        assert_eq!(
            breadcrumb_label(Some("proj"), Some("a/b/c.rs")),
            "proj › a › b › c.rs"
        );
        assert_eq!(
            breadcrumb_label(Some("proj"), Some("a/b/c/d.rs")),
            "proj › … › c › d.rs"
        );
        assert_eq!(
            breadcrumb_label(None, Some("a/b/c/d/e.rs")),
            "a › … › d › e.rs"
        );
        // 完整版不折叠，供 Tooltip。
        assert_eq!(
            breadcrumb_full(Some("proj"), Some("a/b/c/d.rs")),
            "proj › a › b › c › d.rs"
        );
    }

    #[test]
    fn toast_kinds_have_distinct_semantic_styles() {
        for palette in [
            theme::FlintEditColors::darcula(),
            theme::FlintEditColors::light(),
        ] {
            let styles: Vec<_> = [
                ToastKind::Info,
                ToastKind::Success,
                ToastKind::Warning,
                ToastKind::Error,
            ]
            .iter()
            .map(|k| k.style(&palette))
            .collect();
            for i in 0..styles.len() {
                for j in (i + 1)..styles.len() {
                    assert_ne!(styles[i], styles[j], "Toast 语义样式必须可区分");
                }
            }
        }
    }

    #[test]
    fn cursor_label_is_one_based_and_hidden_without_editor() {
        assert_eq!(
            cursor_label(Some((3, 7, 1))).as_deref(),
            Some("Ln 3, Col 7")
        );
        assert_eq!(cursor_label(None), None);
    }

    #[test]
    fn cursor_label_shows_multi_cursor_count() {
        assert_eq!(
            cursor_label(Some((3, 7, 4))).as_deref(),
            Some("Ln 3, Col 7 · 4 cursors")
        );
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
