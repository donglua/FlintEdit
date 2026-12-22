//! 开关原语（MD3 Switch 桌面缩放档，docs/DESIGN.md §8）。
//!
//! 轨道 36×20px 全圆：开启 `accent` 底 + onPrimary 拇指，
//! 关闭 surfaceVariant 档底 + outline 描边 + `text_muted` 拇指。
//! 设置项整行可点、开关只作状态指示——调用方把点击挂在整行，
//! 本原语不持有状态、不发明回调类型。

use crate::ui_kit::prelude::*;
use crate::ui_kit::theme::FlintEditColors;

/// 轨道宽。
pub const SWITCH_TRACK_W: f32 = 36.;
/// 轨道高。
pub const SWITCH_TRACK_H: f32 = 20.;
/// 开启态拇指边长（关闭态小一档，与 MD3 一致）。
pub const SWITCH_THUMB_ON: f32 = 16.;
/// 关闭态拇指边长。
pub const SWITCH_THUMB_OFF: f32 = 12.;

/// 开关在开 / 关 / 禁用态下的纯样式（可单测）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SwitchStyle {
    pub track_bg: Hsla,
    pub track_border: Option<Hsla>,
    pub thumb_bg: Hsla,
    pub thumb_size: f32,
}

/// 根据开关态与禁用态推导样式（遵循 `docs/DESIGN.md` §4/§8）。
pub fn switch_style(on: bool, disabled: bool, palette: &FlintEditColors) -> SwitchStyle {
    if disabled {
        return SwitchStyle {
            track_bg: palette.surface_active,
            track_border: Some(palette.border_subtle),
            thumb_bg: palette.text_muted,
            thumb_size: if on {
                SWITCH_THUMB_ON
            } else {
                SWITCH_THUMB_OFF
            },
        };
    }
    if on {
        SwitchStyle {
            track_bg: palette.accent,
            track_border: None,
            thumb_bg: palette.accent_fg,
            thumb_size: SWITCH_THUMB_ON,
        }
    } else {
        SwitchStyle {
            track_bg: palette.surface_input,
            track_border: Some(palette.border),
            thumb_bg: palette.text_muted,
            thumb_size: SWITCH_THUMB_OFF,
        }
    }
}

/// 渲染开关：`switch(true, &palette)`。只作状态指示，
/// 点击由调用方挂在整行上。
pub fn switch(on: bool, palette: &FlintEditColors) -> Div {
    switch_disabled(on, false, palette)
}

/// 带禁用态的开关。
pub fn switch_disabled(on: bool, disabled: bool, palette: &FlintEditColors) -> Div {
    let style = switch_style(on, disabled, palette);
    let mut track = div()
        .w(px(SWITCH_TRACK_W))
        .h(px(SWITCH_TRACK_H))
        .flex()
        .items_center()
        .rounded_full()
        .bg(style.track_bg)
        .flex_shrink_0()
        .px(px(2.));
    if let Some(border) = style.track_border {
        track = track.border_1().border_color(border);
    }
    track = if on {
        track.justify_end()
    } else {
        track.justify_start()
    };
    track.child(
        div()
            .w(px(style.thumb_size))
            .h(px(style.thumb_size))
            .rounded_full()
            .bg(style.thumb_bg)
            .flex_shrink_0(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_style_follows_md3() {
        for palette in [FlintEditColors::darcula(), FlintEditColors::light()] {
            let on = switch_style(true, false, &palette);
            assert_eq!(on.track_bg, palette.accent);
            assert_eq!(on.thumb_bg, palette.accent_fg);
            assert_eq!(on.thumb_size, SWITCH_THUMB_ON);

            let off = switch_style(false, false, &palette);
            assert_eq!(off.track_bg, palette.surface_input);
            assert_eq!(off.track_border, Some(palette.border));
            assert_eq!(off.thumb_bg, palette.text_muted);
            assert!(off.thumb_size < on.thumb_size);

            let disabled = switch_style(true, true, &palette);
            assert_eq!(disabled.thumb_bg, palette.text_muted);
        }
    }

    #[test]
    fn switch_renders_without_app() {
        let palette = FlintEditColors::darcula();
        let _ = switch(true, &palette);
        let _ = switch(false, &palette);
        let _ = switch_disabled(true, true, &palette);
    }
}
