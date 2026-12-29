//! 弹窗（overlay）共享外壳。
//!
//! 三个新弹窗（分支 / 标签 / 推送）与既有的 QuickOpen 都是「覆盖在
//! `DockArea` 之上的居中卡片」。它们的定位、背景遮罩、宽度与标题栏
//! 完全同构，差别只在内容。
//!
//! 抽出来的理由不是省几行代码，而是**保证行为一致**：遮罩的层级、
//! 点击穿透、`pt(64.)` 这个视觉基线若各写一份，改一处必然漏掉另一处，
//! 表现为「有的弹窗偏下 8px」这种只有肉眼才能发现的偏差。
//!
//! 刻意保持极薄：这里只做布局，不持有任何状态、不发事件。弹窗自己的
//! 打开/关闭、键盘处理、业务数据都留在各自的实现里 —— 把它们也塞进来
//! 会让这个模块变成一个什么都懂的上帝对象。

use crate::ui_kit::prelude::*;
use crate::ui_kit::theme;

/// 弹窗卡片的默认宽度。
///
/// 560 与 QuickOpen 保持一致：三个新弹窗的内容量级相近（都是列表 +
/// 少量操作），宽度统一后连续打开不同弹窗不会有「窗口在跳」的感觉。
pub const DIALOG_WIDTH: f32 = 560.0;

/// 弹窗列表区的最大高度。
///
/// 超过这个高度就内部滚动，保证弹窗永远不超出窗口可视区 —— 用固定的
/// 上限而不是按窗口高度算比例，是因为分支/标签列表的「一屏能看多少条」
/// 应当与窗口大小无关。
pub const DIALOG_LIST_MAX_H: f32 = 360.0;

/// 把弹窗内容包进居中的遮罩层。
///
/// `id` 必须全局唯一（GPUI 用它做元素缓存与命中测试），因此各弹窗传入
/// 自己的名字前缀。
pub fn overlay(id: &'static str, content: impl IntoElement) -> AnyElement {
    div()
        .id(ElementId::Name(SharedString::from(format!(
            "{id}-backdrop"
        ))))
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .items_start()
        .justify_center()
        .pt(px(64.))
        .child(content)
        .into_any_element()
}

/// 弹窗卡片的统一外观：与 `overlay_card` 同一浮层样式
/// （`surface_overlay` 底 + `border_strong` 描边 + `RADIUS_XL` +
/// 双层投影），内边距 `SPACE_4`（16px）、纵向间距 `SPACE_3`
///（12px），见 `docs/DESIGN.md` §5/§8。所有列表型弹窗共用
/// 本函数，改内边距只改这里。
pub fn card(id: &'static str, width: f32, cx: &App) -> Stateful<Div> {
    let colors = theme::colors(cx);
    overlay_card(vec![], &colors)
        .id(ElementId::Name(SharedString::from(id)))
        .gap_3()
        .w(px(width))
        .p_4()
        // 卡片阻断命中穿透：点击卡片内任意位置不得落到遮罩上，
        // 遮罩点击关闭只应由卡片之外的点击触发。
        .occlude()
}

/// 弹窗顶部标题栏：左侧标题，右侧提示（通常是「Esc 关闭」）。
/// 无横向内边距，与卡片内边距对齐（同 `dialog_header`）。
pub fn header(title: impl Into<SharedString>, hint: impl Into<SharedString>, cx: &App) -> Div {
    dialog_header(title, hint, cx)
}

/// 一行可点击的列表项。
///
/// 遵循 `docs/DESIGN.md §8`：选中底铺满卡片内容宽（卡片
/// 内边距即内缩，不再叠加行外边距）、`RADIUS_MD` 圆角、透明
/// 静息底（不把较暗的 `editor_bg` 铺成条带破坏
/// `surface_overlay` 层次），选中用 `selection_bg`，悬停
/// `surface_hover`。
pub fn list_row(id: impl Into<SharedString>, active: bool, cx: &App) -> Stateful<Div> {
    let colors = theme::colors(cx);
    let state = if active {
        ListRowState::active()
    } else {
        ListRowState::default()
    };
    apply_list_row_state(
        div()
            .id(ElementId::Name(id.into()))
            .px_2()
            .py_1p5()
            .text_size(px(crate::ui_kit::theme::ui_font_size())),
        state,
        &colors,
    )
}

