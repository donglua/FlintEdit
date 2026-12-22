//! 冲突文件列表弹窗（AS 式 Conflicts 对话框）。
//!
//! Pull 停在冲突态时弹出：列出全部冲突文件，逐行「解决…」
//! 进三方合并。关掉弹窗不改变仓库状态，冲突仍可从变更面板 /
//! 文件树 / Cmd/Ctrl+Shift+M 继续解决，横幅也还在。

use crate::i18n::tr;
use crate::ui_kit::motion;
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme;
use crate::workbench::dialog_shell as shell;

/// 冲突弹窗发出的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictDialogEvent {
    /// 打开该文件的三方合并解决器。
    Resolve(String),
    Dismiss,
}

impl EventEmitter<ConflictDialogEvent> for ConflictDialog {}

/// 弹窗键盘动作（纯映射，可单测）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DialogKeyAction {
    Close,
    MoveDown,
    MoveUp,
    Accept,
}

/// 把按键映射为弹窗动作。带任何修饰键（Ctrl/Alt/Meta/Shift）
/// 的方向键 / Enter / Esc 一律忽略，避免组合键误触发选择或
/// 解决；无修饰键时保持原行为。
fn map_dialog_key(key: &str, has_modifier: bool) -> Option<DialogKeyAction> {
    if has_modifier {
        return None;
    }
    match key {
        "escape" => Some(DialogKeyAction::Close),
        "down" => Some(DialogKeyAction::MoveDown),
        "up" => Some(DialogKeyAction::MoveUp),
        "enter" => Some(DialogKeyAction::Accept),
        _ => None,
    }
}

pub struct ConflictDialog {
    pub open: bool,
    /// 触发动作名（Pull），标题与说明文案用。
    pub source: String,
    pub paths: Vec<String>,
    pub active: usize,
    focus: Option<FocusHandle>,
    overlay_focus: OverlayFocus,
}

impl ConflictDialog {
    pub fn new() -> Self {
        Self {
            open: false,
            source: String::new(),
            paths: Vec::new(),
            active: 0,
            focus: None,
            overlay_focus: OverlayFocus::new(),
        }
    }

    pub fn with_window(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::new();
        this.focus = Some(cx.focus_handle());
        this
    }

    pub fn show_and_focus(
        &mut self,
        source: String,
        paths: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.source = source;
        self.paths = paths;
        self.active = 0;
        self.open = true;
        self.overlay_focus.capture_from(window, &*cx);
        if let Some(focus) = &self.focus {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    pub fn hide(&mut self) {
        self.open = false;
    }

    /// 关闭并把焦点还给打开前的句柄。
    pub fn hide_and_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hide();
        self.overlay_focus.restore_to(window, cx);
    }

    pub fn move_down(&mut self) {
        if !self.paths.is_empty() {
            self.active = (self.active + 1) % self.paths.len();
        }
    }

    pub fn move_up(&mut self) {
        if !self.paths.is_empty() {
            self.active = (self.active + self.paths.len() - 1) % self.paths.len();
        }
    }

    /// 回车 / 点「解决…」：打开高亮文件的三方合并。
    pub fn accept(&self) -> Option<ConflictDialogEvent> {
        self.paths
            .get(self.active)
            .map(|p| ConflictDialogEvent::Resolve(p.clone()))
    }

    fn resolve_row(&mut self, row: usize) -> Option<ConflictDialogEvent> {
        self.active = row;
        self.accept()
    }
}

impl Default for ConflictDialog {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for ConflictDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);
        if !self.open {
            return div().into_any_element();
        }
        let active = self.active;
        let count = self.paths.len();

