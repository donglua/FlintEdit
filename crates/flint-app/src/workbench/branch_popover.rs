//! 分支弹窗（`Cmd+B`）：本地与远程跟踪分支列表、切换、新建、删除、
//! Merge、Rebase。远程分支只提供「跟踪切换」（本地同名不存在时新建
//! 并设置上游），不提供删除/Merge/Rebase 行内操作。
//!
//! 与 QuickOpen 的分工：QuickOpen 在**文件**之间跳，这里在**分支**之间跳。
//! 两者都是「输入过滤 + 上下选择 + 回车确认」的形态，但本弹窗每一行还带
//! 自己的操作菜单（Merge/Rebase/删除），因此不是纯选择器。
//!
//! ## 为什么 Merge/Rebase 的目标是「当前分支之外的分支」
//!
//! 列在这里的每个分支都是操作**目标**：选中 `feature` 按 Merge 表示
//! 「把 feature 合进当前分支」。当前分支自己不作为目标显示操作按钮 ——
//! 合并/变基到自己没有意义。
//!
//! ## 删除保护
//!
//! - 当前分支不可删（git 也拒绝）。
//! - 非强制删除走 `git branch -d`，未合并的分支会被 git 拒绝；本弹窗只提供
//!   非强制删除，需要强删的场景应由用户明确去终端操作 —— 一个误点就丢掉
//!   未合并分支的风险，不值得为省一次切终端而承担。

use crate::i18n::tr;
use crate::ui_kit::motion;
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme;
use crate::workbench::dialog_shell as shell;

use flint_core::BranchEntry;

/// 分支弹窗发出的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchPopoverEvent {
    /// 切换到该本地分支。
    Switch(String),
    /// 切换到该远程跟踪分支（`origin/name`）：本地同名不存在时
    /// 新建跟踪分支，已存在时切换到本地分支。
    SwitchRemote(String),
    /// 以该名字新建并切换分支。
    Create(String),
    /// 删除该分支（非强制）。
    Delete(String),
    /// 把该分支合并进当前分支。
    Merge(String),
    /// 把当前分支变基到该分支。
    Rebase(String),
    /// 关闭弹窗。
    Dismiss,
}

impl EventEmitter<BranchPopoverEvent> for BranchPopover {}

/// 当前行的操作意图。
///
/// 用枚举而不是直接发事件，是因为「危险操作需要二次确认」这件事要在
/// 弹窗内部完成闭环：先进入 confirm 态，再发最终事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchIntent {
    None,
    ConfirmDelete(String),
    ConfirmRebase(String),
}

/// 分支弹窗状态。
pub struct BranchPopover {
    pub open: bool,
    pub branches: Vec<BranchEntry>,
    pub query: String,
    pub active: usize,
    /// 新建分支的输入模式。
    pub creating: bool,
    /// 待确认的破坏性操作。
    pub intent: BranchIntent,
    input: Option<Entity<InputState>>,
    focus: Option<FocusHandle>,
    /// 打开前焦点的往返状态机（Phase 3：关闭时把焦点还给触发弹窗的控件）。
    overlay_focus: OverlayFocus,
}

impl BranchPopover {
    pub fn new() -> Self {
        Self {
            open: false,
            branches: Vec::new(),
            query: String::new(),
            active: 0,
            creating: false,
            intent: BranchIntent::None,
            input: None,
            focus: None,
            overlay_focus: OverlayFocus::new(),
        }
    }

    pub fn with_window(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                "Filter or type a new branch name…",
                "筛选或输入新分支名…",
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

        let mut this = Self::new();
        this.input = Some(input);
        this.focus = Some(cx.focus_handle());
        this
    }

    pub fn show_and_focus(
        &mut self,
        branches: Vec<BranchEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.branches = branches;
        self.query.clear();
        self.active = 0;
        self.creating = false;
        self.intent = BranchIntent::None;
        self.open = true;
        // Phase 3：打开前记住当前焦点，关闭时由 `hide_and_restore` 还回去。
        self.overlay_focus.capture_from(window, &*cx);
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
        self.query.clear();
        self.creating = false;
        self.intent = BranchIntent::None;
    }