/// 对话框按钮：统一走 `FlintButton` 的 Md 尺寸（28px 高、最小宽
/// 76px、半粗），变体区分主 / 危险 / 次要 / Ghost。调用方链式挂
/// `.on_click(...)`；按钮顺序按 macOS 习惯：取消在左、默认动作在右。
///
/// 可聚焦（Tab 停靠 + 焦点环 + Enter/Space 激活）：对话框是模态
/// 表面，键盘用户必须能到达确认/取消，焦点陷阱也靠这些停靠点
/// 在浮层内循环。
pub fn dialog_button(
    id: &'static str,
    label: &'static str,
    variant: ButtonVariant,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    let colors = theme::colors(cx);
    FlintButton::new(label)
        .variant(variant)
        .size(ButtonSize::Md)
        .render_stateful(id, &colors, window, cx)
}

/// 同 [`dialog_button`]，但焦点句柄由调用方持有：危险确认框
/// 打开时要主动把焦点送到 Cancel（安全默认），句柄必须在
/// 渲染前就存在于业务实体里，不能等 keyed state 建好再找。
pub fn dialog_button_with_focus(
    id: &'static str,
    label: &'static str,
    variant: ButtonVariant,
    focus: &FocusHandle,
    cx: &App,
) -> Stateful<Div> {
    let colors = theme::colors(cx);
    let ring = crate::ui_kit::theme::focus_ring(&colors);
    // 与 render_stateful 同理：显式传入的句柄不会从 tab_index
    // 继承 tab_stop，克隆后在句柄本体上打开，按钮才进 Tab 顺序。
    let focus = focus.clone().tab_stop(true);
    let style = button_style_for(variant, &colors);
    let mut button = FlintButton::new(label)
        .variant(variant)
        .size(ButtonSize::Md)
        .render(&colors)
        .id(id);
    // 补与 render_stateful 同款的按下态：此前 with_focus 版直接
    // 用 render()，鼠标按下没有任何视觉反馈（删除框与回滚框的
    // Cancel 都走这里）。active 是 Stateful 元素的方法（按下
    // 状态要靠元素状态追踪），须在 .id() 之后挂。
    if let Some(pressed_bg) = style.pressed_bg {
        button = button.active(move |s| s.bg(pressed_bg));
    }
    button
        .focus_visible(move |s| s.shadow(ring))
        .track_focus(&focus)
        .tab_index(0)
        .capture_key_down(|event, window, _| {
            // 打开对话框的那次按键可能还按着：其重复 keydown
            // （is_held）会武装已获焦按钮的键盘点击，松手即
            // 误触发。与 gpui-component 的 DialogButton 同款
            // 守卫：重复事件直接 prevent_default，不让它落到
            // 按钮的键盘点击合成上。
            if event.is_held && matches!(event.keystroke.key.as_str(), "enter" | "space") {
                window.prevent_default();
            }
        })
}

/// 对话框正文：界面字号、次要文字色、1.45 倍行高。
pub fn body_text(text: impl Into<SharedString>, cx: &App) -> Div {
    let colors = theme::colors(cx);
    let size = crate::ui_kit::theme::ui_font_size();
    div()
        .text_size(px(size))
        .line_height(px(size * 1.45))
        .text_color(colors.text_secondary)
        .child(text.into())
}

/// 对话框内错误行：危险文字色（深浅两套均可读），与正文同字号。
pub fn error_text(text: impl Into<SharedString>, cx: &App) -> Div {
    let colors = theme::colors(cx);
    let size = crate::ui_kit::theme::ui_font_size();
    div()
        .text_size(px(size))
        .line_height(px(size * 1.45))
        .text_color(colors.danger)
        .child(text.into())
}

/// 确认对话框标题行：无横向内边距（与卡片内边距对齐），标题
/// `TEXT_MD` 半粗，右侧键盘提示弱化显示。
pub fn dialog_header(
    title: impl Into<SharedString>,
    hint: impl Into<SharedString>,
    cx: &App,
) -> Div {
    let colors = theme::colors(cx);
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_size(px(crate::ui_kit::theme::ui_font_size_md()))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.text)
                .child(title.into()),
        )
        .child(
            div()
                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                .text_color(colors.text_muted)
                .child(hint.into()),
        )
}
