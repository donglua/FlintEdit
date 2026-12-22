//! 设置模态窗与应用级设置持久化（Phase 4 最初落地为左栏 Dock 面板，
//! 2026-12-11 改为模态窗交互——见 RFC 附录 E）。
//!
//! 设置项全部是已存在的概念，不发明配置项：
//!
//! - 主题偏好（`ThemePreference`，默认跟随系统，2026-12-11 定稿）；
//! - 界面语言（`Language`，默认 English，见 `crate::i18n`）；
//! - 界面字号（`font_size_px`，默认 13px）；
//! - 编辑器等宽字号（`mono_font_size_px`，默认 13px）；
//! - Pull 策略（`PullStrategy`，默认 Merge，2026-12-12 定稿）；
//! - 同步计数箭头样式（`SyncArrowStyle`，默认箭头式 `↑` / `↓`）；
//! - 合并逐块采纳样式（`MergeAcceptStyle`，默认箭头式 `»` / `«` / `×`）；
//! - 毛玻璃窗口背景（`glass`，默认开；平台不支持模糊时回退不透明）。
//!
//! 持久化：`app_data_dir()/settings.json`（与会话存储同一目录，
//! macOS `~/Library/Application Support/FlintEdit`，Linux
//! `~/.local/share/flintedit`）。逐字段容错：单个坏字段只丢
//! 该字段、其余设置保留；整份不可解析时回落默认值。解析
//! 丢弃过内容时先把原文备份为 `settings.json.bak-<时间戳>`
//! 并经通知告知用户，绝不静默重置后被下一次保存永久化。
//!
//! 模态窗用已有的 `OverlayCard`（`BoxShadow` 投影）与 BranchPopover
//! 同一套焦点往返写法：打开时记住焦点，关闭时还回去。改动即保存、
//! 即生效：主题变更发 `SettingsEvent::ThemeChanged`，由 `Workbench`
//! 接住后调 `install_with_preference` + 重订阅系统外观；字号变更
//! 发 `SettingsEvent::FontSizeChanged`，由 `Workbench` 经
//! `theme::set_font_sizes` + `apply_preference` 重应用主题；
//! 语言变更发 `SettingsEvent::LanguageChanged`，由 `Workbench`
//! 更新全局语言、重建原生菜单并刷新各面板。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use flint_core::ai::{AiProfile, AiSettings, CommitLanguage, KeyEdit, ProviderKind, PRESETS};
use flint_core::git::push::PullStrategy;

use crate::ai::{apply_key_edit, fetch_models, write_atomic_0600, KeyVault};
use crate::i18n::{self, Language};
use crate::ui_kit::app_data_dir;
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme::{self, ThemePreference};
/// 设置模态宽度（px）：左分类导航 + 右卡片分组需要比列表型
/// 弹窗（560px）更宽。
pub const SETTINGS_WIDTH: f32 = 720.0;
/// 设置模态固定高度（px）：切换分类不改变卡片高度，超出
/// 内容在右栏内滚动；窗口更矮时按窗口高度封顶。
pub const SETTINGS_HEIGHT: f32 = 600.0;
/// 设置模态左栏分类导航宽度（px）。
pub const SETTINGS_NAV_WIDTH: f32 = 140.0;

/// 界面字号范围（px）：小于 11 读着费劲，大于 18 会撑坏 40px TabBar 与面板头。
pub const UI_FONT_SIZE_MIN: f32 = 11.0;
pub const UI_FONT_SIZE_MAX: f32 = 18.0;
/// 编辑器等宽字号范围（px）：编辑器行高随字号走，上限放宽到 20。
pub const MONO_FONT_SIZE_MIN: f32 = 11.0;
pub const MONO_FONT_SIZE_MAX: f32 = 20.0;

/// 字号默认值（px）：界面与编辑器同为 13，步进器「恢复默认」回到这里。
pub const DEFAULT_FONT_SIZE_PX: f32 = 13.0;

/// 同步计数（ahead / behind）的显示样式：顶栏分支胶囊与
/// Pull / Push 按钮计数共用。设置文件里按小写字面量存
/// （`"arrows"` / `"plain"` / `"hidden"`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SyncArrowStyle {
    /// 箭头式：`main ↑2 ↓0`、`Pull ↓2`（默认）。
    #[default]
    Arrows,
    /// 纯数字：`main +2 -0`、`Pull 2`，不用箭头字形。
    Plain,
    /// 不显示计数：只显示分支名与动作名。
    Hidden,
}

/// 当前生效的同步箭头样式（全局，与 `i18n::set_current` /
/// `theme::set_font_sizes` 同一模式）：启动时由 `Workbench`
/// 按设置文件注入，设置模态窗变更时即时更新，各面板渲染
/// 时直接读，不必逐层传参。
static SYNC_ARROW_STYLE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub fn sync_arrow_style() -> SyncArrowStyle {
    match SYNC_ARROW_STYLE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => SyncArrowStyle::Plain,
        2 => SyncArrowStyle::Hidden,
        _ => SyncArrowStyle::Arrows,
    }
}

pub fn set_sync_arrow_style(style: SyncArrowStyle) {
    SYNC_ARROW_STYLE.store(
        match style {
            SyncArrowStyle::Arrows => 0,
            SyncArrowStyle::Plain => 1,
            SyncArrowStyle::Hidden => 2,
        },
        std::sync::atomic::Ordering::Relaxed,
    );
}

/// 三方合并逐块采纳 / 忽略的操作样式。设置文件里按小写
/// 字面量存（`"arrows"` / `"text"`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MergeAcceptStyle {
    /// Android Studio 式箭头：`»` 采纳我方、`«` 采纳对方、
    /// `×` 忽略该侧（默认，悬停提示说明含义）。
    #[default]
    Arrows,
    /// 文字按钮：采纳 / 忽略，含义不靠字形猜。
    Text,
}

/// 当前生效的合并采纳样式（全局，模式同 `sync_arrow_style`）：
/// 启动时由 `Workbench` 按设置文件注入，设置模态窗变更时
/// 即时更新，合并视图渲染时直接读。
static MERGE_ACCEPT_STYLE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub fn merge_accept_style() -> MergeAcceptStyle {
    match MERGE_ACCEPT_STYLE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => MergeAcceptStyle::Text,
        _ => MergeAcceptStyle::Arrows,
    }
}

pub fn set_merge_accept_style(style: MergeAcceptStyle) {
    MERGE_ACCEPT_STYLE.store(
        match style {
            MergeAcceptStyle::Arrows => 0,
            MergeAcceptStyle::Text => 1,
        },
        std::sync::atomic::Ordering::Relaxed,
    );
}

fn default_font_size() -> f32 {
    DEFAULT_FONT_SIZE_PX
}

fn default_mono_font_size() -> f32 {
    DEFAULT_FONT_SIZE_PX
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
    /// 同步计数箭头样式；缺失时默认箭头式。
    #[serde(default)]
    pub sync_arrow_style: SyncArrowStyle,
    /// 合并逐块采纳样式；缺失时默认箭头式。
    #[serde(default)]
    pub merge_accept_style: MergeAcceptStyle,
    /// AI 档案与 Commit 生成选项；只存元数据与 key 引用，不落明文 key。
    #[serde(default)]
    pub ai: AiSettings,
    /// 界面语言；缺失时默认 English（旧版设置文件无此字段）。
    #[serde(default)]
    pub language: Language,
    /// 毛玻璃窗口背景；缺失时默认开。仅 chrome 区域半透明，
    /// 编辑区保持不透明底色；平台不支持模糊时优雅回退。
    #[serde(default = "default_glass")]
    pub glass: bool,
}

fn default_glass() -> bool {
    true
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: ThemePreference::System,
            font_size_px: 13.0,
            mono_font_size_px: 13.0,
            pull_strategy: PullStrategy::Merge,
            sync_arrow_style: SyncArrowStyle::Arrows,
            merge_accept_style: MergeAcceptStyle::Arrows,
            ai: AiSettings::default(),
            language: Language::English,
            glass: true,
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

    /// 从 JSON 文本解析，逐字段容错：坏字段只丢该字段。
    pub fn from_json(text: &str) -> Self {
        Self::from_json_report(text).0
    }

    /// 解析并报告丢弃的字段名（整份不可解析时返回 `["<file>"]`）。
    /// 调用方据此备份原文并提示，避免静默重置。
    pub fn from_json_report(text: &str) -> (Self, Vec<&'static str>) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            return (Self::default(), vec!["<file>"]);
        };
        let Some(obj) = value.as_object() else {
            return (Self::default(), vec!["<file>"]);
        };
        let mut dropped: Vec<&'static str> = Vec::new();
        macro_rules! field {
            ($name:literal, $ty:ty, $default:expr) => {
                match obj.get($name) {
                    None => $default,
                    Some(v) => match serde_json::from_value::<$ty>(v.clone()) {
                        Ok(parsed) => parsed,
                        Err(_) => {
                            dropped.push($name);
                            $default
                        }
                    },
                }
            };
        }
        let defaults = Self::default();
        let mut settings = Self {
            theme: field!("theme", ThemePreference, defaults.theme),
            font_size_px: field!("font_size_px", f32, defaults.font_size_px),
            mono_font_size_px: field!("mono_font_size_px", f32, defaults.mono_font_size_px),
            pull_strategy: field!("pull_strategy", PullStrategy, defaults.pull_strategy),
            sync_arrow_style: field!(
                "sync_arrow_style",
                SyncArrowStyle,
                defaults.sync_arrow_style
            ),
            merge_accept_style: field!(
                "merge_accept_style",
                MergeAcceptStyle,
                defaults.merge_accept_style
            ),
            ai: field!("ai", AiSettings, defaults.ai.clone()).sanitized(),
            language: field!("language", Language, defaults.language),
            glass: field!("glass", bool, defaults.glass),
        };
        settings.clamp_font_sizes();
        (settings, dropped)
    }

    /// 读盘；文件不存在或读失败时返回默认值。解析丢弃过
    /// 内容时备份原文并登记一条待显示通知（每份坏内容只
    /// 备份/提示一次，重复 load 不刷屏）。
    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    fn load_from(path: &std::path::Path) -> Self {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        let (settings, dropped) = Self::from_json_report(&text);
        if !dropped.is_empty() {
            if let Some(backup) = backup_settings_file(path, &text) {
                set_settings_notice(format!(
                    "settings.json 部分内容无法解析（{}），已备份到 {}，其余设置已保留",
                    dropped.join(", "),
                    backup
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                ));
            }
        }
        settings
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
        // 原子写：临时文件 + sync + rename，崩溃不留半份 JSON。
        write_atomic_0600(&path, text.as_bytes())
    }
}

