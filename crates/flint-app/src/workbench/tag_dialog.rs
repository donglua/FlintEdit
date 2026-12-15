//! 标签弹窗：列表、新建（轻量/附注）、删除、推送。
//!
//! ## 与分支弹窗的关键差异
//!
//! 标签**不是可切换的目标**，而是历史上的标记点。因此本弹窗没有「切换」，
//! 取而代之的是「推送」—— 这才是标签最常见的后续动作（打完 tag 要推到远端）。
//!
//! ## 附注标签的消息
//!
//! 新建时消息留空 = 轻量标签；填了 = 附注标签（`git tag -a -m`）。
//! 这个映射不做成显式开关，是因为「填了消息就是附注标签」正是 git 自身的
//! 语义，多一个开关反而要用户理解一个多余概念。
//!
//! ## 删除与推送都要确认
//!
//! - 标签删除不可恢复（reflog 不覆盖 `refs/tags`），必须确认。
//! - 推送会写到远端、可能触发 CI 与发布流程，同样必须确认。

use crate::i18n::tr;
use crate::ui_kit::motion;
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme;
use crate::workbench::dialog_shell as shell;

use flint_core::TagInfo;

/// 标签弹窗发出的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagDialogEvent {
    Create { name: String, message: String },
    Delete(String),
    Push(String),
    Dismiss,
}

impl EventEmitter<TagDialogEvent> for TagDialog {}

/// 待确认的破坏性操作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagIntent {
    None,
    ConfirmDelete(String),
    ConfirmPush(String),
}

/// 标签弹窗状态。
pub struct TagDialog {
    pub open: bool,
    pub tags: Vec<TagInfo>,
    pub query: String,
    pub active: usize,
    /// 新建模式：输入行拆成「名字」与「消息」两段。
    pub creating: bool,
    pub new_message: String,
    pub intent: TagIntent,
    input: Option<Entity<InputState>>,
    message_input: Option<Entity<InputState>>,
    focus: Option<FocusHandle>,
    overlay_focus: OverlayFocus,
}

impl TagDialog {
    pub fn new() -> Self {
        Self {
            open: false,
            tags: Vec::new(),
            query: String::new(),
            active: 0,
            creating: false,
            new_message: String::new(),
            intent: TagIntent::None,
            input: None,
            message_input: None,
            focus: None,
            overlay_focus: OverlayFocus::new(),
        }
    }

