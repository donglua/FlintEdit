//! 设置面板与应用级设置持久化（Phase 4）。
//!
//! 设置只有三项，全部是已存在的概念，不发明配置项：
//!
//! - 主题偏好（`ThemePreference`，默认跟随系统——用户 2026-12-11 决定）；
//! - 界面字号（`font_size_px`，默认 13px）；
//! - 编辑器等宽字号（`mono_font_size_px`，默认 13px）。
//!
//! 持久化：`app_data_dir()/settings.json`（与会话存储同一目录，
//! macOS `~/Library/Application Support/FlintEdit`，Linux
//! `~/.local/share/flintedit`）。文件缺失、损坏或字段非法时整份
//! 回落到默认值，绝不 panic——设置文件坏了不能导致应用起不来。
//!
//! 面板是左栏 Dock 面板（与 Stash 同组，惰性构造），改动即保存、
//! 即生效：主题变更发 `SettingsEvent::ThemeChanged`，由 `Workbench`
//! 接住后调 `install_with_preference` + 重订阅系统外观；字号变更
//! 发 `SettingsEvent::FontSizeChanged`，由 `Workbench` 经
//! `theme::set_font_sizes` + `apply_preference` 重应用主题。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::ui_kit::app_data_dir;
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme::{self, ThemePreference};

/// 界面字号范围（px）：小于 11 读着费劲，大于 18 会撑坏 40px TabBar 与面板头。
pub const UI_FONT_SIZE_MIN: f32 = 11.0;
pub const UI_FONT_SIZE_MAX: f32 = 18.0;
/// 编辑器等宽字号范围（px）：编辑器行高随字号走，上限放宽到 20。
pub const MONO_FONT_SIZE_MIN: f32 = 11.0;
pub const MONO_FONT_SIZE_MAX: f32 = 20.0;

fn default_font_size() -> f32 {
    13.0
}

/// 应用级设置（可序列化，见 [`AppSettings::load`] / [`AppSettings::save`]）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppSettings {
    /// 主题偏好；缺失时默认跟随系统。
    #[serde(default)]
    pub theme: ThemePreference,
    /// 界面字号 px；缺失时默认 13。
    #[serde(default = "default_font_size")]
    pub font_size_px: f32,
    /// 编辑器等宽字号 px；缺失时默认 13。
    #[serde(default = "default_font_size")]
    pub mono_font_size_px: f32,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: ThemePreference::System,
            font_size_px: 13.0,
            mono_font_size_px: 13.0,
        }
    }
}

impl AppSettings {
    /// 设置文件路径：`app_data_dir()/settings.json`。
    pub fn path() -> PathBuf {
        app_data_dir().join("settings.json")
    }

    /// 把字号夹取到合法范围（解析后调用；主题偏好本身只有三档，无需夹取）。
    pub fn clamp_font_sizes(&mut self) {
        self.font_size_px = self
            .font_size_px
            .clamp(UI_FONT_SIZE_MIN, UI_FONT_SIZE_MAX);
        self.mono_font_size_px = self
            .mono_font_size_px
            .clamp(MONO_FONT_SIZE_MIN, MONO_FONT_SIZE_MAX);
    }

    /// 从 JSON 文本解析；任何错误（非法 JSON、未知主题字面量、类型不对）
    /// 都回落到默认值，不 panic、不返回错误——调用方不该为一份设置文件
    /// 写三路错误处理。
    pub fn from_json(text: &str) -> Self {
        serde_json::from_str::<Self>(text)
            .map(|mut settings| {
                settings.clamp_font_sizes();
                settings
            })
            .unwrap_or_default()
    }

    /// 读盘；文件不存在或读失败时返回默认值。
    pub fn load() -> Self {
        std::fs::read_to_string(Self::path())
            .map(|text| Self::from_json(&text))
            .unwrap_or_default()
    }

    /// 写盘（父目录不存在时先建）。调用方忽略错误即可：设置丢了只是
    /// 下次启动回默认，不值得为此弹错。
    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(path, text)
    }
}