/// 待显示的设置解析通知（load 时登记，工作台首帧取走弹 Toast）。
static SETTINGS_NOTICE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn set_settings_notice(msg: String) {
    if let Ok(mut slot) = SETTINGS_NOTICE.lock() {
        if slot.is_none() {
            *slot = Some(msg);
        }
    }
}

/// 取走待显示的设置解析通知（只取一次）。
pub fn take_settings_notice() -> Option<String> {
    SETTINGS_NOTICE.lock().ok().and_then(|mut slot| slot.take())
}

/// 把坏掉的 settings.json 原文备份为 `settings.json.bak-<unix秒>`。
/// 已有内容相同的备份时不重复写，返回既有备份路径。
fn backup_settings_file(path: &std::path::Path, text: &str) -> Option<PathBuf> {
    let dir = path.parent()?;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("settings.json.bak-")
                && std::fs::read_to_string(entry.path()).is_ok_and(|old| old == text)
            {
                return Some(entry.path());
            }
        }
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut backup = dir.join(format!("settings.json.bak-{ts}"));
    let mut n = 1;
    while backup.exists() {
        backup = dir.join(format!("settings.json.bak-{ts}-{n}"));
        n += 1;
    }
    std::fs::write(&backup, text).ok()?;
    Some(backup)
}

/// 设置模态窗发出的变更事件（`Workbench` 订阅后应用 + 重订阅外观）。
#[derive(Debug, Clone)]
pub enum SettingsEvent {
    /// 主题偏好变更。
    ThemeChanged(ThemePreference),
    /// 字号变更（界面 / 编辑器等宽）。
    FontSizeChanged { ui: f32, mono: f32 },
    /// 界面语言变更。
    LanguageChanged(Language),
    /// 同步计数箭头样式变更。
    SyncArrowStyleChanged(SyncArrowStyle),
    /// 合并逐块采纳样式变更。
    MergeAcceptStyleChanged(MergeAcceptStyle),
    /// 毛玻璃开关变更。
    GlassChanged(bool),
}

// Phase 4 漏掉了这个实现（全仓其它发事件的实体都有）：`cx.emit` 与
// `cx.subscribe_in` 都要求发事件的实体实现 `EventEmitter<SettingsEvent>`，
// 缺了它编译不过。此前无人跑过构建所以没被发现，本次随改名补上。
impl EventEmitter<SettingsEvent> for SettingsModal {}

// 设置模态窗（NavRail 底部 Settings 图标 / `⌘,` / 菜单“设置…”打开）。
//
// 打开时 `show_and_focus` 从盘上重读一份设置快照、记住打开前焦点、
//
// 把焦点移进卡片；关闭（Esc / 回车 / 关闭按钮 / 点击遮罩）时经
// `hide_and_restore` 把焦点还回去。改动即保存、即生效，与面板时代一致。

/// AI 档案编辑草稿（未保存前不进 settings.json）。
#[derive(Debug, Clone, Default)]
struct AiDraft {
    /// 正在编辑的档案 id；None = 未在编辑，Some("") = 新建未落盘。
    editing_id: Option<String>,
    provider: ProviderKind,
    name: String,
    base_url: String,
    model: String,
    /// key 输入：空 = 保持原 key（不是清除）；非空 = 替换。
    key_input: String,
    clear_key: bool,
    /// 已有 key 的引用（编辑既有档案时）。
    key_ref: Option<String>,
    temperature: String,
    max_tokens: String,
    timeout_secs: String,
    status: Option<String>,
    fetched_models: Vec<String>,
}

/// AI 输入框标识（订阅 Change 时分发到草稿字段）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AiField {
    Name,
    BaseUrl,
    Model,
    Key,
    Temperature,
    MaxTokens,
    Timeout,
    CustomInstructions,
}

/// 设置分类（左栏导航）：外观、Git 与 AI。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsCategory {
    #[default]
    Appearance,
    Git,
    Ai,
}

/// 分段控件键盘切换的下一选中下标（循环：到头绕回，
/// 与选项数量少、左右键来回切的使用方式匹配）。
pub fn segmented_next(current: usize, count: usize, delta: isize) -> usize {
    if count == 0 {
        return 0;
    }
    (current as isize + delta).rem_euclid(count as isize) as usize
}

/// 字号步进器状态：`(可减小, 可增大, 已是默认值)`。
/// 上下限禁用与「恢复默认」禁用都由它决定，渲染与点击守卫共用。
pub fn font_stepper_state(value: f32, min: f32, max: f32, default: f32) -> (bool, bool, bool) {
    (
        value > min,
        value < max,
        (value - default).abs() < f32::EPSILON,
    )
}

/// 每个分类可键盘聚焦的控件数（外观：主题/语言/界面字号/
/// 编辑器字号/毛玻璃；Git：Pull 策略 / 同步箭头样式 /
/// 合并采纳样式；AI 区是表单，焦点归输入框，不参与区位导航）。
pub fn settings_zone_count(category: SettingsCategory) -> usize {
    match category {
        SettingsCategory::Appearance => 5,
        SettingsCategory::Git => 3,
        SettingsCategory::Ai => 0,
    }
}

/// 键盘区位移动（Tab / 上下键）：循环绕回。
pub fn next_settings_zone(current: usize, count: usize, delta: isize) -> usize {
    segmented_next(current, count, delta)
}

/// AI 保存 / 拉取两个异步操作的世代与忙碌状态。
///
/// 两操作各有独立世代号：保存后点拉取（或反之）不得作废
/// 对方回调——共享世代号时先发操作的回调因陈旧提前返回，
/// 忙碌标志永远不清、按钮卡在 Saving… 且档案未保存。
/// 完成回调先按本操作世代判定并清标志，再决定是否应用
/// 结果；两操作互斥，任一进行中另一不得启动。
#[derive(Debug, Default)]
struct AiOpState {
    save_generation: u64,
    fetch_generation: u64,
    saving: bool,
    fetching: bool,
}

impl AiOpState {
    /// 启动保存；任一操作进行中返回 None（互斥）。
    fn begin_save(&mut self) -> Option<u64> {
        if self.saving || self.fetching {
            return None;
        }
        self.saving = true;
        self.save_generation = self.save_generation.wrapping_add(1);
        Some(self.save_generation)
    }

    fn begin_fetch(&mut self) -> Option<u64> {
        if self.saving || self.fetching {
            return None;
        }
        self.fetching = true;
        self.fetch_generation = self.fetch_generation.wrapping_add(1);
        Some(self.fetch_generation)
    }

    /// 保存完成：清忙碌标志；返回结果是否仍应应用
    /// （世代被更新的保存取代时为 false）。
    fn finish_save(&mut self, generation: u64) -> bool {
        if generation == self.save_generation {
            self.saving = false;
            true
        } else {
            false
        }
    }

    fn finish_fetch(&mut self, generation: u64) -> bool {
        if generation == self.fetch_generation {
            self.fetching = false;
            true
        } else {
            false
        }
    }

    /// 取消编辑：作废在途结果并清标志。
    fn cancel_all(&mut self) {
        self.save_generation = self.save_generation.wrapping_add(1);
        self.fetch_generation = self.fetch_generation.wrapping_add(1);
        self.saving = false;
        self.fetching = false;
    }
}

pub struct SettingsModal {
    pub open: bool,
    pub focus: Option<FocusHandle>,
    settings: AppSettings,
    /// 当前选中的分类（跨开关保留，回到上次看的页）。
    category: SettingsCategory,
    /// 键盘聚焦的控件区位（见 `settings_zone_count`）：
    /// Tab / 上下键移动，左右键调整该控件的值。
    kbd_zone: usize,
    /// 打开前焦点的往返状态机（与 BranchPopover 同一套写法）。
    overlay_focus: OverlayFocus,
    ai_draft: AiDraft,
    ai_inputs: Vec<(AiField, Entity<InputState>)>,
    custom_instructions: String,
    /// 任一 AI 输入框聚焦中（防 Enter 误关模态）。
    ai_input_focused: bool,
    /// 拉取模型 / 保存的世代与忙碌状态（独立世代、互斥）。
    ai_ops: AiOpState,
    scroll: ScrollHandle,
}

impl SettingsModal {
    pub fn new() -> Self {
        Self {
            open: false,
            focus: None,
            settings: AppSettings::default(),
            category: SettingsCategory::default(),
            kbd_zone: 0,
            overlay_focus: OverlayFocus::new(),
            ai_draft: AiDraft::default(),
            ai_inputs: Vec::new(),
            custom_instructions: String::new(),
            ai_input_focused: false,
            ai_ops: AiOpState::default(),
            scroll: ScrollHandle::new(),
        }
    }

    /// 用已加载的设置构造（`Workbench::ensure_settings_modal` 负责读盘）。
    pub fn with_window(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::new();
        this.settings = AppSettings::load();
        this.custom_instructions = this.settings.ai.custom_instructions.clone();
        this.focus = Some(cx.focus_handle());
        for (field, placeholder) in [
            (AiField::Name, i18n::tr("Profile name", "档案名称")),
            (AiField::BaseUrl, "https://api.example.com/v1"),
            (
                AiField::Model,
                i18n::tr("Model name (editable)", "model 名称（可手填）"),
            ),
            (
                AiField::Key,
                i18n::tr("API key (blank keeps current)", "API key（留空保持原 key）"),
            ),
            (
                AiField::Temperature,
                i18n::tr("Optional, e.g. 0.2", "可选，如 0.2"),
            ),
            (
                AiField::MaxTokens,
                i18n::tr("Optional, e.g. 1024", "可选，如 1024"),
            ),
            (
                AiField::Timeout,
                i18n::tr("Optional, default 60", "可选，默认 60"),
            ),
            (
                AiField::CustomInstructions,
                i18n::tr(
                    "Project conventions (added to system prompt)",
                    "项目补充约定（拼入系统提示）",
                ),
            ),
        ] {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
            cx.subscribe(&input, move |this, state, event: &InputEvent, cx| {
                match event {
                    InputEvent::Change => {
                        let value = state.read(cx).value().to_string();
                        this.on_ai_field_change(field, value);
                        cx.notify();
                    }
                    InputEvent::Focus => {
                        this.ai_input_focused = true;
                    }
                    InputEvent::Blur => {
                        this.ai_input_focused = false;
                    }
                    // 输入框内回车不关模态（防误关）；保存走显式按钮。
                    InputEvent::PressEnter { .. } => {}
                }
            })
            .detach();
            this.ai_inputs.push((field, input));
        }
        this
    }

