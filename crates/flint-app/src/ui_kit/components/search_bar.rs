//! 搜索栏原语（MD3 Search bar，docs/DESIGN.md §8）。
//!
//! 全圆、`surface_input` 底 + `border_subtle` 描边；悬停
//! 描边提亮 `border_strong`，聚焦描边转 `accent`。顶栏
//! 命令框、面板内定宽搜索框共用同一外壳，普通文本输入框
//! 不用此形态（Outlined text field，`RADIUS_SM`）。
//! 内容（搜索图标 / 输入框 / 占位文案）由调用方组装。

use crate::ui_kit::prelude::*;
use crate::ui_kit::theme::FlintEditColors;

/// 搜索栏高（§5：普通档 28px，顶栏取 pill 高）。
pub const SEARCH_BAR_HEIGHT: f32 = 28.;

/// 搜索栏纯样式（可单测）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SearchBarStyle {
    pub bg: Hsla,
    pub border: Hsla,
    pub hover_border: Hsla,
    pub text: Hsla,
}

/// 根据聚焦态推导样式（遵循 `docs/DESIGN.md` §4/§8）。
pub fn search_bar_style(focused: bool, palette: &FlintEditColors) -> SearchBarStyle {
    SearchBarStyle {
        bg: palette.surface_input,
        border: if focused {
            palette.accent
        } else {
            palette.border_subtle
        },
        hover_border: if focused {
            palette.accent
        } else {
            palette.border_strong
        },
        text: palette.text_muted,
    }
}

/// 搜索栏外壳：`search_bar_shell(id, focused, &palette).child(...)`。
/// 高度默认 [`SEARCH_BAR_HEIGHT`]，顶栏等场景链式 `.h(...)` 覆盖。
pub fn search_bar_shell(
    id: impl Into<ElementId>,
    focused: bool,
    palette: &FlintEditColors,
) -> Stateful<Div> {
    let style = search_bar_style(focused, palette);
    let hover_border = style.hover_border;
    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .h(px(SEARCH_BAR_HEIGHT))
        .px_3()
        .rounded_full()
        .overflow_hidden()
        .bg(style.bg)
        .border_1()
        .border_color(style.border)
        .text_color(style.text)
        .hover(move |s| s.border_color(hover_border))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_bar_style_focus() {
        for palette in [FlintEditColors::darcula(), FlintEditColors::light()] {
            let idle = search_bar_style(false, &palette);
            assert_eq!(idle.bg, palette.surface_input);
            assert_eq!(idle.border, palette.border_subtle);
            assert_eq!(idle.hover_border, palette.border_strong);

            let focused = search_bar_style(true, &palette);
            assert_eq!(focused.border, palette.accent);
            assert_eq!(focused.hover_border, palette.accent);
        }
    }

    #[test]
    fn search_bar_renders_without_app() {
        let palette = FlintEditColors::darcula();
        let _ = search_bar_shell("sb1", false, &palette).child("搜索文件…");
        let _ = search_bar_shell("sb2", true, &palette);
    }
}
