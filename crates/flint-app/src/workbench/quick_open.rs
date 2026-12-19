//! `Cmd + P` 模糊打开文件弹窗。
//!
//! 匹配算法在 `state::fuzzy_score`，这里只负责 UI 与状态。
//! 弹窗打开时把全部候选一次性 rank 好，之后每次输入只重新 rank——候选通常
//! 几千个，rank 一次是微秒级，没必要做成增量。
//!
//! 一个刻意的取舍：**不做文件内容搜索**，只按路径匹配。
//! 全仓检索需要 ripgrep 级别的索引，与本视图的「毫秒级弹窗」定位冲突。

use crate::i18n::tr;
use crate::ui_kit::motion;
use crate::ui_kit::prelude::*;

use crate::state::rank_paths;
use crate::ui_kit::theme;
use crate::workbench::dialog_shell as shell;

/// 弹窗里最多显示的候选行数。
///
/// 再多用户也看不过来，而且会拖慢每帧的关键渲染。
const MAX_VISIBLE: usize = 50;

/// Quick Open 向工作台发出的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickOpenEvent {
    OpenFile(String),
    Dismiss,
}

impl EventEmitter<QuickOpenEvent> for QuickOpen {}

/// Quick Open 弹窗状态。
pub struct QuickOpen {
    /// 全部候选文件（仓库相对路径）。
    pub candidates: Vec<String>,
    /// 当前输入。
    pub query: String,
    /// 当前高亮的候选下标（在 `ranked` 里的位置）。
    pub active: usize,
    /// 已 rank 的结果。
    pub ranked: Vec<(String, i32)>,
    /// 是否打开。
    pub open: bool,
    /// 候选仍在后台索引中（文件树扫描未完成）：显示
    /// indexing… 而不是在 UI 线程同步扫全仓。
    pub indexing: bool,
    /// 单行输入状态（仅真窗口模式下存在）。
    input: Option<Entity<InputState>>,
    overlay_focus: OverlayFocus,
    scroll_handle: ScrollHandle,
}

impl QuickOpen {
    pub fn new() -> Self {
        Self {
            candidates: Vec::new(),
            query: String::new(),
            active: 0,
            ranked: Vec::new(),
            open: false,
            indexing: false,
            input: None,
            overlay_focus: OverlayFocus::new(),
            scroll_handle: ScrollHandle::new(),
        }
    }

    pub fn with_window(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                "Type a path to fuzzy-search files…",
                "输入路径模糊搜索文件…",
            ))
        });
        cx.subscribe(&input, |this, state, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                let q = state.read(cx).value().to_string();
                this.set_query(q);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                if let Some(path) = this.accept() {
                    this.hide();
                    cx.emit(QuickOpenEvent::OpenFile(path));
                    cx.notify();
                }
            }
            _ => {}
        })
        .detach();

        let mut this = Self::new();
        this.input = Some(input);
        this
    }

    /// 打开弹窗并载入候选。
    pub fn show(&mut self, candidates: Vec<String>) {
        self.candidates = candidates;
        self.query.clear();
        self.active = 0;
        self.open = true;
        self.recompute();
    }

    /// 在真窗口里打开并清空、聚焦输入框。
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

    /// 后台索引完成：换入候选并按当前查询重排。
    pub fn set_candidates(&mut self, candidates: Vec<String>) {
        self.candidates = candidates;
        self.indexing = false;
        self.active = 0;
        self.recompute();
    }

    pub fn hide(&mut self) {
        self.open = false;
        self.indexing = false;
        self.query.clear();
        self.ranked.clear();
    }

    /// 关闭并把焦点还给打开前的句柄。
    pub fn hide_and_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hide();
        self.overlay_focus.restore_to(window, cx);
    }

    /// 输入变化时重算候选。
    pub fn set_query(&mut self, query: impl Into<String>) {
        self.query = query.into();
        self.active = 0;
        self.recompute();
    }

    fn recompute(&mut self) {
        self.ranked = rank_paths(&self.query, &self.candidates, MAX_VISIBLE)
            .into_iter()
            .map(|(p, s)| (p.clone(), s))
            .collect();
    }

    /// 下移高亮。
    pub fn move_down(&mut self) {
        if self.ranked.is_empty() {
            return;
        }
        self.active = (self.active + 1) % self.ranked.len();
        self.scroll_handle.scroll_to_item(self.active);
    }

    /// 上移高亮。
    pub fn move_up(&mut self) {
        if self.ranked.is_empty() {
            return;
        }
        self.active = if self.active == 0 {
            self.ranked.len() - 1
        } else {
            self.active - 1
        };
        self.scroll_handle.scroll_to_item(self.active);
    }

    /// 回车确认：返回选中的路径。
    pub fn accept(&self) -> Option<String> {
        self.ranked.get(self.active).map(|(p, _)| p.clone())
    }
}