    fn ai_input(&self, field: AiField) -> Option<Entity<InputState>> {
        self.ai_inputs
            .iter()
            .find(|(f, _)| *f == field)
            .map(|(_, e)| e.clone())
    }

    fn on_ai_field_change(&mut self, field: AiField, value: String) {
        match field {
            AiField::Name => self.ai_draft.name = value,
            AiField::BaseUrl => self.ai_draft.base_url = value,
            AiField::Model => self.ai_draft.model = value,
            AiField::Key => {
                self.ai_draft.key_input = value;
                if !self.ai_draft.key_input.trim().is_empty() {
                    self.ai_draft.clear_key = false;
                }
            }
            AiField::Temperature => self.ai_draft.temperature = value,
            AiField::MaxTokens => self.ai_draft.max_tokens = value,
            AiField::Timeout => self.ai_draft.timeout_secs = value,
            AiField::CustomInstructions => self.custom_instructions = value,
        }
    }

    /// 把草稿字段同步进输入框（选择档案 / 预设 / 拉取模型后）。
    fn sync_ai_inputs(&self, window: &mut Window, cx: &mut Context<Self>) {
        let values = [
            (AiField::Name, self.ai_draft.name.clone()),
            (AiField::BaseUrl, self.ai_draft.base_url.clone()),
            (AiField::Model, self.ai_draft.model.clone()),
            (AiField::Key, String::new()),
            (AiField::Temperature, self.ai_draft.temperature.clone()),
            (AiField::MaxTokens, self.ai_draft.max_tokens.clone()),
            (AiField::Timeout, self.ai_draft.timeout_secs.clone()),
            (
                AiField::CustomInstructions,
                self.custom_instructions.clone(),
            ),
        ];
        for (field, value) in values {
            if let Some(input) = self.ai_input(field) {
                input.update(cx, |state, cx| state.set_value(value, window, cx));
            }
        }
    }