    /// 关闭并把焦点还给打开前的句柄（Phase 3）。
    ///
    /// 有 `window` 的关闭路径（键盘 Esc/回车/确认、行内按钮点击）都走这里；
    /// `InputEvent::PressEnter` 的订阅回调没有 `window`，仍走 `hide()`，
    /// 焦点恢复由同一按键冒泡到卡片 `on_key_down` 的回车分支补上。
    pub fn hide_and_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hide();
        self.overlay_focus.restore_to(window, cx);
    }

    /// 用最新数据替换分支列表，**保留用户当前的筛选与高亮**。
    ///
    /// 与 `show_and_focus` 的区别：那个是「打开弹窗」语义，会清空查询并
    /// 重置高亮；这个是「后台刷新回来了」语义 —— 用户可能正在输入筛选词，
    /// 不能把它清掉。
    ///
    /// 高亮按**分支名**恢复而不是按下标：刷新后列表顺序可能改变
    /// （分支被删除、上游变化导致重排），按下标恢复会悄悄跳到另一个分支上，
    /// 而用户的下一步操作（回车/删除）正是作用在高亮项上的。
    pub fn set_branches(&mut self, branches: Vec<BranchEntry>) {
        let prev_name = self.active_name();
        self.branches = branches;
        let n = self.filtered().len();
        if n == 0 {
            self.active = 0;
            return;
        }
        self.active = match prev_name {
            Some(name) => self
                .filtered()
                .iter()
                .position(|b| b.name == name)
                .unwrap_or(0),
            None => self.active.min(n - 1),
        };
    }

    pub fn set_query(&mut self, query: impl Into<String>) {
        self.query = query.into();
        self.active = 0;
        // 输入变了就退出确认态：确认针对的是某一行，行变了确认就失效。
        self.intent = BranchIntent::None;
    }

    /// 过滤后的分支列表。
    pub fn filtered(&self) -> Vec<&BranchEntry> {
        if self.query.trim().is_empty() {
            return self.branches.iter().collect();
        }
        let q = self.query.to_ascii_lowercase();
        self.branches
            .iter()
            .filter(|b| b.name.to_ascii_lowercase().contains(&q))
            .collect()
    }

    pub fn move_down(&mut self) {
        let n = self.filtered().len();
        if n == 0 {
            return;
        }
        self.active = (self.active + 1) % n;
        self.intent = BranchIntent::None;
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
        self.intent = BranchIntent::None;
    }

    /// 当前高亮的分支名。
    pub fn active_name(&self) -> Option<String> {
        self.filtered().get(self.active).map(|b| b.name.clone())
    }

    /// 回车：有筛选词且无完全匹配时视为「新建」，否则切换到高亮项。
    ///
    /// 这个双义是有意设计的（与 VS Code 一致）：输入一个新名字直接回车即可
    /// 创建，不必先点「新建」再输入。
    pub fn accept(&mut self) -> Option<BranchPopoverEvent> {
        let name = self.query.trim().to_string();
        let exact = self.branches.iter().find(|b| b.name == name);
        if !name.is_empty() && exact.is_none() {
            return Some(BranchPopoverEvent::Create(name));
        }
        if let Some(b) = exact {
            return Some(if b.is_remote {
                BranchPopoverEvent::SwitchRemote(b.name.clone())
            } else {
                BranchPopoverEvent::Switch(b.name.clone())
            });
        }
        let active = self.filtered().get(self.active).copied()?;
        Some(if active.is_remote {
            BranchPopoverEvent::SwitchRemote(active.name.clone())
        } else {
            BranchPopoverEvent::Switch(active.name.clone())
        })
    }

    /// 请求删除当前高亮分支，返回「是否需要确认」。
    ///
    /// 删除一律要确认：即便 `git branch -d` 会拒绝未合并分支，已合并分支也
    /// 会被静默删掉，而「删错了一个已合并分支」依然需要重新创建。
    pub fn request_delete(&mut self) -> bool {
        let Some(name) = self.active_name() else {
            return false;
        };
        // 当前分支与远程跟踪分支不能在此删除。
        if self
            .branches
            .iter()
            .any(|b| b.name == name && (b.is_head || b.is_remote))
        {
            return false;
        }
        self.intent = BranchIntent::ConfirmDelete(name);
        true
    }

    /// 确认当前的破坏性操作，返回要发出的事件。
    pub fn confirm_intent(&mut self) -> Option<BranchPopoverEvent> {
        let intent = std::mem::replace(&mut self.intent, BranchIntent::None);
        match intent {
            BranchIntent::ConfirmDelete(name) => Some(BranchPopoverEvent::Delete(name)),
            BranchIntent::ConfirmRebase(name) => Some(BranchPopoverEvent::Rebase(name)),
            BranchIntent::None => None,
        }
    }

    pub fn cancel_intent(&mut self) {
        self.intent = BranchIntent::None;
    }

    /// 进入确认态时把焦点从输入框移到弹窗卡片：
    /// 否则后续按键 `y`/`n` 会被 `InputState` 吃掉并触发 `set_query` 清空 `intent`。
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

    /// 当前处于确认态时的提示文案。
    pub fn confirm_prompt(&self) -> Option<String> {
        match &self.intent {
            BranchIntent::ConfirmDelete(name) => Some(if crate::i18n::is_zh() {
                format!("确认删除分支 {name}？此操作不可撤销（y 确认 / n 取消）")
            } else {
                format!("Delete branch {name}? This cannot be undone (y confirm / n cancel)")
            }),
            BranchIntent::ConfirmRebase(name) => Some(if crate::i18n::is_zh() {
                format!("确认把当前分支变基到 {name}？这会重写当前分支历史（y 确认 / n 取消）")
            } else {
                format!(
                    "Rebase the current branch onto {name}? This rewrites its history (y confirm / n cancel)"
                )
            }),
            BranchIntent::None => None,
        }
    }
}

