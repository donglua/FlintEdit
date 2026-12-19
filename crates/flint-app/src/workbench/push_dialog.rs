//! 推送弹窗：远端/分支/领先落后/待推提交 + `--force-with-lease` 强推。
//!
//! ## 为什么预览不自动 fetch
//!
//! `push_preview` 是**纯本地计算**（读 `refs/remotes` 缓存）。打开弹窗即
//! 自动 `fetch` 会在离线、弱网或 SSH 需要交互时把一个本该瞬开的弹窗挂死
//! 两分钟（`network_timeout` 默认 120s）—— 而弹窗恰恰是用户按下「推送」
//! 之前需要立刻看清内容的界面。
//!
//! 因此刷新联网数据是**显式**的：弹窗里有一个「刷新（Fetch）」按钮，点了
//! 才联网。数字旁边会标注它是本地缓存值。
//!
//! ## 强推保护
//!
//! `--force-with-lease` 本身比裸 `--force` 安全（远端被别人推进过时会拒绝），
//! 但它仍然可能覆盖远端历史。因此：
//! 1. 默认不勾选；
//! 2. 勾选后按推送仍需一次额外的 y/n 确认；
//! 3. 落后（behind > 0）时把「你可能需要先 Pull」写在显眼位置。
//!
//! 内核层根本不存在裸 `--force` 的入口（`PushOptions` 无对应字段），所以
//! 这里的确认是「减少误操作」而非「唯一的防线」。

use crate::i18n::tr;
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme;
use crate::workbench::dialog_shell as shell;

use flint_core::{PushOptions, PushPreview, RemoteInfo};

/// 推送弹窗发出的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushDialogEvent {
    /// 用这些选项执行推送。
    Push(PushOptions),
    /// 切换远端，请求重算本地预览。
    SelectRemote(String),
    /// 请求联网刷新预览。
    Refresh(Option<String>),
    /// 关闭。
    Dismiss,
}

impl EventEmitter<PushDialogEvent> for PushDialog {}

/// 推送弹窗状态。
pub struct PushDialog {
    pub open: bool,
    pub remotes: Vec<RemoteInfo>,
    /// 当前选中的远端（下标）。
    pub remote_index: usize,
    pub preview: Option<PushPreview>,
    pub force_with_lease: bool,
    /// 是否处在「强推最终确认」态。
    pub confirming_force: bool,
    /// 预览是否已被联网刷新过（仅用于提示文案）。
    pub refreshed: bool,
    /// 远端列表是否已至少回填过一次。
    ///
    /// 首次打开弹窗时调用方手里的 `remotes` 可能还是空的（`refresh_remotes`
    /// 是异步的，`show` 用的是刷新**之前**的快照）。此时不能显示「仓库没有
    /// 配置远端」——那是假报错，一帧之后 `sync_remotes` 就会把列表填上。
    /// 这个标志用来把「还没加载」与「真的没有远端」区分开。
    pub remotes_loaded: bool,
    focus: Option<FocusHandle>,
    overlay_focus: OverlayFocus,
}

impl PushDialog {
    pub fn new() -> Self {
        Self {
            open: false,
            remotes: Vec::new(),
            remote_index: 0,
            preview: None,
            force_with_lease: false,
            confirming_force: false,
            refreshed: false,
            remotes_loaded: false,
            focus: None,
            overlay_focus: OverlayFocus::new(),
        }
    }

    /// 在真窗口上下文中构造，带焦点句柄以接收键盘导航（Esc / Enter / F / Space）。
    pub fn with_window(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::new();
        this.focus = Some(cx.focus_handle());
        this
    }

    /// 兼容保留。
    pub fn new_with_context(cx: &mut Context<Self>) -> Self {
        let mut this = Self::new();
        this.focus = Some(cx.focus_handle());
        this
    }