/// 设置面板发出的变更事件（`Workbench` 订阅后应用 + 重订阅外观）。
#[derive(Debug, Clone)]
pub enum SettingsEvent {
    /// 主题偏好变更。
    ThemeChanged(ThemePreference),
    /// 字号变更（界面 / 编辑器等宽）。
    FontSizeChanged { ui: f32, mono: f32 },
}

/// 设置面板（左栏 Dock 面板，与 Stash 同组惰性构造）。
pub struct SettingsPanel {
    pub focus: Option<FocusHandle>,
    settings: AppSettings,
}

impl SettingsPanel {
    /// 用已加载的设置构造（`Workbench::ensure_settings_panel` 负责读盘）。
    pub fn new(settings: AppSettings, cx: &mut Context<Self>) -> Self {
        Self {
            focus: Some(cx.focus_handle()),
            settings,
        }
    }

    /// 当前设置快照（`Workbench` 应用变更后如需读取用）。
    pub fn settings(&self) -> &AppSettings {
        &self.settings
    }

    /// 主题选项行：6px 实心圆点 + 名称；选中时圆点为强调色。
    fn theme_row(
        &self,
        pref: ThemePreference,
        label: &str,
        colors: &theme::FlintEditColors,
        cx: &mut Context<Self>,
    ) -> Div {
        let selected = self.settings.theme == pref;
        div()
            .id(ElementId::Name(SharedString::from(format!(
                "settings-theme-{}",
                pref.as_str()
            ))))
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .cursor_pointer()
            .text_sm()
            .text_color(if selected {
                colors.text
            } else {
                colors.text_muted
            })
            .hover(|s| s.bg(colors.surface_hover))
            .child(
                div()
                    .w(px(6.))
                    .h(px(6.))
                    .rounded_full()
                    .flex_shrink_0()
                    .bg(if selected {
                        colors.accent
                    } else {
                        colors.border
                    }),
            )
            .child(SharedString::from(label.to_string()))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.settings.theme = pref;
                let _ = this.settings.save();
                cx.emit(SettingsEvent::ThemeChanged(pref));
                cx.notify();
            }))
    }

    /// 字号步进器行：标签 + [−] 数值 [+]，步长 1px，夹取到合法范围。
    fn font_stepper(
        &self,
        label: &str,
        current: f32,
        is_mono: bool,
        colors: &theme::FlintEditColors,
        cx: &mut Context<Self>,
    ) -> Div {
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .px_2()
            .py_1()
            .text_sm()
            .text_color(colors.text)
            .child(SharedString::from(label.to_string()))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id(ElementId::Name(SharedString::from(format!(
                                "settings-font-{}-minus",
                                if is_mono { "mono" } else { "ui" }
                            ))))
                            .px_2()
                            .rounded_sm()
                            .cursor_pointer()
                            .bg(colors.surface_hover)
                            .text_color(colors.text_muted)
                            .child("−")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.step_font_size(is_mono, -1.0, cx);
                            })),
                    )
                    .child(
                        div()
                            .w(px(28.))
                            .flex()
                            .justify_center()
                            .text_sm()
                            .text_color(colors.text)
                            .child(SharedString::from(format!("{current:.0}"))),
                    )
                    .child(
                        div()
                            .id(ElementId::Name(SharedString::from(format!(
                                "settings-font-{}-plus",
                                if is_mono { "mono" } else { "ui" }
                            ))))
                            .px_2()
                            .rounded_sm()
                            .cursor_pointer()
                            .bg(colors.surface_hover)
                            .text_color(colors.text_muted)
                            .child("+")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.step_font_size(is_mono, 1.0, cx);
                            })),
                    ),
            )
    }

    /// 字号步进（`delta` 为 ±1）：夹取、保存、发事件。
    fn step_font_size(&mut self, is_mono: bool, delta: f32, cx: &mut Context<Self>) {
        if is_mono {
            self.settings.mono_font_size_px =
                (self.settings.mono_font_size_px + delta).clamp(MONO_FONT_SIZE_MIN, MONO_FONT_SIZE_MAX);
        } else {
            self.settings.font_size_px =
                (self.settings.font_size_px + delta).clamp(UI_FONT_SIZE_MIN, UI_FONT_SIZE_MAX);
        }
        let _ = self.settings.save();
        cx.emit(SettingsEvent::FontSizeChanged {
            ui: self.settings.font_size_px,
            mono: self.settings.mono_font_size_px,
        });
        cx.notify();
    }

    /// 小节标题（12px 次要文字，全大写不是必须的，这里只做视觉分区）。
    fn section_title(label: &str, colors: &theme::FlintEditColors) -> Div {
        div()
            .px_2()
            .pt_2()
            .pb_1()
            .text_xs()
            .text_color(colors.text_muted)
            .child(SharedString::from(label.to_string()))
    }
}

