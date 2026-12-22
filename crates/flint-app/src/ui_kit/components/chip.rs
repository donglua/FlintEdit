//! 芯片原语（MD3 Chip 桌面档，docs/DESIGN.md §8）。
//!
//! 24px 高、`RADIUS_MD`、左右内边距 8px。两种语义：
//! - Assist：触发一个动作（未选中描边形态）；
//! - Filter：开关一个过滤条件，选中用 secondaryContainer
//!   底 + 勾选图标（语义不只靠颜色，§9），未选中描边形态。
//!
//! 只读引用徽标 / 分支胶囊仍走 `pill` 原语，不混用本原语。
//! 行为由调用方链式挂 `.on_click(...)`，原语不持有状态。

use crate::ui_kit::icons::{icon, FlintIconName};
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme::{self, FlintEditColors};

/// 芯片高（§5 密度表）。
pub const CHIP_HEIGHT: f32 = 24.;

/// 芯片语义（调用方按语义选，不按颜色选）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChipKind {
    /// 触发动作。
    #[default]
    Assist,
    /// 开关过滤条件（选中带勾选图标）。
    Filter,
}

/// 芯片在选中 / 禁用态下的纯样式（可单测）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChipStyle {
    pub bg: Option<Hsla>,
    pub border: Hsla,
    pub text: Hsla,
    pub hover_bg: Option<Hsla>,
    pub pressed_bg: Option<Hsla>,
    /// Filter 选中时显示勾选图标。
    pub show_check: bool,
}

/// 根据语义与状态推导样式（遵循 `docs/DESIGN.md` §4/§8）。
pub fn chip_style(
    kind: ChipKind,
    selected: bool,
    disabled: bool,
    palette: &FlintEditColors,
) -> ChipStyle {
    if disabled {
        return ChipStyle {
            bg: None,
            border: palette.border_subtle,
            text: palette.text_muted,
            hover_bg: None,
            pressed_bg: None,
            show_check: kind == ChipKind::Filter && selected,
        };
    }
    if kind == ChipKind::Filter && selected {
        // secondaryContainer 档：悬停 / 按下叠状态层预计算档，
        // 与 Tonal 按钮同一套（tonal_hover / tonal_pressed）。
        ChipStyle {
            bg: Some(palette.rail_active_bg),
            border: palette.rail_active_bg,
            text: palette.rail_fg,
            hover_bg: Some(palette.tonal_hover),
            pressed_bg: Some(palette.tonal_pressed),
            show_check: true,
        }
    } else {
        ChipStyle {
            bg: None,
            border: palette.border_subtle,
            text: palette.text,
            hover_bg: Some(palette.surface_hover),
            pressed_bg: Some(palette.surface_active),
            show_check: false,
        }
    }
}

/// 渲染芯片：`chip(id, "Aa", ChipKind::Filter, active, &palette)`，
/// 调用方链式挂 `.on_click(...)`。
pub fn chip(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: ChipKind,
    selected: bool,
    palette: &FlintEditColors,
) -> Stateful<Div> {
    chip_disabled(id, label, kind, selected, false, palette)
}

/// 带禁用态的芯片（无悬停、无手型，§4）。
pub fn chip_disabled(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: ChipKind,
    selected: bool,
    disabled: bool,
    palette: &FlintEditColors,
) -> Stateful<Div> {
    let style = chip_style(kind, selected, disabled, palette);
    let mut el = div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap_1()
        .h(px(CHIP_HEIGHT))
        .px(px(theme::SPACE_2))
        .rounded(px(theme::RADIUS_MD))
        .border_1()
        .border_color(style.border)
        .flex_shrink_0()
        .whitespace_nowrap()
        .text_size(px(theme::ui_font_size_xs()))
        .text_color(style.text)
        .when_some(style.bg, |d, bg| d.bg(bg))
        .when(!disabled, |d| d.cursor_pointer());
    if let Some(hover_bg) = style.hover_bg {
        el = el.hover(move |s| s.bg(hover_bg));
    }
    if let Some(pressed_bg) = style.pressed_bg {
        el = el.active(move |s| s.bg(pressed_bg));
    }
    if style.show_check {
        el = el.child(
            icon(FlintIconName::Check)
                .text_color(style.text)
                .size(px(theme::ICON_SM)),
        );
    }
    el.child(label.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chip_style_filter_selected_vs_idle() {
        for palette in [FlintEditColors::darcula(), FlintEditColors::light()] {
            let selected = chip_style(ChipKind::Filter, true, false, &palette);
            assert_eq!(selected.bg, Some(palette.rail_active_bg));
            assert_eq!(selected.hover_bg, Some(palette.tonal_hover));
            assert_eq!(selected.pressed_bg, Some(palette.tonal_pressed));
            assert_eq!(selected.text, palette.rail_fg);
            assert!(selected.show_check);

            let idle = chip_style(ChipKind::Filter, false, false, &palette);
            assert_eq!(idle.bg, None);
            assert_eq!(idle.border, palette.border_subtle);
            assert_eq!(idle.hover_bg, Some(palette.surface_hover));
            assert!(!idle.show_check);

            // Assist 不因 selected 换选中底、不带勾。
            let assist = chip_style(ChipKind::Assist, true, false, &palette);
            assert_eq!(assist.bg, None);
            assert!(!assist.show_check);

            let disabled = chip_style(ChipKind::Filter, true, true, &palette);
            assert_eq!(disabled.text, palette.text_muted);
            assert_eq!(disabled.hover_bg, None);
            assert!(disabled.show_check);
        }
    }

    #[test]
    fn chip_renders_without_app() {
        let palette = FlintEditColors::darcula();
        let _ = chip("c1", "Aa", ChipKind::Filter, true, &palette);
        let _ = chip("c2", "Aa", ChipKind::Filter, false, &palette);
        let _ = chip_disabled("c3", "x", ChipKind::Assist, false, true, &palette);
    }
}