    pub fn show_and_focus(
        &mut self,
        remotes: Vec<RemoteInfo>,
        preview: Option<PushPreview>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlay_focus.capture_from(window, &*cx);
        self.show(remotes, preview);
        if let Some(focus) = &self.focus {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    /// 异步刷新远端列表回填：尽量保住当前选中远端，否则按 `origin` > 第一个选中。
    pub fn sync_remotes(&mut self, remotes: Vec<RemoteInfo>) {
        let prev = self.selected_remote();
        self.remotes = remotes;
        // 刷新结果已到达：此后空列表才真正意味着「没有远端」。
        self.remotes_loaded = true;
        if self.remotes.is_empty() {
            self.remote_index = 0;
            return;
        }
        self.remote_index = prev
            .and_then(|name| self.remotes.iter().position(|r| r.name == name))
            .or_else(|| self.remotes.iter().position(|r| r.name == "origin"))
            .unwrap_or(0);
    }

    /// 打开弹窗。
    ///
    /// `preview` 是调用方在打开前算好的本地预览（可传 `None` 表示还在算）。
    pub fn show(&mut self, remotes: Vec<RemoteInfo>, preview: Option<PushPreview>) {
        self.remotes = remotes;
        // 调用方传进来的一定是「当时已知」的列表。非空即视为已加载；
        // 空列表则留给 `sync_remotes` 判定（它才知道刷新结果）。
        self.remotes_loaded = !self.remotes.is_empty();
        // 默认选中 origin，否则选第一个：与 core 的 default_remote 规则一致。
        self.remote_index = self
            .remotes
            .iter()
            .position(|r| r.name == "origin")
            .unwrap_or(0);
        self.preview = preview;
        self.force_with_lease = false;
        self.confirming_force = false;
        self.refreshed = false;
        self.open = true;
    }

    pub fn hide(&mut self) {
        self.open = false;
        self.confirming_force = false;
    }

    /// 关闭并把焦点还给打开前的句柄。
    pub fn hide_and_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hide();
        self.overlay_focus.restore_to(window, cx);
    }

    /// 当前选中的远端名。
    pub fn selected_remote(&self) -> Option<String> {
        self.remotes.get(self.remote_index).map(|r| r.name.clone())
    }

    /// 切换到下一个远端并**请求重算预览**。
    ///
    /// 返回值是要发出的事件：只改 `remote_index` 而不请求重算是错的 ——
    /// `preview = None` 之后界面会停在「正在计算预览…」，而实际上没有任何
    /// 计算在跑，用户只能反复按键重试。
    pub fn move_remote_down(&mut self) -> Option<PushDialogEvent> {
        if self.remotes.is_empty() {
            return None;
        }
        self.remote_index = (self.remote_index + 1) % self.remotes.len();
        // 换远端后旧预览失效：它说的是另一个远端的差异。
        self.preview = None;
        self.refreshed = false;
        self.confirming_force = false;
        self.selected_remote().map(PushDialogEvent::SelectRemote)
    }

    /// 切换到上一个远端并请求重算预览。语义同 [`Self::move_remote_down`]。
    pub fn move_remote_up(&mut self) -> Option<PushDialogEvent> {
        if self.remotes.is_empty() {
            return None;
        }
        self.remote_index = if self.remote_index == 0 {
            self.remotes.len() - 1
        } else {
            self.remote_index - 1
        };
        self.preview = None;
        self.refreshed = false;
        self.confirming_force = false;
        self.selected_remote().map(PushDialogEvent::SelectRemote)
    }

    pub fn toggle_force(&mut self) {
        self.force_with_lease = !self.force_with_lease;
        self.confirming_force = false;
    }

    /// 是否可以推送。
    ///
    /// 三条前提：有远端、有预览数据、确实有领先提交（或用户显式强推）。
    pub fn can_push(&self) -> bool {
        let Some(p) = &self.preview else {
            return false;
        };
        if p.remote.is_empty() {
            return false;
        }
        // 没有领先提交普通推送没有意义；强推则可能用于修正远端历史。
        p.ahead > 0 || self.force_with_lease
    }

    /// 推送前的提示语（落后、无上游、无待推等）。
    ///
    /// 判定「无远端」看的是 `remotes` 列表而不是 `preview.remote` 字段：
    /// 后者是 core 在计算预览时填的期望远端名，即便仓库一个远端都没有
    /// （此时它会退化成空串或沿用调用方传入的名字），列表为空才是
    /// 「用户无法选择任何远端」这个真实状态。
    pub fn warning(&self) -> Option<String> {
        if !self.remotes_loaded {
            // 远端列表还没回填：既不能说「没有远端」，也不该让用户点推送。
            // 用一个中性的加载提示，避免假报错。
            return Some(tr("Loading remotes…", "正在读取远端列表…").to_string());
        }
        if self.remotes.is_empty() {
            return Some(
                tr(
                    "No remote configured; add a remote first",
                    "仓库没有配置远端，请先添加 remote",
                )
                .to_string(),
            );
        }
        let p = self.preview.as_ref()?;
        if p.remote.is_empty() {
            return Some(
                tr(
                    "No remote configured; add a remote first",
                    "仓库没有配置远端，请先添加 remote",
                )
                .to_string(),
            );
        }
        if p.behind > 0 && !self.force_with_lease {
            return Some(if crate::i18n::is_zh() {
                format!(
                    "本地落后远端 {} 个提交，直接推送可能被拒绝；建议先 Pull",
                    p.behind
                )
            } else {
                format!(
                    "Local branch is {} commits behind the remote; pushing may be rejected. Pull first",
                    p.behind
                )
            });
        }
        if p.ahead == 0 && !self.force_with_lease {
            return Some(tr("No commits to push", "没有需要推送的提交").to_string());
        }
        if p.upstream.is_none() {
            return Some(
                tr(
                    "This branch has no upstream yet; pushing will set up tracking",
                    "该分支还没有上游，推送时会自动建立跟踪关系",
                )
                .to_string(),
            );
        }
        None
    }

    /// 构造推送选项。
    pub fn build_options(&self) -> Option<PushOptions> {
        let p = self.preview.as_ref()?;
        if p.remote.is_empty() || p.branch.is_empty() {
            return None;
        }
        Some(PushOptions {
            remote: p.remote.clone(),
            branch: p.branch.clone(),
            // 无上游时顺手建立跟踪：这是用户在这个界面里最可能的意图。
            set_upstream: p.upstream.is_none(),
            force_with_lease: self.force_with_lease,
        })
    }

    /// 按下「推送」时的决策：返回事件，或进入强推确认态。
    ///
    /// 强推需要二次确认，普通推送直接发出 —— 前者可能覆盖远端历史，
    /// 后者最坏也只是被远端拒绝（`non-fast-forward`），不具破坏性。
    pub fn press_push(&mut self) -> Option<PushDialogEvent> {
        if !self.can_push() {
            return None;
        }
        if self.force_with_lease && !self.confirming_force {
            self.confirming_force = true;
            return None;
        }
        let opts = self.build_options()?;
        self.hide();
        Some(PushDialogEvent::Push(opts))
    }

    /// 确认强推。
    pub fn confirm_force(&mut self) -> Option<PushDialogEvent> {
        if !self.confirming_force {
            return None;
        }
        let opts = self.build_options()?;
        self.hide();
        Some(PushDialogEvent::Push(opts))
    }

    pub fn cancel_force(&mut self) {
        self.confirming_force = false;
    }

    pub fn force_prompt(&self) -> Option<&'static str> {
        self.confirming_force
            .then_some(tr(
                "Force push with --force-with-lease? This overwrites remote history (y confirm / n cancel)",
                "确认使用 --force-with-lease 强制推送？这会覆盖远端历史（y 确认 / n 取消）",
            ))
    }