impl Default for BranchPopover {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for BranchPopover {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);
        if !self.open {
            return div().into_any_element();
        }

        let rows = self.filtered();
        let active = self.active;
        let confirm = self.confirm_prompt();

        let mut list = div()
            .id("branch-popover-list")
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
                        tr("No branches", "没有分支")
                    } else {
                        tr(
                            "No matching branches; press Enter to create one",
                            "没有匹配的分支；回车可新建同名分支",
                        )
                    }),
            );
        }

        let mut prev_remote: Option<bool> = None;
        for (i, b) in rows.iter().enumerate() {
            // 本地/远程分组头：只在组别变化时画一行。
            if prev_remote != Some(b.is_remote) {
                prev_remote = Some(b.is_remote);
                list = list.child(
                    div()
                        .px_2()
                        .pt_1()
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(if b.is_remote {
                            tr("Remote Branches", "远程分支")
                        } else {
                            tr("Local Branches", "本地分支")
                        }),
                );
            }
            let is_active = i == active;
            let name = b.name.clone();
            let is_head = b.is_head;
            let is_remote = b.is_remote;
            let upstream = b.upstream.clone();

            let mut row =
                shell::list_row(SharedString::from(format!("branch-row-{i}")), is_active, cx)
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .text_color(if is_active {
                        colors.text
                    } else {
                        colors.text_secondary
                    })
                    .child(div().flex_1().child(SharedString::from(match &upstream {
                        Some(up) => format!("{}  →  {up}", b.name),
                        None => b.name.clone(),
                    })));

            if is_head {
                row = row.child(pill(tr("current", "当前"), PillTone::Accent, &colors));
            }

            if is_remote {
                // 远程分支只给「跟踪切换」：删除远程跟踪引用、直接对
                // 远程分支 Merge/Rebase 都不在此提供，避免误操作。
                row = row.child(action_chip(
                    tr("Track & Switch", "跟踪切换"),
                    "branch-track",
                    i,
                    colors,
                    cx,
                    BranchPopoverEvent::SwitchRemote(name.clone()),
                ));
            } else if !is_head {
                // 操作按钮只在非当前本地分支上出现：合并/变基/删除自己都没有意义。
                let n_switch = name.clone();
                let n_merge = name.clone();
                row = row.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_1()
                        // 切换与合并是**非破坏性**的：切换可随时切回，合并没有
                        // 冲突时会直接生成合并提交、冲突时停在可 abort 的状态。
                        // 两者点一下即执行。
                        .child(action_chip(
                            tr("Switch", "切换"),
                            "branch-switch",
                            i,
                            colors,
                            cx,
                            BranchPopoverEvent::Switch(n_switch.clone()),
                        ))
                        .child(action_chip(
                            tr("Merge", "合并"),
                            "branch-merge",
                            i,
                            colors,
                            cx,
                            BranchPopoverEvent::Merge(n_merge.clone()),
                        ))
                        // 变基与删除是**破坏性**的：变基重写当前分支历史，
                        // 删除会丢掉分支引用。两者都必须先进入确认态 ——
                        // 因此这里不直接 emit，而是先选中该行再请求确认。
                        .child(confirm_chip(
                            tr("Rebase", "变基"),
                            "branch-rebase",
                            i,
                            colors,
                            cx,
                            ConfirmKind::Rebase,
                        ))
                        .child(confirm_chip(
                            tr("Delete", "删除"),
                            "branch-del",
                            i,
                            colors,
                            cx,
                            ConfirmKind::Delete,
                        )),
                );
            }

            list = list.child(motion::selection_transition(
                SharedString::from(format!("branch-row-{i}")),
                is_active,
                colors.surface_overlay,
                colors.selection_bg,
                row,
            ));
        }

        // 卡片走 `dialog_shell::card` 统一外壳（`overlay_card`
        // 浮层样式 + 统一内边距），与其它弹窗同步；定位仍走 Dock
        // 的居中遮罩（与其它弹窗同一 `pt(64.)` 基线），真正锚定
        // 到分支按钮的触发点定位是后续工作，不在这里假装。随后挂
        // `track_focus` 与 `on_key_down`。
        let mut card =
            shell::card("branch-popover-card", shell::DIALOG_WIDTH, cx).child(shell::header(
                tr("Branches", "分支"),
                tr(
                    "↑↓ select · Enter switch · Del delete · Esc close",
                    "↑↓ 选择 · 回车切换 · Del 删除 · Esc 关闭",
                ),
                cx,
            ));
        if let Some(input) = &self.input {
            card = card.child(Input::new(input));
        }
        if let Some(focus) = &self.focus {
            card = card.track_focus(focus);
        }
        card = card
            .occlude()
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let key = ev.keystroke.key.as_str();
                if !this.open {
                    // `InputEvent::PressEnter` 已在订阅里消费并关闭了弹层，
                    // 冒泡到这里时只补做焦点归还，绝不再触发一次 `accept()`。
                    if key == "enter" {
                        this.overlay_focus.restore_to(window, cx);
                    }
                    return;
                }
                if key == "escape" {
                    cx.stop_propagation();
                }
                // 确认态优先：y/n 只对确认生效，不触发导航。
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
                        cx.emit(BranchPopoverEvent::Dismiss);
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
                        // Delete 键发起删除，但只进入确认态，不立即执行。
                        if this.request_delete() {
                            this.focus_confirm(window, cx);
                        }
                        cx.notify();
                    }
                    _ => {}
                }
            }));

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
                                    "branch-confirm-no",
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
                                    "branch-confirm-yes",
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