    /// 打开模态窗并把焦点移进卡片。
    ///
    /// 每次打开都从盘上重读设置：用户可能在应用运行时手改了
    /// `settings.json`，打开时应看到最新值而不是构造时的旧快照。
    pub fn show_and_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings = AppSettings::load();
        self.custom_instructions = self.settings.ai.custom_instructions.clone();
        self.ai_draft = AiDraft::default();
        self.kbd_zone = 0;
        self.sync_ai_inputs(window, cx);
        self.open = true;
        // 打开前记住当前焦点，关闭时由 `hide_and_restore` 还回去。
        self.overlay_focus.capture_from(window, cx);
        if let Some(focus) = &self.focus {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    /// 打开模态并直达 AI 区（未配置档案时 AI 入口的引导目标）。
    pub fn show_ai_and_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.category = SettingsCategory::Ai;
        self.show_and_focus(window, cx);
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
    /// 应用主题偏好（分段控件点击与键盘切换共用）。
    fn apply_theme(&mut self, pref: ThemePreference, cx: &mut Context<Self>) {
        if self.settings.theme == pref {
            return;
        }
        self.settings.theme = pref;
        let _ = self.settings.save();
        cx.emit(SettingsEvent::ThemeChanged(pref));
        cx.notify();
    }

    /// 应用界面语言：先更新全局语言再发事件，本模态窗随后的
    /// 重渲染即按新语言出文案。
    fn apply_language(&mut self, language: Language, cx: &mut Context<Self>) {
        if self.settings.language == language {
            return;
        }
        self.settings.language = language;
        let _ = self.settings.save();
        i18n::set_current(language);
        cx.emit(SettingsEvent::LanguageChanged(language));
        cx.notify();
    }

    /// 应用 Pull 策略。
    fn apply_pull_strategy(&mut self, strategy: PullStrategy, cx: &mut Context<Self>) {
        if self.settings.pull_strategy == strategy {
            return;
        }
        self.settings.pull_strategy = strategy;
        let _ = self.settings.save();
        cx.notify();
    }

    /// 应用同步箭头样式：更新全局样式并发事件，顶栏胶囊与
    /// Pull / Push 按钮计数随即按新样式重渲染。
    fn apply_sync_arrow_style(&mut self, style: SyncArrowStyle, cx: &mut Context<Self>) {
        if self.settings.sync_arrow_style == style {
            return;
        }
        self.settings.sync_arrow_style = style;
        let _ = self.settings.save();
        set_sync_arrow_style(style);
        cx.emit(SettingsEvent::SyncArrowStyleChanged(style));
        cx.notify();
    }

    /// 应用合并采纳样式：更新全局样式并发事件，合并视图
    /// 逐块操作随即按新样式重渲染。
    fn apply_merge_accept_style(&mut self, style: MergeAcceptStyle, cx: &mut Context<Self>) {
        if self.settings.merge_accept_style == style {
            return;
        }
        self.settings.merge_accept_style = style;
        let _ = self.settings.save();
        set_merge_accept_style(style);
        cx.emit(SettingsEvent::MergeAcceptStyleChanged(style));
        cx.notify();
    }

    /// 应用毛玻璃开关：更新全局标志并发事件，Workbench
    /// 随即切换全部窗口的背景外观并重渲染 chrome 半透明层。
    fn apply_glass(&mut self, glass: bool, cx: &mut Context<Self>) {
        if self.settings.glass == glass {
            return;
        }
        self.settings.glass = glass;
        let _ = self.settings.save();
        theme::set_glass(glass);
        cx.emit(SettingsEvent::GlassChanged(glass));
        cx.notify();
    }

    /// 分段控件（MD3 Segmented Button 描边形态）：纯描边
    /// 圆角胶囊容器、相邻分段间 1px 纵向分隔线，选中段
    /// secondaryContainer 填充 + 勾选图标 + 半粗，未选中段
    /// 次级文字、悬停现底。键盘区位落在本控件时整组描边
    /// 换强调色，提示左右键作用于此。
    #[allow(clippy::too_many_arguments)]
    fn segmented<T>(
        &self,
        id_prefix: &'static str,
        options: &[(T, &'static str)],
        current: T,
        focused: bool,
        colors: &theme::FlintEditColors,
        cx: &mut Context<Self>,
        apply: fn(&mut Self, T, &mut Context<Self>),
    ) -> Div
    where
        T: std::marker::Copy + PartialEq + 'static,
    {
        let mut row = div()
            .flex()
            .flex_row()
            .mx_2()
            .mb_1()
            .rounded_full()
            .overflow_hidden()
            .border_1()
            .border_color(if focused {
                colors.accent
            } else {
                colors.border_subtle
            });
        for (index, (value, label)) in options.iter().enumerate() {
            let selected = *value == current;
            let value = *value;
            if index > 0 {
                // 相邻分段间的 1px 纵向分隔线（MD3 outline）。
                row = row.child(div().w(px(1.)).flex_shrink_0().bg(colors.border_subtle));
            }
            row = row.child(
                div()
                    .id(ElementId::Name(SharedString::from(format!(
                        "{id_prefix}-{index}"
                    ))))
                    .flex_1()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .px_2()
                    .py_1p5()
                    .cursor_pointer()
                    .text_size(px(crate::ui_kit::theme::ui_font_size()))
                    .when(selected, |d| {
                        // MD3 Segmented Button 选中段：secondaryContainer。
                        d.bg(colors.rail_active_bg)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.rail_fg)
                    })
                    .when(!selected, |d| {
                        d.text_color(colors.text_secondary)
                            .hover(|s| s.bg(colors.surface_hover).text_color(colors.text))
                    })
                    // 选中勾选指示与 Filter chip 同一形态，
                    // 语义不只靠颜色（DESIGN.md §9）。
                    .when(selected, |d| {
                        d.child(
                            icon(FlintIconName::Check)
                                .text_color(colors.rail_fg)
                                .size(px(theme::ICON_SM)),
                        )
                    })
                    .child(SharedString::from(label.to_string()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        apply(this, value, cx);
                    })),
            );
        }
        row
    }

    /// 字号步进器行：标签 + 范围提示，右侧 [−] 数值 px [+]
    /// 与「恢复默认」。到上下限时对应按钮禁用（弱化、无手型、
    /// 点击无操作），已是默认值时恢复按钮禁用。
    fn font_stepper(
        &self,
        label: &str,
        current: f32,
        is_mono: bool,
        focused: bool,
        colors: &theme::FlintEditColors,
        cx: &mut Context<Self>,
    ) -> Div {
        let (min, max) = if is_mono {
            (MONO_FONT_SIZE_MIN, MONO_FONT_SIZE_MAX)
        } else {
            (UI_FONT_SIZE_MIN, UI_FONT_SIZE_MAX)
        };
        let (can_dec, can_inc, is_default) =
            font_stepper_state(current, min, max, DEFAULT_FONT_SIZE_PX);
        let kind = if is_mono { "mono" } else { "ui" };

        let step_button =
            |id: String, glyph: &'static str, enabled: bool, delta: f32, cx: &mut Context<Self>| {
                div()
                    .id(ElementId::Name(SharedString::from(id)))
                    .w(px(26.))
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(crate::ui_kit::theme::RADIUS_MD))
                    .border_1()
                    .border_color(colors.border_subtle)
                    .text_size(px(crate::ui_kit::theme::ui_font_size()))
                    .when(enabled, |d| {
                        d.bg(colors.surface_hover)
                            .text_color(colors.text)
                            .cursor_pointer()
                            .hover(|s| s.bg(colors.surface_active))
                    })
                    .when(!enabled, |d| {
                        d.bg(colors.surface_input).text_color(colors.text_muted)
                    })
                    .child(glyph)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if enabled {
                            this.step_font_size(is_mono, delta, cx);
                        }
                    }))
            };

        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_3()
            .mx_2()
            .px_2()
            .py_1p5()
            .rounded(px(crate::ui_kit::theme::RADIUS_MD))
            .border_1()
            .border_color(if focused {
                colors.accent
            } else {
                transparent_black()
            })
            .text_size(px(crate::ui_kit::theme::ui_font_size()))
            .text_color(colors.text)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .child(SharedString::from(label.to_string()))
                    .child(
                        div()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(SharedString::from(format!("{min:.0}–{max:.0} px"))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(step_button(
                        format!("settings-font-{kind}-minus"),
                        "−",
                        can_dec,
                        -1.0,
                        cx,
                    ))
                    .child(
                        div()
                            .w(px(52.))
                            .flex()
                            .justify_center()
                            .text_size(px(crate::ui_kit::theme::ui_font_size()))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.text)
                            .child(SharedString::from(format!("{current:.0} px"))),
                    )
                    .child(step_button(
                        format!("settings-font-{kind}-plus"),
                        "+",
                        can_inc,
                        1.0,
                        cx,
                    ))
                    .child(
                        div()
                            .id(ElementId::Name(SharedString::from(format!(
                                "settings-font-{kind}-reset"
                            ))))
                            .px_2()
                            .py_1()
                            .rounded(px(crate::ui_kit::theme::RADIUS_MD))
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .when(!is_default, |d| {
                                d.text_color(colors.accent_text)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(colors.surface_hover))
                            })
                            .when(is_default, |d| d.text_color(colors.text_muted))
                            .child(i18n::tr("Reset", "恢复默认"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !is_default {
                                    this.reset_font_size(is_mono, cx);
                                }
                            })),
                    ),
            )
    }

    /// 字号步进（`delta` 为 ±1）：到界无操作（不保存、不发事件），
    /// 其余夹取、保存、发事件。
    fn step_font_size(&mut self, is_mono: bool, delta: f32, cx: &mut Context<Self>) {
        let (value, min, max) = if is_mono {
            (
                self.settings.mono_font_size_px,
                MONO_FONT_SIZE_MIN,
                MONO_FONT_SIZE_MAX,
            )
        } else {
            (
                self.settings.font_size_px,
                UI_FONT_SIZE_MIN,
                UI_FONT_SIZE_MAX,
            )
        };
        let next = (value + delta).clamp(min, max);
        if (next - value).abs() < f32::EPSILON {
            return;
        }
        if is_mono {
            self.settings.mono_font_size_px = next;
        } else {
            self.settings.font_size_px = next;
        }
        let _ = self.settings.save();
        cx.emit(SettingsEvent::FontSizeChanged {
            ui: self.settings.font_size_px,
            mono: self.settings.mono_font_size_px,
        });
        cx.notify();
    }

    /// 字号恢复默认（13 px）；已是默认值时无操作。
    fn reset_font_size(&mut self, is_mono: bool, cx: &mut Context<Self>) {
        let value = if is_mono {
            self.settings.mono_font_size_px
        } else {
            self.settings.font_size_px
        };
        if (value - DEFAULT_FONT_SIZE_PX).abs() < f32::EPSILON {
            return;
        }
        if is_mono {
            self.settings.mono_font_size_px = DEFAULT_FONT_SIZE_PX;
        } else {
            self.settings.font_size_px = DEFAULT_FONT_SIZE_PX;
        }
        let _ = self.settings.save();
        cx.emit(SettingsEvent::FontSizeChanged {
            ui: self.settings.font_size_px,
            mono: self.settings.mono_font_size_px,
        });
        cx.notify();
    }

    /// 键盘左右键调整当前区位控件的值（分段切换 / 字号步进 /
    /// 开关翻转），与点击走同一应用路径。
    fn adjust_focused(&mut self, delta: isize, cx: &mut Context<Self>) {
        match (self.category, self.kbd_zone) {
            (SettingsCategory::Appearance, 0) => {
                let options = [
                    ThemePreference::System,
                    ThemePreference::Dark,
                    ThemePreference::Light,
                ];
                let current = options
                    .iter()
                    .position(|pref| *pref == self.settings.theme)
                    .unwrap_or(0);
                let next = options[segmented_next(current, options.len(), delta)];
                self.apply_theme(next, cx);
            }
            (SettingsCategory::Appearance, 1) => {
                let options = [Language::English, Language::SimplifiedChinese];
                let current = options
                    .iter()
                    .position(|lang| *lang == self.settings.language)
                    .unwrap_or(0);
                let next = options[segmented_next(current, options.len(), delta)];
                self.apply_language(next, cx);
            }
            (SettingsCategory::Appearance, 2) => {
                self.step_font_size(false, delta as f32, cx);
            }
            (SettingsCategory::Appearance, 3) => {
                self.step_font_size(true, delta as f32, cx);
            }
            (SettingsCategory::Appearance, 4) => {
                let next = delta >= 0;
                self.apply_glass(next, cx);
            }
            (SettingsCategory::Git, 0) => {
                let options = [PullStrategy::Merge, PullStrategy::Rebase];
                let current = options
                    .iter()
                    .position(|strategy| *strategy == self.settings.pull_strategy)
                    .unwrap_or(0);
                let next = options[segmented_next(current, options.len(), delta)];
                self.apply_pull_strategy(next, cx);
            }
            (SettingsCategory::Git, 1) => {
                let options = [
                    SyncArrowStyle::Arrows,
                    SyncArrowStyle::Plain,
                    SyncArrowStyle::Hidden,
                ];
                let current = options
                    .iter()
                    .position(|style| *style == self.settings.sync_arrow_style)
                    .unwrap_or(0);
                let next = options[segmented_next(current, options.len(), delta)];
                self.apply_sync_arrow_style(next, cx);
            }
            (SettingsCategory::Git, 2) => {
                let options = [MergeAcceptStyle::Arrows, MergeAcceptStyle::Text];
                let current = options
                    .iter()
                    .position(|style| *style == self.settings.merge_accept_style)
                    .unwrap_or(0);
                let next = options[segmented_next(current, options.len(), delta)];
                self.apply_merge_accept_style(next, cx);
            }
            _ => {}
        }
    }

    /// 键盘移动区位（Tab / 上下键），循环绕回。
    fn move_kbd_zone(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = settings_zone_count(self.category);
        if count == 0 {
            return;
        }
        self.kbd_zone = next_settings_zone(self.kbd_zone, count, delta);
        cx.notify();
    }

    // ---- AI 档案 -------------------------------------------------------

    fn start_new_profile(
        &mut self,
        preset: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut draft = AiDraft {
            editing_id: Some(String::new()),
            ..AiDraft::default()
        };
        if let Some(p) = preset.and_then(|i| PRESETS.get(i)) {
            draft.provider = p.provider;
            draft.name = p.name.trim_end_matches("（本地）").to_string();
            if p.name.starts_with("自定义") {
                draft.name = String::new();
            }
            draft.base_url = p.base_url.to_string();
            draft.model = p.model.to_string();
        }
        self.ai_draft = draft;
        self.sync_ai_inputs(window, cx);
        cx.notify();
    }

    fn start_edit_profile(
        &mut self,
        profile: AiProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ai_draft = AiDraft {
            editing_id: Some(profile.id.clone()),
            provider: profile.provider,
            name: profile.name.clone(),
            base_url: profile.base_url.clone(),
            model: profile.model.clone(),
            key_input: String::new(),
            clear_key: false,
            key_ref: profile.key_ref.clone(),
            temperature: profile
                .temperature
                .map(|t| t.to_string())
                .unwrap_or_default(),
            max_tokens: profile
                .max_tokens
                .map(|t| t.to_string())
                .unwrap_or_default(),
            timeout_secs: profile
                .timeout_secs
                .map(|t| t.to_string())
                .unwrap_or_default(),
            status: None,
            fetched_models: Vec::new(),
        };
        self.sync_ai_inputs(window, cx);
        cx.notify();
    }

    fn draft_profile(&self) -> Result<AiProfile, String> {
        let parse_opt = |label: &str, text: &str| -> Result<Option<String>, String> {
            let t = text.trim();
            if t.is_empty() {
                Ok(None)
            } else {
                let _ = label;
                Ok(Some(t.to_string()))
            }
        };
        let temperature = parse_opt("temperature", &self.ai_draft.temperature)?
            .map(|t| {
                t.parse::<f32>().map_err(|_| {
                    i18n::tr(
                        "Temperature is not a valid number",
                        "Temperature 不是合法数字",
                    )
                    .to_string()
                })
            })
            .transpose()?;
        let max_tokens = parse_opt("max_tokens", &self.ai_draft.max_tokens)?
            .map(|t| {
                t.parse::<u32>().map_err(|_| {
                    i18n::tr(
                        "Max tokens is not a valid integer",
                        "Max tokens 不是合法整数",
                    )
                    .to_string()
                })
            })
            .transpose()?;
        let timeout_secs = parse_opt("timeout", &self.ai_draft.timeout_secs)?
            .map(|t| {
                t.parse::<u64>().map_err(|_| {
                    i18n::tr("Timeout is not a valid integer", "超时不是合法整数").to_string()
                })
            })
            .transpose()?;
        let id = match self.ai_draft.editing_id.as_deref() {
            Some("") | None => {
                let millis = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                let mut candidate = format!("p{millis}");
                let mut n = 1;
                while self.settings.ai.profiles.iter().any(|p| p.id == candidate) {
                    candidate = format!("p{millis}-{n}");
                    n += 1;
                }
                candidate
            }
            Some(id) => id.to_string(),
        };
        let profile = AiProfile {
            id,
            name: self.ai_draft.name.trim().to_string(),
            provider: self.ai_draft.provider,
            base_url: self.ai_draft.base_url.trim().to_string(),
            model: self.ai_draft.model.trim().to_string(),
            temperature,
            max_tokens,
            timeout_secs,
            key_ref: self.ai_draft.key_ref.clone(),
        };
        profile.validate().map_err(|e| e.message)?;
        Ok(profile)
    }

    /// 保存草稿档案：key 三态落本地文件（后台线程，不阻塞 UI）。
    fn save_ai_profile(&mut self, cx: &mut Context<Self>) {
        let profile = match self.draft_profile() {
            Ok(p) => p,
            Err(msg) => {
                self.ai_draft.status = Some(msg);
                cx.notify();
                return;
            }
        };
        let edit = if self.ai_draft.clear_key {
            KeyEdit::Clear
        } else {
            KeyEdit::from_input(&self.ai_draft.key_input)
        };
        let Some(generation) = self.ai_ops.begin_save() else {
            return;
        };
        self.ai_draft.status = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    let vault = KeyVault::new();
                    let key_ref =
                        apply_key_edit(&vault, &profile.id, profile.key_ref.as_deref(), &edit)?;
                    let mut profile = profile;
                    profile.key_ref = key_ref;
                    Ok::<_, String>(profile)
                })
                .await;
            this.update(cx, |this, cx| {
                if !this.ai_ops.finish_save(generation) {
                    cx.notify();
                    return;
                }
                match outcome {
                    Ok(profile) => {
                        let id = profile.id.clone();
                        if let Some(existing) =
                            this.settings.ai.profiles.iter_mut().find(|p| p.id == id)
                        {
                            *existing = profile;
                        } else {
                            this.settings.ai.profiles.push(profile);
                            if this.settings.ai.default_profile_id.is_none() {
                                this.settings.ai.default_profile_id = Some(id.clone());
                            }
                        }
                        let _ = this.settings.save();
                        this.ai_draft.status = Some(i18n::tr("Saved", "已保存").to_string());
                        // 保存后留在编辑态（id 落盘），key 输入清空 = 保持。
                        this.ai_draft.editing_id = Some(id);
                        this.ai_draft.key_input.clear();
                        this.ai_draft.clear_key = false;
                        if let Some(p) = this
                            .settings
                            .ai
                            .profiles
                            .iter()
                            .find(|p| Some(&p.id) == this.ai_draft.editing_id.as_ref())
                        {
                            this.ai_draft.key_ref = p.key_ref.clone();
                        }
                    }
                    Err(msg) => {
                        this.ai_draft.status = Some(if i18n::is_zh() {
                            format!("保存失败：{msg}")
                        } else {
                            format!("Save failed: {msg}")
                        });
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn delete_ai_profile(&mut self, id: String, cx: &mut Context<Self>) {
        let key_ref = self
            .settings
            .ai
            .profiles
            .iter()
            .find(|p| p.id == id)
            .and_then(|p| p.key_ref.clone());
        self.settings.ai.profiles.retain(|p| p.id != id);
        if self.settings.ai.default_profile_id.as_deref() == Some(id.as_str()) {
            self.settings.ai.default_profile_id =
                self.settings.ai.profiles.first().map(|p| p.id.clone());
        }
        if self.ai_draft.editing_id.as_deref() == Some(id.as_str()) {
            self.ai_ops.cancel_all();
            self.ai_draft = AiDraft::default();
        }
        let _ = self.settings.save();
        cx.notify();
        // key 删除放后台，不阻塞 UI。
        cx.spawn(async move |_this, cx| {
            cx.background_executor()
                .spawn(async move {
                    let vault = KeyVault::new();
                    if let Some(r) = key_ref {
                        vault.delete(&r);
                    }
                    vault.delete(&id);
                })
                .await;
        })
        .detach();
    }

    /// 拉取模型列表（后台线程）；失败保留手填 model，不阻塞保存。
    fn fetch_ai_models(&mut self, cx: &mut Context<Self>) {
        // 拉取不要求 model 已填：临时给占位通过校验路径之外的构建。
        let mut profile = match self.draft_profile() {
            Ok(p) => p,
            Err(_) => {
                // 仅 base_url 必填时手工构造。
                let mut p = AiProfile::new("draft", "draft");
                p.provider = self.ai_draft.provider;
                p.base_url = self.ai_draft.base_url.trim().to_string();
                p.model = "draft".to_string();
                p.key_ref = self.ai_draft.key_ref.clone();
                if p.base_url.is_empty() {
                    self.ai_draft.status =
                        Some(i18n::tr("Enter a Base URL first", "请先填 Base URL").to_string());
                    cx.notify();
                    return;
                }
                p
            }
        };
        profile.model = if profile.model.is_empty() {
            "draft".to_string()
        } else {
            profile.model
        };
        let key_input = self.ai_draft.key_input.trim().to_string();
        let Some(generation) = self.ai_ops.begin_fetch() else {
            return;
        };
        self.ai_draft.status =
            Some(i18n::tr("Fetching model list…", "正在拉取模型列表…").to_string());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    let key = if !key_input.is_empty() {
                        Some(key_input)
                    } else {
                        profile
                            .key_ref
                            .as_deref()
                            .and_then(|r| KeyVault::new().get(r))
                    };
                    fetch_models(&profile, key.as_deref())
                })
                .await;
            this.update(cx, |this, cx| {
                if !this.ai_ops.finish_fetch(generation) {
                    cx.notify();
                    return;
                }
                match outcome {
                    Ok(models) if !models.is_empty() => {
                        this.ai_draft.status = Some(if i18n::is_zh() {
                            format!("拉取到 {} 个模型，点击填入", models.len())
                        } else {
                            format!("Fetched {} models; click to fill", models.len())
                        });
                        this.ai_draft.fetched_models = models;
                    }
                    Ok(_) => {
                        this.ai_draft.status = Some(
                            i18n::tr(
                                "Endpoint returned no models; enter Model manually",
                                "端点未返回模型，可手填 Model",
                            )
                            .to_string(),
                        );
                    }
                    Err(e) => {
                        this.ai_draft.status = Some(if i18n::is_zh() {
                            format!("拉取失败：{}（可手填 Model）", e.message)
                        } else {
                            format!("Fetch failed: {} (enter Model manually)", e.message)
                        });
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn small_button(
        &self,
        id: String,
        label: &str,
        colors: &theme::FlintEditColors,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        div()
            .id(ElementId::Name(SharedString::from(id)))
            .px_2()
            .py_0p5()
            .rounded(px(crate::ui_kit::theme::RADIUS_SM))
            .cursor_pointer()
            .bg(colors.surface_hover)
            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
            .text_color(colors.text)
            .hover(|s| s.bg(colors.surface_active))
            .child(SharedString::from(label.to_string()))
            .on_click(cx.listener(move |this, _, window, cx| {
                on_click(this, window, cx);
            }))
    }

    fn ai_field_row(&self, label: &str, field: AiField, colors: &theme::FlintEditColors) -> Div {
        let mut row = div().flex().flex_row().items_center().gap_2().px_2().child(
            div()
                .w(px(110.))
                .flex_shrink_0()
                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                .text_color(colors.text_muted)
                .child(SharedString::from(label.to_string())),
        );
        if let Some(input) = self.ai_input(field) {
            row = row.child(div().flex_1().min_w_0().child(Input::new(&input)));
        }
        row
    }

    fn ai_section(
        &self,
        colors: &theme::FlintEditColors,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut out: Vec<AnyElement> = Vec::new();
        out.push(
            Self::section_title(i18n::tr("AI Model Profiles", "AI 模型档案"), colors)
                .into_any_element(),
        );
        out.push(
            div()
                .px_2()
                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                .text_color(colors.text_muted)
                .child(i18n::tr(
                    "Generating a commit sends the staged diff to the configured endpoint.",
                    "生成 Commit 时会把暂存 diff 发送到所配置端点。",
                ))
                .into_any_element(),
        );
        // 档案列表
        if self.settings.ai.profiles.is_empty() {
            out.push(
                div()
                    .px_2()
                    .py_1()
                    .text_size(px(crate::ui_kit::theme::ui_font_size()))
                    .text_color(colors.text_muted)
                    .child(i18n::tr(
                        "No AI profile yet; create one from a preset below.",
                        "尚未配置 AI 档案，从下方预设新建。",
                    ))
                    .into_any_element(),
            );
        }
        for profile in self.settings.ai.profiles.clone() {
            let is_default =
                self.settings.ai.default_profile_id.as_deref() == Some(profile.id.as_str());
            let editing = self.ai_draft.editing_id.as_deref() == Some(profile.id.as_str());
            let edit_profile = profile.clone();
            let default_id = profile.id.clone();
            let delete_id = profile.id.clone();
            let key_hint = if profile.key_ref.is_some() {
                "key ••••••••"
            } else {
                i18n::tr("No key", "无 key")
            };
            let row = div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                .bg(if editing {
                    colors.surface_hover
                } else {
                    colors.surface_overlay
                })
                .child(
                    div()
                        .id(ElementId::Name(SharedString::from(format!(
                            "ai-profile-{}",
                            profile.id
                        ))))
                        .flex_1()
                        .min_w_0()
                        .cursor_pointer()
                        .text_size(px(crate::ui_kit::theme::ui_font_size()))
                        .text_color(colors.text)
                        .child(SharedString::from(format!(
                            "{}{} · {} · {}",
                            profile.name,
                            if is_default {
                                i18n::tr(" (default)", "（默认）")
                            } else {
                                ""
                            },
                            profile.model,
                            key_hint
                        )))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.start_edit_profile(edit_profile.clone(), window, cx);
                        })),
                )
                .child(self.small_button(
                    format!("ai-default-{}", profile.id),
                    i18n::tr("Set default", "设为默认"),
                    colors,
                    cx,
                    move |this, _, cx| {
                        this.settings.ai.default_profile_id = Some(default_id.clone());
                        let _ = this.settings.save();
                        cx.notify();
                    },
                ))
                .child(self.small_button(
                    format!("ai-delete-{}", profile.id),
                    i18n::tr("Delete", "删除"),
                    colors,
                    cx,
                    move |this, _, cx| {
                        this.delete_ai_profile(delete_id.clone(), cx);
                    },
                ));
            out.push(row.into_any_element());
        }
        // 预设新建
        let mut presets = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .child(
                div()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.text_muted)
                    .child(i18n::tr("New:", "新建：")),
            );
        for (i, preset) in PRESETS.iter().enumerate() {
            presets = presets.child(self.small_button(
                format!("ai-preset-{i}"),
                preset.name,
                colors,
                cx,
                move |this, window, cx| {
                    this.start_new_profile(Some(i), window, cx);
                },
            ));
        }
        out.push(presets.into_any_element());

        // 编辑表单
        if self.ai_draft.editing_id.is_some() {
            let mut provider_row = div().flex().flex_row().items_center().gap_2().px_2().child(
                div()
                    .w(px(110.))
                    .flex_shrink_0()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.text_muted)
                    .child(i18n::tr("Provider", "服务商")),
            );
            for kind in ProviderKind::ALL {
                let selected = self.ai_draft.provider == kind;
                provider_row = provider_row.child(
                    div()
                        .id(ElementId::Name(SharedString::from(format!(
                            "ai-provider-{}",
                            kind.as_str()
                        ))))
                        .px_2()
                        .py_0p5()
                        .rounded(px(crate::ui_kit::theme::RADIUS_MD))
                        .cursor_pointer()
                        .bg(if selected {
                            colors.accent
                        } else {
                            colors.surface_hover
                        })
                        .when(!selected, |d| {
                            d.hover(|s| s.bg(colors.surface_active))
                                .active(|s| s.bg(colors.surface_active))
                        })
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(if selected {
                            colors.accent_fg
                        } else {
                            colors.text
                        })
                        .child(kind.label())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.ai_draft.provider = kind;
                            cx.notify();
                        })),
                );
            }
            out.push(provider_row.into_any_element());
            out.push(
                self.ai_field_row(i18n::tr("Name", "名称"), AiField::Name, colors)
                    .into_any_element(),
            );
            out.push(
                self.ai_field_row("Base URL", AiField::BaseUrl, colors)
                    .into_any_element(),
            );
            out.push(
                self.ai_field_row("Model", AiField::Model, colors)
                    .into_any_element(),
            );
            if !self.ai_draft.fetched_models.is_empty() {
                let mut models = div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap_1()
                    .px_2()
                    .pl(px(126.));
                for model in self.ai_draft.fetched_models.iter().take(12) {
                    let m = model.clone();
                    models = models.child(self.small_button(
                        format!("ai-model-{model}"),
                        model,
                        colors,
                        cx,
                        move |this, window, cx| {
                            this.ai_draft.model = m.clone();
                            this.sync_ai_inputs(window, cx);
                            cx.notify();
                        },
                    ));
                }
                out.push(models.into_any_element());
            }
            out.push(
                self.ai_field_row("API Key", AiField::Key, colors)
                    .into_any_element(),
            );
            let key_state = if self.ai_draft.clear_key {
                i18n::tr("Stored key will be cleared on save", "保存后清除已存 key").to_string()
            } else if self.ai_draft.key_ref.is_some() {
                i18n::tr(
                    "Set (••••••••); blank keeps, new value replaces",
                    "已设置（••••••••），留空保持，填新值替换",
                )
                .to_string()
            } else {
                i18n::tr(
                    "Not set (may stay blank for local runtimes)",
                    "未设置（本地运行时可留空）",
                )
                .to_string()
            };
            let mut key_row = div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .px_2()
                .pl(px(126.))
                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                .text_color(colors.text_muted)
                .child(SharedString::from(key_state));
            if self.ai_draft.key_ref.is_some() && !self.ai_draft.clear_key {
                key_row = key_row.child(self.small_button(
                    "ai-clear-key".into(),
                    i18n::tr("Clear Key", "清除 Key"),
                    colors,
                    cx,
                    |this, _, cx| {
                        this.ai_draft.clear_key = true;
                        this.ai_draft.key_input.clear();
                        cx.notify();
                    },
                ));
            }
            out.push(key_row.into_any_element());
            out.push(
                self.ai_field_row("Temperature", AiField::Temperature, colors)
                    .into_any_element(),
            );
            out.push(
                self.ai_field_row("Max Tokens", AiField::MaxTokens, colors)
                    .into_any_element(),
            );
            out.push(
                self.ai_field_row(
                    i18n::tr("Timeout (s)", "超时（秒）"),
                    AiField::Timeout,
                    colors,
                )
                .into_any_element(),
            );
            let fetch_label = if self.ai_ops.fetching {
                i18n::tr("Fetching…", "拉取中…")
            } else {
                i18n::tr("Fetch Models", "拉取模型")
            };
            let save_label = if self.ai_ops.saving {
                i18n::tr("Saving…", "保存中…")
            } else {
                i18n::tr("Save Profile", "保存档案")
            };
            let actions = div()
                .flex()
                .flex_row()
                .gap_2()
                .px_2()
                .py_1()
                .child(self.small_button(
                    "ai-fetch-models".into(),
                    fetch_label,
                    colors,
                    cx,
                    |this, _, cx| {
                        if !this.ai_ops.fetching && !this.ai_ops.saving {
                            this.fetch_ai_models(cx);
                        }
                    },
                ))
                .child(self.small_button(
                    "ai-save-profile".into(),
                    save_label,
                    colors,
                    cx,
                    |this, _, cx| {
                        if !this.ai_ops.saving && !this.ai_ops.fetching {
                            this.save_ai_profile(cx);
                        }
                    },
                ))
                .child(self.small_button(
                    "ai-cancel-edit".into(),
                    i18n::tr("Cancel Editing", "取消编辑"),
                    colors,
                    cx,
                    |this, window, cx| {
                        this.ai_ops.cancel_all();
                        this.ai_draft = AiDraft::default();
                        this.sync_ai_inputs(window, cx);
                        cx.notify();
                    },
                ));
            out.push(actions.into_any_element());
            if let Some(status) = &self.ai_draft.status {
                out.push(
                    div()
                        .px_2()
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(SharedString::from(status.clone()))
                        .into_any_element(),
                );
            }
        }

        // AI Commit 选项
        out.push(Self::section_title("AI Commit", colors).into_any_element());
        let mut lang_row = div().flex().flex_row().items_center().gap_2().px_2().child(
            div()
                .w(px(110.))
                .flex_shrink_0()
                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                .text_color(colors.text_muted)
                .child(i18n::tr("Commit Language", "语言")),
        );
        for lang in CommitLanguage::ALL {
            let selected = self.settings.ai.commit_language == lang;
            lang_row = lang_row.child(
                chip(
                    ElementId::Name(SharedString::from(format!("ai-lang-{}", lang.label()))),
                    lang.label(),
                    ChipKind::Filter,
                    selected,
                    colors,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.settings.ai.commit_language = lang;
                    let _ = this.settings.save();
                    cx.notify();
                })),
            );
        }
        out.push(lang_row.into_any_element());
        let conventional = self.settings.ai.conventional_commits;
        out.push(
            div()
                .id("ai-conventional")
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .px_2()
                .py_1()
                .cursor_pointer()
                .text_size(px(crate::ui_kit::theme::ui_font_size()))
                .text_color(colors.text)
                .hover(|s| s.bg(colors.surface_hover))
                .child(switch(conventional, colors))
                .child(SharedString::from(if i18n::is_zh() {
                    format!(
                        "Conventional Commits 格式（{}）",
                        if conventional { "开" } else { "关" }
                    )
                } else {
                    format!(
                        "Conventional Commits format ({})",
                        if conventional { "On" } else { "Off" }
                    )
                }))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.settings.ai.conventional_commits = !this.settings.ai.conventional_commits;
                    let _ = this.settings.save();
                    cx.notify();
                }))
                .into_any_element(),
        );
        // 最近标题条数步进
        let recent = self.settings.ai.recent_titles;
        out.push(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px_2()
                .py_1()
                .text_size(px(crate::ui_kit::theme::ui_font_size()))
                .text_color(colors.text)
                .child(i18n::tr("Style reference commits", "风格参考提交标题条数"))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(self.small_button(
                            "ai-recent-minus".into(),
                            "−",
                            colors,
                            cx,
                            |this, _, cx| {
                                this.settings.ai.recent_titles =
                                    this.settings.ai.recent_titles.saturating_sub(1);
                                let _ = this.settings.save();
                                cx.notify();
                            },
                        ))
                        .child(SharedString::from(recent.to_string()))
                        .child(self.small_button(
                            "ai-recent-plus".into(),
                            "+",
                            colors,
                            cx,
                            |this, _, cx| {
                                this.settings.ai.recent_titles =
                                    (this.settings.ai.recent_titles + 1).min(20);
                                let _ = this.settings.save();
                                cx.notify();
                            },
                        )),
                )
                .into_any_element(),
        );
        out.push(
            self.ai_field_row(
                i18n::tr("Extra Instructions", "补充指令"),
                AiField::CustomInstructions,
                colors,
            )
            .into_any_element(),
        );
        out.push(
            div()
                .flex()
                .flex_row()
                .px_2()
                .py_1()
                .child(self.small_button(
                    "ai-save-custom".into(),
                    i18n::tr("Save Instructions", "保存补充指令"),
                    colors,
                    cx,
                    |this, _, cx| {
                        this.settings.ai.custom_instructions = this.custom_instructions.clone();
                        let _ = this.settings.save();
                        this.ai_draft.status =
                            Some(i18n::tr("Instructions saved", "补充指令已保存").to_string());
                        cx.notify();
                    },
                ))
                .into_any_element(),
        );
        out
    }

    /// 小节标题（12px 次要文字，全大写不是必须的，这里只做视觉分区）。
    fn section_title(label: &str, colors: &theme::FlintEditColors) -> Div {
        div()
            .px_2()
            .pt_2()
            .pb_1()
            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
            .text_color(colors.text_muted)
            .child(SharedString::from(label.to_string()))
    }
}

