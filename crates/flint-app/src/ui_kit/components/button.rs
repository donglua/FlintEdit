//! 按钮原语（Phase 1）。
//!
//! 零业务依赖：只读 [`FlintEditColors`]，不 `use` 任何 `flint-core`
//! 或 Git 类型。返回 `Div`，由调用方在实体里链式挂
//! `.on_click(cx.listener(...))`——原语不发明回调类型。
//!
//! 四种变体：
//!
//! - `Primary`：主操作，实底 `accent` + 白字；
//! - `Secondary`：次要操作，`surface_input` 底 + 细边框；
//! - `Ghost`：工具栏/标题栏里的无边框按钮，悬停才现底色；
//! - `Danger`：危险操作，`danger` 色文字 + `diff_del_bg` 悬停底，
//!   不做实底红按钮（白字在 `#d1685f` 上对比度不足 AA）。

use crate::ui_kit::icons::{icon, FlintIconName};
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme::FlintEditColors;

/// 按钮变体。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ButtonVariant {
    /// 主操作。
    #[default]
    Primary,
    /// 次要操作。
    Secondary,
    /// 无边框（工具栏/标题栏）。
    Ghost,
    /// 危险操作（文字着色，不做实底）。
    Danger,
}

/// 按钮尺寸。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ButtonSize {
    /// 紧凑（行内操作、弹窗按钮）。
    #[default]
    Sm,
    /// 常规（对话框主按钮）。
    Md,
}

/// 变体映射出的纯样式（可单测，不依赖渲染）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ButtonStyle {
    /// 底色；`None` = 透明（Ghost）。
    pub bg: Option<Hsla>,
    /// 文字色。
    pub text: Hsla,
    /// 边框色；`None` = 无边框。
    pub border: Option<Hsla>,
    /// 悬停底色；`None` = 悬停不变（Primary 实底，Phase 2 再补亮度阶梯）。
    pub hover_bg: Option<Hsla>,
}

/// 变体 → 样式的纯函数：主题一改，只改这里，所有按钮同步。
pub fn style_for(variant: ButtonVariant, palette: &FlintEditColors) -> ButtonStyle {
    match variant {
        ButtonVariant::Primary => ButtonStyle {
            bg: Some(palette.accent),
            text: palette.accent_fg,
            border: None,
            hover_bg: None,
        },
        ButtonVariant::Secondary => ButtonStyle {
            bg: Some(palette.surface_input),
            text: palette.text,
            border: Some(palette.border),
            hover_bg: Some(palette.surface_hover),
        },
        ButtonVariant::Ghost => ButtonStyle {
            bg: None,
            text: palette.text,
            border: None,
            hover_bg: Some(palette.surface_hover),
        },
        ButtonVariant::Danger => ButtonStyle {
            bg: Some(palette.surface_input),
            text: palette.danger,
            border: Some(palette.border),
            hover_bg: Some(palette.diff_del_bg),
        },
    }
}

/// 按钮构造器（builder 风格，`render` 时一次性定型）。
pub struct FlintButton {
    label: SharedString,
    variant: ButtonVariant,
    size: ButtonSize,
    icon: Option<FlintIconName>,
    disabled: bool,
}

impl FlintButton {
    /// `FlintButton::new("提交").variant(ButtonVariant::Primary)`。
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            variant: ButtonVariant::default(),
            size: ButtonSize::default(),
            icon: None,
            disabled: false,
        }
    }

    /// 变体（默认 `Primary`）。
    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    /// 尺寸（默认 `Sm`）。
    pub fn size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    /// 文字前的图标（`FlintIcons` 选定的 44 个之一）。
    pub fn icon(mut self, name: FlintIconName) -> Self {
        self.icon = Some(name);
        self
    }

    /// 禁用态：文字走 `text_muted`，无悬停、无指针手型。
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// 渲染为 `Div`（调用方链式挂 `.on_click(...)`）。
    pub fn render(self, palette: &FlintEditColors) -> Div {
        let style = style_for(self.variant, palette);
        let mut button = div()
            .flex()
            .items_center()
            .justify_center()
            .gap_1()
            .rounded(px(crate::ui_kit::theme::RADIUS_MD));
        if let Some(bg) = style.bg {
            button = button.bg(bg);
        }
        if let Some(border) = style.border {
            button = button.border_1().border_color(border);
        }
        let text_color = if self.disabled {
            palette.text_muted
        } else {
            style.text
        };
        button = button.text_color(text_color);
        match self.size {
            ButtonSize::Sm => {
                button = button
                    .px_2()
                    .py_1()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()));
            }
            ButtonSize::Md => {
                button = button
                    .px_3()
                    .py_1()
                    .text_size(px(crate::ui_kit::theme::ui_font_size()));
            }
        }
        if !self.disabled {
            button = button.cursor_pointer();
            if let Some(hover_bg) = style.hover_bg {
                button = button.hover(move |s| s.bg(hover_bg));
            }
        }
        if let Some(name) = self.icon {
            button = button.child(icon(name));
        }
        button.child(self.label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn palette() -> FlintEditColors {
        FlintEditColors::darcula()
    }

    #[test]
    fn button_style_mapping_follows_theme() {
        let palette = palette();
        let primary = style_for(ButtonVariant::Primary, &palette);
        assert_eq!(primary.bg, Some(palette.accent));
        assert_eq!(primary.text, palette.accent_fg);
        assert_eq!(primary.border, None);

        let secondary = style_for(ButtonVariant::Secondary, &palette);
        assert_eq!(secondary.bg, Some(palette.surface_input));
        assert_eq!(secondary.border, Some(palette.border));
        assert_eq!(secondary.hover_bg, Some(palette.surface_hover));

        let ghost = style_for(ButtonVariant::Ghost, &palette);
        assert_eq!(ghost.bg, None);
        assert_eq!(ghost.border, None);

        let danger = style_for(ButtonVariant::Danger, &palette);
        assert_eq!(danger.text, palette.danger);
        assert_eq!(danger.hover_bg, Some(palette.diff_del_bg));
    }

    #[test]
    fn button_renders_without_app() {
        // 构造即纯函数：不需要 App 上下文。
        let palette = palette();
        let _ = FlintButton::new("提交").render(&palette);
        let _ = FlintButton::new("删除")
            .variant(ButtonVariant::Danger)
            .size(ButtonSize::Md)
            .icon(FlintIconName::Trash)
            .render(&palette);
        let _ = FlintButton::new("已禁用")
            .variant(ButtonVariant::Ghost)
            .disabled(true)
            .render(&palette);
    }
}