/// 需要二次确认的操作种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfirmKind {
    Delete,
    Rebase,
}

/// 需要二次确认的行内按钮：点击只进入确认态，不直接执行。
///
/// 与 [`action_chip`] 分开是为了让「点一下会立刻发生」和「点一下还要再确认」
/// 在代码层面就是两种东西 —— 混用一个 helper 迟早会出现某处漏了确认。
fn confirm_chip(
    label: &'static str,
    prefix: &'static str,
    row: usize,
    colors: crate::ui_kit::theme::FlintEditColors,
    cx: &mut Context<BranchPopover>,
    kind: ConfirmKind,
) -> impl IntoElement {
    FlintButton::new(label)
        .variant(ButtonVariant::Ghost)
        .size(ButtonSize::Xs)
        .render(&colors)
        .id(ElementId::Name(SharedString::from(format!(
            "{prefix}-{row}"
        ))))
        .on_click(cx.listener(move |this, _, window, cx| {
            // 点击行内按钮时先把高亮移到该行，保证「确认的就是点的那一行」。
            this.active = row;
            let entered = match kind {
                ConfirmKind::Delete => this.request_delete(),
                ConfirmKind::Rebase => {
                    if let Some(name) = this.active_name() {
                        this.intent = BranchIntent::ConfirmRebase(name);
                        true
                    } else {
                        false
                    }
                }
            };
            if entered {
                this.focus_confirm(window, cx);
            }
            cx.notify();
        }))
}

