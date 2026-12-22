//! 列表行状态层原语（docs/DESIGN.md §4/§8）。
//!
//! 文件树、变更、搜索、快速打开、分支列表共用同一套行
//! 状态语义：选中 `selection_bg` + `RADIUS_MD` 整行内缩底，
//! 悬停叠加 8% 状态层、按下 10%；选中行悬停时状态层叠加
//! 在 `selection_bg` 之上（不退回普通悬停底盖掉选中语义）。
//! 面板失焦时选中退到 `surface_active`，一眼能看出键盘
//! 归谁管。各列表的行高 / 缩进 / 内容仍由业务组装，本原语
//! 只收敛状态底色推导与应用。

use crate::ui_kit::prelude::*;
use crate::ui_kit::theme::{self, FlintEditColors};

/// 列表行状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ListRowState {
    /// 当前选中行。
    pub selected: bool,
    /// 所在面板持有键盘焦点（失焦选中退一档）。
    pub panel_focused: bool,
}

impl ListRowState {
    /// 选中且面板有焦点（弹窗列表恒为此档）。
    pub fn active() -> Self {
        Self {
            selected: true,
            panel_focused: true,
        }
    }
}

/// 列表行纯样式（可单测）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ListRowStyle {
    /// 静止底；`None` = 透明（透出面板表面）。
    pub bg: Option<Hsla>,
    pub hover_bg: Hsla,
    pub pressed_bg: Hsla,
    pub radius: f32,
}

/// 根据状态推导样式（遵循 `docs/DESIGN.md` §4/§8）。
pub fn list_row_style(state: ListRowState, palette: &FlintEditColors) -> ListRowStyle {
    if state.selected && state.panel_focused {
        ListRowStyle {
            bg: Some(palette.selection_bg),
            hover_bg: palette
                .selection_bg
                .blend(palette.text.opacity(theme::STATE_HOVER_ALPHA)),
            pressed_bg: palette
                .selection_bg
                .blend(palette.text.opacity(theme::STATE_PRESSED_ALPHA)),
            radius: theme::RADIUS_MD,
        }
    } else if state.selected {
        ListRowStyle {
            bg: Some(palette.surface_active),
            hover_bg: palette.surface_active,
            pressed_bg: palette.surface_active,
            radius: theme::RADIUS_MD,
        }
    } else {
        ListRowStyle {
            bg: None,
            hover_bg: palette.surface_hover,
            pressed_bg: palette.surface_active,
            radius: theme::RADIUS_MD,
        }
    }
}

/// 把行状态样式应用到已组装的行元素（圆角 + 静止底 +
/// 悬停 / 按下状态层 + 手型）。行高、内缩、内容由调用方
/// 在应用前后链式补齐。
pub fn apply_list_row_state(
    el: Stateful<Div>,
    state: ListRowState,
    palette: &FlintEditColors,
) -> Stateful<Div> {
    let style = list_row_style(state, palette);
    let hover_bg = style.hover_bg;
    let pressed_bg = style.pressed_bg;
    el.rounded(px(style.radius))
        .cursor_pointer()
        .when_some(style.bg, |d, bg| d.bg(bg))
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(pressed_bg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_row_style_states() {
        for palette in [FlintEditColors::darcula(), FlintEditColors::light()] {
            let idle = list_row_style(ListRowState::default(), &palette);
            assert_eq!(idle.bg, None);
            assert_eq!(idle.hover_bg, palette.surface_hover);
            assert_eq!(idle.pressed_bg, palette.surface_active);
            assert_eq!(idle.radius, theme::RADIUS_MD);

            let active = list_row_style(ListRowState::active(), &palette);
            assert_eq!(active.bg, Some(palette.selection_bg));
            // 选中悬停叠状态层，不退回普通悬停底、也不与静止底相同。
            assert_ne!(active.hover_bg, palette.surface_hover);
            assert_ne!(Some(active.hover_bg), active.bg);
            assert_ne!(active.pressed_bg, active.hover_bg);

            let unfocused = list_row_style(
                ListRowState {
                    selected: true,
                    panel_focused: false,
                },
                &palette,
            );
            assert_eq!(unfocused.bg, Some(palette.surface_active));
        }
    }

    #[test]
    fn list_row_applies_without_app() {
        let palette = FlintEditColors::light();
        let _ = apply_list_row_state(div().id("row-1"), ListRowState::active(), &palette);
        let _ = apply_list_row_state(div().id("row-2"), ListRowState::default(), &palette);
    }
}
