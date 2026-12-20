//! 右下角事件通知浮层。
//!
//! 事件通知（操作成功 / 失败 / 警告）与常驻状态分工：分支、编码、
//! 光标位置、忙碌指示留在状态栏；一次性事件走本浮层，状态栏不再
//! 复述同一条，避免双份展示。
//!
//! 规则：
//! - 锚定窗口右下角、状态栏上方 16px，宽 380px；
//! - 最多同时显示 3 张，超出排队，前一张关闭后依次补位；
//! - 同文案 + 同语义合并为一张并累计计数，计时重新开始；
//! - Info / Success 5 秒、Warning 8 秒自动消失，Error 不自动消失；
//! - 悬停暂停计时，移开后按剩余时长继续；可手动关闭；
//! - 卡片遵循 `docs/DESIGN.md` 浮层规范：`surface_overlay` 底、
//!   `RADIUS_XL` 圆角、`theme::overlay_shadow` 双层投影、左侧语义图标
//!   徽标（不再同时叠加圆点与左边条）；Error 卡片增加弱化危险色描边；
//! - 入场复用 `motion::toast_in` 上浮淡入动效。首版无动作按钮。

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::i18n::tr;
use crate::ui_kit::motion;
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme;
use crate::workbench::status_bar::ToastKind;

/// 同时显示上限。
pub const MAX_VISIBLE: usize = 3;
/// 卡片宽度（逻辑像素）。
pub const TOAST_WIDTH: f32 = 380.0;
/// 距窗口右边缘与状态栏顶部的间距（收敛到 `theme::SPACE_4`）。
pub const TOAST_MARGIN: f32 = theme::SPACE_4;
/// 状态栏高度（与 `StatusBar` / `docs/DESIGN.md` §5 一致），浮层底边 = 状态栏高 + 间距。
const STATUS_BAR_HEIGHT: f32 = 24.0;
/// 左侧语义图标徽标外框尺寸（`ICON_SM` 14px 图标居中留 4px 内距）。
const ICON_BADGE_SIZE: f32 = 22.0;

/// 各语义类别的自动消失时长；`None` 表示不自动消失。
pub fn auto_dismiss_after(kind: ToastKind) -> Option<Duration> {
    match kind {
        ToastKind::Info | ToastKind::Success => Some(Duration::from_secs(5)),
        ToastKind::Warning => Some(Duration::from_secs(8)),
        ToastKind::Error => None,
    }
}

/// 一张通知卡片的数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastCard {
    pub id: u64,
    pub title: String,
    pub detail: Option<String>,
    pub kind: ToastKind,
    /// 同文案合并计数（1 = 未合并）。
    pub count: usize,
}

/// 把一条事件文案拆成标题与说明：首行作标题，其余行作说明。
/// 单行文案只有标题。标题为空（文案以换行开头）时整段作说明，
/// 标题回落到语义类别名，避免出现无标题卡片。
pub fn split_title_detail(message: &str, kind: ToastKind) -> (String, Option<String>) {
    let message = message.trim();
    match message.split_once('\n') {
        Some((title, detail)) if !title.trim().is_empty() => {
            let detail = detail.trim();
            (
                title.trim().to_string(),
                (!detail.is_empty()).then(|| detail.to_string()),
            )
        }
        _ if message.is_empty() => (kind_label(kind).to_string(), None),
        _ => (message.to_string(), None),
    }
}

fn kind_label(kind: ToastKind) -> &'static str {
    match kind {
        ToastKind::Info => tr("Info", "提示"),
        ToastKind::Success => tr("Done", "完成"),
        ToastKind::Warning => tr("Warning", "警告"),
        ToastKind::Error => tr("Error", "错误"),
    }
}

fn kind_icon(kind: ToastKind) -> FlintIconName {
    match kind {
        ToastKind::Info => FlintIconName::Info,
        ToastKind::Success => FlintIconName::Check,
        ToastKind::Warning => FlintIconName::TriangleAlert,
        ToastKind::Error => FlintIconName::CircleDot,
    }
}

/// 纯逻辑队列：可见区 + 等待区 + 去重合并。
///
/// 与 GPUI 实体分离是为了可单测：堆叠上限、排队补位、去重计数
/// 都是纯状态转移，不需要窗口。
#[derive(Debug, Default)]
pub struct ToastQueue {
    visible: Vec<ToastCard>,
    queued: VecDeque<ToastCard>,
    next_id: u64,
}