impl Default for QuickOpen {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for QuickOpen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);

        if !self.open {
            return div().into_any_element();
        }

        let mut list = div()
            .id("quick-open-list")
            .flex()
            .flex_col()
            .max_h(px(400.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle);

        if self.ranked.is_empty() {
            list = list.child(
                div()
                    .p_2()
                    .text_size(px(crate::ui_kit::theme::ui_font_size()))
                    .text_color(colors.text_muted)
                    .child(if self.indexing {
                        tr("Indexing files…", "正在索引文件…")
                    } else {
                        tr("No matching files", "没有匹配的文件")
                    }),
            );
        }

        for (i, (path, _score)) in self.ranked.iter().enumerate() {
            let is_active = i == self.active;
            let path_for_click = path.clone();
            let row = shell::list_row(SharedString::from(format!("qo-{i}")), is_active, cx)
                .text_color(if is_active {
                    colors.text
                } else {
                    colors.text_secondary
                })
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(SharedString::from(path.clone())),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.hide();
                    cx.emit(QuickOpenEvent::OpenFile(path_for_click.clone()));
                    cx.notify();
                }));
            list = list.child(motion::selection_transition(
                SharedString::from(format!("qo-{i}")),
                is_active,
                colors.surface_overlay,
                colors.selection_bg,
                row,
            ));
        }

        let mut card = shell::card("quick-open-card", shell::DIALOG_WIDTH, cx)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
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
                        cx.emit(QuickOpenEvent::Dismiss);
                        cx.notify();
                    }
                    "enter" => {
                        if let Some(p) = this.accept() {
                            this.hide();
                            cx.emit(QuickOpenEvent::OpenFile(p));
                            cx.notify();
                        }
                    }
                    _ => {}
                }
            }))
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
                            .text_size(px(crate::ui_kit::theme::ui_font_size_md()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text)
                            .child(SharedString::from(if crate::i18n::is_zh() {
                                format!("快速打开 · {} 个候选", self.candidates.len())
                            } else {
                                format!("Quick Open · {} candidates", self.candidates.len())
                            })),
                    )
                    .child(
                        FlintButton::new(tr("Esc to close", "Esc 关闭"))
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Xs)
                            .render(&colors)
                            .id("qo-close")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.hide();
                                cx.emit(QuickOpenEvent::Dismiss);
                                cx.notify();
                            })),
                    ),
            );

        if let Some(input) = &self.input {
            card = card.child(Input::new(input));
        }

        card.child(list).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidates() -> Vec<String> {
        vec![
            "src/main.rs".to_string(),
            "src/state.rs".to_string(),
            "src/workbench/dock.rs".to_string(),
            "README.md".to_string(),
            "Cargo.toml".to_string(),
        ]
    }

    #[test]
    fn show_loads_candidates_and_ranks_all() {
        let mut qo = QuickOpen::new();
        qo.show(candidates());
        assert!(qo.open);
        assert_eq!(qo.ranked.len(), 5, "空查询应匹配全部候选");
    }

    #[test]
    fn query_filters_candidates() {
        let mut qo = QuickOpen::new();
        qo.show(candidates());
        qo.set_query("main");
        assert_eq!(qo.ranked.len(), 1);
        assert_eq!(qo.ranked[0].0, "src/main.rs");
    }

    #[test]
    fn query_resets_active_index() {
        let mut qo = QuickOpen::new();
        qo.show(candidates());
        qo.move_down();
        qo.move_down();
        assert_eq!(qo.active, 2);

        qo.set_query("src");
        assert_eq!(qo.active, 0, "换查询后高亮应回到首项");
    }

    #[test]
    fn navigation_wraps_around() {
        let mut qo = QuickOpen::new();
        qo.show(vec!["a.rs".into(), "b.rs".into()]);
        assert_eq!(qo.active, 0);

        qo.move_up();
        assert_eq!(qo.active, 1, "上移应回绕到末尾");
        qo.move_down();
        assert_eq!(qo.active, 0, "下移应回绕到开头");
    }

    #[test]
    fn navigation_on_empty_result_is_safe() {
        let mut qo = QuickOpen::new();
        qo.show(candidates());
        qo.set_query("zzzzz-no-match");
        assert!(qo.ranked.is_empty());
        qo.move_down();
        qo.move_up();
        assert_eq!(qo.active, 0, "空结果下导航不应 panic 也不应改下标");
    }

    #[test]
    fn accept_returns_active_path() {
        let mut qo = QuickOpen::new();
        qo.show(vec!["a.rs".into(), "b.rs".into()]);
        assert_eq!(qo.accept().as_deref(), Some("a.rs"));

        qo.move_down();
        assert_eq!(qo.accept().as_deref(), Some("b.rs"));
    }

    #[test]
    fn accept_on_empty_result_is_none() {
        let mut qo = QuickOpen::new();
        qo.show(vec!["a.rs".into()]);
        qo.set_query("nomatch");
        assert!(qo.accept().is_none());
    }

    #[test]
    fn hide_clears_state() {
        let mut qo = QuickOpen::new();
        qo.show(candidates());
        qo.set_query("main");
        qo.hide();

        assert!(!qo.open);
        assert!(qo.query.is_empty());
        assert!(qo.ranked.is_empty());
    }

    #[test]
    fn results_are_capped_at_max_visible() {
        let many: Vec<String> = (0..500).map(|i| format!("src/f{i}.rs")).collect();
        let mut qo = QuickOpen::new();
        qo.show(many);
        assert_eq!(qo.ranked.len(), MAX_VISIBLE);
    }

    #[test]
    fn exact_basename_ranks_first() {
        let mut qo = QuickOpen::new();
        qo.show(candidates());
        qo.set_query("dock.rs");
        assert_eq!(qo.ranked[0].0, "src/workbench/dock.rs");
    }
}
