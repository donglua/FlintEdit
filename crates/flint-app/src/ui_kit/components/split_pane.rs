//! 分隔面板原语与拖拽分隔条。
//!
//! 两个窗格 + 1px 分隔线，按比例分配空间。比例由拥有该面板的实体
//! 持有（钳制在 `[0.1, 0.9]`），本模块只提供布局与拖拽所需的
//! 无状态部件：
//!
//! - [`SplitPane`]：固定比例的两窗格布局；
//! - [`split_divider`]：5px 热区的可拖拽分隔条（1px 线居中，
//!   悬停 / 拖拽中以强调色显形，`ew-resize` 光标）。行为由拥有
//!   实体链式挂接 `on_mouse_down`，容器挂 `on_mouse_move` /
//!   `on_mouse_up` 完成一次拖拽——原语不发明回调类型；
//! - [`SplitGeometry`] + [`ratio_at_pointer`]：容器在
//!   `on_children_prepainted` 里把自身左边缘与宽度写入共享几何，
//!   拖拽时按指针窗口坐标换算比例。没有这一步，比例增量只能按
//!   窗口宽度估算，分隔条跟不上指针（侧栏越宽偏差越大）。
//!
//! 零业务依赖：只读 [`FlintEditColors`]，不 `use` 任何 `flint-core`
//! 或 Git 类型。返回 `Div`。

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use crate::ui_kit::prelude::*;
use crate::ui_kit::theme::FlintEditColors;

/// 分隔方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SplitDirection {
    /// 左右分（第一窗格在左）。
    #[default]
    Horizontal,
    /// 上下分（第一窗格在上）。
    Vertical,
}

/// 比例下限 / 上限：窗格不得被压到看不见（0.1）或独占（0.9）。
pub const SPLIT_RATIO_MIN: f32 = 0.1;
pub const SPLIT_RATIO_MAX: f32 = 0.9;

/// 可拖拽分隔条的热区宽度。线本身 1px，热区放宽到 5px 才好抓；
/// 再宽会侵占相邻窗格的点击（编辑器首列、行首复选框）。
pub const SPLIT_DIVIDER_HIT_PX: f32 = 5.0;

/// 比例钳制的纯函数（可单测）。
pub const fn clamp_ratio(ratio: f32) -> f32 {
    if ratio < SPLIT_RATIO_MIN {
        SPLIT_RATIO_MIN
    } else if ratio > SPLIT_RATIO_MAX {
        SPLIT_RATIO_MAX
    } else {
        ratio
    }
}

/// 按调用方给定的上下限钳制比例。非有限值回落到下限：
/// 几何未就绪时算出的 NaN 不得写进布局状态。
pub fn clamp_ratio_range(ratio: f32, min: f32, max: f32) -> f32 {
    if !ratio.is_finite() {
        return min;
    }
    ratio.clamp(min, max)
}

/// 指针窗口坐标 → 容器内比例（已按 `[min, max]` 钳制）。
///
/// `container_left` / `container_width` 来自 [`SplitGeometry`]。
/// 宽度未就绪（首帧 prepaint 之前）或退化时返回 `None`，
/// 调用方保持原比例，而不是把窗格压到下限。
pub fn ratio_at_pointer(
    pointer_x: f32,
    container_left: f32,
    container_width: f32,
    min: f32,
    max: f32,
) -> Option<f32> {
    if !pointer_x.is_finite() || !container_left.is_finite() || container_width <= 1.0 {
        return None;
    }
    Some(clamp_ratio_range(
        (pointer_x - container_left) / container_width,
        min,
        max,
    ))
}

/// 分隔容器的几何（窗口坐标系下的左边缘与宽度），供拖拽换算。
///
/// 为什么是共享原子量：几何只在 `on_children_prepainted` 回调里
/// 知道（闭包不能持有 `&mut self`），而拖拽处理器在另一条回调里
/// 读它。`Arc` 克隆给两处，`f32` 以位模式存 `AtomicU32`。
#[derive(Clone, Default)]
pub struct SplitGeometry {
    inner: Arc<SplitGeometryInner>,
}

