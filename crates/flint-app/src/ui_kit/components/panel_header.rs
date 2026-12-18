//! 面板头原语（Phase 1）。
//!
//! 40px 高的面板标题栏：左标题、右操作区（按钮/徽标等任意元素）。
//! 文件树、变更列表、搜索结果、Blame 等面板共用同一高度与底色，
//! 不再各写一套 `h(px(40.)) + chrome_bg + border_b_1`。高度与中心
//! 统一 TabBar 齐平，避免左右标题行错位。
//!
//! 零业务依赖：只读 [`FlintEditColors`]，不 `use` 任何 `flint-core`
//! 或 Git 类型。返回 `Div`，操作区元素的行为由调用方挂接。

use crate::ui_kit::prelude::*;
use crate::ui_kit::theme::FlintEditColors;

/// 面板头的固定高度，与中心统一 TabBar 的 40px 齐平。
pub const PANEL_HEADER_HEIGHT: f32 = 40.;

/// 渲染面板头：`panel_header("文件", vec![...], &palette)`。
///
/// - 左侧：标题（`text_sm`，正文色）；
/// - 右侧：调用方传入的操作元素（`FlintButton`、徽标 `pill` 等），
///   横向排列、`gap_1`，垂直居中。
pub fn panel_header(
    title: impl Into<SharedString>,
    actions: Vec<AnyElement>,
    palette: &FlintEditColors,
) -> Div {
    let mut actions_row = div().flex().items_center().gap_1();
    for action in actions {
        actions_row = actions_row.child(action);
    }
    div()
        .h(px(PANEL_HEADER_HEIGHT))
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_between()
        .gap_2()
        .px_3()
        .bg(palette.chrome_bg)
        .border_b_1()
        .border_color(palette.border)
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(crate::ui_kit::theme::ui_font_size()))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.text)
                .child(title.into()),
        )
        .child(actions_row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_header_renders_without_app() {
        let palette = FlintEditColors::darcula();
        let _ = panel_header("文件", vec![], &palette);
        let _ = panel_header(
            "变更",
            vec![crate::ui_kit::components::pill(
                "3",
                crate::ui_kit::components::PillTone::Modified,
                &palette,
            )
            .into_any_element()],
            &palette,
        );
        assert_eq!(PANEL_HEADER_HEIGHT, 40.);
    }
}