    pub fn with_window(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("Filter or type a new tag name…", "筛选或输入新标签名…"))
        });
        let message_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                "Annotation message (empty for a lightweight tag)",
                "附注消息（留空则为轻量标签）",
            ))
        });

        cx.subscribe(&input, |this, state, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                let q = state.read(cx).value().to_string();
                this.set_query(q);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                if let Some(ev) = this.accept() {
                    this.hide();
                    cx.emit(ev);
                    cx.notify();
                }
            }
            _ => {}
        })
        .detach();

        cx.subscribe(
            &message_input,
            |this, state, event: &InputEvent, cx| match event {
                InputEvent::Change => {
                    this.new_message = state.read(cx).value().to_string();
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    if let Some(ev) = this.accept() {
                        this.hide();
                        cx.emit(ev);
                        cx.notify();
                    }
                }
                _ => {}
            },
        )
        .detach();

        let mut this = Self::new();
        this.input = Some(input);
        this.message_input = Some(message_input);
        this.focus = Some(cx.focus_handle());
        this
    }

    pub fn show_and_focus(
        &mut self,
        tags: Vec<TagInfo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tags = tags;
        self.query.clear();
        self.active = 0;
        self.creating = false;
        self.new_message.clear();
        self.intent = TagIntent::None;
        self.open = true;
        self.overlay_focus.capture_from(window, &*cx);
        if let Some(input) = self.input.clone() {
            input.update(cx, |state, cx| {
                state.set_value("", window, cx);
                state.focus(window, cx);
            });
        }
        if let Some(mi) = self.message_input.clone() {
            mi.update(cx, |state, cx| {
                state.set_value("", window, cx);
            });
        }
        cx.notify();
    }

    pub fn hide(&mut self) {
        self.open = false;
        self.query.clear();
        self.creating = false;
        self.new_message.clear();
        self.intent = TagIntent::None;
    }

    /// 关闭并把焦点还给打开前的句柄。
    pub fn hide_and_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hide();
        self.overlay_focus.restore_to(window, cx);
    }

    /// 用最新数据替换标签列表，保留筛选与高亮。
    ///
    /// 与 `set_branches` 同构（见其文档）：高亮按标签名恢复而非下标，
    /// 避免刷新后用户的下一步操作作用到另一个标签上。
    pub fn set_tags(&mut self, tags: Vec<TagInfo>) {
        let prev_name = self.active_name();
        self.tags = tags;
        let n = self.filtered().len();
        if n == 0 {
            self.active = 0;
            return;
        }
        self.active = match prev_name {
            Some(name) => self
                .filtered()
                .iter()
                .position(|t| t.name == name)
                .unwrap_or(0),
            None => self.active.min(n - 1),
        };
    }

    pub fn set_query(&mut self, query: impl Into<String>) {
        self.query = query.into();
        self.active = 0;
        self.intent = TagIntent::None;
    }

    pub fn filtered(&self) -> Vec<&TagInfo> {
        if self.query.trim().is_empty() {
            return self.tags.iter().collect();
        }
        let q = self.query.to_ascii_lowercase();
        self.tags
            .iter()
            .filter(|t| t.name.to_ascii_lowercase().contains(&q))
            .collect()
    }

    pub fn active_name(&self) -> Option<String> {
        self.filtered().get(self.active).map(|t| t.name.clone())
    }

    pub fn move_down(&mut self) {
        let n = self.filtered().len();
        if n == 0 {
            return;
        }
        self.active = (self.active + 1) % n;
        self.intent = TagIntent::None;
    }

    pub fn move_up(&mut self) {
        let n = self.filtered().len();
        if n == 0 {
            return;
        }
        self.active = if self.active == 0 {
            n - 1
        } else {
            self.active - 1
        };
        self.intent = TagIntent::None;
    }

    /// 回车：查询词非空且无同名标签时创建，否则无操作（标签不能「切换」）。
    ///
    /// 与分支弹窗不同，回车在已有标签上**不**做任何事：标签没有「激活」
    /// 这个概念，误按回车不该产生副作用。
    pub fn accept(&mut self) -> Option<TagDialogEvent> {
        let name = self.query.trim().to_string();
        if name.is_empty() {
            return None;
        }
        if self.tags.iter().any(|t| t.name == name) {
            return None;
        }
        Some(TagDialogEvent::Create {
            name,
            message: self.new_message.trim().to_string(),
        })
    }

    pub fn request_delete(&mut self) -> bool {
        let Some(name) = self.active_name() else {
            return false;
        };
        self.intent = TagIntent::ConfirmDelete(name);
        true
    }

    pub fn request_push(&mut self) -> bool {
        let Some(name) = self.active_name() else {
            return false;
        };
        self.intent = TagIntent::ConfirmPush(name);
        true
    }

    pub fn confirm_intent(&mut self) -> Option<TagDialogEvent> {
        let intent = std::mem::replace(&mut self.intent, TagIntent::None);
        match intent {
            TagIntent::ConfirmDelete(n) => Some(TagDialogEvent::Delete(n)),
            TagIntent::ConfirmPush(n) => Some(TagDialogEvent::Push(n)),
            TagIntent::None => None,
        }
    }

    pub fn cancel_intent(&mut self) {
        self.intent = TagIntent::None;
    }

    /// 进入确认态时把焦点从输入框移到弹窗卡片，避免 `y`/`n` 被输入进筛选框。
    fn focus_confirm(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(focus) = &self.focus {
            focus.focus(window, cx);
        }
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = &self.input {
            input.update(cx, |state, cx| state.focus(window, cx));
        }
    }

    pub fn confirm_prompt(&self) -> Option<String> {
        match &self.intent {
            TagIntent::ConfirmDelete(n) => Some(if crate::i18n::is_zh() {
                format!("确认删除标签 {n}？标签删除不可恢复（y 确认 / n 取消）")
            } else {
                format!("Delete tag {n}? This cannot be undone (y confirm / n cancel)")
            }),
            TagIntent::ConfirmPush(n) => Some(if crate::i18n::is_zh() {
                format!("确认推送标签 {n} 到远端？可能触发远端 CI 与发布流程（y 确认 / n 取消）")
            } else {
                format!(
                    "Push tag {n} to the remote? This may trigger CI and release pipelines (y confirm / n cancel)"
                )
            }),
            TagIntent::None => None,
        }
    }

    /// 当前查询词是否构成「新建」意图（用于决定是否显示消息输入框）。
    pub fn is_new_name(&self) -> bool {
        let name = self.query.trim();
        !name.is_empty() && !self.tags.iter().any(|t| t.name == name)
    }
}

