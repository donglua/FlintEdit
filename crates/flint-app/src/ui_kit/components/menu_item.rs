//! 菜单项原语（MD3 Menu item 桌面档，docs/DESIGN.md §8）。
//!
//! 28px 高、左右内缩由菜单卡片内边距承担、项内 `RADIUS_MD`
//! 状态底：悬停 8% / 按下 10% 状态层（预计算档
//! `surface_hover` / `surface_active`），选中（当前项）用
//! `selection_bg` 且悬停时状态层叠在其上，危险项文字
//! `danger`、悬停底 `diff_del_bg`，禁用无悬停无手型。
//!
//! 右键 / 下拉菜单走组件库 `PopupMenu`，其外观由
//! `theme::apply_theme` 的 popover / list_hover / list_active
//! 映射统一；本原语服务自绘菜单（项目菜单等），两处状态
//! 语义一致。内容（图标 / 标签 / 快捷键）由调用方组装。

use crate::ui_kit::prelude::*;
use crate::ui_kit::theme::{self, FlintEditColors};

/// 菜单项高（§5 密度表）。
pub const MENU_ITEM_HEIGHT: f32 = 28.;

/// 菜单项状态（可组合：选中 + 危险等由样式函数定优先级）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MenuItemState {
    /// 当前项（勾选 / 高亮语义）。
    pub selected: bool,
    /// 危险动作（删除等）。
    pub danger: bool,
    /// 禁用（无悬停、无手型）。
    pub disabled: bool,
}

/// 菜单项纯样式（可单测）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MenuItemStyle {
    pub bg: Option<Hsla>,
    pub text: Hsla,
    pub hover_bg: Option<Hsla>,
    pub pressed_bg: Option<Hsla>,
}

/// 根据状态推导样式（遵循 `docs/DESIGN.md` §4/§8）。
/// 优先级：禁用 > 危险 > 选中 > 普通。
pub fn menu_item_style(state: MenuItemState, palette: &FlintEditColors) -> MenuItemStyle {
    if state.disabled {
        return MenuItemStyle {
            bg: None,
            text: palette.text_muted,
            hover_bg: None,
            pressed_bg: None,
        };
    }
    if state.danger {
        return MenuItemStyle {
            bg: None,
            text: palette.danger,
            hover_bg: Some(palette.diff_del_bg),
            pressed_bg: Some(palette.diff_del_bg),
        };
    }
    if state.selected {
        // 选中行悬停：状态层叠在 selection_bg 之上（§8 列表行
        // 同规），不退回 surface_hover 把选中语义盖掉。
        let hover = palette
            .selection_bg
            .blend(palette.text.opacity(theme::STATE_HOVER_ALPHA));
        let pressed = palette
            .selection_bg
            .blend(palette.text.opacity(theme::STATE_PRESSED_ALPHA));
        return MenuItemStyle {
            bg: Some(palette.selection_bg),
            text: palette.text,
            hover_bg: Some(hover),
            pressed_bg: Some(pressed),
        };
    }
    MenuItemStyle {
        bg: None,
        text: palette.text,
        hover_bg: Some(palette.surface_hover),
        pressed_bg: Some(palette.surface_active),
    }
}

/// 菜单项外壳：`menu_item_shell(id, state, &palette).child(...)`，
/// 调用方组装图标 / 标签 / 快捷键并挂 `.on_click(...)`。
pub fn menu_item_shell(
    id: impl Into<ElementId>,
    state: MenuItemState,
    palette: &FlintEditColors,
) -> Stateful<Div> {
    let style = menu_item_style(state, palette);
    let mut el = div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .h(px(MENU_ITEM_HEIGHT))
        .px_2()
        .rounded(px(theme::RADIUS_MD))
        .text_size(px(theme::ui_font_size()))
        .text_color(style.text)
        .when_some(style.bg, |d, bg| d.bg(bg))
        .when(!state.disabled, |d| d.cursor_pointer());
    if let Some(hover_bg) = style.hover_bg {
        el = el.hover(move |s| s.bg(hover_bg));
    }
    if let Some(pressed_bg) = style.pressed_bg {
        el = el.active(move |s| s.bg(pressed_bg));
    }
    el
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_item_style_states() {
        for palette in [FlintEditColors::darcula(), FlintEditColors::light()] {
            let idle = menu_item_style(MenuItemState::default(), &palette);
            assert_eq!(idle.bg, None);
            assert_eq!(idle.hover_bg, Some(palette.surface_hover));
            assert_eq!(idle.pressed_bg, Some(palette.surface_active));

            let selected = menu_item_style(
                MenuItemState {
                    selected: true,
                    ..Default::default()
                },
                &palette,
            );
            assert_eq!(selected.bg, Some(palette.selection_bg));
            // 选中悬停不得退回普通悬停底（选中语义不能被盖掉）。
            assert_ne!(selected.hover_bg, Some(palette.surface_hover));
            assert_ne!(selected.hover_bg, selected.bg);

            let danger = menu_item_style(
                MenuItemState {
                    danger: true,
                    ..Default::default()
                },
                &palette,
            );
            assert_eq!(danger.text, palette.danger);
            assert_eq!(danger.hover_bg, Some(palette.diff_del_bg));

            let disabled = menu_item_style(
                MenuItemState {
                    selected: true,
                    danger: true,
                    disabled: true,
                },
                &palette,
            );
            assert_eq!(disabled.text, palette.text_muted);
            assert_eq!(disabled.hover_bg, None);
        }
    }

    #[test]
    fn menu_item_renders_without_app() {
        let palette = FlintEditColors::light();
        let _ = menu_item_shell("m1", MenuItemState::default(), &palette).child("打开…");
        let _ = menu_item_shell(
            "m2",
            MenuItemState {
                selected: true,
                ..Default::default()
            },
            &palette,
        );
    }
}
