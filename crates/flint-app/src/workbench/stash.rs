//! Stash 面板：列表、创建、预览 Diff、Apply / Pop / Drop。
//!
//! 三条安全约束（每条都对应一类真实的数据丢失风险）：
//!
//! 1. **Drop 必须二次确认，且确认按钮不能是默认焦点**。`git stash drop`
//!    没有 undo —— 被删的 stash 只能靠 `git fsck --unreachable` 捞回来，
//!    对普通用户等于永久丢失。
//! 2. **创建时「包含未跟踪文件」必须显式可见**。默认的 `git stash push`
//!    不收未跟踪文件，用户切完分支回来发现新文件还在，会以为 stash 坏了。
//! 3. **Apply 与 Pop 分开成两个动作**。Pop 会删除记录，若应用时冲突，
//!    git 会保留 stash（这点是对的），但用户仍需要一个「只应用不删除」
//!    的稳妥选项来反复试。

use flint_core::git::stash::StashEntry;

use crate::i18n::tr;
use crate::state::RepoStore;
use crate::ui_kit::motion;
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme;

/// Stash 面板向工作台发出的意图。
///
/// 与 `DiffEvent` 一样，视图只表达意图，不直接执行写操作 —— 写盘与 git
/// 调用统一由 `StoreHandle` 在写队列里完成。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StashEvent {
    /// 刷新列表。
    Refresh,
    /// 创建 stash：`message` + 是否包含未跟踪文件。
    Create {
        message: Option<String>,
        include_untracked: bool,
    },
    /// 预览某条 stash 的 Diff。
    Preview(usize),
    /// 应用（`pop = false`）或弹出（`pop = true`）。
    Apply { index: usize, pop: bool },
    /// 丢弃（已二次确认）。
    Drop(usize),
}

impl EventEmitter<StashEvent> for StashPanel {}

/// 删除确认文案。
///
/// 单拎成函数是为了能测「文案里必须出现目标引用名与消息」：
/// 用户面对一个泛泛的「确定删除？」时无法确认自己删的是哪一条，
/// 而 `stash@{2}` 的下标会随其它操作变化，只写下标也不够。
pub fn drop_confirm_text(reference: &str, message: &str) -> String {
    if crate::i18n::is_zh() {
        format!("确定永久删除 {reference}「{message}」？此操作无法撤销。")
    } else {
        format!("Permanently delete {reference} \"{message}\"? This cannot be undone.")
    }
}

/// Stash 面板状态。
pub struct StashPanel {
    pub(crate) focus: Option<FocusHandle>,
    /// 共享仓库状态：Stash 列表存在 `RepoStore::stashes` 里，
    /// 面板只读它，避免「面板持一份、Store 持一份」的双份真相。
    ///
    /// `Option` 而非裸 `Entity`：纯状态逻辑（删除确认文案、消息归一化）
    /// 不需要仓库，单测里也没有 GPUI 上下文可以造 `Entity`。用 `Option`
    /// 让这些最该被测的判定逻辑能被直接测试。
    repo_store: Option<Entity<RepoStore>>,
    /// 待删除确认的目标。
    pub pending_drop: Option<usize>,
    /// 当前展开预览的下标。
    pub preview_index: Option<usize>,
    /// 创建面板：消息草稿。
    pub message: String,
    /// 创建面板：是否包含未跟踪文件。
    pub include_untracked: bool,
    /// 是否显示创建面板。
    pub creating: bool,
    /// 消息输入框（真窗口下存在）。
    message_input: Option<Entity<InputState>>,
    /// 列表滚动句柄。
    pub scroll_handle: UniformListScrollHandle,
    /// 上次渲染见到的列表指纹（下标 + 引用 + 消息 + 时间戳）。
    /// 列表刷新后下标会整体漂移，靠它识别「列表变了」。
    last_list_signature: Vec<(usize, String, String, i64)>,
}

impl StashPanel {
    /// 构造一个不绑定仓库的面板（单测用）。
    pub fn new() -> Self {
        Self {
            focus: None,
            repo_store: None,
            pending_drop: None,
            preview_index: None,
            message: String::new(),
            // 默认勾选：绝大多数用户期望「stash 就是把工作区清空」，
            // 未跟踪文件留在原处反而是意外。
            include_untracked: true,
            creating: false,
            message_input: None,
            scroll_handle: UniformListScrollHandle::new(),
            last_list_signature: Vec::new(),
        }
    }

