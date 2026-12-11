//! 分隔面板原语（Phase 1）。
//!
//! 两个窗格 + 1px 分隔线，按比例分配空间。比例是结构体的状态
//! （`ratio`，钳制在 `[0.1, 0.9]`），由拥有该面板的实体持有并在
//! 需要时更新；本原语只负责布局，不持有拖拽状态。
//!
//! 拖拽分隔线改比例是 Phase 2 的工作（需要在拥有实体里接鼠标
//! 拖拽事件并回写 `ratio`），Phase 1 不假装它已存在：
//! 这里没有 `on_resize` 回调，调用方用固定比例或自己的拖拽接线。
//!
//! 零业务依赖：只读 [`FlintEditColors`]，不 `use` 任何 `flint-core`
//! 或 Git 类型。返回 `Div`。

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
            SplitDirection::Horizontal => div()
                .w(px(1.))
                .h_full()
                .bg(palette.border)
                .flex_shrink_0(),
            SplitDirection::Vertical => div()
                .h(px(1.))
                .w_full()
                .bg(palette.border)
                .flex_shrink_0(),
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
    }
}
