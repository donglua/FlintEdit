//! 设置模态窗与应用级设置持久化（Phase 4 最初落地为左栏 Dock 面板，
//! 2026-12-11 改为模态窗交互——见 RFC 附录 E）。
//!
//! 设置只有四项，全部是已存在的概念，不发明配置项：
//!
//! - 主题偏好（`ThemePreference`，默认跟随系统，2026-12-11 定稿）；
//! - 界面字号（`font_size_px`，默认 13px）；
//! - 编辑器等宽字号（`mono_font_size_px`，默认 13px）；
//! - Pull 策略（`PullStrategy`，默认 Merge，2026-12-12 定稿）。
//!
//! 持久化：`app_data_dir()/settings.json`（与会话存储同一目录，
//! macOS `~/Library/Application Support/FlintEdit`，Linux
//! `~/.local/share/flintedit`）。文件缺失、损坏或字段非法时整份
//! 回落到默认值，绝不 panic——设置文件坏了不能导致应用起不来。
//!
//! 模态窗为左分类导航 + 右卡片分组形态（外观：主题与字号；
//! Git：Pull 策略），卡片与导航样式走 `ui_kit` 的 `group_card`
//! / `nav_item` 原语，规范见 `docs/DESIGN.md` §8。
//!
//! 模态窗用已有的 `OverlayCard`（`BoxShadow` 投影）与 BranchPopover
//! 同一套焦点往返写法：打开时记住焦点，关闭时还回去。改动即保存、
//! 即生效：主题变更发 `SettingsEvent::ThemeChanged`，由 `Workbench`
//! 接住后调 `install_with_preference` + 重订阅系统外观；字号变更
//! 发 `SettingsEvent::FontSizeChanged`，由 `Workbench` 经
//! `theme::set_font_sizes` + `apply_preference` 重应用主题。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use flint_core::git::push::PullStrategy;

use crate::ui_kit::app_data_dir;
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme::{self, ThemePreference};

/// 设置模态宽度（px）：左分类导航 + 右卡片分组需要比列表型
/// 弹窗（`dialog_shell::DIALOG_WIDTH` 560px）更宽，见
/// `docs/DESIGN.md` §8。
pub const SETTINGS_WIDTH: f32 = 720.0;
/// 设置模态左栏分类导航宽度（px）。
pub const SETTINGS_NAV_WIDTH: f32 = 180.0;

/// 界面字号范围（px）：小于 11 读着费劲，大于 18 会撑坏 40px TabBar 与面板头。
pub const UI_FONT_SIZE_MIN: f32 = 11.0;
pub const UI_FONT_SIZE_MAX: f32 = 18.0;
/// 编辑器等宽字号范围（px）：编辑器行高随字号走，上限放宽到 20。
pub const MONO_FONT_SIZE_MIN: f32 = 11.0;
pub const MONO_FONT_SIZE_MAX: f32 = 20.0;

fn default_font_size() -> f32 {
    13.0
}

fn default_mono_font_size() -> f32 {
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
    /// 编辑器等宽字号 px；缺失时默认 13。已保存的值原样保留。
    #[serde(default = "default_mono_font_size")]
    pub mono_font_size_px: f32,
    /// Pull 分叉时的整合策略；缺失时默认 Merge。
    #[serde(default)]
    pub pull_strategy: PullStrategy,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: ThemePreference::System,
            font_size_px: 13.0,
            mono_font_size_px: 13.0,
            pull_strategy: PullStrategy::Merge,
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
        self.font_size_px = self.font_size_px.clamp(UI_FONT_SIZE_MIN, UI_FONT_SIZE_MAX);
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

/// 设置模态窗发出的变更事件（`Workbench` 订阅后应用 + 重订阅外观）。
#[derive(Debug, Clone)]
pub enum SettingsEvent {
    /// 主题偏好变更。
    ThemeChanged(ThemePreference),
    /// 字号变更（界面 / 编辑器等宽）。
    FontSizeChanged { ui: f32, mono: f32 },
}

// Phase 4 漏掉了这个实现（全仓其它发事件的实体都有）：`cx.emit` 与
// `cx.subscribe_in` 都要求发事件的实体实现 `EventEmitter<SettingsEvent>`，
// 缺了它编译不过。此前无人跑过构建所以没被发现，本次随改名补上。
impl EventEmitter<SettingsEvent> for SettingsModal {}

/// 设置模态窗（NavRail 底部 Settings 图标 / `⌘,` / 菜单“设置…”打开）。
///
/// 打开时 `show_and_focus` 从盘上重读一份设置快照、记住打开前焦点、
///
/// 把焦点移进卡片；关闭（Esc / 回车 / 关闭按钮 / 点击遮罩）时经
/// `hide_and_restore` 把焦点还回去。改动即保存、即生效，与面板时代一致。
/// 设置分类（左栏导航）：外观（主题 + 字号）与 Git（Pull 策略）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsCategory {
    #[default]
    Appearance,
    Git,
}