impl Default for SettingsModal {
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsModal {
    fn category_nav_item(
        &self,
        category: SettingsCategory,
        label: &'static str,
        colors: &theme::FlintEditColors,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let selected = self.category == category;
        div()
            .id(ElementId::Name(SharedString::from(format!(
                "settings-nav-{}",
                match category {
                    SettingsCategory::Appearance => "appearance",
                    SettingsCategory::Git => "git",
                    SettingsCategory::Ai => "ai",
                }
            ))))
            .px_2()
            .py_1p5()
            .rounded(px(crate::ui_kit::theme::RADIUS_MD))
            .cursor_pointer()
            .text_size(px(crate::ui_kit::theme::ui_font_size()))
            .text_color(if selected {
                colors.text
            } else {
                colors.text_muted
            })
            .when(selected, |d| d.bg(colors.surface_active))
            .when(!selected, |d| d.hover(|s| s.bg(colors.surface_hover)))
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.category = category;
                this.kbd_zone = 0;
                // 切页回到内容顶部，避免沿用上一分类的滚动位置。
                this.scroll.scroll_to_top_of_item(0);
                cx.notify();
            }))
    }

    fn row_divider(colors: &theme::FlintEditColors) -> Div {
        div().mx_2().h(px(1.)).bg(colors.border_hairline)
    }

    fn group_card(children: Vec<AnyElement>, colors: &theme::FlintEditColors) -> Div {
        group_card(children, colors)
    }
}

