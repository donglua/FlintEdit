//! 分组卡片与分类导航原语（`docs/DESIGN.md` §1/§8）。
//!
//! 「左分类导航 + 右卡片分组」是设置类界面的统一形态：右栏每个
//! 小节是一张 [`group_card`]（`surface_card` 底 + `RADIUS_LG`（MD3 卡片 12px）
//! 大圆角 + `border_subtle` 描边 + `SPACE_4` 内边距），左栏分类
//! 用 [`nav_item`]（选中 secondaryContainer pill 全圆角 +
//! 半粗）。卡片与导航的样式只在这里定义，业务界面只组装内容、
//! 挂点击行为，不自写卡片底色与圆角。
//!
//! 零业务依赖：只读 [`FlintEditColors`]，不 `use` 任何
//! `flint-core` 或 Git 类型。返回 `Div`，行为由调用方链式挂接。

use crate::ui_kit::prelude::*;
use crate::ui_kit::theme::{self, FlintEditColors};

/// 分组卡片的纯样式（可单测，不依赖渲染）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GroupCardStyle {
    /// 卡片底色（压在浮层 / 面板之上的分组表面）。
    pub bg: Hsla,
    /// 卡片描边。
    pub border: Hsla,
    /// 卡片圆角（浮层级大圆角，内层控件用 `RADIUS_MD`）。
    pub radius: f32,
    /// 卡片统一内边距。
    pub padding: f32,
}

/// 分组卡片样式：主题一改，只改这里，所有卡片同步。
pub fn group_card_style(palette: &FlintEditColors) -> GroupCardStyle {
    GroupCardStyle {
        bg: palette.surface_card,
        border: palette.border_subtle,
        radius: theme::RADIUS_LG,
        padding: theme::SPACE_4,
    }
}

/// 分组卡片：`group_card(vec![...], &palette)`。
///
/// 纵向排列子元素、间距 `SPACE_2`；小节标题用
/// [`card_section_title`]，选项行由调用方给出（行内边距与
/// 悬停底遵循 `docs/DESIGN.md` §4/§5）。
pub fn group_card(children: Vec<AnyElement>, palette: &FlintEditColors) -> Div {
    let style = group_card_style(palette);
    let mut card = div()
        .flex()
        .flex_col()
        .gap_2()
        .p(px(style.padding))
        .rounded(px(style.radius))
        .border_1()
        .border_color(style.border)
        .bg(style.bg);
    for child in children {
        card = card.child(child);
    }
    card
}

/// 卡片小节标题：界面字号、半粗、正文色。
///
/// 标题与首行内容之间由卡片的纵向间距分隔，标题自身不带
/// 内边距，与卡片内边距对齐。
pub fn card_section_title(label: impl Into<SharedString>, palette: &FlintEditColors) -> Div {
    div()
        .text_size(px(theme::ui_font_size()))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette.text)
        .child(label.into())
}

/// 分类导航项的纯样式（可单测，不依赖渲染）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NavItemStyle {
    /// 底色；`None` = 透明（未选中，悬停才现 `surface_hover`）。
    pub bg: Option<Hsla>,
    /// 文字色。
    pub text: Hsla,
    /// 字重（选中半粗，未选中常规）。
    pub weight: FontWeight,
    /// 圆角。
    pub radius: f32,
}

/// 导航项样式：MD3 选中 pill（secondaryContainer 底 + 全圆角，
/// 与 NavRail 激活项同一语义，不用 primaryContainer 内容选中色）。
pub fn nav_item_style(selected: bool, palette: &FlintEditColors) -> NavItemStyle {
    if selected {
        // MD3 Navigation Drawer 选中 pill：secondaryContainer 底
        // （复用 rail_active_bg token）+ 全圆角。
        NavItemStyle {
            bg: Some(palette.rail_active_bg),
            text: palette.rail_fg,
            weight: FontWeight::SEMIBOLD,
            radius: 999.,
        }
    } else {
        NavItemStyle {
            bg: None,
            text: palette.text_secondary,
            weight: FontWeight::NORMAL,
            radius: 999.,
        }
    }
}

/// 分类导航项：`nav_item(id, "外观", selected, &palette)`，调用方
/// 链式挂 `.id(...)` 与 `.on_click(...)`。
pub fn nav_item(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    palette: &FlintEditColors,
) -> Stateful<Div> {
    let style = nav_item_style(selected, palette);
    div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .px(px(theme::SPACE_3))
        .py(px(theme::SPACE_2))
        .rounded(px(style.radius))
        .cursor_pointer()
        .text_size(px(theme::ui_font_size()))
        .font_weight(style.weight)
        .text_color(style.text)
        .when_some(style.bg, |d, bg| d.bg(bg))
        .when(!selected, |d| {
            d.hover(|s| s.bg(palette.surface_hover))
                .active(|s| s.bg(palette.surface_active))
        })
        .child(label.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_card_style_uses_card_surface_and_large_radius() {
        for palette in [FlintEditColors::darcula(), FlintEditColors::light()] {
            let style = group_card_style(&palette);
            assert_eq!(style.bg, palette.surface_card);
            assert_eq!(style.border, palette.border_subtle);
            assert_eq!(style.radius, theme::RADIUS_LG);
            assert_eq!(style.padding, theme::SPACE_4);
            // 卡片底必须与浮层底可辨（压在浮层上不融成一片）。
            assert_ne!(style.bg, palette.surface_overlay);
        }
    }

    #[test]
    fn nav_item_style_selected_vs_idle() {
        let palette = FlintEditColors::darcula();
        let selected = nav_item_style(true, &palette);
        assert_eq!(selected.bg, Some(palette.rail_active_bg));
        assert_eq!(selected.text, palette.rail_fg);
        assert_eq!(selected.weight, FontWeight::SEMIBOLD);
        assert_eq!(selected.radius, 999.);

        let idle = nav_item_style(false, &palette);
        assert_eq!(idle.bg, None);
        assert_eq!(idle.text, palette.text_secondary);
        assert_eq!(idle.weight, FontWeight::NORMAL);
    }

    #[test]
    fn card_primitives_render_without_app() {
        let palette = FlintEditColors::light();
        let _ = group_card(
            vec![card_section_title("主题", &palette).into_any_element()],
            &palette,
        );
        let _ = nav_item("nav-appearance", "外观", true, &palette);
        let _ = nav_item("nav-git", "Git", false, &palette);
    }
}
