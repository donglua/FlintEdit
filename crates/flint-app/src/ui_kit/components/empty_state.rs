//! 空状态原语：居中图标、标题与辅助说明。
//!
//! 统一空白视图（文件空状态、Search 无仓库、Stash 空记录、Git Log 未选中/空历史）
//! 的视觉层级与留白，避免各面板自写散落的纯文本提示。图标圈
//! 用分组卡片表面（`surface_card` + `border_subtle` 描边），
//! 留白取间距阶梯大档（`SPACE_6`），见 `docs/DESIGN.md` §5/§8。

use crate::ui_kit::icons::{icon, FlintIconName};
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme::FlintEditColors;

/// 渲染居中空状态：`empty_state(FlintIconName::Clock, title, subtitle, &palette)`。
pub fn empty_state(
    icon_name: FlintIconName,
    title: impl Into<SharedString>,
    subtitle: impl Into<SharedString>,
    palette: &FlintEditColors,
) -> Div {
    let subtitle: SharedString = subtitle.into();
    div()
        .flex()
        .flex_col()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_3()
        .px_6()
        .py_6()
        .text_color(palette.text_muted)
        .child(
            div()
                .w(px(40.))
                .h(px(40.))
                .rounded_full()
                .bg(palette.surface_card)
                .border_1()
                .border_color(palette.border_subtle)
                .flex()
                .items_center()
                .justify_center()
                .child(icon(icon_name)),
        )
        .child(
            div()
                .text_size(px(crate::ui_kit::theme::ui_font_size_md()))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.text)
                .text_center()
                .child(title.into()),
        )
        .when(!subtitle.is_empty(), |d| {
            d.child(
                div()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(palette.text_muted)
                    .text_center()
                    .child(subtitle),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_state_renders_without_app() {
        let palette = FlintEditColors::darcula();
        let _ = empty_state(
            FlintIconName::Clock,
            "Select a commit",
            "Inspect its message and changed files here.",
            &palette,
        );
        let _ = empty_state(FlintIconName::Search, "暂无结果", "", &palette);
    }
}