    /// 刷新联网预览的请求事件。
    pub fn press_refresh(&mut self) -> PushDialogEvent {
        PushDialogEvent::Refresh(self.selected_remote())
    }

    /// 应用一次刷新结果。
    pub fn apply_preview(&mut self, preview: PushPreview, refreshed: bool) {
        self.preview = Some(preview);
        self.refreshed = refreshed;
    }
}

impl Default for PushDialog {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for PushDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);
        if !self.open {
            return div().into_any_element();
        }

        let mut card = shell::card("push-dialog-card", shell::DIALOG_WIDTH, cx);
        if let Some(focus) = &self.focus {
            card = card.track_focus(focus);
        }
        card = card
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let key = ev.keystroke.key.as_str();
                if key == "escape" {
                    // 卡片已处理 Esc（关弹窗或取消确认态），不再冒泡到
                    // 根节点的全局 Esc，避免一次按键连关两层。
                    cx.stop_propagation();
                }
                if this.force_prompt().is_some() {
                    match key {
                        "y" => {
                            if let Some(e) = this.confirm_force() {
                                cx.emit(e);
                            }
                            cx.notify();
                        }
                        "n" | "escape" => {
                            this.cancel_force();
                            cx.notify();
                        }
                        _ => {}
                    }
                    return;
                }
                match key {
                    "escape" => {
                        this.hide_and_restore(window, cx);
                        cx.emit(PushDialogEvent::Dismiss);
                        cx.notify();
                    }
                    "enter" => {
                        if let Some(e) = this.press_push() {
                            cx.emit(e);
                        }
                        cx.notify();
                    }
                    "f" => {
                        let e = this.press_refresh();
                        cx.emit(e);
                        cx.notify();
                    }
                    "up" => {
                        if let Some(e) = this.move_remote_up() {
                            cx.emit(e);
                        }
                        cx.notify();
                    }
                    "down" => {
                        if let Some(e) = this.move_remote_down() {
                            cx.emit(e);
                        }
                        cx.notify();
                    }
                    key if is_space_key(key) => {
                        this.toggle_force();
                        cx.notify();
                    }
                    _ => {}
                }
            }))
            .child(shell::header(
                tr("Push", "推送"),
                tr(
                    "↑↓ remote · F refresh · Space force · Enter push",
                    "↑↓ 换远端 · F 联网刷新 · 空格 切换强推 · 回车推送",
                ),
                cx,
            ));

        // 远端列表
        let mut remote_row = div().flex().flex_row().items_center().gap_2().px_2().py_1();
        remote_row = remote_row.child(
            div()
                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                .text_color(colors.text_muted)
                .child(tr("Remote", "远端")),
        );
        for (i, r) in self.remotes.iter().enumerate() {
            let selected = i == self.remote_index;
            remote_row = remote_row.child(
                div()
                    .id(ElementId::Name(SharedString::from(format!(
                        "push-remote-{i}"
                    ))))
                    .px_2()
                    .py_0p5()
                    .rounded(px(crate::ui_kit::theme::RADIUS_MD))
                    .cursor_pointer()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .bg(if selected {
                        colors.selection_bg
                    } else {
                        colors.surface_card
                    })
                    .when(!selected, |d| {
                        d.hover(|s| s.bg(colors.surface_hover))
                            .active(|s| s.bg(colors.surface_active))
                    })
                    .text_color(if selected {
                        colors.text
                    } else {
                        colors.text_secondary
                    })
                    .child(SharedString::from(r.name.clone()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.remote_index != i {
                            this.remote_index = i;
                            this.preview = None;
                            this.refreshed = false;
                            this.confirming_force = false;
                            if let Some(r) = this.selected_remote() {
                                cx.emit(PushDialogEvent::SelectRemote(r));
                            }
                            cx.notify();
                        }
                    })),
            );
        }
        if self.remotes.is_empty() {
            remote_row = remote_row.child(
                div()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.danger)
                    .child(tr("(no remote)", "（无远端）")),
            );
        }
        card = card.child(remote_row);

        // 预览内容
        if let Some(p) = &self.preview {
            let mut summary = div().flex().flex_col().gap_1().px_2().py_1();
            summary = summary.child(
                div()
                    .text_size(px(crate::ui_kit::theme::ui_font_size()))
                    .text_color(colors.text)
                    .child(SharedString::from(format!(
                        "{} → {}/{}",
                        p.branch, p.remote, p.branch
                    ))),
            );
            summary = summary.child(
                div()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.text_muted)
                    .child(SharedString::from(if crate::i18n::is_zh() {
                        format!(
                            "领先 {} 个提交 · 落后 {} 个提交{}",
                            p.ahead,
                            p.behind,
                            if self.refreshed {
                                "（已联网刷新）"
                            } else {
                                "（本地缓存）"
                            }
                        )
                    } else {
                        format!(
                            "{} ahead · {} behind{}",
                            p.ahead,
                            p.behind,
                            if self.refreshed {
                                " (refreshed)"
                            } else {
                                " (cached)"
                            }
                        )
                    })),
            );
            card = card.child(summary);

            // 待推提交列表
            let mut commits = div()
                .id("push-commits")
                .flex()
                .flex_col()
                .max_h(px(shell::DIALOG_LIST_MAX_H))
                .overflow_y_scroll();
            if p.commits.is_empty() {
                commits = commits.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(tr("No commits to push", "没有待推送的提交")),
                );
            }
            for c in p.commits.iter() {
                let short: String = c.oid.chars().take(7).collect();
                commits = commits.child(
                    div()
                        .px_2()
                        .py_0p5()
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(SharedString::from(format!("{short}  {}", c.summary))),
                );
            }
            card = card.child(commits);
        } else {
            card = card.child(
                div()
                    .px_2()
                    .py_1()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.text_muted)
                    .child(tr(
                        "Computing preview… (press F to refresh)",
                        "正在计算预览…（按 F 联网刷新）",
                    )),
            );
        }

        // 强推开关
        card = card.child(
            div()
                .id("push-force-toggle")
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .rounded(px(crate::ui_kit::theme::RADIUS_MD))
                .cursor_pointer()
                .hover(|s| s.bg(colors.surface_hover))
                .active(|s| s.bg(colors.surface_active))
                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                .text_color(if self.force_with_lease {
                    colors.danger
                } else {
                    colors.text_secondary
                })
                .child(checkbox_box(self.force_with_lease, &colors))
                .child("--force-with-lease")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_force();
                    cx.notify();
                })),
        );

        if let Some(w) = self.warning() {
            card = card.child(
                div()
                    .px_2()
                    .py_1()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.text_muted)
                    .child(SharedString::from(w)),
            );
        }

        if let Some(prompt) = self.force_prompt() {
            card = card.child(
                div()
                    .px_2()
                    .py_1()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.danger)
                    .child(prompt),
            );
        }

        // 底部按钮：刷新为 Ghost、推送为默认主按钮（不可推时禁用态）。
        let can = self.can_push();
        let push_button = FlintButton::new(tr("Push", "推送"))
            .variant(ButtonVariant::Primary)
            .size(ButtonSize::Md)
            .disabled(!can)
            .render_stateful("push-confirm-btn", &colors, window, cx)
            .on_click(cx.listener(|this, _, _, cx| {
                if let Some(e) = this.press_push() {
                    cx.emit(e);
                }
                cx.notify();
            }));
        card = card.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_end()
                .gap_2()
                .px_2()
                .pt_1()
                .child(
                    shell::dialog_button(
                        "push-refresh-btn",
                        tr("Refresh (F)", "联网刷新 (F)"),
                        ButtonVariant::Ghost,
                        window,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        let e = this.press_refresh();
                        cx.emit(e);
                        cx.notify();
                    })),
                )
                .child(push_button),
        );

        card.into_any_element()
    }
}