impl Render for SettingsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);
        let settings = self.settings.clone();
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(colors.sidebar_bg)
            .child(panel_header("设置", vec![], &colors))
            .child(Self::section_title("主题", &colors))
            .child(self.theme_row(ThemePreference::System, "跟随系统", &colors, cx))
            .child(self.theme_row(ThemePreference::Dark, "深色", &colors, cx))
            .child(self.theme_row(ThemePreference::Light, "浅色", &colors, cx))
            .child(Self::section_title("字号", &colors))
            .child(self.font_stepper(
                "界面字号",
                settings.font_size_px,
                false,
                &colors,
                cx,
            ))
            .child(self.font_stepper(
                "编辑器字号",
                settings.mono_font_size_px,
                true,
                &colors,
                cx,
            ))
            .child(div().flex_1())
            .child(
                div()
                    .px_2()
                    .py_2()
                    .text_xs()
                    .text_color(colors.text_muted)
                    .child(SharedString::from(format!(
                        "设置保存在 {}",
                        AppSettings::path().display()
                    ))),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_default_is_system_theme_and_13px_fonts() {
        let settings = AppSettings::default();
        assert_eq!(settings.theme, ThemePreference::System);
        assert_eq!(settings.font_size_px, 13.0);
        assert_eq!(settings.mono_font_size_px, 13.0);
    }

    #[test]
    fn settings_json_roundtrip_preserves_all_fields() {
        let settings = AppSettings {
            theme: ThemePreference::Light,
            font_size_px: 15.0,
            mono_font_size_px: 14.0,
        };
        let text = serde_json::to_string(&settings).expect("设置应可序列化");
        let back = AppSettings::from_json(&text);
        assert_eq!(back, settings);
    }

    #[test]
    fn settings_unknown_theme_falls_back_to_default() {
        // 未知主题字面量（手改文件写错）不能让整份设置解析失败后静默
        // 丢掉字号：这里整份回默认是刻意的设计（见 `from_json` 注释）。
        let back = AppSettings::from_json(
            r#"{"theme": "neon", "font_size_px": 15.0, "mono_font_size_px": 14.0}"#,
        );
        assert_eq!(back, AppSettings::default());
    }

    #[test]
    fn settings_garbage_json_falls_back_to_default() {
        assert_eq!(AppSettings::from_json("not json"), AppSettings::default());
        assert_eq!(AppSettings::from_json(""), AppSettings::default());
    }

    #[test]
    fn settings_font_sizes_are_clamped_on_parse() {
        let back = AppSettings::from_json(
            r#"{"theme": "dark", "font_size_px": 99.0, "mono_font_size_px": 1.0}"#,
        );
        assert_eq!(back.font_size_px, UI_FONT_SIZE_MAX);
        assert_eq!(back.mono_font_size_px, MONO_FONT_SIZE_MIN);
    }

    #[test]
    fn settings_path_is_settings_json_under_app_data_dir() {
        let path = AppSettings::path();
        assert_eq!(path.file_name().and_then(|n| n.to_str()), Some("settings.json"));
        assert!(path.starts_with(app_data_dir()), "设置应在应用数据目录下");
    }
}
