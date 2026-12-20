//! 动效原语：统一时长、缓动与入场动画。
//!
//! 约束：
//! - 时长只用本模块常量，调用方不自造数值，保证全应用节奏一致；
//! - 只动画 `opacity`、边距位移与背景色，不动画布局尺寸，避免
//!   重排与滚动位置跳动；
//! - 全部走 GPUI `AnimationExt::with_animation`，系统「减少动态
//!   效果」开启时 GPUI 直接渲染终态、不调度动画帧，无需调用方判断；
//! - 动画均为一次性（oneshot），结束后不保留帧调度，不影响
//!   空闲功耗与启动/内存门禁。

use std::time::Duration;

use crate::ui_kit::prelude::*;

/// 弹层 / 下拉 / 模态入场时长。
pub const POP_IN: Duration = Duration::from_millis(160);
/// 列表选中背景色过渡时长。
pub const SELECTION: Duration = Duration::from_millis(120);
/// Toast 入场时长。
pub const TOAST_IN: Duration = Duration::from_millis(180);
/// Tab 芯片入场时长。
pub const TAB_IN: Duration = Duration::from_millis(140);
/// 面板内容入场时长。
pub const PANEL_IN: Duration = Duration::from_millis(160);

/// 三次 ease-out：起步快、收尾缓，入场动画的标准曲线。
pub fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// 三次 ease-in-out：两端缓、中段快，颜色过渡用。
pub fn ease_in_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

/// 弹层入场：淡入 + 自上方 8px 落定（位移 -8 → 0）。`id` 必须在
/// 同一父级内唯一，且元素移除后重挂载会重播（弹窗每次打开都播，
/// 符合预期）。
///
/// 位移方向：起点在终点上方 8px（负边距），向下沉降到 0。反过来
/// （正边距起步、向上浮）会让卡片先压住下方内容再弹回。
pub fn pop_in(id: impl Into<ElementId>, content: impl IntoElement) -> AnyElement {
    div()
        .child(content)
        .with_animation(
            id,
            Animation::new(POP_IN).with_easing(ease_out_cubic),
            |el, t| el.opacity(t).mt(px(-8.0 * (1.0 - t))),
        )
        .into_any_element()
}

/// 面板内容入场：`PANEL_IN` 纯淡入。左栏面板切换 / 底栏打开时
/// 内容挂载即播；面板实体常驻、元素移除后重挂载会重播，正是
/// 切换时想要的一次过渡。只动画透明度，不动画尺寸/位移，避免
/// 列表滚动位置与布局在切换瞬间跳动。
pub fn panel_in(id: impl Into<ElementId>, content: impl IntoElement) -> AnyElement {
    div()
        .size_full()
        .child(content)
        .with_animation(
            id,
            Animation::new(PANEL_IN).with_easing(ease_out_cubic),
            |el, t| el.opacity(t),
        )
        .into_any_element()
}

/// Toast 入场：淡入 + 自下方 6px 上浮。锚定窗口右下角时纵向
/// 上浮不会带动卡片左右宽幅抖动。调用方以代次作 `id`，连续 Toast 每条都重播。
pub fn toast_in(id: impl Into<ElementId>, content: impl IntoElement) -> AnyElement {
    div()
        .child(content)
        .with_animation(
            id,
            Animation::new(TOAST_IN).with_easing(ease_out_cubic),
            |el, t| el.opacity(t).mt(px(6.0 * (1.0 - t))),
        )
        .into_any_element()
}

/// 纯淡入：Tab 芯片、面板内容等挂载时出现。
pub fn fade_in(
    id: impl Into<ElementId>,
    duration: Duration,
    content: impl IntoElement,
) -> AnyElement {
    div()
        .flex()
        .h_full()
        .flex_shrink_0()
        .child(content)
        .with_animation(
            id,
            Animation::new(duration).with_easing(ease_out_cubic),
            |el, t| el.opacity(t),
        )
        .into_any_element()
}

/// 列表行选中背景色过渡：包装已构造完成的行元素。选中翻转时
/// 背景色约 120ms 渐变；悬停样式在终态之上叠加。
pub fn selection_transition(
    id: impl Into<SharedString>,
    active: bool,
    inactive_bg: Hsla,
    active_bg: Hsla,
    el: Stateful<Div>,
) -> AnyElement {
    // 用 spring 而非一次性动画：首次挂载停在目标值（列表打开时
    // 不闪色），选中翻转时才从当前值过渡到新目标，快速上下移动
    // 时速度连续。临界阻尼、无过冲，约 120ms 落定。
    el.with_spring(
        ElementId::Name(SharedString::from(format!("{}-sel", id.into()))),
        SpringAnimation::new(SpringConfig::new(900.0, 60.0, 1.0)).to(if active {
            1.0f32
        } else {
            0.0f32
        }),
        move |el, t| el.bg(mix(inactive_bg, active_bg, t)),
    )
    .into_any_element()
}

/// 颜色线性混合（按 alpha 加权，与 `Hsla::blend` 语义一致）。
/// 选中态过渡的用法：把目标态编进元素动画 `id`，状态翻转时
/// id 变化、动画重播，静止时停在终态色。
pub fn mix(from: Hsla, to: Hsla, t: f32) -> Hsla {
    from.blend(to.opacity(t.clamp(0.0, 1.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easing_endpoints_and_monotonic() {
        for f in [ease_out_cubic, ease_in_out_cubic] {
            assert_eq!(f(0.0), 0.0);
            assert_eq!(f(1.0), 1.0);
            let mut prev = 0.0;
            for i in 1..=20 {
                let v = f(i as f32 / 20.0);
                assert!(v >= prev, "easing must be monotonic");
                prev = v;
            }
        }
    }

    #[test]
    fn easing_clamps_out_of_range() {
        assert_eq!(ease_out_cubic(-1.0), 0.0);
        assert_eq!(ease_out_cubic(2.0), 1.0);
        assert_eq!(ease_in_out_cubic(-1.0), 0.0);
        assert_eq!(ease_in_out_cubic(2.0), 1.0);
    }
}