impl Render for SettingsModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);
        if !self.open {
            return div().into_any_element();
        }
        let settings = self.settings.clone();
        // 固定高度：只随窗口封顶，不随分类内容伸缩。
        let card_h = (window.bounds().size.height - px(64.)).min(px(SETTINGS_HEIGHT));

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_md()))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.text)
                    .child(i18n::tr("Settings", "设置")),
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
                            .child(i18n::tr(
                                "Tab / arrows to adjust · Esc to close",
                                "Tab / 方向键调整 · Esc 关闭",
                            )),
                    )
                    .child(
                        FlintButton::icon_only(FlintIconName::X)
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .muted(true)
                            .tooltip(i18n::tr("Close", "关闭"))
                            .render(&colors)
                            .id("settings-modal-close")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.hide_and_restore(window, cx);
                                cx.notify();
                            })),
                    ),
            );

        let nav = div()
            .w(px(SETTINGS_NAV_WIDTH))
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap_1()
            .child(self.category_nav_item(
                SettingsCategory::Appearance,
                i18n::tr("Appearance", "外观"),
                &colors,
                cx,
            ))
            .child(self.category_nav_item(SettingsCategory::Git, "Git", &colors, cx))
            .child(self.category_nav_item(SettingsCategory::Ai, "AI", &colors, cx));

        let content = match self.category {
            SettingsCategory::Appearance => div()
                .flex()
                .flex_col()
                .w_full()
                .gap_4()
                .child(Self::group_card(
                    vec![
                        Self::section_title(i18n::tr("Theme", "主题"), &colors).into_any_element(),
                        self.segmented(
                            "settings-theme",
                            &[
                                (
                                    ThemePreference::System,
                                    i18n::tr("Follow System", "跟随系统"),
                                ),
                                (ThemePreference::Dark, i18n::tr("Dark", "深色")),
                                (ThemePreference::Light, i18n::tr("Light", "浅色")),
                            ],
                            settings.theme,
                            self.kbd_zone == 0,
                            &colors,
                            cx,
                            Self::apply_theme,
                        )
                        .into_any_element(),
                    ],
                    &colors,
                ))
                .child(Self::group_card(
                    vec![
                        Self::section_title(i18n::tr("Language", "语言"), &colors)
                            .into_any_element(),
                        self.segmented(
                            "settings-language",
                            &[
                                (Language::English, Language::English.native_name()),
                                (
                                    Language::SimplifiedChinese,
                                    Language::SimplifiedChinese.native_name(),
                                ),
                            ],
                            settings.language,
                            self.kbd_zone == 1,
                            &colors,
                            cx,
                            Self::apply_language,
                        )
                        .into_any_element(),
                    ],
                    &colors,
                ))
                .child(Self::group_card(
                    vec![
                        Self::section_title(i18n::tr("Font Size", "字号"), &colors).into_any_element(),
                        self.font_stepper(
                            i18n::tr("Interface Font", "界面字号"),
                            settings.font_size_px,
                            false,
                            self.kbd_zone == 2,
                            &colors,
                            cx,
                        )
                        .into_any_element(),
                        Self::row_divider(&colors).into_any_element(),
                        self.font_stepper(
                            i18n::tr("Editor Font", "编辑器字号"),
                            settings.mono_font_size_px,
                            true,
                            self.kbd_zone == 3,
                            &colors,
                            cx,
                        )
                        .into_any_element(),
                    ],
                    &colors,
                ))
                .child(Self::group_card(
                    vec![
                        Self::section_title(i18n::tr("Glass", "毛玻璃"), &colors)
                            .into_any_element(),
                        self.segmented(
                            "settings-glass",
                            &[
                                (true, i18n::tr("On", "开")),
                                (false, i18n::tr("Off", "关")),
                            ],
                            settings.glass,
                            self.kbd_zone == 4,
                            &colors,
                            cx,
                            Self::apply_glass,
                        )
                        .into_any_element(),
                        div()
                            .px_2()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(i18n::tr("Blurred window background behind the sidebar and toolbars; the editor stays opaque. Falls back where the platform has no blur.", "侧栏与工具栏后透出模糊的窗口背景；编辑区保持不透明。平台不支持模糊时自动回退。"))
                            .into_any_element(),
                    ],
                    &colors,
                ))
                .into_any_element(),
            SettingsCategory::Git => div()
                .flex()
                .flex_col()
                .w_full()
                .gap_4()
                .child(Self::group_card(
                    vec![
                        Self::section_title(i18n::tr("Pull Strategy", "Pull 策略"), &colors).into_any_element(),
                        self.segmented(
                            "settings-pull",
                            &[
                                (PullStrategy::Merge, i18n::tr("Merge", "合并（Merge）")),
                                (
                                    PullStrategy::Rebase,
                                    i18n::tr("Rebase", "变基（Rebase）"),
                                ),
                            ],
                            settings.pull_strategy,
                            self.kbd_zone == 0,
                            &colors,
                            cx,
                            Self::apply_pull_strategy,
                        )
                        .into_any_element(),
                        div()
                            .px_2()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(i18n::tr("How Pull integrates when local and remote diverge; fast-forward is unaffected.", "本地与远程分叉时 Pull 的整合方式；可快进时不受此设置影响。"))
                            .into_any_element(),
                    ],
                    &colors,
                ))
                .child(Self::group_card(
                    vec![
                        Self::section_title(i18n::tr("Sync Count Style", "同步计数样式"), &colors).into_any_element(),
                        self.segmented(
                            "settings-sync-arrow",
                            &[
                                (SyncArrowStyle::Arrows, i18n::tr("Arrows ↑↓", "箭头 ↑↓")),
                                (SyncArrowStyle::Plain, i18n::tr("Plain +2 -0", "数字 +2 -0")),
                                (SyncArrowStyle::Hidden, i18n::tr("Hidden", "不显示")),
                            ],
                            settings.sync_arrow_style,
                            self.kbd_zone == 1,
                            &colors,
                            cx,
                            Self::apply_sync_arrow_style,
                        )
                        .into_any_element(),
                        div()
                            .px_2()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(i18n::tr("How ahead/behind counts appear in the branch pill and Pull/Push buttons.", "顶栏分支胶囊与 Pull / Push 按钮上 ahead / behind 计数的显示方式。"))
                            .into_any_element(),
                    ],
                    &colors,
                ))
                .child(Self::group_card(
                    vec![
                        Self::section_title(i18n::tr("Merge Accept Style", "合并采纳样式"), &colors).into_any_element(),
                        self.segmented(
                            "settings-merge-accept",
                            &[
                                (MergeAcceptStyle::Arrows, i18n::tr("Arrows » « ×", "箭头 » « ×")),
                                (MergeAcceptStyle::Text, i18n::tr("Text", "文字")),
                            ],
                            settings.merge_accept_style,
                            self.kbd_zone == 2,
                            &colors,
                            cx,
                            Self::apply_merge_accept_style,
                        )
                        .into_any_element(),
                        div()
                            .px_2()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(i18n::tr("Per-block actions in the merge resolver: arrows accept a side into the result, × ignores that side; or plain text buttons.", "三方合并里逐块操作的样式：箭头把该侧采纳进结果、× 忽略该侧；或用文字按钮。"))
                            .into_any_element(),
                    ],
                    &colors,
                ))
                .into_any_element(),
            SettingsCategory::Ai => {
                let mut column = div().flex().flex_col().w_full().gap_1();
                for element in self.ai_section(&colors, cx) {
                    column = column.child(element);
                }
                column.into_any_element()
            }
        };

        // 右栏统一滚动容器：内容长短只影响滚动，不影响卡片高度。
        let content = div()
            .id("settings-content-scroll")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(content);

        let body = div()
            .flex()
            .flex_row()
            .gap_5()
            .flex_1()
            .min_h_0()
            .child(nav)
            .child(content);

        let mut card =
            overlay_card_with_radius(vec![header.into_any_element()], &colors, theme::RADIUS_2XL)
                .id("settings-modal-card")
                .w(px(SETTINGS_WIDTH))
                .h(card_h)
                .p_5()
                .gap_4()
                .child(body)
                .child(
                    div()
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(SharedString::from(if i18n::is_zh() {
                            format!("设置保存在 {}", AppSettings::path().display())
                        } else {
                            format!("Settings are saved in {}", AppSettings::path().display())
                        })),
                );
        if let Some(focus) = &self.focus {
            card = card.track_focus(focus);
        }
        card = card.on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
            // Esc 永远关闭（AI 输入框聚焦时先退回卡片焦点）。
            if ev.keystroke.key == "escape" {
                cx.stop_propagation();
                if this.ai_input_focused {
                    this.ai_input_focused = false;
                    if let Some(focus) = &this.focus {
                        focus.focus(window, cx);
                    }
                } else {
                    this.hide_and_restore(window, cx);
                }
                cx.notify();
                return;
            }
            // AI 输入框聚焦时键盘归输入框；AI 分类本身是表单，
            // 回车关闭沿用旧行为。外观 / Git 分类走区位导航：
            // Tab 与上下键移动控件，左右键调整值
            //（分段与步进已即时生效）。
            if this.ai_input_focused {
                return;
            }
            if this.category == SettingsCategory::Ai {
                if ev.keystroke.key == "enter" {
                    this.hide_and_restore(window, cx);
                    cx.notify();
                }
                return;
            }
            match ev.keystroke.key.as_str() {
                "tab" => {
                    cx.stop_propagation();
                    let delta = if ev.keystroke.modifiers.shift { -1 } else { 1 };
                    this.move_kbd_zone(delta, cx);
                }
                "down" => {
                    cx.stop_propagation();
                    this.move_kbd_zone(1, cx);
                }
                "up" => {
                    cx.stop_propagation();
                    this.move_kbd_zone(-1, cx);
                }
                "left" | "-" => {
                    cx.stop_propagation();
                    this.adjust_focused(-1, cx);
                }
                "right" | "+" | "=" => {
                    cx.stop_propagation();
                    this.adjust_focused(1, cx);
                }
                _ => {}
            }
        }));
        card = card
            .occlude()
            .on_click(cx.listener(|_, _, _, cx| cx.stop_propagation()));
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
        assert_eq!(settings.language, Language::English);
    }

    #[test]
    fn settings_modal_size_is_fixed_across_categories() {
        // 固定宽高：切换分类只滚动右栏内容，卡片不伸缩。
        assert_eq!(SETTINGS_WIDTH, 720.0);
        assert_eq!(SETTINGS_HEIGHT, 600.0);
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
            mono_font_size_px: 13.0,
            pull_strategy: PullStrategy::Rebase,
            sync_arrow_style: SyncArrowStyle::Plain,
            merge_accept_style: MergeAcceptStyle::Text,
            ai: AiSettings::default(),
            language: Language::SimplifiedChinese,
            glass: false,
        };
        let text = serde_json::to_string(&settings).expect("设置应可序列化");
        let back = AppSettings::from_json(&text);
        assert_eq!(back, settings);
    }

    #[test]
    fn settings_ai_section_is_tolerant_and_never_stores_plain_key() {
        // AI 段损坏只丢 AI，不丢主题与字号。
        let back = AppSettings::from_json(
            r#"{"theme": "dark", "font_size_px": 15.0, "ai": {"profiles": "oops"}}"#,
        );
        assert_eq!(back.theme, ThemePreference::Dark);
        assert_eq!(back.font_size_px, 15.0);
        assert!(back.ai.profiles.is_empty());
        // 合法 AI 段完整保留，且序列化不含明文 key 字段。
        let back = AppSettings::from_json(
            r#"{"ai": {"profiles": [{"id": "p1", "name": "本地", "provider": "openai-compatible", "base_url": "http://localhost:11434/v1", "model": "llama3.1", "key_ref": "p1"}], "default_profile_id": "p1", "commit_language": "chinese", "conventional_commits": false}}"#,
        );
        assert_eq!(back.ai.profiles.len(), 1);
        assert_eq!(back.ai.default_profile().map(|p| p.id.as_str()), Some("p1"));
        assert_eq!(back.ai.commit_language, CommitLanguage::Chinese);
        assert!(!back.ai.conventional_commits);
        let text = serde_json::to_string(&back).unwrap();
        assert!(!text.contains("api_key"), "settings.json 不得落明文 key");
        // 旧版无 ai 字段补默认。
        let back = AppSettings::from_json(r#"{"theme": "dark"}"#);
        assert_eq!(back.ai, AiSettings::default());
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
        // 未知策略字面量只丢该字段，其余保留。
        let (back, dropped) =
            AppSettings::from_json_report(r#"{"pull_strategy": "squash", "font_size_px": 15.0}"#);
        assert_eq!(back.pull_strategy, PullStrategy::Merge);
        assert_eq!(back.font_size_px, 15.0);
        assert_eq!(dropped, vec!["pull_strategy"]);
    }

    #[test]
    fn settings_sync_arrow_style_defaults_to_arrows() {
        assert_eq!(
            AppSettings::default().sync_arrow_style,
            SyncArrowStyle::Arrows
        );
        let back = AppSettings::from_json(r#"{"sync_arrow_style": "plain"}"#);
        assert_eq!(back.sync_arrow_style, SyncArrowStyle::Plain);
        let back = AppSettings::from_json(r#"{"sync_arrow_style": "hidden"}"#);
        assert_eq!(back.sync_arrow_style, SyncArrowStyle::Hidden);
        let (back, dropped) =
            AppSettings::from_json_report(r#"{"sync_arrow_style": "emoji", "font_size_px": 15.0}"#);
        assert_eq!(back.sync_arrow_style, SyncArrowStyle::Arrows);
        assert_eq!(back.font_size_px, 15.0);
        assert_eq!(dropped, vec!["sync_arrow_style"]);
    }

    #[test]
    fn settings_merge_accept_style_defaults_to_arrows() {
        assert_eq!(
            AppSettings::default().merge_accept_style,
            MergeAcceptStyle::Arrows
        );
        let back = AppSettings::from_json(r#"{"merge_accept_style": "text"}"#);
        assert_eq!(back.merge_accept_style, MergeAcceptStyle::Text);
        let (back, dropped) = AppSettings::from_json_report(
            r#"{"merge_accept_style": "emoji", "font_size_px": 15.0}"#,
        );
        assert_eq!(back.merge_accept_style, MergeAcceptStyle::Arrows);
        assert_eq!(back.font_size_px, 15.0);
        assert_eq!(dropped, vec!["merge_accept_style"]);
    }

    #[test]
    fn settings_language_defaults_to_english_and_roundtrips() {
        // 旧版 settings.json 没有 language 字段时补默认 English，
        // 且不丢其它字段。
        let back = AppSettings::from_json(
            r#"{"theme": "dark", "font_size_px": 15.0, "mono_font_size_px": 14.0}"#,
        );
        assert_eq!(back.language, Language::English);
        assert_eq!(back.font_size_px, 15.0);
        let back = AppSettings::from_json(r#"{"language": "zh-CN"}"#);
        assert_eq!(back.language, Language::SimplifiedChinese);
        let back = AppSettings::from_json(r#"{"language": "en"}"#);
        assert_eq!(back.language, Language::English);
        // 未知语言字面量只丢该字段，其余保留。
        let (back, dropped) =
            AppSettings::from_json_report(r#"{"language": "fr", "theme": "dark"}"#);
        assert_eq!(back.language, Language::English);
        assert_eq!(back.theme, ThemePreference::Dark);
        assert_eq!(dropped, vec!["language"]);
    }

    #[test]
    fn settings_legacy_inline_blame_field_is_ignored() {
        // 行内 Blame 已移除：旧版 settings.json 的该字段解析时
        // 忽略、不连带丢其它设置，保存时不再写回。
        let (back, dropped) =
            AppSettings::from_json_report(r#"{"theme": "dark", "inline_blame": false}"#);
        assert_eq!(back.theme, ThemePreference::Dark);
        assert!(dropped.is_empty());
        let text = serde_json::to_string(&back).unwrap();
        assert!(!text.contains("inline_blame"));
    }

    #[test]
    fn settings_legacy_key_storage_field_is_ignored() {
        // 旧版本写入的存储偏好字段不再使用，解析时忽略、
        // 不连带丢其它设置。
        let back =
            AppSettings::from_json(r#"{"theme": "dark", "ai_key_storage": "system_keychain"}"#);
        assert_eq!(back.theme, ThemePreference::Dark);
    }

    #[test]
    fn settings_unknown_theme_drops_only_theme() {
        // 未知主题字面量（手改文件写错）只丢主题字段，
        // 字号等其余设置保留，不再整份静默重置。
        let (back, dropped) = AppSettings::from_json_report(
            r#"{"theme": "neon", "font_size_px": 15.0, "mono_font_size_px": 14.0}"#,
        );
        assert_eq!(back.theme, ThemePreference::System);
        assert_eq!(back.font_size_px, 15.0);
        assert_eq!(back.mono_font_size_px, 14.0);
        assert_eq!(dropped, vec!["theme"]);
    }

    #[test]
    fn settings_load_backs_up_unparseable_file_once() {
        let dir = std::env::temp_dir().join(format!("flint-settings-bak-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"theme": "neon", "font_size_px": 15.0}"#).unwrap();
        let loaded = AppSettings::load_from(&path);
        assert_eq!(loaded.font_size_px, 15.0);
        // 原文件未被改写（save 前不覆盖未解析内容），备份已生成。
        assert!(std::fs::read_to_string(&path).unwrap().contains("neon"));
        let backups: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("settings.json.bak-")
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert!(std::fs::read_to_string(backups[0].path())
            .unwrap()
            .contains("neon"));
        // 重复 load 不再生成第二份备份。
        let _ = AppSettings::load_from(&path);
        let count = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("settings.json.bak-")
            })
            .count();
        assert_eq!(count, 1);
        let _ = take_settings_notice();
        let _ = std::fs::remove_dir_all(&dir);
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

    #[test]
    fn segmented_next_wraps_both_ways() {
        assert_eq!(segmented_next(0, 3, 1), 1);
        assert_eq!(segmented_next(2, 3, 1), 0, "到末段绕回首段");
        assert_eq!(segmented_next(0, 3, -1), 2, "首段左移绕到末段");
        assert_eq!(segmented_next(0, 0, 1), 0, "空选项不 panic");
    }

    #[test]
    fn font_stepper_state_bounds_and_default() {
        assert_eq!(
            font_stepper_state(
                13.0,
                UI_FONT_SIZE_MIN,
                UI_FONT_SIZE_MAX,
                DEFAULT_FONT_SIZE_PX
            ),
            (true, true, true)
        );
        assert_eq!(
            font_stepper_state(
                UI_FONT_SIZE_MIN,
                UI_FONT_SIZE_MIN,
                UI_FONT_SIZE_MAX,
                DEFAULT_FONT_SIZE_PX
            ),
            (false, true, false)
        );
        assert_eq!(
            font_stepper_state(
                MONO_FONT_SIZE_MAX,
                MONO_FONT_SIZE_MIN,
                MONO_FONT_SIZE_MAX,
                DEFAULT_FONT_SIZE_PX
            ),
            (true, false, false)
        );
    }

    #[test]
    fn settings_zones_per_category_and_wrap() {
        assert_eq!(settings_zone_count(SettingsCategory::Appearance), 5);
        assert_eq!(settings_zone_count(SettingsCategory::Git), 3);
        assert_eq!(settings_zone_count(SettingsCategory::Ai), 0);
        // Appearance has 5 zones (including glass at index 4).
        assert_eq!(next_settings_zone(4, 5, 1), 0);
        assert_eq!(next_settings_zone(0, 5, -1), 4);
        assert_eq!(next_settings_zone(3, 4, 1), 0);
        assert_eq!(next_settings_zone(0, 4, -1), 3);
        assert_eq!(next_settings_zone(0, 0, 1), 0);
    }
    #[test]
    fn ai_ops_interleaved_completion_clears_flags() {
        // 回归：Save 后点 Fetch 不得让 Save 回调陈旧返回、
        // 按钮永久 Saving…。互斥下 Fetch 在 Save 完成前
        // 根本启动不了；两世代独立，互不作废。
        let mut ops = AiOpState::default();
        let save_gen = ops.begin_save().expect("save starts");
        assert!(ops.saving);
        assert_eq!(ops.begin_fetch(), None, "fetch blocked while saving");
        assert_eq!(ops.begin_save(), None, "save blocked while saving");
        // Save 完成：标志清、结果应用。
        assert!(ops.finish_save(save_gen));
        assert!(!ops.saving);
        // 之后 Fetch 可启动并完成。
        let fetch_gen = ops.begin_fetch().expect("fetch starts after save");
        assert_eq!(ops.begin_save(), None, "save blocked while fetching");
        assert!(ops.finish_fetch(fetch_gen));
        assert!(!ops.fetching);
    }

    #[test]
    fn ai_ops_stale_completion_does_not_apply_or_stick() {
        let mut ops = AiOpState::default();
        let first = ops.begin_save().unwrap();
        ops.cancel_all();
        assert!(!ops.saving && !ops.fetching);
        let second = ops.begin_save().unwrap();
        // 旧回调晚到：不应用、不清新操作的忙碌标志。
        assert!(!ops.finish_save(first));
        assert!(ops.saving);
        assert!(ops.finish_save(second));
        assert!(!ops.saving);
    }
}