pub struct SettingsModal {
    pub open: bool,
    pub focus: Option<FocusHandle>,
    settings: AppSettings,
    /// 当前选中的分类（跨开关保留，回到上次看的页）。
    category: SettingsCategory,
    /// 打开前焦点的往返状态机（与 BranchPopover 同一套写法）。
    overlay_focus: OverlayFocus,
}

impl SettingsModal {
    pub fn new() -> Self {
        Self {
            open: false,
            focus: None,
            settings: AppSettings::default(),
            category: SettingsCategory::default(),
            overlay_focus: OverlayFocus::new(),
        }
    }

    /// 用已加载的设置构造（`Workbench::ensure_settings_modal` 负责读盘）。
    pub fn with_window(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::new();
        this.settings = AppSettings::load();
        this.focus = Some(cx.focus_handle());
        this
    }

    /// 打开模态窗并把焦点移进卡片。
    ///
    /// 每次打开都从盘上重读设置：用户可能在应用运行时手改了
    /// `settings.json`，打开时应看到最新值而不是构造时的旧快照。
    pub fn show_and_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings = AppSettings::load();
        self.open = true;
        // 打开前记住当前焦点，关闭时由 `hide_and_restore` 还回去。
        self.overlay_focus.capture_from(window, cx);
        if let Some(focus) = &self.focus {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    pub fn hide(&mut self) {
        self.open = false;
    }

    /// 关闭并把焦点还给打开前的句柄（与 BranchPopover 同一套写法）。
    pub fn hide_and_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hide();
        self.overlay_focus.restore_to(window, cx);
    }

    /// 当前设置快照（`Workbench` 应用变更后如需读取用）。
    pub fn settings(&self) -> &AppSettings {
        &self.settings
    }

    /// 主题选项行：6px 实心圆点 + 名称；选中时圆点为强调色。
    ///
    /// 返回 `Stateful<Div>` 而不是 `Div`：行首调了 `.id()`，而 `.id()`
    /// 返回的就是 `Stateful`（Linux 编译失败后纠正）。
    fn theme_row(
        &self,
        pref: ThemePreference,
        label: &str,
        colors: &theme::FlintEditColors,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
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
            .py_1p5()
            .rounded(px(crate::ui_kit::theme::RADIUS_MD))
            .cursor_pointer()
            .text_size(px(crate::ui_kit::theme::ui_font_size()))
            .text_color(if selected {
                colors.text
            } else {
                colors.text_secondary
            })
            .when(selected, |d| d.bg(colors.surface_active))
            .when(!selected, |d| d.hover(|s| s.bg(colors.surface_hover)))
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

    /// Pull 策略选项行（与主题行同一样式：6px 实心圆点 + 名称）。
    fn pull_strategy_row(
        &self,
        strategy: PullStrategy,
        label: &str,
        colors: &theme::FlintEditColors,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let selected = self.settings.pull_strategy == strategy;
        div()
            .id(ElementId::Name(SharedString::from(format!(
                "settings-pull-{}",
                strategy.as_str()
            ))))
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_2()
            .py_1p5()
            .rounded(px(crate::ui_kit::theme::RADIUS_MD))
            .cursor_pointer()
            .text_size(px(crate::ui_kit::theme::ui_font_size()))
            .text_color(if selected {
                colors.text
            } else {
                colors.text_secondary
            })
            .when(selected, |d| d.bg(colors.surface_active))
            .when(!selected, |d| d.hover(|s| s.bg(colors.surface_hover)))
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
                this.settings.pull_strategy = strategy;
                let _ = this.settings.save();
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
            .py_1p5()
            .text_size(px(crate::ui_kit::theme::ui_font_size()))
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
                            .rounded(px(crate::ui_kit::theme::RADIUS_MD))
                            .cursor_pointer()
                            .bg(colors.surface_active)
                            .text_color(colors.text)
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
                            .text_size(px(crate::ui_kit::theme::ui_font_size()))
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
                            .rounded(px(crate::ui_kit::theme::RADIUS_MD))
                            .cursor_pointer()
                            .bg(colors.surface_active)
                            .text_color(colors.text)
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
            self.settings.mono_font_size_px = (self.settings.mono_font_size_px + delta)
                .clamp(MONO_FONT_SIZE_MIN, MONO_FONT_SIZE_MAX);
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

    /// 卡片内行分隔线：发丝线、左右内缩与行内边距对齐。
    fn row_divider(colors: &theme::FlintEditColors) -> Div {
        div().mx_2().h(px(1.)).bg(colors.border_hairline)
    }

    /// 左栏分类导航项（样式走 `nav_item` 原语，点击切分类）。
    fn category_nav_item(
        &self,
        category: SettingsCategory,
        label: &'static str,
        colors: &theme::FlintEditColors,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        nav_item(label, self.category == category, colors)
            .id(ElementId::Name(SharedString::from(format!(
                "settings-nav-{}",
                match category {
                    SettingsCategory::Appearance => "appearance",
                    SettingsCategory::Git => "git",
                }
            ))))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.category = category;
                cx.notify();
            }))
    }
}