impl Default for TagDialog {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for TagDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);
        if !self.open {
            return div().into_any_element();
        }

        let rows = self.filtered();
        let active = self.active;
        let confirm = self.confirm_prompt();
        let show_message_input = self.is_new_name();

        let mut list = div()
            .id("tag-dialog-list")
            .flex()
            .flex_col()
            .max_h(px(shell::DIALOG_LIST_MAX_H))
            .overflow_y_scroll();

        if rows.is_empty() {
            list = list.child(
                div()
                    .p_2()
                    .text_size(px(crate::ui_kit::theme::ui_font_size()))
                    .text_color(colors.text_muted)
                    .child(if self.query.trim().is_empty() {
                        tr(
                            "No tags yet; type a name and press Enter to create one",
                            "还没有标签；输入名字后回车即可创建",
                        )
                    } else {
                        tr("No matching tags", "没有匹配的标签")
                    }),
            );
        }

        for (i, t) in rows.iter().enumerate() {
            let is_active = i == active;
            let name = t.name.clone();
            let kind = if t.is_annotated {
                tr("annotated", "附注")
            } else {
                tr("lightweight", "轻量")
            };
            let short = t.target_oid.chars().take(7).collect::<String>();

            let row = shell::list_row(SharedString::from(format!("tag-row-{i}")), is_active, cx)
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .text_color(if is_active {
                    colors.text
                } else {
                    colors.text_secondary
                })
                .child(
                    div()
                        .flex_1()
                        .child(SharedString::from(format!("{name}   {short}   [{kind}]"))),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_1()
                        .child(confirm_chip(
                            tr("Push", "推送"),
                            "tag-push",
                            i,
                            colors,
                            cx,
                            TagIntent::ConfirmPush(name.clone()),
                        ))
                        .child(confirm_chip(
                            tr("Delete", "删除"),
                            "tag-del",
                            i,
                            colors,
                            cx,
                            TagIntent::ConfirmDelete(name.clone()),
                        )),
                );

            list = list.child(motion::selection_transition(
                SharedString::from(format!("tag-row-{i}")),
                is_active,
                colors.surface_overlay,
                colors.selection_bg,
                row,
            ));
        }

        let mut card = shell::card("tag-dialog-card", shell::DIALOG_WIDTH, cx);
        if let Some(focus) = &self.focus {
            card = card.track_focus(focus);
        }
        card = card
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let key = ev.keystroke.key.as_str();
                if !this.open {
                    if key == "enter" {
                        this.overlay_focus.restore_to(window, cx);
                    }
                    return;
                }
                if key == "escape" {
                    // 卡片已处理 Esc（关弹窗或取消确认态），不再冒泡到
                    // 根节点的全局 Esc，避免一次按键连关两层。
                    cx.stop_propagation();
                }
                if this.confirm_prompt().is_some() {
                    match key {
                        "y" => {
                            if let Some(ev) = this.confirm_intent() {
                                this.hide_and_restore(window, cx);
                                cx.emit(ev);
                            }
                            cx.notify();
                        }
                        "n" | "escape" => {
                            this.cancel_intent();
                            this.focus_input(window, cx);
                            cx.notify();
                        }
                        _ => {}
                    }
                    return;
                }
                match key {
                    "up" => {
                        this.move_up();
                        cx.notify();
                    }
                    "down" => {
                        this.move_down();
                        cx.notify();
                    }
                    "escape" => {
                        this.hide_and_restore(window, cx);
                        cx.emit(TagDialogEvent::Dismiss);
                        cx.notify();
                    }
                    "enter" => {
                        if let Some(ev) = this.accept() {
                            this.hide_and_restore(window, cx);
                            cx.emit(ev);
                            cx.notify();
                        }
                    }
                    "delete" => {
                        if this.request_delete() {
                            this.focus_confirm(window, cx);
                        }
                        cx.notify();
                    }
                    _ => {}
                }
            }))
            .child(shell::header(
                tr("Tags", "标签"),
                tr(
                    "↑↓ select · type a name + Enter to create · Del delete · Esc close",
                    "↑↓ 选择 · 输入名字回车创建 · Del 删除 · Esc 关闭",
                ),
                cx,
            ));

        if let Some(input) = &self.input {
            card = card.child(Input::new(input));
        }
        // 消息输入框只在「查询词构成新名字」时出现：不做成常驻控件，
        // 避免用户在浏览标签时还要看一个当前用不上的输入框。
        if show_message_input {
            if let Some(mi) = &self.message_input {
                card = card.child(Input::new(mi));
            }
        }

        if let Some(prompt) = confirm {
            card = card.child(
                div()
                    .px_2()
                    .py_2()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .rounded(px(crate::ui_kit::theme::RADIUS_LG))
                    .bg(colors.diff_del_bg)
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(crate::ui_kit::theme::ui_font_size()))
                            .text_color(colors.text)
                            .child(SharedString::from(prompt)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(
                                shell::dialog_button(
                                    "tag-confirm-no",
                                    tr("Cancel", "取消"),
                                    ButtonVariant::Secondary,
                                    window,
                                    cx,
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.cancel_intent();
                                        this.focus_input(window, cx);
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                shell::dialog_button(
                                    "tag-confirm-yes",
                                    tr("Confirm", "确认"),
                                    ButtonVariant::Danger,
                                    window,
                                    cx,
                                )
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        if let Some(ev) = this.confirm_intent() {
                                            this.hide_and_restore(window, cx);
                                            cx.emit(ev);
                                        }
                                        cx.notify();
                                    },
                                )),
                            ),
                    ),
            );
        }

        card.child(list).into_any_element()
    }
}

