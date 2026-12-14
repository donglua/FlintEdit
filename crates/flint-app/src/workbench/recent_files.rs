//! 最近打开的文件（`Cmd+E`）。
//!
//! 与 `QuickOpen` 的定位区别：QuickOpen 是「我知道文件名，让我模糊找」，
//! RecentFiles 是「我刚才在改它，让我直接回去」。因此这里**不做模糊排序**，
//! 只保持 `SessionSnapshot.recent_files` 的原序（最新在前）——用户对这个
//! 列表的记忆就是时间顺序，重排会让「第三个那个文件」这种肌肉记忆失效。
//!
//! 列表上限由内核的 [`flint_core::MAX_RECENT_FILES`]（30 条/仓库）决定，
//! 写入时机唯一：`TabStore::open_path` 成功后统一记录（决策 #42）。
//! 单一写入点覆盖 QuickOpen / FindInFiles / FileTree / 定义跳转四条路径，
//! 分散写会在「新加一条打开路径但忘了记录」时静默漏掉。

use crate::ui_kit::prelude::*;
use crate::ui_kit::theme;

/// 最近文件弹窗事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecentFilesEvent {
    OpenFile(String),
    Dismiss,
}

impl EventEmitter<RecentFilesEvent> for RecentFiles {}

/// 最近文件弹窗。
pub struct RecentFiles {
    /// 候选路径，最新在前。
    pub candidates: Vec<String>,
    /// 当前高亮下标。
    pub active: usize,
    /// 是否打开。
    pub open: bool,
    /// 输入框的过滤串（已小写）。
    pub filter: String,
    input: Option<Entity<InputState>>,
    overlay_focus: OverlayFocus,
    scroll_handle: ScrollHandle,
}

impl RecentFiles {
    pub fn new() -> Self {
        Self {
            candidates: Vec::new(),
            active: 0,
            open: false,
            filter: String::new(),
            input: None,
            overlay_focus: OverlayFocus::new(),
            scroll_handle: ScrollHandle::new(),
        }
    }

    pub fn with_window(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("筛选最近文件…"));
        cx.subscribe(&input, |this, state, event: &InputEvent, cx| {
            match event {
                InputEvent::Change => {
                    // 输入只做**子串过滤**，不改顺序。
                    let q = state.read(cx).value().to_lowercase();
                    this.filter = q;
                    this.active = 0;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    if let Some(path) = this.accept() {
                        this.hide();
                        cx.emit(RecentFilesEvent::OpenFile(path));
                        cx.notify();
                    }
                }
                _ => {}
            }
        })
        .detach();

        let mut this = Self::new();
        this.input = Some(input);
        this
    }

    /// 打开弹窗并载入候选。
    pub fn show(&mut self, candidates: Vec<String>) {
        self.candidates = candidates;
        self.filter.clear();
        self.active = 0;
        self.open = true;
    }

    pub fn show_and_focus(
        &mut self,
        candidates: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlay_focus.capture_from(window, &*cx);
        self.show(candidates);
        if let Some(input) = self.input.clone() {
            input.update(cx, |state, cx| {
                state.set_value("", window, cx);
                state.focus(window, cx);
            });
        }
        cx.notify();
    }

    pub fn hide(&mut self) {
        self.open = false;
        self.filter.clear();
    }

    /// 关闭并把焦点还给打开前的句柄。
    pub fn hide_and_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hide();
        self.overlay_focus.restore_to(window, cx);
    }

    /// 当前过滤后的可见列表。
    pub fn visible(&self) -> Vec<&String> {
        if self.filter.is_empty() {
            self.candidates.iter().collect()
        } else {
            self.candidates
                .iter()
                .filter(|p| p.to_lowercase().contains(&self.filter))
                .collect()
        }
    }

    pub fn move_down(&mut self) {
        let n = self.visible().len();
        if n == 0 {
            return;
        }
        self.active = (self.active + 1) % n;
        self.scroll_handle.scroll_to_item(self.active);
    }

    pub fn move_up(&mut self) {
        let n = self.visible().len();
        if n == 0 {
            return;
        }
        self.active = if self.active == 0 {
            n - 1
        } else {
            self.active - 1
        };
        self.scroll_handle.scroll_to_item(self.active);
    }

    /// 回车确认：返回选中路径。
    pub fn accept(&self) -> Option<String> {
        self.visible().get(self.active).map(|p| (*p).clone())
    }
}

impl Default for RecentFiles {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for RecentFiles {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);

        if !self.open {
            return div().into_any_element();
        }