/// 行内小按钮（点击立即生效）。
///
/// 单独抽出来是因为按钮的样式与命中区域必须完全一致，散在循环里
/// 写多遍必然出现某个按钮的内边距不一致。
fn action_chip(
    label: &'static str,
    prefix: &'static str,
    row: usize,
    colors: crate::ui_kit::theme::FlintEditColors,
    cx: &mut Context<BranchPopover>,
    event: BranchPopoverEvent,
) -> impl IntoElement {
    FlintButton::new(label)
        .variant(ButtonVariant::Ghost)
        .size(ButtonSize::Xs)
        .render(&colors)
        .id(ElementId::Name(SharedString::from(format!(
            "{prefix}-{row}"
        ))))
        .on_click(cx.listener(move |this, _, window, cx| {
            // 切换/合并都是「点一下就发生」的：先关弹窗再发事件，
            // 避免操作完成后弹窗还盖在结果上面；关闭时焦点还给触发者。
            this.hide_and_restore(window, cx);
            cx.emit(event.clone());
            cx.notify();
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn branches() -> Vec<BranchEntry> {
        vec![
            BranchEntry {
                name: "main".into(),
                is_head: true,
                is_remote: false,
                upstream: Some("origin/main".into()),
                short_oid: "aaaa".into(),
                summary: "head".into(),
            },
            BranchEntry {
                name: "feature/login".into(),
                is_head: false,
                is_remote: false,
                upstream: None,
                short_oid: "bbbb".into(),
                summary: "feat".into(),
            },
            BranchEntry {
                name: "fix/typo".into(),
                is_head: false,
                is_remote: false,
                upstream: None,
                short_oid: "cccc".into(),
                summary: "fix".into(),
            },
        ]
    }

    #[test]
    fn filtering_is_case_insensitive() {
        let mut p = BranchPopover::new();
        p.branches = branches();
        p.set_query("FEATURE");
        let names: Vec<_> = p.filtered().iter().map(|b| b.name.clone()).collect();
        assert_eq!(names, vec!["feature/login".to_string()]);
    }

    #[test]
    fn empty_query_lists_all() {
        let mut p = BranchPopover::new();
        p.branches = branches();
        assert_eq!(p.filtered().len(), 3);
    }

    /// 输入一个不存在的名字回车 = 新建。
    ///
    /// 这条双义（不存在则新建、存在则切换）是刻意对齐 VS Code 的：
    /// 用户想建新分支时不必先点按钮。
    #[test]
    fn enter_on_new_name_creates() {
        let mut p = BranchPopover::new();
        p.branches = branches();
        p.set_query("feature/new-thing");
        assert_eq!(
            p.accept(),
            Some(BranchPopoverEvent::Create("feature/new-thing".into()))
        );
    }

    /// 输入已存在的名字回车 = 切换，而不是重复创建。
    #[test]
    fn enter_on_existing_name_switches() {
        let mut p = BranchPopover::new();
        p.branches = branches();
        p.set_query("main");
        assert_eq!(p.accept(), Some(BranchPopoverEvent::Switch("main".into())));
    }

    #[test]
    fn enter_with_empty_query_switches_to_active() {
        let mut p = BranchPopover::new();
        p.branches = branches();
        assert_eq!(
            p.accept(),
            Some(BranchPopoverEvent::Switch("main".into())),
            "空查询时应切换高亮项"
        );
    }

    /// 当前分支不允许删除。
    #[test]
    fn cannot_request_delete_for_head_branch() {
        let mut p = BranchPopover::new();
        p.branches = branches();
        // active = 0 是 main（is_head = true）
        assert!(!p.request_delete(), "当前分支不应进入删除确认");
        assert_eq!(p.intent, BranchIntent::None);
    }

    #[test]
    fn delete_requires_confirmation() {
        let mut p = BranchPopover::new();
        p.branches = branches();
        p.move_down(); // 移到 feature/login
        assert!(p.request_delete(), "非当前分支应进入删除确认");
        assert_eq!(
            p.intent,
            BranchIntent::ConfirmDelete("feature/login".into())
        );
        assert!(p.confirm_prompt().is_some(), "确认态必须给出提示文案");

        // 确认前不会有任何事件发出
        assert_eq!(
            p.confirm_intent(),
            Some(BranchPopoverEvent::Delete("feature/login".into()))
        );
        assert_eq!(p.intent, BranchIntent::None, "确认后应退出确认态");
    }

    #[test]
    fn cancel_intent_clears_state() {
        let mut p = BranchPopover::new();
        p.branches = branches();
        p.move_down();
        p.request_delete();
        p.cancel_intent();
        assert_eq!(p.intent, BranchIntent::None);
        assert_eq!(p.confirm_intent(), None, "取消后不应再发出事件");
    }

    /// 导航会退出确认态：确认针对的是特定行，行一变失效。
    #[test]
    fn navigation_clears_confirmation() {
        let mut p = BranchPopover::new();
        p.branches = branches();
        p.move_down();
        p.request_delete();
        assert!(p.confirm_prompt().is_some());
        p.move_down();
        assert_eq!(p.intent, BranchIntent::None, "移动后确认应失效");
    }

    /// 改查询同样退出确认态。
    #[test]
    fn query_change_clears_confirmation() {
        let mut p = BranchPopover::new();
        p.branches = branches();
        p.move_down();
        p.request_delete();
        p.set_query("fix");
        assert_eq!(p.intent, BranchIntent::None);
    }

    #[test]
    fn navigation_wraps_around() {
        let mut p = BranchPopover::new();
        p.branches = branches();
        assert_eq!(p.active, 0);
        p.move_up();
        assert_eq!(p.active, 2, "从首项上移应回绕到末项");
        p.move_down();
        assert_eq!(p.active, 0);
    }

    #[test]
    fn hide_resets_transient_state() {
        let mut p = BranchPopover::new();
        p.branches = branches();
        p.open = true;
        p.set_query("x");
        p.move_down();
        p.request_delete();
        p.hide();
        assert!(!p.open);
        assert!(p.query.is_empty());
        assert_eq!(p.intent, BranchIntent::None);
    }

    /// 焦点往返状态机（Phase 3）：打开时记住、关闭时取出且只取一次；
    /// 真实句柄的往返（`capture_from` → `restore_to`）走 Mac UI 集成测试。
    #[test]
    fn overlay_focus_round_trip_state() {
        let mut p = BranchPopover::new();
        assert!(!p.overlay_focus.is_open());
        p.overlay_focus.capture(None);
        assert!(p.overlay_focus.is_open());
        assert_eq!(p.overlay_focus.restore(), None);
        assert!(!p.overlay_focus.is_open());
        assert_eq!(p.overlay_focus.restore(), None, "未打开时不应再取焦点");
    }

    /// `overlay_card` 不依赖 App 上下文即可构造（卡片底色 + 投影来自色板）。
    #[test]
    fn overlay_card_constructs_without_app() {
        let palette = FlintEditColors::darcula();
        let _ = overlay_card(vec![], &palette);
    }

    #[test]
    fn remote_branch_accept_switches_with_tracking_and_cannot_delete() {
        let mut p = BranchPopover::new();
        let mut all = branches();
        all.push(BranchEntry {
            name: "origin/feature/login".into(),
            is_head: false,
            is_remote: true,
            upstream: None,
            short_oid: "dddd".into(),
            summary: "feat".into(),
        });
        p.branches = all;
        // 精确输入远程名回车 = 跟踪切换，不是新建。
        p.set_query("origin/feature/login");
        assert_eq!(
            p.accept(),
            Some(BranchPopoverEvent::SwitchRemote(
                "origin/feature/login".into()
            ))
        );
        // 高亮远程行时 Del 不进入删除确认。
        assert!(!p.request_delete());
        assert_eq!(p.intent, BranchIntent::None);
    }

    #[test]
    fn rebase_intent_prompts_and_confirms_rebase_event() {
        let mut p = BranchPopover::new();
        p.branches = branches();
        p.intent = BranchIntent::ConfirmRebase("feature/login".into());
        let prompt = p.confirm_prompt().expect("rebase 确认必须有提示文案");
        assert!(
            prompt.contains("Rebase"),
            "提示文案应明确指出变基: {prompt}"
        );
        assert_eq!(
            p.confirm_intent(),
            Some(BranchPopoverEvent::Rebase("feature/login".into()))
        );
        assert_eq!(p.intent, BranchIntent::None);
    }
}