impl ToastQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// 推入一条通知。返回被合并或新入队的卡片 id。
    ///
    /// 去重范围含等待区：同一事件连发多次时只占一张卡，
    /// 计数累加，位置不变。
    pub fn push(&mut self, message: &str, kind: ToastKind) -> u64 {
        let (title, detail) = split_title_detail(message, kind);
        for card in self.visible.iter_mut().chain(self.queued.iter_mut()) {
            if card.kind == kind && card.title == title && card.detail == detail {
                card.count += 1;
                return card.id;
            }
        }
        self.next_id += 1;
        let card = ToastCard {
            id: self.next_id,
            title,
            detail,
            kind,
            count: 1,
        };
        let id = card.id;
        if self.visible.len() < MAX_VISIBLE {
            self.visible.push(card);
        } else {
            self.queued.push_back(card);
        }
        id
    }

    /// 关闭一张卡片（手动关闭或计时到期）。可见区腾出位置时
    /// 从等待区补位一张。返回被补位卡片的 id（若有）。
    pub fn dismiss(&mut self, id: u64) -> Option<u64> {
        if let Some(pos) = self.queued.iter().position(|c| c.id == id) {
            self.queued.remove(pos);
            return None;
        }
        let pos = self.visible.iter().position(|c| c.id == id)?;
        self.visible.remove(pos);
        if let Some(next) = self.queued.pop_front() {
            let promoted = next.id;
            self.visible.push(next);
            Some(promoted)
        } else {
            None
        }
    }

    pub fn visible(&self) -> &[ToastCard] {
        &self.visible
    }

    pub fn queued_len(&self) -> usize {
        self.queued.len()
    }

    pub fn is_empty(&self) -> bool {
        self.visible.is_empty() && self.queued.is_empty()
    }
}

/// 通知浮层实体。计时用「剩余时长 + 截止时刻」表达：
/// 悬停时冻结剩余时长，移开后以剩余时长重设定时器。
pub struct ToastStack {
    queue: ToastQueue,
    /// 每张可见卡片的计时状态：`(剩余时长, 截止时刻)`。
    /// 悬停中截止时刻为 `None`。
    timers: std::collections::HashMap<u64, (Duration, Option<Instant>)>,
    /// 定时器世代：重设定时器时递增，旧定时器醒来后自检作废。
    timer_generation: std::collections::HashMap<u64, u64>,
}

impl Default for ToastStack {
    fn default() -> Self {
        Self::new()
    }
}

impl ToastStack {
    pub fn new() -> Self {
        Self {
            queue: ToastQueue::new(),
            timers: std::collections::HashMap::new(),
            timer_generation: std::collections::HashMap::new(),
        }
    }

    /// 显示一条事件通知。
    pub fn push(&mut self, message: String, kind: ToastKind, cx: &mut Context<Self>) {
        let id = self.queue.push(&message, kind);
        // 新卡片或合并计数都重新计时；排队中的卡片不计时，
        // 补位到可见区时才开始（见 `dismiss`）。
        if self.queue.visible().iter().any(|c| c.id == id) {
            self.arm_timer(id, kind, cx);
        }
        cx.notify();
    }

    fn arm_timer(&mut self, id: u64, kind: ToastKind, cx: &mut Context<Self>) {
        let Some(duration) = auto_dismiss_after(kind) else {
            self.timers.remove(&id);
            return;
        };
        self.timers
            .insert(id, (duration, Some(Instant::now() + duration)));
        self.spawn_timer(id, duration, cx);
    }