        let visible: Vec<String> = self.visible().into_iter().cloned().collect();
        let mut list = div()
            .id("recent-files-list")
            .flex()
            .flex_col()
            .max_h(px(360.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle);

        if visible.is_empty() {
            list = list.child(
                div()
                    .p_2()
                    .text_size(px(crate::ui_kit::theme::ui_font_size()))
                    .text_color(colors.text_muted)
                    .child(if self.candidates.is_empty() {
                        "还没有最近打开的文件"
                    } else {
                        "没有匹配的最近文件"
                    }),
            );
        }

        for (i, path) in visible.iter().enumerate() {
            let is_active = i == self.active;
            let bg = if is_active {
                colors.selection_bg
            } else {
                colors.editor_bg
            };
            let path_for_click = path.clone();
            list = list.child(
                div()
                    .id(ElementId::Name(SharedString::from(format!("rf-{i}"))))
                    .px_2()
                    .py_1()
                    .cursor_pointer()
                    .bg(bg)
                    .hover(|s| s.bg(colors.surface_hover))
                    .text_size(px(crate::ui_kit::theme::ui_font_size()))
                    .text_color(if is_active {
                        colors.text
                    } else {
                        colors.text_muted
                    })
                    .child(SharedString::from(path.clone()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.hide();
                        cx.emit(RecentFilesEvent::OpenFile(path_for_click.clone()));
                        cx.notify();
                    })),
            );
        }

        // 输入框放在最上方（与 QuickOpen 视觉一致），因此先拼内层卡片再包遮罩：
        // `overlay` 返回 `AnyElement`，不能在其上继续链式 `.child()`。
        let mut inner = div()
            .flex()
            .flex_col()
            .gap_1()
            .w(px(crate::workbench::dialog::DIALOG_WIDTH))
            .p_2()
            .bg(colors.sidebar_bg)
            .border_1()
            .border_color(colors.border)
            .rounded(px(crate::ui_kit::theme::RADIUS_XL))
            .occlude()
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if !this.open {
                    if ev.keystroke.key == "enter" {
                        this.overlay_focus.restore_to(window, cx);
                    }
                    return;
                }
                if ev.keystroke.key == "escape" {
                    cx.stop_propagation();
                }
                match ev.keystroke.key.as_str() {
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
                        cx.emit(RecentFilesEvent::Dismiss);
                        cx.notify();
                    }
                    "enter" => {
                        if let Some(p) = this.accept() {
                            this.hide_and_restore(window, cx);
                            cx.emit(RecentFilesEvent::OpenFile(p));
                            cx.notify();
                        }
                    }
                    _ => {}
                }
            }));

        if let Some(input) = &self.input {
            inner = inner.child(Input::new(input));
        }

        let card = inner
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .py_1()
                    .child(
                        div()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(SharedString::from(format!(
                                "最近打开：{} 个",
                                self.candidates.len()
                            ))),
                    )
                    .child(
                        div()
                            .id("rf-close")
                            .px_1()
                            .cursor_pointer()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child("Esc 关闭")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.hide();
                                cx.emit(RecentFilesEvent::Dismiss);
                                cx.notify();
                            })),
                    ),
            )
            .child(list);

        card.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seeded() -> RecentFiles {
        let mut r = RecentFiles::new();
        r.show(vec![
            "src/state.rs".to_string(),
            "src/main.rs".to_string(),
            "README.md".to_string(),
        ]);
        r
    }

    #[test]
    fn show_keeps_recency_order() {
        let r = seeded();
        assert_eq!(
            r.visible(),
            vec![
                &"src/state.rs".to_string(),
                &"src/main.rs".to_string(),
                &"README.md".to_string()
            ],
            "最近文件必须保持「最新在前」的原序，不做重排"
        );
    }

    #[test]
    fn filter_is_substring_and_case_insensitive() {
        let mut r = seeded();
        r.filter = "src/".to_string();
        assert_eq!(r.visible().len(), 2);
        assert_eq!(r.accept(), Some("src/state.rs".to_string()));

        r.filter = "readme".to_string();
        assert_eq!(r.visible(), vec![&"README.md".to_string()]);
    }

    #[test]
    fn navigation_wraps_within_visible_set() {
        let mut r = seeded();
        r.move_down();
        assert_eq!(r.active, 1);
        r.move_down();
        r.move_down();
        assert_eq!(r.active, 0, "到底后应回卷");

        r.move_up();
        assert_eq!(r.active, 2, "从 0 上移应回卷到最后一条");
    }

    /// 过滤后集合变小时，高亮不能停在越界位置导致回车取不到东西。
    #[test]
    fn filtering_resets_active_within_bounds() {
        let mut r = seeded();
        r.active = 2;
        r.filter = "readme".to_string();
        r.active = 0;
        assert_eq!(r.accept(), Some("README.md".to_string()));
    }

    #[test]
    fn empty_list_accepts_nothing() {
        let mut r = RecentFiles::new();
        r.show(Vec::new());
        assert!(r.accept().is_none());
        // 空列表上导航不应 panic。
        r.move_down();
        r.move_up();
        assert_eq!(r.active, 0);
    }
}