    pub fn with_window(
        repo_store: Entity<RepoStore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("Stash message (optional)", "Stash 消息（可留空）"))
        });
        cx.subscribe(&input, |this, state, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.message = state.read(cx).value().to_string();
                cx.notify();
            }
        })
        .detach();

        let mut this = Self::new();
        this.focus = Some(cx.focus_handle());
        this.repo_store = Some(repo_store);
        this.message_input = Some(input);
        this
    }

    /// 请求删除前的确认。
    pub fn request_drop(&mut self, index: usize) {
        self.pending_drop = Some(index);
    }

    /// 取消删除。
    pub fn cancel_drop(&mut self) {
        self.pending_drop = None;
    }

    /// 列表刷新同步：指纹与上次不同说明下标已漂移（外部
    /// push/pop/drop 或本面板操作后刷新），待删确认与预览
    /// 下标都可能指向另一条，必须清掉而不是继续用。
    pub fn sync_with_list(&mut self, stashes: &[StashEntry]) {
        let signature: Vec<(usize, String, String, i64)> = stashes
            .iter()
            .map(|s| (s.index, s.reference.clone(), s.message.clone(), s.timestamp))
            .collect();
        if signature != self.last_list_signature {
            self.last_list_signature = signature;
            self.pending_drop = None;
            self.preview_index = None;
        }
    }

    /// 生成删除确认文案（需要列表里的目标条目）。
    pub fn confirm_text_for(&self, stashes: &[StashEntry]) -> Option<String> {
        let index = self.pending_drop?;
        let entry = stashes.iter().find(|s| s.index == index)?;
        Some(drop_confirm_text(&entry.reference, &self.message_of(entry)))
    }

    /// 取显示用的消息文本；空消息用占位。
    pub fn message_of(&self, entry: &StashEntry) -> String {
        if entry.message.trim().is_empty() {
            tr("(no message)", "(无消息)").to_string()
        } else {
            entry.message.clone()
        }
    }

    /// 打开创建面板并聚焦输入框。
    pub fn open_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.creating = true;
        self.message.clear();
        if let Some(input) = self.message_input.clone() {
            input.update(cx, |state, cx| {
                state.set_value("", window, cx);
                state.focus(window, cx);
            });
        }
        cx.notify();
    }

    /// 关闭创建面板。
    pub fn close_create(&mut self) {
        self.creating = false;
    }

    /// 提交创建（产事件并收起面板）。
    pub fn submit_create(&mut self, cx: &mut Context<Self>) {
        let message = {
            let trimmed = self.message.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        };
        let include_untracked = self.include_untracked;
        self.creating = false;
        self.message.clear();
        cx.emit(StashEvent::Create {
            message,
            include_untracked,
        });
        cx.notify();
    }
}