        let mut list = div()
            .id("conflict-dialog-list")
            .flex()
            .flex_col()
            .max_h(px(shell::DIALOG_LIST_MAX_H))
            .overflow_y_scroll();
        for (i, path) in self.paths.iter().enumerate() {
            let is_active = i == active;
            let row = shell::list_row(
                SharedString::from(format!("conflict-row-{i}")),
                is_active,
                cx,
            )
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .text_color(if is_active {
                colors.text
            } else {
                colors.text_secondary
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.active = i;
                cx.notify();
            }))
            .child(
                div()
                    .text_color(colors.status_conflicted)
                    .child(SharedString::from("!")),
            )
            .child(div().flex_1().child(SharedString::from(path.clone())))
            .child(
                FlintButton::new(tr("Merge…", "解决…"))
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .render(&colors)
                    .id(ElementId::Name(SharedString::from(format!(
                        "conflict-resolve-{i}"
                    ))))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(ev) = this.resolve_row(i) {
                            this.hide_and_restore(window, cx);
                            cx.emit(ev);
                        }
                        cx.notify();
                    })),
            );
            list = list.child(motion::selection_transition(
                SharedString::from(format!("conflict-row-{i}")),
                is_active,
                colors.surface_overlay,
                colors.selection_bg,
                row,
            ));
        }

        let intro = if crate::i18n::is_zh() {
            format!(
                "{} 产生 {} 个冲突文件。逐个解决后，在变更面板继续合并；也可以先关掉此弹窗稍后处理。",
                self.source, count
            )
        } else {
            format!(
                "{} left {} conflicted file(s). Resolve each one, then continue the merge from the Changes panel; or close this dialog and handle them later.",
                self.source, count
            )
        };

        let mut card = shell::card("conflict-dialog-card", shell::DIALOG_WIDTH, cx);
        if let Some(focus) = &self.focus {
            card = card.track_focus(focus);
        }
        card.on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
            if !this.open {
                return;
            }
            let m = ev.keystroke.modifiers;
            let has_modifier = m.control || m.alt || m.platform || m.shift;
            match map_dialog_key(ev.keystroke.key.as_str(), has_modifier) {
                Some(DialogKeyAction::Close) => {
                    cx.stop_propagation();
                    this.hide_and_restore(window, cx);
                    cx.emit(ConflictDialogEvent::Dismiss);
                    cx.notify();
                }
                Some(DialogKeyAction::MoveDown) => {
                    cx.stop_propagation();
                    this.move_down();
                    cx.notify();
                }
                Some(DialogKeyAction::MoveUp) => {
                    cx.stop_propagation();
                    this.move_up();
                    cx.notify();
                }
                Some(DialogKeyAction::Accept) => {
                    cx.stop_propagation();
                    if let Some(ev) = this.accept() {
                        this.hide_and_restore(window, cx);
                        cx.emit(ev);
                    }
                    cx.notify();
                }
                None => {}
            }
        }))
        .child(shell::header(
            tr("Conflicts", "冲突文件"),
            tr(
                "↑↓ select · Enter merge · Esc close",
                "↑↓ 选择 · 回车解决 · Esc 关闭",
            ),
            cx,
        ))
        .child(shell::body_text(intro, cx))
        .child(list)
        .child(
            div()
                .flex()
                .flex_row()
                .justify_end()
                .gap_2()
                .child(
                    shell::dialog_button(
                        "conflict-close",
                        tr("Close", "关闭"),
                        ButtonVariant::Secondary,
                        window,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.hide_and_restore(window, cx);
                        cx.emit(ConflictDialogEvent::Dismiss);
                        cx.notify();
                    })),
                )
                .child(
                    shell::dialog_button(
                        "conflict-merge",
                        tr("Merge…", "解决…"),
                        ButtonVariant::Primary,
                        window,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(ev) = this.accept() {
                            this.hide_and_restore(window, cx);
                            cx.emit(ev);
                        }
                        cx.notify();
                    })),
                ),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dialog() -> ConflictDialog {
        let mut d = ConflictDialog::new();
        d.paths = vec!["a.rs".into(), "b.rs".into()];
        d
    }

    #[test]
    fn accept_opens_active_file() {
        let mut d = dialog();
        assert_eq!(
            d.accept(),
            Some(ConflictDialogEvent::Resolve("a.rs".into()))
        );
        d.move_down();
        assert_eq!(
            d.accept(),
            Some(ConflictDialogEvent::Resolve("b.rs".into()))
        );
        d.move_down();
        assert_eq!(d.active, 0, "应回绕");
        d.move_up();
        assert_eq!(d.active, 1, "向上回绕到末行");
    }

    #[test]
    fn resolve_row_selects_clicked_file() {
        let mut d = dialog();
        assert_eq!(
            d.resolve_row(1),
            Some(ConflictDialogEvent::Resolve("b.rs".into()))
        );
        assert_eq!(d.active, 1);
    }

    #[test]
    fn modified_keys_are_ignored() {
        for key in ["escape", "down", "up", "enter"] {
            assert_eq!(map_dialog_key(key, true), None, "{key} 带修饰键应忽略");
        }
        assert_eq!(
            map_dialog_key("escape", false),
            Some(DialogKeyAction::Close)
        );
        assert_eq!(
            map_dialog_key("down", false),
            Some(DialogKeyAction::MoveDown)
        );
        assert_eq!(map_dialog_key("up", false), Some(DialogKeyAction::MoveUp));
        assert_eq!(
            map_dialog_key("enter", false),
            Some(DialogKeyAction::Accept)
        );
        assert_eq!(map_dialog_key("a", false), None);
    }

    #[test]
    fn empty_list_accepts_nothing() {
        let mut d = ConflictDialog::new();
        d.move_down();
        d.move_up();
        assert_eq!(d.accept(), None);
    }
}