/// 需要二次确认的行内按钮。
fn confirm_chip(
    label: &'static str,
    prefix: &'static str,
    row: usize,
    colors: crate::ui_kit::theme::FlintEditColors,
    cx: &mut Context<TagDialog>,
    intent: TagIntent,
) -> impl IntoElement {
    FlintButton::new(label)
        .variant(ButtonVariant::Ghost)
        .size(ButtonSize::Xs)
        .render(&colors)
        .id(ElementId::Name(SharedString::from(format!(
            "{prefix}-{row}"
        ))))
        .on_click(cx.listener(move |this, _, window, cx| {
            // 高亮先移到被点的行，保证「确认的就是点的那一行」。
            this.active = row;
            this.intent = intent.clone();
            this.focus_confirm(window, cx);
            cx.notify();
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(name: &str, annotated: bool) -> TagInfo {
        TagInfo {
            name: name.into(),
            target_oid: "abcdef1234567890".into(),
            object_oid: "abcdef1234567890".into(),
            is_annotated: annotated,
            message: annotated.then(|| "msg".to_string()),
            timestamp: 1700000000,
        }
    }

    fn tags() -> Vec<TagInfo> {
        vec![tag("v1.0.0", false), tag("v2.0.0", true)]
    }

    #[test]
    fn filtering_is_case_insensitive() {
        let mut d = TagDialog::new();
        d.tags = tags();
        d.set_query("V2");
        let names: Vec<_> = d.filtered().iter().map(|t| t.name.clone()).collect();
        assert_eq!(names, vec!["v2.0.0".to_string()]);
    }

    /// 填了消息 → 附注标签；留空 → 轻量标签。映射直接体现在事件里。
    #[test]
    fn create_event_carries_message_for_annotated() {
        let mut d = TagDialog::new();
        d.tags = tags();
        d.set_query("v3.0.0");
        d.new_message = "  release 3  ".into();
        assert_eq!(
            d.accept(),
            Some(TagDialogEvent::Create {
                name: "v3.0.0".into(),
                message: "release 3".into(), // 已 trim
            })
        );
    }

    #[test]
    fn create_event_has_empty_message_for_lightweight() {
        let mut d = TagDialog::new();
        d.tags = tags();
        d.set_query("v3.0.0");
        assert_eq!(
            d.accept(),
            Some(TagDialogEvent::Create {
                name: "v3.0.0".into(),
                message: String::new(),
            })
        );
    }

    /// 标签没有「激活」概念，回车在已有标签上必须无副作用。
    #[test]
    fn enter_on_existing_tag_does_nothing() {
        let mut d = TagDialog::new();
        d.tags = tags();
        d.set_query("v1.0.0");
        assert_eq!(d.accept(), None, "已存在的标签不应产生任何事件");
    }

    #[test]
    fn enter_with_empty_query_does_nothing() {
        let mut d = TagDialog::new();
        d.tags = tags();
        assert_eq!(d.accept(), None);
    }

    #[test]
    fn new_name_detection_drives_message_input_visibility() {
        let mut d = TagDialog::new();
        d.tags = tags();
        assert!(!d.is_new_name(), "空查询不是新名字");
        d.set_query("v1.0.0");
        assert!(!d.is_new_name(), "已存在的名字不是新名字");
        d.set_query("v9.9.9");
        assert!(d.is_new_name(), "不存在的名字应视为新建意图");
    }

    #[test]
    fn delete_and_push_require_confirmation() {
        let mut d = TagDialog::new();
        d.tags = tags();
        assert!(d.request_delete());
        assert_eq!(d.intent, TagIntent::ConfirmDelete("v1.0.0".into()));
        assert_eq!(
            d.confirm_intent(),
            Some(TagDialogEvent::Delete("v1.0.0".into()))
        );

        assert!(d.request_push());
        assert_eq!(d.intent, TagIntent::ConfirmPush("v1.0.0".into()));
        assert_eq!(
            d.confirm_intent(),
            Some(TagDialogEvent::Push("v1.0.0".into()))
        );
    }

    #[test]
    fn request_on_empty_list_returns_false() {
        let mut d = TagDialog::new();
        assert!(!d.request_delete());
        assert!(!d.request_push());
        assert_eq!(d.intent, TagIntent::None);
    }

    #[test]
    fn cancel_clears_intent() {
        let mut d = TagDialog::new();
        d.tags = tags();
        d.request_delete();
        d.cancel_intent();
        assert_eq!(d.confirm_intent(), None);
    }

    #[test]
    fn navigation_clears_confirmation_and_wraps() {
        let mut d = TagDialog::new();
        d.tags = tags();
        d.request_delete();
        d.move_down();
        assert_eq!(d.intent, TagIntent::None, "移动后确认失效");
        assert_eq!(d.active, 1);
        d.move_down();
        assert_eq!(d.active, 0, "应回绕");
    }

    #[test]
    fn overlay_focus_round_trip_state() {
        let mut d = TagDialog::new();
        assert!(!d.overlay_focus.is_open());
        d.overlay_focus.capture(None);
        assert!(d.overlay_focus.is_open());
        assert_eq!(d.overlay_focus.restore(), None);
        assert!(!d.overlay_focus.is_open());
    }

    #[test]
    fn both_prompts_are_distinct() {
        let mut d = TagDialog::new();
        d.tags = tags();
        d.request_delete();
        let del = d.confirm_prompt().unwrap();
        d.request_push();
        let push = d.confirm_prompt().unwrap();
        assert_ne!(del, push, "删除与推送的确认文案必须可区分");
    }
}