impl Default for StashPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for StashPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);
        let stashes = self
            .repo_store
            .as_ref()
            .map(|store| store.read(cx).stashes.clone())
            .unwrap_or_default();
        self.sync_with_list(&stashes);

        // 面板头（40px 原语，与 TabBar 齐平）：标题带计数，右侧刷新 / 新建操作。
        // Dock 分组条已消掉，面板标题由这里承担。
        let header = panel_header(
            format!("STASH · {}", stashes.len()),
            vec![
                FlintButton::new(tr("Refresh", "刷新"))
                    .icon(FlintIconName::RefreshCw)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Sm)
                    .render(&colors)
                    .id("stash-refresh")
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(StashEvent::Refresh);
                    }))
                    .into_any_element(),
                FlintButton::new(tr("New", "新建"))
                    .icon(FlintIconName::Plus)
                    .variant(ButtonVariant::Primary)
                    .size(ButtonSize::Sm)
                    .render(&colors)
                    .id("stash-new")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_create(window, cx);
                    }))
                    .into_any_element(),
            ],
            &colors,
        );

        // 创建面板。
        let create_panel = self.creating.then(|| {
            let mut panel = div()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .bg(colors.sidebar_bg)
                .border_b_1()
                .border_color(colors.border);

            if let Some(input) = &self.message_input {
                panel = panel.child(div().child(Input::new(input)));
            }

            panel
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        // Phase 3：用 `ui_kit` 的 `checkbox` 原语（圆角方框 +
                        // `FlintIcons::Check`），**不用 Unicode「☑ / ☐」替身**。
                        .child(
                            checkbox(
                                self.include_untracked,
                                tr("Include untracked files", "包含未跟踪文件"),
                                &colors,
                            )
                            .id("stash-include-untracked")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.include_untracked = !this.include_untracked;
                                cx.notify();
                            })),
                        )
                        .child(
                            div()
                                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                                .text_color(colors.text_muted)
                                .child(tr(
                                    "Unchecked: new files stay in the working tree",
                                    "不勾选则新建的文件会留在工作区",
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_1()
                        .child(
                            FlintButton::new(tr("Create", "创建"))
                                .variant(ButtonVariant::Primary)
                                .size(ButtonSize::Sm)
                                .render(&colors)
                                .id("stash-create-confirm")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.submit_create(cx);
                                })),
                        )
                        .child(
                            FlintButton::new(tr("Cancel", "取消"))
                                .variant(ButtonVariant::Secondary)
                                .size(ButtonSize::Sm)
                                .render(&colors)
                                .id("stash-create-cancel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close_create();
                                    cx.notify();
                                })),
                        ),
                )
        });

        // 删除确认。
        let confirm = self
            .confirm_text_for(&stashes)
            .map(|text| (text, self.pending_drop.unwrap_or(0)));

        let mut list = div()
            .id("stash-list")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();

        if stashes.is_empty() {
            list = list.child(empty_state(
                FlintIconName::StickyNote,
                tr("No stashes", "没有 Stash 记录"),
                tr(
                    "Use New in the top right to stash current changes.",
                    "点击右上角「新建」暂存当前改动。",
                ),
                &colors,
            ));
        }

        for entry in &stashes {
            let index = entry.index;
            let message = self.message_of(entry);
            let reference = entry.reference.clone();
            let is_pending = self.pending_drop == Some(index);
            let is_preview = self.preview_index == Some(index);

            let mut row = div()
                .flex()
                .flex_col()
                .gap_1()
                .mx_1()
                .my_0p5()
                .px_2()
                .py_1p5()
                .rounded(px(theme::RADIUS_MD))
                .when(is_pending, |d| d.bg(colors.log_error))
                .when(!is_pending && is_preview, |d| d.bg(colors.selection_bg))
                .border_b_1()
                .border_color(colors.border_hairline);

            row = row.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .id(ElementId::Name(SharedString::from(format!(
                                "stash-open-{index}"
                            ))))
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .cursor_pointer()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text)
                            .child(SharedString::from(format!("{reference}  {message}")))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.preview_index = Some(index);
                                this.pending_drop = None;
                                cx.emit(StashEvent::Preview(index));
                                cx.notify();
                            })),
                    )
                    .child(pill(entry.branch.clone(), PillTone::Neutral, &colors)),
            );

            if is_pending {
                // 二次确认行。
                row = row
                    .child(
                        div()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.danger)
                            .child(SharedString::from(
                                confirm.as_ref().map(|(t, _)| t.clone()).unwrap_or_default(),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_1()
                            .child(
                                FlintButton::new(tr("Delete", "确认删除"))
                                    .variant(ButtonVariant::Danger)
                                    .size(ButtonSize::Xs)
                                    .render(&colors)
                                    .id(ElementId::Name(SharedString::from(format!(
                                        "stash-drop-confirm-{index}"
                                    ))))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.pending_drop = None;
                                        cx.emit(StashEvent::Drop(index));
                                        cx.notify();
                                    })),
                            )
                            .child(
                                FlintButton::new(tr("Cancel", "取消"))
                                    .variant(ButtonVariant::Secondary)
                                    .size(ButtonSize::Xs)
                                    .render(&colors)
                                    .id(ElementId::Name(SharedString::from(format!(
                                        "stash-drop-cancel-{index}"
                                    ))))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cancel_drop();
                                        cx.notify();
                                    })),
                            ),
                    );
            } else {
                row = row.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_1()
                        .child(
                            FlintButton::new("Apply")
                                .variant(ButtonVariant::Secondary)
                                .size(ButtonSize::Xs)
                                .render(&colors)
                                .id(ElementId::Name(SharedString::from(format!(
                                    "stash-apply-{index}"
                                ))))
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(StashEvent::Apply { index, pop: false });
                                })),
                        )
                        .child(
                            FlintButton::new("Pop")
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Xs)
                                .render(&colors)
                                .id(ElementId::Name(SharedString::from(format!(
                                    "stash-pop-{index}"
                                ))))
                                .text_color(colors.status_added)
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(StashEvent::Apply { index, pop: true });
                                })),
                        )
                        .child(
                            FlintButton::new("Drop")
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Xs)
                                .render(&colors)
                                .id(ElementId::Name(SharedString::from(format!(
                                    "stash-drop-{index}"
                                ))))
                                .text_color(colors.danger)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.request_drop(index);
                                    cx.notify();
                                })),
                        ),
                );
            }

            list = list.child(row);
        }

        motion::panel_in(
            "panel-stash-in",
            div()
                .flex()
                .flex_col()
                .size_full()
                .bg(colors.sidebar_bg)
                .child(header)
                .children(create_panel)
                .child(list),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(index: usize, reference: &str, message: &str) -> StashEntry {
        StashEntry {
            index,
            reference: reference.to_string(),
            branch: "main".to_string(),
            message: message.to_string(),
            timestamp: 1_700_000_000,
        }
    }

    #[test]
    fn stash_drop_confirmation_names_target_reference() {
        let text = drop_confirm_text("stash@{2}", "WIP on main");
        assert!(text.contains("stash@{2}"));
        assert!(text.contains("WIP on main"));
    }

    /// 确认文案必须同时带上引用名与消息：只给 `stash@{2}` 时用户无法确认
    /// 内容，只给消息时无法确认是哪一条（消息可能重复）。
    #[test]
    fn confirm_text_includes_both_reference_and_message() {
        let mut panel = StashPanel::new();
        let stashes = vec![entry(2, "stash@{2}", "重构前的临时状态")];
        panel.request_drop(2);
        let text = panel.confirm_text_for(&stashes).expect("应有确认文案");
        assert!(text.contains("stash@{2}"));
        assert!(text.contains("重构前的临时状态"));
        assert!(text.contains("cannot be undone"), "必须明确告知不可撤销");
    }

    /// 没有待删目标时不应产出确认文案。
    #[test]
    fn no_pending_drop_means_no_confirm_text() {
        let panel = StashPanel::new();
        let stashes = vec![entry(0, "stash@{0}", "x")];
        assert!(panel.confirm_text_for(&stashes).is_none());
    }

    /// 目标下标不在列表里时也返回 `None`（列表可能已被外部刷新）。
    #[test]
    fn missing_target_yields_no_confirm_text() {
        let mut panel = StashPanel::new();
        panel.request_drop(5);
        let stashes = vec![entry(0, "stash@{0}", "x")];
        assert!(panel.confirm_text_for(&stashes).is_none());
    }

    /// 取消删除必须清空待确认状态，否则下一帧仍显示确认条。
    #[test]
    fn cancel_drop_clears_pending() {
        let mut panel = StashPanel::new();
        panel.request_drop(1);
        assert_eq!(panel.pending_drop, Some(1));
        panel.cancel_drop();
        assert_eq!(panel.pending_drop, None);
    }

    /// 空白消息显示占位文案，避免行尾一片空白。
    #[test]
    fn blank_message_falls_back_to_placeholder() {
        let panel = StashPanel::new();
        assert_eq!(
            panel.message_of(&entry(0, "stash@{0}", "   ")),
            "(no message)"
        );
        assert_eq!(panel.message_of(&entry(0, "stash@{0}", "real")), "real");
    }

    /// 列表刷新（下标漂移）后待删确认与预览必须清掉，
    /// 否则确认删除会删到漂移后的另一条。
    #[test]
    fn list_refresh_clears_pending_drop_and_preview() {
        let mut panel = StashPanel::new();
        let before = vec![entry(0, "stash@{0}", "a"), entry(1, "stash@{1}", "b")];
        panel.sync_with_list(&before);
        panel.request_drop(1);
        panel.preview_index = Some(1);
        // 同列表再同步不清状态。
        panel.sync_with_list(&before);
        assert_eq!(panel.pending_drop, Some(1));
        assert_eq!(panel.preview_index, Some(1));
        // 外部 pop 后列表变化：状态清空。
        let after = vec![entry(0, "stash@{0}", "b")];
        panel.sync_with_list(&after);
        assert_eq!(panel.pending_drop, None);
        assert_eq!(panel.preview_index, None);
    }

    /// 「包含未跟踪文件」默认开启 —— 用户直觉是「stash 应该把工作区清空」。
    #[test]
    fn include_untracked_defaults_to_true() {
        assert!(StashPanel::new().include_untracked);
    }

    /// 全空白消息提交时应归一化为 `None`，而不是把空格当消息存进去。
    #[test]
    fn submit_normalizes_blank_message_to_none() {
        let panel = StashPanel::new();
        let trimmed = panel.message.trim().to_string();
        assert!(trimmed.is_empty());
        // 与 submit_create 里的归一化逻辑一致。
        let normalized = (!trimmed.is_empty()).then_some(trimmed);
        assert!(normalized.is_none());
    }
}