#[derive(Default)]
struct SplitGeometryInner {
    left_bits: AtomicU32,
    width_bits: AtomicU32,
    ready: AtomicBool,
}

impl SplitGeometry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 记录容器跨度：左边缘取首个子元素、右边缘取末个子元素，
    /// 因此容器内插多少条分隔条都不影响总宽。
    pub fn store_children(&self, bounds: &[Bounds<Pixels>]) {
        let (Some(first), Some(last)) = (bounds.first(), bounds.last()) else {
            return;
        };
        let left = f32::from(first.origin.x);
        let right = f32::from(last.origin.x) + f32::from(last.size.width);
        self.store_span(left, right - left);
    }

    /// 记录单个元素的跨度（覆盖式分隔条场景：几何取被覆盖的列表）。
    pub fn store_bounds(&self, bounds: Bounds<Pixels>) {
        self.store_span(f32::from(bounds.origin.x), f32::from(bounds.size.width));
    }

    fn store_span(&self, left: f32, width: f32) {
        if !left.is_finite() || !width.is_finite() || width <= 0.0 {
            return;
        }
        self.inner
            .left_bits
            .store(left.to_bits(), Ordering::Relaxed);
        self.inner
            .width_bits
            .store(width.to_bits(), Ordering::Relaxed);
        self.inner.ready.store(true, Ordering::Relaxed);
    }

    /// `(左边缘, 宽度)`；尚未 prepaint 过返回 `None`。
    pub fn load(&self) -> Option<(f32, f32)> {
        if !self.inner.ready.load(Ordering::Relaxed) {
            return None;
        }
        Some((
            f32::from_bits(self.inner.left_bits.load(Ordering::Relaxed)),
            f32::from_bits(self.inner.width_bits.load(Ordering::Relaxed)),
        ))
    }
}

/// 可拖拽分隔条：5px 热区 + 居中 1px 线。
///
/// `active` 为真（拖拽中）时线常亮强调色；悬停同样显形，
/// 让用户在按下之前就知道这里可拖。调用方链式挂
/// `on_mouse_down(MouseButton::Left, ...)` 开始拖拽。
pub fn split_divider(id: &'static str, palette: &FlintEditColors, active: bool) -> Stateful<Div> {
    let line_color = if active {
        palette.accent
    } else {
        palette.border
    };
    let accent = palette.accent;
    div()
        .id(id)
        .group(id)
        .relative()
        .w(px(SPLIT_DIVIDER_HIT_PX))
        .h_full()
        .flex_shrink_0()
        .cursor_ew_resize()
        .child(
            div()
                .absolute()
                .left(px(2.))
                .top_0()
                .bottom_0()
                .w(px(1.))
                .bg(line_color)
                .group_hover(id, move |s| s.bg(accent)),
        )
}

/// 分隔面板（`SplitPane::new(first, second).ratio(0.3).render(&palette)`）。
pub struct SplitPane {
    first: AnyElement,
    second: AnyElement,
    ratio: f32,
    direction: SplitDirection,
}

impl SplitPane {
    /// 第一窗格在左（`Horizontal`）或在上（`Vertical`）。
    pub fn new(first: AnyElement, second: AnyElement) -> Self {
        Self {
            first,
            second,
            ratio: 0.5,
            direction: SplitDirection::default(),
        }
    }

    /// 第一窗格占比（越界时钳制到 `[0.1, 0.9]`）。
    pub fn ratio(mut self, ratio: f32) -> Self {
        self.ratio = clamp_ratio(ratio);
        self
    }

    /// 分隔方向（默认左右）。
    pub fn direction(mut self, direction: SplitDirection) -> Self {
        self.direction = direction;
        self
    }

    /// 当前比例（拥有实体在拖拽后读回、持久化用）。
    pub fn current_ratio(&self) -> f32 {
        self.ratio
    }

