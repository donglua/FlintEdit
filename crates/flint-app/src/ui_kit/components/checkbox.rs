//! 复选框原语（Phase 1）。
//!
//! 14px 方框 + 标签。勾选态用 `FlintIcons` 的 `Check` 图标，
//! **不用 Unicode「✓」等替身字符**（RFC Phase 3 要求消灭替身图标）。
//!
//! 零业务依赖：只读 [`FlintEditColors`]，不 `use` 任何 `flint-core`
//! 或 Git 类型。返回 `Div`，由调用方在实体里链式挂
//! `.on_click(cx.listener(...))` 切换状态——原语不持有状态，
//! 也不发明回调类型。

use crate::ui_kit::icons::{icon, FlintIconName};
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme::FlintEditColors;

/// 复选框方框边长。
pub const CHECKBOX_SIZE: f32 = 14.;

/// 方框底色 / 边框色的纯函数（可单测）。
pub fn checkbox_box_style(checked: bool, palette: &FlintEditColors) -> (Hsla, Hsla) {
    if checked {
        (palette.accent, palette.accent)
    } else {
        (palette.surface_input, palette.border)
    }
}

/// 渲染复选框：`checkbox(true, "包含子模块", &palette)`。
pub fn checkbox(checked: bool, label: impl Into<SharedString>, palette: &FlintEditColors) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .child(checkbox_box(checked, palette))
        .child(
            div()
                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                .text_color(palette.text)
                .child(label.into()),
        )
}

/// 只有方框、没有标签的复选框（Phase 3：Diff 行级勾选）。
///
/// 方框 14px、圆角（`rounded_sm`，与 `checkbox` 一致）；勾选态用
/// `FlintIcons` 的 `Check` 图标，**不用 Unicode「☑ / ☐」替身**。
pub fn checkbox_box(checked: bool, palette: &FlintEditColors) -> Div {
    let (box_bg, box_border) = checkbox_box_style(checked, palette);
    let mut box_div = div()
        .w(px(CHECKBOX_SIZE))
        .h(px(CHECKBOX_SIZE))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(crate::ui_kit::theme::RADIUS_SM))
        .border_1()
        .border_color(box_border)
        .bg(box_bg)
        .flex_shrink_0();
    if checked {
        // 勾选图标显式使用 accent_fg 白字，避免在浅色模式下继承深色前景色。
        box_div = box_div.child(
            icon(FlintIconName::Check)
                .text_color(palette.accent_fg)
                .size(px(10.)),
        );
    }
    box_div
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkbox_box_style_follows_theme() {
        let palette = FlintEditColors::darcula();
        assert_eq!(
            checkbox_box_style(true, &palette),
            (palette.accent, palette.accent)
        );
        assert_eq!(
            checkbox_box_style(false, &palette),
            (palette.surface_input, palette.border)
        );
    }

    #[test]
    fn checkbox_box_renders_without_app() {
        let palette = FlintEditColors::darcula();
        let _ = checkbox_box(true, &palette);
        let _ = checkbox_box(false, &palette);
    }

    #[test]
    fn checkbox_renders_without_app() {
        let palette = FlintEditColors::darcula();
        let _ = checkbox(true, "包含子模块", &palette);
        let _ = checkbox(false, "仅已暂存", &palette);
    }
}
