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
/// 勾选态对勾图标边长。
pub const CHECK_ICON_SIZE: f32 = 10.;

/// 复选框方框在静止、悬停与禁用态下的纯样式（可单测）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CheckboxBoxStyle {
    pub bg: Hsla,
    pub border: Hsla,
    pub hover_bg: Option<Hsla>,
    pub hover_border: Option<Hsla>,
    pub icon_color: Hsla,
    pub label_color: Hsla,
}

/// 根据勾选态与禁用态推导方框样式（遵循 `docs/DESIGN.md` §4）。
pub fn checkbox_box_state_style(
    checked: bool,
    disabled: bool,
    palette: &FlintEditColors,
) -> CheckboxBoxStyle {
    if disabled {
        return CheckboxBoxStyle {
            bg: if checked {
                palette.surface_active
            } else {
                palette.surface_card
            },
            border: palette.border_subtle,
            hover_bg: None,
            hover_border: None,
            icon_color: palette.text_muted,
            label_color: palette.text_muted,
        };
    }
    if checked {
        CheckboxBoxStyle {
            bg: palette.accent,
            border: palette.accent,
            hover_bg: Some(palette.accent_hover),
            hover_border: Some(palette.accent_hover),
            icon_color: palette.accent_fg,
            label_color: palette.text,
        }
    } else {
        CheckboxBoxStyle {
            bg: palette.surface_input,
            border: palette.border,
            hover_bg: Some(palette.surface_hover),
            hover_border: Some(palette.border_strong),
            icon_color: palette.accent_fg,
            label_color: palette.text,
        }
    }
}

/// 方框底色 / 边框色的纯函数（可单测）。
pub fn checkbox_box_style(checked: bool, palette: &FlintEditColors) -> (Hsla, Hsla) {
    let style = checkbox_box_state_style(checked, false, palette);
    (style.bg, style.border)
}

/// 渲染复选框：`checkbox(true, "包含子模块", &palette)`。
pub fn checkbox(checked: bool, label: impl Into<SharedString>, palette: &FlintEditColors) -> Div {
    checkbox_disabled(checked, false, label, palette)
}

/// 带禁用态的复选框：禁用时无手型指针、无悬停反馈、文字降为 `text_muted`。
pub fn checkbox_disabled(
    checked: bool,
    disabled: bool,
    label: impl Into<SharedString>,
    palette: &FlintEditColors,
) -> Div {
    let style = checkbox_box_state_style(checked, disabled, palette);
    div()
        .flex()
        .items_center()
        .gap_2()
        .when(!disabled, |d| d.cursor_pointer())
        .child(checkbox_box_disabled(checked, disabled, palette))
        .child(
            div()
                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                .text_color(style.label_color)
                .child(label.into()),
        )
}

/// 只有方框、没有标签的复选框（Phase 3：Diff 行级勾选）。
///
/// 方框 14px、圆角（`RADIUS_SM`，与 `checkbox` 一致）；勾选态用
/// `FlintIcons` 的 `Check` 图标，**不用 Unicode「☑ / ☐」替身**。
pub fn checkbox_box(checked: bool, palette: &FlintEditColors) -> Div {
    checkbox_box_disabled(checked, false, palette)
}

/// 带禁用态的复选框方框。
pub fn checkbox_box_disabled(checked: bool, disabled: bool, palette: &FlintEditColors) -> Div {
    let style = checkbox_box_state_style(checked, disabled, palette);
    let mut box_div = div()
        .w(px(CHECKBOX_SIZE))
        .h(px(CHECKBOX_SIZE))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(crate::ui_kit::theme::RADIUS_SM))
        .border_1()
        .border_color(style.border)
        .bg(style.bg)
        .flex_shrink_0();
    if let (Some(hover_bg), Some(hover_border)) = (style.hover_bg, style.hover_border) {
        box_div = box_div.hover(move |s| s.bg(hover_bg).border_color(hover_border));
    }
    if checked {
        // 勾选图标显式使用状态色，避免在浅色模式下继承深色前景色。
        box_div = box_div.child(
            icon(FlintIconName::Check)
                .text_color(style.icon_color)
                .size(px(CHECK_ICON_SIZE)),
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
        let _ = checkbox_disabled(true, true, "已禁用", &palette);
    }

    #[test]
    fn checkbox_state_style_covers_hover_and_disabled() {
        for palette in [FlintEditColors::darcula(), FlintEditColors::light()] {
            let unchecked = checkbox_box_state_style(false, false, &palette);
            assert_eq!(unchecked.hover_bg, Some(palette.surface_hover));
            assert_eq!(unchecked.hover_border, Some(palette.border_strong));

            let checked = checkbox_box_state_style(true, false, &palette);
            assert_eq!(checked.hover_bg, Some(palette.accent_hover));
            assert_eq!(checked.icon_color, palette.accent_fg);

            let disabled = checkbox_box_state_style(true, true, &palette);
            assert_eq!(disabled.hover_bg, None);
            assert_eq!(disabled.hover_border, None);
            assert_eq!(disabled.label_color, palette.text_muted);
            assert_eq!(disabled.icon_color, palette.text_muted);
        }
    }
}