impl Default for SettingsModal {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for SettingsModal {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);
        if !self.open {
            return div().into_any_element();
        }
        let settings = self.settings.clone();

        // 标题行：左侧“设置”，右侧提示 + 关闭按钮（`FlintIcons::X`，
        // 不用 Unicode ×——全仓功能性 Unicode 替身图标已清零）。
        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(crate::ui_kit::theme::TEXT_MD))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.text)
                    .child("设置"),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child("Esc 关闭"),
                    )
                    .child(
                        div()
                            .id("settings-modal-close")
                            .px_1()
                            .py_0p5()
                            .rounded(px(crate::ui_kit::theme::RADIUS_MD))
                            .cursor_pointer()
                            .text_color(colors.text_muted)
                            .hover(|s| s.bg(colors.surface_hover))
                            .child(icon(FlintIconName::X))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.hide_and_restore(window, cx);
                                cx.notify();
                            })),
                    ),
            );

        // 左分类导航 + 右卡片分组（`docs/DESIGN.md` §8）：导航
        // 样式走 `nav_item` 原语，右栏每小节一张 `group_card`。
        let nav = div()
            .w(px(SETTINGS_NAV_WIDTH))
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_1()
            .child(self.category_nav_item(SettingsCategory::Appearance, "外观", &colors, cx))
            .child(self.category_nav_item(SettingsCategory::Git, "Git", &colors, cx));

        let content = match self.category {
            SettingsCategory::Appearance => div()
                .flex()
                .flex_col()
                .flex_1()
                .gap_4()
                .child(group_card(
                    vec![
                        card_section_title("主题", &colors).into_any_element(),
                        self.theme_row(ThemePreference::System, "跟随系统", &colors, cx)
                            .into_any_element(),
                        Self::row_divider(&colors).into_any_element(),
                        self.theme_row(ThemePreference::Dark, "深色", &colors, cx)
                            .into_any_element(),
                        Self::row_divider(&colors).into_any_element(),
                        self.theme_row(ThemePreference::Light, "浅色", &colors, cx)
                            .into_any_element(),
                    ],
                    &colors,
                ))
                .child(group_card(
                    vec![
                        card_section_title("字号", &colors).into_any_element(),
                        self.font_stepper("界面字号", settings.font_size_px, false, &colors, cx)
                            .into_any_element(),
                        Self::row_divider(&colors).into_any_element(),
                        self.font_stepper(
                            "编辑器字号",
                            settings.mono_font_size_px,
                            true,
                            &colors,
                            cx,
                        )
                        .into_any_element(),
                    ],
                    &colors,
                )),
            SettingsCategory::Git => div()
                .flex()
                .flex_col()
                .flex_1()
                .gap_4()
                .child(group_card(
                    vec![
                        card_section_title("Pull 策略", &colors).into_any_element(),
                        self.pull_strategy_row(PullStrategy::Merge, "合并（Merge）", &colors, cx)
                            .into_any_element(),
                        Self::row_divider(&colors).into_any_element(),
                        self.pull_strategy_row(PullStrategy::Rebase, "变基（Rebase）", &colors, cx)
                            .into_any_element(),
                        div()
                            .px_2()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child("本地与远程分叉时 Pull 的整合方式；可快进时不受此设置影响。")
                            .into_any_element(),
                    ],
                    &colors,
                )),
        };

        // 主体最小高度按外观页两张卡片定，切换分类时卡片不跳高。
        let body = div()
            .flex()
            .flex_row()
            .gap_5()
            .min_h(px(320.))
            .child(nav)
            .child(content);

        let mut card = overlay_card(vec![header.into_any_element()], &colors)
            .id("settings-modal-card")
            .w(px(SETTINGS_WIDTH))
            .p_5()
            .gap_4()
            .child(body)
            .child(
                div()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.text_muted)
                    .child(SharedString::from(format!(
                        "设置保存在 {}",
                        AppSettings::path().display()
                    ))),
            );
        if let Some(focus) = &self.focus {
            card = card.track_focus(focus);
        }
        card = card.on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
            if ev.keystroke.key == "escape" {
                cx.stop_propagation();
            }
            match ev.keystroke.key.as_str() {
                // 回车即确认关闭：三项设置改动时已即时保存生效，
                // 回车不需要再做什么，只关窗并把焦点还回去。
                "escape" | "enter" => {
                    this.hide_and_restore(window, cx);
                    cx.notify();
                }
                _ => {}
            }
        }));

        // 卡片本身阻断鼠标穿透：点卡片内任意位置都不能落到遮罩上。
        // `occlude` 让卡片的 hitbox 挡住其后元素，`stop_propagation`
        // 再兜一层点击冒泡。
        card = card
            .occlude()
            .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()));

        // 只返回卡片本体：遮罩与居中定位由外层 `Modal::into_overlay`
        // 统一提供（与其它弹窗一致）。卡片若再自带 absolute 全屏根，
        // 外层 flex 按内容收缩时 absolute 子元素不贡献尺寸，父宽塌为
        // 0，卡片被挤成居中竖条、右侧只剩遮罩空白。
        card.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_default_is_system_theme_ui_13px_editor_13px() {
        let settings = AppSettings::default();
        assert_eq!(settings.theme, ThemePreference::System);
        assert_eq!(settings.font_size_px, 13.0);
        assert_eq!(settings.mono_font_size_px, 13.0);
    }

    #[test]
    fn settings_missing_editor_font_defaults_13_saved_value_is_kept() {
        let back = AppSettings::from_json(r#"{"theme": "dark"}"#);
        assert_eq!(back.font_size_px, 13.0);
        assert_eq!(back.mono_font_size_px, 13.0);
        let back = AppSettings::from_json(r#"{"mono_font_size_px": 15.0}"#);
        assert_eq!(back.mono_font_size_px, 15.0);
    }

    #[test]
    fn settings_json_roundtrip_preserves_all_fields() {
        let settings = AppSettings {
            theme: ThemePreference::Light,
            font_size_px: 15.0,
            mono_font_size_px: 14.0,
            pull_strategy: PullStrategy::Rebase,
        };
        let text = serde_json::to_string(&settings).expect("设置应可序列化");
        let back = AppSettings::from_json(&text);
        assert_eq!(back, settings);
    }

    #[test]
    fn settings_pull_strategy_defaults_to_merge() {
        let settings = AppSettings::default();
        assert_eq!(settings.pull_strategy, PullStrategy::Merge);
        // 旧版 settings.json 没有该字段时补默认，不丢其它字段。
        let back = AppSettings::from_json(
            r#"{"theme": "dark", "font_size_px": 15.0, "mono_font_size_px": 14.0}"#,
        );
        assert_eq!(back.pull_strategy, PullStrategy::Merge);
        assert_eq!(back.font_size_px, 15.0);
        let back = AppSettings::from_json(r#"{"pull_strategy": "rebase"}"#);
        assert_eq!(back.pull_strategy, PullStrategy::Rebase);
        // 未知策略字面量使整份设置解析失败、回落到默认
        //（与主题未知字面量的处理一致，见 `from_json` 注释）。
        let back = AppSettings::from_json(r#"{"pull_strategy": "squash"}"#);
        assert_eq!(back, AppSettings::default());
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
        assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some("settings.json")
        );
        assert!(path.starts_with(app_data_dir()), "设置应在应用数据目录下");
    }

    #[test]
    fn settings_modal_defaults_to_appearance_category() {
        let modal = SettingsModal::new();
        assert_eq!(modal.category, SettingsCategory::Appearance);
        // 左导航 + 右卡片的宽度关系：导航占小头，内容区为其两倍以上。
        assert!(SETTINGS_NAV_WIDTH * 2.0 < SETTINGS_WIDTH);
    }

    #[test]
    fn settings_modal_starts_closed() {
        let modal = SettingsModal::new();
        assert!(!modal.open);
    }

    #[test]
    fn settings_modal_hide_keeps_it_closed() {
        let mut modal = SettingsModal::new();
        modal.hide();
        assert!(!modal.open);
    }

    /// 焦点往返状态机（与 BranchPopover 同一套写法）：打开时记住、关闭时
    /// 取出且只取一次；真实句柄的往返（`capture_from` → `restore_to`）
    /// 走 Mac UI 集成测试。
    #[test]
    fn settings_modal_overlay_focus_round_trip_state() {
        let mut modal = SettingsModal::new();
        assert!(!modal.overlay_focus.is_open());
        modal.overlay_focus.capture(None);
        assert!(modal.overlay_focus.is_open());
        assert_eq!(modal.overlay_focus.restore(), None);
        assert!(!modal.overlay_focus.is_open());
        assert_eq!(modal.overlay_focus.restore(), None, "未打开时不应再取焦点");
    }

    /// `overlay_card` 与 `overlay_backdrop` 不依赖 App 上下文即可构造
    ///（卡片底色 + 投影、遮罩底色都来自色板）。
    #[test]
    fn settings_modal_card_and_backdrop_render_without_app() {
        let palette = theme::FlintEditColors::darcula();
        let _ = overlay_card(vec![], &palette);
        let _ = overlay_backdrop(&palette);
    }
}