    fn spawn_timer(&mut self, id: u64, duration: Duration, cx: &mut Context<Self>) {
        let generation = {
            let entry = self.timer_generation.entry(id).or_insert(0);
            *entry = entry.wrapping_add(1);
            *entry
        };
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            executor.timer(duration).await;
            let _ = this.update(cx, |stack, cx| {
                if stack.timer_generation.get(&id) != Some(&generation) {
                    return;
                }
                // 悬停中（截止时刻被冻结）不关闭；移开时会重设定时器。
                match stack.timers.get(&id) {
                    Some((_, Some(deadline))) if *deadline <= Instant::now() => {}
                    Some((_, None)) => return,
                    _ => return,
                }
                stack.dismiss(id, cx);
            });
        })
        .detach();
    }

    /// 关闭卡片并为补位卡片启动计时。
    pub fn dismiss(&mut self, id: u64, cx: &mut Context<Self>) {
        self.timers.remove(&id);
        self.timer_generation.remove(&id);
        if let Some(promoted) = self.queue.dismiss(id) {
            if let Some(kind) = self
                .queue
                .visible()
                .iter()
                .find(|c| c.id == promoted)
                .map(|c| c.kind)
            {
                self.arm_timer(promoted, kind, cx);
            }
        }
        cx.notify();
    }

    /// 悬停进入 / 离开：暂停或恢复计时。
    fn set_hovered(&mut self, id: u64, hovered: bool, cx: &mut Context<Self>) {
        let Some((remaining, deadline)) = self.timers.get(&id).copied() else {
            return;
        };
        if hovered {
            if let Some(deadline) = deadline {
                let left = deadline.saturating_duration_since(Instant::now());
                self.timers.insert(id, (left, None));
                // 作废在途定时器，移开时重设。
                if let Some(g) = self.timer_generation.get_mut(&id) {
                    *g = g.wrapping_add(1);
                }
            }
        } else if deadline.is_none() {
            self.timers
                .insert(id, (remaining, Some(Instant::now() + remaining)));
            self.spawn_timer(id, remaining, cx);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
}

impl Render for ToastStack {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);
        let mut stack = div()
            .absolute()
            .right(px(TOAST_MARGIN))
            .bottom(px(STATUS_BAR_HEIGHT + TOAST_MARGIN))
            .w(px(TOAST_WIDTH))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2));

        for card in self.queue.visible() {
            let (_, accent) = card.kind.style(&colors);
            let id = card.id;
            let border_color = match card.kind {
                ToastKind::Error => colors.danger.opacity(0.45),
                _ => colors.border_strong,
            };
            let mut title_row = div()
                .flex()
                .flex_row()
                .items_start()
                .gap(px(theme::SPACE_2))
                .min_w_0()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .text_size(px(theme::ui_font_size()))
                        .line_height(px(theme::ui_font_size() * 1.35))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.text)
                        .child(SharedString::from(card.title.clone())),
                );
            if card.count > 1 {
                title_row = title_row.child(
                    div()
                        .flex_shrink_0()
                        .mt(px(1.))
                        .px(px(theme::SPACE_2))
                        .py(px(1.))
                        .rounded_full()
                        .bg(colors.surface_card)
                        .border_1()
                        .border_color(colors.border_subtle)
                        .text_size(px(theme::ui_font_size_xs()))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.text_secondary)
                        .child(SharedString::from(format!("×{}", card.count))),
                );
            }
            let mut body = div()
                .flex()
                .flex_col()
                .gap(px(theme::SPACE_1))
                .flex_1()
                .min_w_0()
                .child(title_row);
            if let Some(detail) = &card.detail {
                body = body.child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_size(px(theme::ui_font_size_xs()))
                        .line_height(px(theme::ui_font_size_xs() * 1.45))
                        .text_color(colors.text_secondary)
                        .child(SharedString::from(detail.clone())),
                );
            }
            let icon_badge = div()
                .w(px(ICON_BADGE_SIZE))
                .h(px(ICON_BADGE_SIZE))
                .flex_shrink_0()
                .rounded(px(theme::RADIUS_SM))
                .bg(accent.opacity(0.14))
                .flex()
                .items_center()
                .justify_center()
                .text_color(accent)
                .child(
                    div()
                        .w(px(theme::ICON_SM))
                        .h(px(theme::ICON_SM))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(icon(kind_icon(card.kind))),
                );
            let card_el = div()
                .id(ElementId::NamedInteger("toast-card".into(), id))
                .flex()
                .flex_row()
                .items_start()
                .gap(px(theme::SPACE_3))
                .pl(px(theme::SPACE_3))
                .pr(px(theme::SPACE_2))
                .py(px(theme::SPACE_3))
                .rounded(px(theme::RADIUS_XL))
                .border_1()
                .border_color(border_color)
                .bg(colors.surface_overlay)
                .shadow(theme::overlay_shadow(&colors))
                .occlude()
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    this.set_hovered(id, *hovered, cx);
                }))
                .child(icon_badge)
                .child(body)
                .child(
                    FlintButton::icon_only(FlintIconName::X)
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .muted(true)
                        .tooltip(tr("Dismiss", "关闭"))
                        .render(&colors)
                        .id(ElementId::NamedInteger("toast-close".into(), id))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.dismiss(id, cx);
                        })),
                );
            stack = stack.child(motion::toast_in(
                ElementId::NamedInteger("toast-in".into(), id),
                card_el,
            ));
        }

        if self.queue.queued_len() > 0 {
            stack = stack.child(
                div().flex().justify_end().child(
                    div()
                        .px(px(theme::SPACE_2))
                        .py(px(theme::SPACE_1))
                        .rounded(px(theme::RADIUS_SM))
                        .border_1()
                        .border_color(colors.border_subtle)
                        .bg(colors.surface_overlay)
                        .shadow(theme::overlay_shadow(&colors))
                        .text_size(px(theme::ui_font_size_xs()))
                        .text_color(colors.text_secondary)
                        .child(SharedString::from(if crate::i18n::is_zh() {
                            format!("还有 {} 条通知排队", self.queue.queued_len())
                        } else {
                            format!("{} more notifications queued", self.queue.queued_len())
                        })),
                ),
            );
        }

        stack
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_dismiss_durations_by_kind() {
        assert_eq!(
            auto_dismiss_after(ToastKind::Info),
            Some(Duration::from_secs(5))
        );
        assert_eq!(
            auto_dismiss_after(ToastKind::Success),
            Some(Duration::from_secs(5))
        );
        assert_eq!(
            auto_dismiss_after(ToastKind::Warning),
            Some(Duration::from_secs(8))
        );
        assert_eq!(auto_dismiss_after(ToastKind::Error), None);
    }

    #[test]
    fn split_title_detail_uses_first_line_as_title() {
        assert_eq!(
            split_title_detail("提交成功\n已提交 3 个文件", ToastKind::Success),
            ("提交成功".to_string(), Some("已提交 3 个文件".to_string()))
        );
        assert_eq!(
            split_title_detail("单行", ToastKind::Info),
            ("单行".to_string(), None)
        );
        assert_eq!(split_title_detail("", ToastKind::Error).1, None);
    }

    #[test]
    fn queue_caps_visible_and_promotes_in_order() {
        let mut q = ToastQueue::new();
        let ids: Vec<u64> = (0..5)
            .map(|i| q.push(&format!("msg-{i}"), ToastKind::Info))
            .collect();
        assert_eq!(q.visible().len(), MAX_VISIBLE);
        assert_eq!(q.queued_len(), 2);
        // 关闭一张可见卡，等待区首张补位。
        let promoted = q.dismiss(ids[0]);
        assert_eq!(promoted, Some(ids[3]));
        assert_eq!(q.visible().len(), MAX_VISIBLE);
        assert!(q.visible().iter().any(|c| c.id == ids[3]));
        assert_eq!(q.queued_len(), 1);
    }

    #[test]
    fn duplicate_messages_merge_with_count() {
        let mut q = ToastQueue::new();
        let first = q.push("已保存", ToastKind::Success);
        let second = q.push("已保存", ToastKind::Success);
        assert_eq!(first, second);
        assert_eq!(q.visible().len(), 1);
        assert_eq!(q.visible()[0].count, 2);
        // 同文案不同语义不合并。
        q.push("已保存", ToastKind::Warning);
        assert_eq!(q.visible().len(), 2);
    }

    #[test]
    fn dismiss_queued_card_does_not_promote() {
        let mut q = ToastQueue::new();
        let ids: Vec<u64> = (0..4)
            .map(|i| q.push(&format!("m{i}"), ToastKind::Error))
            .collect();
        assert_eq!(q.dismiss(ids[3]), None);
        assert_eq!(q.visible().len(), MAX_VISIBLE);
        assert_eq!(q.queued_len(), 0);
    }

    #[test]
    fn kind_icon_maps_all_toast_variants() {
        assert_eq!(kind_icon(ToastKind::Info), FlintIconName::Info);
        assert_eq!(kind_icon(ToastKind::Success), FlintIconName::Check);
        assert_eq!(kind_icon(ToastKind::Warning), FlintIconName::TriangleAlert);
        assert_eq!(kind_icon(ToastKind::Error), FlintIconName::CircleDot);
    }

    #[test]
    fn toast_margin_uses_space_4_token() {
        assert_eq!(TOAST_MARGIN, theme::SPACE_4);
    }
}
