//! 按钮原语（Phase 1）。
//!
//! 零业务依赖：只读 [`FlintEditColors`]，不 `use` 任何 `flint-core`
//! 或 Git 类型。返回 `Div`，由调用方在实体里链式挂
//! `.on_click(cx.listener(...))`——原语不发明回调类型。
//!
//! 变体与 MD3 对应（docs/DESIGN.md §8）：
//!
//! - `Primary`（Filled）：主操作（对话框默认按钮），实底 `accent`（MD3 primary）+ `accent_fg`（onPrimary），
//!   悬停加深一阶；一个界面区域至多一个；
//! - `Tonal`：次要强调，secondaryContainer 底（`rail_active_bg`）+
//!   onSecondaryContainer 字（`rail_fg`），悬停/按下叠状态层预计算档；
//! - `Secondary`（Outlined）：次要操作（取消等），`surface_hover` 灰底 +
//!   `border_strong` 描边，悬停 `surface_active`；
//! - `Ghost`：工具栏/标题栏里的无边框按钮，悬停才现底色；
//! - `Danger`：危险操作（删除 / 丢弃），实底 `danger_bg`（MD3 error）+ `accent_fg`
//!   （深色浅红底深字、浅色深红底白字，均过 AA）。

use crate::ui_kit::components::tooltip::attach_tooltip;
use crate::ui_kit::icons::{icon, FlintIconName};
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme::FlintEditColors;

/// 按钮变体。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ButtonVariant {
    /// 主操作。
    #[default]
    Primary,
    /// 次要强调（MD3 Tonal）。
    Tonal,
    /// 次要操作（MD3 Outlined）。
    Secondary,
    /// 无边框（工具栏/标题栏）。
    Ghost,
    /// 危险操作（实底 `danger_bg` + `accent_fg`）。
    Danger,
}

/// 按钮尺寸。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ButtonSize {
    /// 超紧凑（行内操作、Hunk 工具栏、分组动作）。
    Xs,
    /// 紧凑（工具栏按钮、弹窗列表操作）。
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
    /// 悬停底色；`None` = 悬停不变。
    pub hover_bg: Option<Hsla>,
    /// 按下底色；`None` = 按下不变。比悬停再深一阶（或回到实底），
    /// 让「正在按」与「只是悬停」可区分。
    pub pressed_bg: Option<Hsla>,
}

