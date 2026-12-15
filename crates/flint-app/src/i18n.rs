//! 界面语言（English / 简体中文）。
//!
//! 语言是应用级单例状态：启动时由 `settings.json` 的 `language`
//! 字段初始化（缺失时默认 English），设置模态窗切换后经
//! [`set_current`] 即时更新，各 UI 模块在渲染时经 [`tr`] 读取
//! 当前语言的文案。文案在调用点以 `(en, zh)` 成对给出，新增
//! 文案时两边必须同时补齐，避免某一语言下出现另一语言的残留。
//!
//! 全局状态用原子量而不是 GPUI `Global`：渲染路径之外（菜单
//! 构建、确认文案生成等纯函数）也需要读当前语言，且这些路径
//! 不持有 `App` 上下文。

use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

/// 界面语言。序列化字面量为 `en` / `zh-CN`（BCP 47 形式，
/// 与 `settings.json` 中其它字段的短字面量风格一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Language {
    /// English（默认；旧版设置文件无 `language` 字段时取此值）。
    #[default]
    #[serde(rename = "en")]
    English,
    /// 简体中文。
    #[serde(rename = "zh-CN")]
    SimplifiedChinese,
}

impl Language {
    /// 配置文件里的字面量（`en` / `zh-CN`）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::SimplifiedChinese => "zh-CN",
        }
    }

    /// 解析配置字面量；无法识别时回落到默认 `English`，绝不 panic。
    // 回落语义与 `FromStr` 的 `Result` 契约不同，故不实现该 trait。
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "zh-cn" | "zh" | "zh-hans" => Self::SimplifiedChinese,
            _ => Self::English,
        }
    }

    /// 语言自身的名称（设置界面选项行用，两种语言下都以母语显示，
    /// 保证用户切错语言后仍能认出切回的选项）。
    pub const fn native_name(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::SimplifiedChinese => "简体中文",
        }
    }
}

const ENGLISH: u8 = 0;
const SIMPLIFIED_CHINESE: u8 = 1;

/// 当前界面语言（进程级单例，见模块注释）。
static CURRENT: AtomicU8 = AtomicU8::new(ENGLISH);

/// 当前界面语言。
pub fn current() -> Language {
    match CURRENT.load(Ordering::Relaxed) {
        SIMPLIFIED_CHINESE => Language::SimplifiedChinese,
        _ => Language::English,
    }
}

/// 设置当前界面语言。调用方负责随后刷新界面（通知各面板重渲染、
/// 重建原生菜单），本函数只更新状态本身。
pub fn set_current(language: Language) {
    CURRENT.store(
        match language {
            Language::English => ENGLISH,
            Language::SimplifiedChinese => SIMPLIFIED_CHINESE,
        },
        Ordering::Relaxed,
    );
}

/// 按当前语言取文案：`tr("Settings", "设置")`。
pub fn tr(en: &'static str, zh: &'static str) -> &'static str {
    match current() {
        Language::English => en,
        Language::SimplifiedChinese => zh,
    }
}

/// 是否当前为简体中文（格式串分支用：`if is_zh() { format!(…) } else { … }`）。
pub fn is_zh() -> bool {
    current() == Language::SimplifiedChinese
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_default_is_english() {
        assert_eq!(Language::default(), Language::English);
        assert_eq!(Language::English.as_str(), "en");
        assert_eq!(Language::SimplifiedChinese.as_str(), "zh-CN");
    }

    #[test]
    fn language_serde_roundtrip_and_literals() {
        for language in [Language::English, Language::SimplifiedChinese] {
            let text = serde_json::to_string(&language).expect("语言应可序列化");
            assert_eq!(text, format!("\"{}\"", language.as_str()));
            let back: Language = serde_json::from_str(&text).expect("语言应可反序列化");
            assert_eq!(back, language);
        }
        // 未知字面量解析失败，由上层设置解析整份回落默认
        //（与主题、Pull 策略未知字面量的处理一致）。
        assert!(serde_json::from_str::<Language>("\"fr\"").is_err());
    }

    #[test]
    fn language_from_str_falls_back_to_english() {
        assert_eq!(Language::from_str("zh-CN"), Language::SimplifiedChinese);
        assert_eq!(Language::from_str(" ZH "), Language::SimplifiedChinese);
        assert_eq!(Language::from_str("en"), Language::English);
        assert_eq!(Language::from_str("fr"), Language::English);
        assert_eq!(Language::from_str(""), Language::English);
    }

    #[test]
    fn tr_follows_current_language() {
        // 全局状态会被并行测试读到：只在本测试内切换并恢复默认，
        // 其它测试不依赖当前语言的具体值（断言文案时按默认 English 写）。
        set_current(Language::SimplifiedChinese);
        assert_eq!(current(), Language::SimplifiedChinese);
        assert_eq!(tr("Settings", "设置"), "设置");
        assert!(is_zh());
        set_current(Language::English);
        assert_eq!(current(), Language::English);
        assert_eq!(tr("Settings", "设置"), "Settings");
        assert!(!is_zh());
    }
}