fn is_space_key(key: &str) -> bool {
    matches!(key, "space" | " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remotes() -> Vec<RemoteInfo> {
        vec![
            RemoteInfo {
                name: "upstream".into(),
                url: "git@example.com:up/a.git".into(),
            },
            RemoteInfo {
                name: "origin".into(),
                url: "git@example.com:me/a.git".into(),
            },
        ]
    }

    fn preview(ahead: usize, behind: usize) -> PushPreview {
        PushPreview {
            remote: "origin".into(),
            branch: "main".into(),
            upstream: Some("origin/main".into()),
            ahead,
            behind,
            commits: Vec::new(),
        }
    }

    #[test]
    fn origin_is_selected_by_default() {
        let mut d = PushDialog::new();
        d.show(remotes(), None);
        assert_eq!(d.selected_remote().as_deref(), Some("origin"));
    }

    #[test]
    fn falls_back_to_first_remote_when_no_origin() {
        let mut d = PushDialog::new();
        d.show(
            vec![RemoteInfo {
                name: "fork".into(),
                url: "x".into(),
            }],
            None,
        );
        assert_eq!(d.selected_remote().as_deref(), Some("fork"));
    }

    /// 换远端会作废旧预览：它描述的是另一个远端的差异。
    #[test]
    fn changing_remote_invalidates_preview() {
        let mut d = PushDialog::new();
        d.show(remotes(), Some(preview(2, 0)));
        assert!(d.preview.is_some());
        d.move_remote_down();
        assert!(d.preview.is_none(), "换远端后必须重新计算预览");
    }

    #[test]
    fn cannot_push_without_preview() {
        let mut d = PushDialog::new();
        d.show(remotes(), None);
        assert!(!d.can_push());
        assert_eq!(d.press_push(), None);
    }

    #[test]
    fn cannot_push_when_up_to_date() {
        let mut d = PushDialog::new();
        d.show(remotes(), Some(preview(0, 0)));
        assert!(!d.can_push(), "没有领先提交时普通推送无意义");
    }

    /// 强推即使 ahead=0 也允许：它可能用于修正远端历史。
    #[test]
    fn force_allows_push_when_no_ahead() {
        let mut d = PushDialog::new();
        d.show(remotes(), Some(preview(0, 0)));
        assert!(!d.can_push());
        d.toggle_force();
        assert!(d.can_push(), "强推模式下允许无领先提交的推送");
    }

    /// 强推必须二次确认：第一次按只进入确认态，不产生推送事件。
    #[test]
    fn force_requires_second_confirmation() {
        let mut d = PushDialog::new();
        d.show(remotes(), Some(preview(1, 0)));
        d.toggle_force();

        assert_eq!(d.press_push(), None, "第一次按只应进入确认态");
        assert!(d.confirming_force);
        assert!(d.force_prompt().is_some(), "必须给出确认提示");

        let ev = d.confirm_force().expect("确认后应产生推送事件");
        match ev {
            PushDialogEvent::Push(opts) => {
                assert!(opts.force_with_lease);
                assert_eq!(opts.remote, "origin");
            }
            other => panic!("期望 Push 事件，得到 {other:?}"),
        }
    }

    /// 普通推送不需要二次确认。
    #[test]
    fn normal_push_goes_through_immediately() {
        let mut d = PushDialog::new();
        d.show(remotes(), Some(preview(1, 0)));
        let ev = d.press_push().expect("普通推送应直接发出");
        match ev {
            PushDialogEvent::Push(opts) => assert!(!opts.force_with_lease),
            other => panic!("期望 Push 事件，得到 {other:?}"),
        }
    }

    #[test]
    fn cancel_force_clears_confirmation() {
        let mut d = PushDialog::new();
        d.show(remotes(), Some(preview(1, 0)));
        d.toggle_force();
        d.press_push();
        d.cancel_force();
        assert!(!d.confirming_force);
        assert_eq!(d.confirm_force(), None);
    }

    /// 无上游时自动建立跟踪。
    #[test]
    fn set_upstream_when_branch_has_no_upstream() {
        let mut d = PushDialog::new();
        let mut p = preview(1, 0);
        p.upstream = None;
        d.show(remotes(), Some(p));
        let opts = d.build_options().unwrap();
        assert!(opts.set_upstream, "无上游时应顺手建立跟踪");
    }

    /// 落后时给出先 Pull 的建议。
    #[test]
    fn behind_produces_pull_hint() {
        let mut d = PushDialog::new();
        d.show(remotes(), Some(preview(1, 3)));
        let w = d.warning().unwrap();
        assert!(w.contains("behind"), "落后时必须提示: {w}");
        assert!(w.contains("Pull"), "并给出可操作建议: {w}");
    }

    #[test]
    fn no_remote_produces_config_hint() {
        let mut d = PushDialog::new();
        d.show(Vec::new(), Some(preview(1, 0)));
        // 刚打开、远端列表还没回填：不能说「没有远端」，那是假报错
        // （`refresh_remotes` 是异步的，一帧后就会填上）。
        let w = d.warning().unwrap();
        assert!(w.contains("Loading"), "未回填时应提示加载中: {w}");

        // 回填后仍为空，才是真的没有远端。
        d.sync_remotes(Vec::new());
        let w = d.warning().unwrap();
        assert!(w.contains("remote"), "无远端时应提示配置: {w}");
    }

    /// `sync_remotes` 之后空列表才等于「真的没有远端」。
    ///
    /// 这条守的是首次打开弹窗的假报错：`show` 拿到的 `remotes` 来自
    /// `refresh_remotes` **之前**的快照，通常为空，但仓库其实有 origin。
    #[test]
    fn remotes_loaded_gate_distinguishes_pending_from_absent() {
        let mut d = PushDialog::new();
        assert!(!d.remotes_loaded);

        d.show(Vec::new(), None);
        assert!(!d.remotes_loaded, "空列表不算已加载");
        assert!(d.warning().unwrap().contains("Loading"));

        d.sync_remotes(remotes());
        assert!(d.remotes_loaded);
        assert!(!d.remotes.is_empty());
        // 有远端且无预览时不该报「没有远端」。
        assert!(!d
            .warning()
            .is_some_and(|w| w.contains("No remote configured")));
    }

    /// 切远端必须请求重算预览，否则界面停在「正在计算预览…」。
    ///
    /// 原实现 `move_remote_down/up` 只清 `preview` 而不发事件，
    /// 结果没有任何计算在跑，用户只能反复按键。
    #[test]
    fn switching_remote_requests_a_recompute() {
        let mut d = PushDialog::new();
        d.show(remotes(), Some(preview(1, 0)));
        let before = d.selected_remote();

        let ev = d.move_remote_down().expect("切远端必须产生事件");
        assert!(
            matches!(ev, PushDialogEvent::SelectRemote(_)),
            "应为 SelectRemote，实际 {ev:?}"
        );
        assert!(d.preview.is_none(), "旧远端预览必须失效");
        assert_ne!(d.selected_remote(), before, "选中远端应已变化");

        // 上移同样要发事件。
        assert!(matches!(
            d.move_remote_up(),
            Some(PushDialogEvent::SelectRemote(_))
        ));
    }

    /// 没有远端时切远端不该产生事件（否则会去算一个不存在的远端）。
    #[test]
    fn switching_remote_without_remotes_is_a_noop() {
        let mut d = PushDialog::new();
        d.show(Vec::new(), None);
        assert!(d.move_remote_down().is_none());
        assert!(d.move_remote_up().is_none());
    }

    #[test]
    fn refresh_event_carries_selected_remote() {
        let mut d = PushDialog::new();
        d.show(remotes(), None);
        assert_eq!(
            d.press_refresh(),
            PushDialogEvent::Refresh(Some("origin".into()))
        );
    }

    #[test]
    fn hide_resets_confirmation() {
        let mut d = PushDialog::new();
        d.show(remotes(), Some(preview(1, 0)));
        d.toggle_force();
        d.press_push();
        d.hide();
        assert!(!d.open);
        assert!(!d.confirming_force);
    }

    #[test]
    fn sync_remotes_selects_origin_when_populated_async_and_preserves_choice() {
        let mut d = PushDialog::new();
        // 首次打开时远端列表尚空，之后异步回填
        d.show(Vec::new(), None);
        d.sync_remotes(remotes());
        assert_eq!(d.selected_remote().as_deref(), Some("origin"));

        // 用户切到 upstream 后再次同步，不能被重置回 origin
        d.move_remote_down();
        assert_eq!(d.selected_remote().as_deref(), Some("upstream"));
        d.sync_remotes(remotes());
        assert_eq!(d.selected_remote().as_deref(), Some("upstream"));
    }

    #[test]
    fn space_key_matcher_accepts_gpui_space_and_literal_space() {
        assert!(is_space_key("space"));
        assert!(is_space_key(" "));
        assert!(!is_space_key("enter"));
    }
}