    /// 渲染为 `Div`。
    pub fn render(self, palette: &FlintEditColors) -> Div {
        let divider = match self.direction {
            SplitDirection::Horizontal => {
                div().w(px(1.)).h_full().bg(palette.border).flex_shrink_0()
            }
            SplitDirection::Vertical => div().h(px(1.)).w_full().bg(palette.border).flex_shrink_0(),
        };
        let (first, second) = match self.direction {
            SplitDirection::Horizontal => (
                div()
                    .w(relative(self.ratio))
                    .h_full()
                    .overflow_hidden()
                    .child(self.first),
                div().flex_1().h_full().overflow_hidden().child(self.second),
            ),
            SplitDirection::Vertical => (
                div()
                    .h(relative(self.ratio))
                    .w_full()
                    .overflow_hidden()
                    .child(self.first),
                div().flex_1().w_full().overflow_hidden().child(self.second),
            ),
        };
        match self.direction {
            SplitDirection::Horizontal => div()
                .size_full()
                .flex()
                .flex_row()
                .child(first)
                .child(divider)
                .child(second),
            SplitDirection::Vertical => div()
                .size_full()
                .flex()
                .flex_col()
                .child(first)
                .child(divider)
                .child(second),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_ratio_is_clamped() {
        assert_eq!(clamp_ratio(0.5), 0.5);
        assert_eq!(clamp_ratio(0.0), SPLIT_RATIO_MIN);
        assert_eq!(clamp_ratio(-1.0), SPLIT_RATIO_MIN);
        assert_eq!(clamp_ratio(1.0), SPLIT_RATIO_MAX);
        assert_eq!(clamp_ratio(2.0), SPLIT_RATIO_MAX);
    }

    #[test]
    fn ratio_at_pointer_maps_and_clamps() {
        // 容器 [200, 1200]：中点 700 → 0.5；越界钳制到给定区间。
        assert_eq!(
            ratio_at_pointer(700.0, 200.0, 1000.0, 0.15, 0.85),
            Some(0.5)
        );
        assert_eq!(
            ratio_at_pointer(200.0, 200.0, 1000.0, 0.15, 0.85),
            Some(0.15)
        );
        assert_eq!(
            ratio_at_pointer(5000.0, 200.0, 1000.0, 0.15, 0.85),
            Some(0.85)
        );
        // 几何未就绪 / 退化宽度：不给比例，调用方保持原值。
        assert_eq!(ratio_at_pointer(700.0, 200.0, 0.0, 0.15, 0.85), None);
        assert_eq!(ratio_at_pointer(f32::NAN, 200.0, 1000.0, 0.15, 0.85), None);
        assert_eq!(clamp_ratio_range(f32::NAN, 0.15, 0.85), 0.15);
    }

    #[test]
    fn split_geometry_round_trips_span() {
        let geometry = SplitGeometry::new();
        assert_eq!(geometry.load(), None);
        geometry.store_children(&[
            Bounds {
                origin: point(px(200.), px(0.)),
                size: size(px(400.), px(600.)),
            },
            Bounds {
                origin: point(px(605.), px(0.)),
                size: size(px(595.), px(600.)),
            },
        ]);
        assert_eq!(geometry.load(), Some((200.0, 1000.0)));
        // 克隆共享同一份几何（prepaint 闭包与拖拽处理器各持一份）。
        assert_eq!(geometry.clone().load(), Some((200.0, 1000.0)));
    }

    #[test]
    fn split_pane_renders_without_app() {
        let palette = FlintEditColors::darcula();
        let first = div().child("左").into_any_element();
        let second = div().child("右").into_any_element();
        let pane = SplitPane::new(first, second).ratio(0.3);
        assert_eq!(pane.current_ratio(), 0.3);
        let _ = pane.render(&palette);

        let top = div().child("上").into_any_element();
        let bottom = div().child("下").into_any_element();
        let _ = SplitPane::new(top, bottom)
            .direction(SplitDirection::Vertical)
            .ratio(99.0) // 越界 → 钳制到 0.9
            .render(&palette);

        let _ = split_divider("test-divider", &palette, true);
    }
}