/// 变体 → 样式的纯函数：主题一改，只改这里，所有按钮同步。
pub fn style_for(variant: ButtonVariant, palette: &FlintEditColors) -> ButtonStyle {
    match variant {
        ButtonVariant::Primary => ButtonStyle {
            bg: Some(palette.accent),
            text: palette.accent_fg,
            border: None,
            hover_bg: Some(palette.accent_hover),
            // 实底按钮按下回到实底色：悬停已加深，按下再深会与
            // 禁用灰底混淆，回落一阶反而有「压下去」的感觉。
            pressed_bg: Some(palette.accent),
        },
        ButtonVariant::Tonal => ButtonStyle {
            bg: Some(palette.rail_active_bg),
            text: palette.rail_fg,
            border: None,
            hover_bg: Some(palette.tonal_hover),
            pressed_bg: Some(palette.tonal_pressed),
        },
        ButtonVariant::Secondary => ButtonStyle {
            bg: Some(palette.surface_hover),
            text: palette.text,
            border: Some(palette.border_strong),
            hover_bg: Some(palette.surface_active),
            // 与 Primary / Danger 同理：悬停提亮至 surface_active，
            // 按下回落至 surface_hover，使「悬停」与「按下」可区分。
            pressed_bg: Some(palette.surface_hover),
        },
        ButtonVariant::Ghost => ButtonStyle {
            bg: None,
            text: palette.text,
            border: None,
            hover_bg: Some(palette.surface_hover),
            pressed_bg: Some(palette.surface_active),
        },
        ButtonVariant::Danger => ButtonStyle {
            bg: Some(palette.danger_bg),
            text: palette.accent_fg,
            border: None,
            hover_bg: Some(palette.danger_bg_hover),
            pressed_bg: Some(palette.danger_bg),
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
    active: bool,
    muted: bool,
    tooltip: Option<SharedString>,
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
            active: false,
            muted: false,
            tooltip: None,
        }
    }

    /// 纯图标按钮（无文案）。
    pub fn icon_only(name: FlintIconName) -> Self {
        Self::new("").icon(name)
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

    /// 切换型按钮的激活态：`selection_bg` 底 + `text` 正文色。
    pub fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    /// 弱化档（顶栏 / 面板头 Ghost 动作）：静止 `text_secondary`，
    /// 悬停 `surface_hover` 底 + `text`。悬停样式由原语统一设置，
    /// 调用方不得在 `render` 后再链 `.hover(...)`（GPUI 同一元素
    /// 只允许设置一次悬停样式，重复设置在 debug 构建下 panic）。
    pub fn muted(mut self, muted: bool) -> Self {
        self.muted = muted;
        self
    }

    /// 悬停提示文案。纯图标按钮必须给（无文案可读时这是唯一的
    /// 功能说明）；禁用态按钮给禁用理由，悬停即可见，不必在界面
    /// 上常驻解释行。文案拼装（带快捷键）见 `tooltip_label`。
    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    /// 渲染为 `Div`（调用方链式挂 `.on_click(...)`）。
    pub fn render(self, palette: &FlintEditColors) -> Div {
        let style = style_for(self.variant, palette);
        let icon_only = self.label.is_empty();
        let mut button = div()
            .flex()
            .items_center()
            .justify_center()
            .gap_1()
            .flex_shrink_0()
            .rounded_full();
        // 禁用态统一灰底，不保留主/危险实底，避免「看起来能点」。
        if self.disabled {
            button = button.bg(palette.surface_hover);
        } else if self.active
            && matches!(
                self.variant,
                ButtonVariant::Ghost | ButtonVariant::Secondary
            )
        {
            button = button.bg(palette.selection_bg);
        } else if let Some(bg) = style.bg {
            button = button.bg(bg);
        }
        if let Some(border) = style.border {
            button = button.border_1().border_color(border);
        }
        let text_color = if self.disabled {
            palette.text_muted
        } else if self.active
            && matches!(
                self.variant,
                ButtonVariant::Ghost | ButtonVariant::Secondary
            )
        {
            palette.text
        } else if self.muted {
            palette.text_secondary
        } else {
            style.text
        };
        // 弱化档悬停时文字提亮到正文色，其余档位悬停不换字色。
        let hover_text_color = if self.muted && !self.active {
            palette.text
        } else {
            text_color
        };
        button = button.text_color(text_color);
        match self.size {
            ButtonSize::Xs => {
                button = button
                    .h(px(20.))
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()));
                button = if icon_only {
                    button.w(px(22.))
                } else {
                    button.px_2()
                };
            }
            ButtonSize::Sm => {
                button = button
                    .h(px(24.))
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()));
                button = if icon_only {
                    button.w(px(26.))
                } else {
                    button.px_2p5()
                };
            }
            // 对话框按钮：28px 高、最小宽 76px（短标签也不显局促），
            // 半粗字重标出默认/危险动作，与 macOS 告警框一致。
            ButtonSize::Md => {
                button = button
                    .h(px(28.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(crate::ui_kit::theme::ui_font_size()));
                button = if icon_only {
                    button.w(px(28.))
                } else {
                    button.min_w(px(76.)).px_4()
                };
            }
        }
        if !self.disabled {
            button = button.cursor_pointer();
            let hover_bg = if self.active
                && matches!(
                    self.variant,
                    ButtonVariant::Ghost | ButtonVariant::Secondary
                ) {
                Some(palette.surface_active)
            } else {
                style.hover_bg
            };
            if let Some(hover_bg) = hover_bg {
                button = button.hover(move |s| s.bg(hover_bg).text_color(hover_text_color));
            }
        }
        if let Some(name) = self.icon {
            button = button.child(icon(name));
        }
        if !icon_only {
            button = button.child(self.label);
        }
        if let Some(text) = self.tooltip {
            button = attach_tooltip(button, text);
        }
        button
    }

    /// 渲染为可聚焦的 `Stateful<Div>`：在 [`Self::render`] 之上加
    /// 按下态与键盘焦点环，并成为 Tab 停靠点（Enter / Space 由
    /// GPUI 合成键盘点击，调用方的 `on_click` 照常触发）。
    ///
    /// 焦点句柄按 `id` 存入窗口 keyed state，跨帧稳定；`id` 必须
    /// 在同一父级内唯一（与元素 id 同一要求）。禁用态不进 Tab
    /// 顺序，也不画按下态。需要键盘可达的表面（对话框按钮、
    /// Commit、顶栏动作）用本方法；列表行内的小按钮仍用
    /// [`Self::render`]，避免 Tab 顺序被行内动作淹没。
    pub fn render_stateful(
        self,
        id: impl Into<ElementId>,
        palette: &FlintEditColors,
        window: &mut Window,
        cx: &mut App,
    ) -> Stateful<Div> {
        let disabled = self.disabled;
        let style = style_for(self.variant, palette);
        let id = id.into();
        let mut button = self.render(palette).id(id.clone());
        if disabled {
            return button;
        }
        if let Some(pressed_bg) = style.pressed_bg {
            button = button.active(move |s| s.bg(pressed_bg));
        }
        let ring = crate::ui_kit::theme::focus_ring(palette);
        button = button.focus_visible(move |s| s.shadow(ring));
        // Tab 停靠必须落在句柄本体上：`FocusHandle` 默认
        // tab_stop 为 false，而 `Div::tab_index` 只在元素自建
        // 句柄时才把 tab_stop 传播过去；这里的句柄是显式
        // track_focus 传入的，不打开它，按钮永远不在 Tab
        // 顺序里（删除/回滚确认框曾因此四个按钮全部键盘
        // 不可达）。
        let focus = window
            .use_keyed_state(id, cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone()
            .tab_stop(true);
        button
            .track_focus(&focus)
            .tab_index(0)
            .capture_key_down(|event, window, _| {
                // 打开对话框的那次按键可能还按着：其重复 keydown
                // （is_held）会武装已获焦按钮的键盘点击，松手即
                // 误触发。与 gpui-component 的 DialogButton 同款
                // 守卫：重复事件直接 prevent_default，不让它落到
                // 按钮的键盘点击合成上。
                if event.is_held && matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    window.prevent_default();
                }
            })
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
        assert_eq!(primary.hover_bg, Some(palette.accent_hover));
        assert_eq!(primary.pressed_bg, Some(palette.accent));

        let tonal = style_for(ButtonVariant::Tonal, &palette);
        assert_eq!(tonal.bg, Some(palette.rail_active_bg));
        assert_eq!(tonal.text, palette.rail_fg);
        assert_eq!(tonal.border, None);
        assert_eq!(tonal.hover_bg, Some(palette.tonal_hover));
        assert_eq!(tonal.pressed_bg, Some(palette.tonal_pressed));

        let secondary = style_for(ButtonVariant::Secondary, &palette);
        assert_eq!(secondary.bg, Some(palette.surface_hover));
        assert_eq!(secondary.border, Some(palette.border_strong));
        assert_eq!(secondary.hover_bg, Some(palette.surface_active));
        assert_eq!(secondary.pressed_bg, Some(palette.surface_hover));

        let ghost = style_for(ButtonVariant::Ghost, &palette);
        assert_eq!(ghost.bg, None);
        assert_eq!(ghost.border, None);
        assert_eq!(ghost.hover_bg, Some(palette.surface_hover));
        assert_eq!(ghost.pressed_bg, Some(palette.surface_active));

        let danger = style_for(ButtonVariant::Danger, &palette);
        assert_eq!(danger.bg, Some(palette.danger_bg));
        assert_eq!(danger.text, palette.accent_fg);
        assert_eq!(danger.hover_bg, Some(palette.danger_bg_hover));
        assert_eq!(danger.pressed_bg, Some(palette.danger_bg));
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
        // 弱化档：静止次级文字、悬停提亮，悬停样式只由原语设置一次。
        let _ = FlintButton::icon_only(FlintIconName::Search)
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Md)
            .muted(true)
            .render(&palette);
        let _ = FlintButton::new("分段")
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Xs)
            .active(true)
            .render(&palette);
        let _ = FlintButton::icon_only(FlintIconName::Search)
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Md)
            .render(&palette);
        // 带 Tooltip 的图标按钮与禁用按钮同样纯构造。
        let _ = FlintButton::icon_only(FlintIconName::Search)
            .variant(ButtonVariant::Ghost)
            .tooltip("Find in Files  Ctrl+Shift+F")
            .render(&palette);
        let _ = FlintButton::new("Pull")
            .variant(ButtonVariant::Tonal)
            .render(&palette);
        let _ = FlintButton::new("Commit")
            .disabled(true)
            .tooltip("No staged changes")
            .render(&palette);
    }
}
