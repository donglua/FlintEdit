//! AI 档案与三协议纯层：类型、请求构建、响应 / SSE 解析、错误脱敏、
//! Commit prompt 与 diff 截断。
//!
//! 本模块零网络、零 UI、零钥匙串依赖：HTTP 发送与密钥存取在 app 层，
//! 这里只做可固定夹具单测的编解码。未配置档案时 app 层不构造任何
//! 请求对象，满足懒初始化（零网络、零常驻线程）。
//!
//! 协议按线格式分三类：
//! - [`ProviderKind::OpenAiCompatible`]：Chat Completions，覆盖兼容
//!   端点与本地运行时（允许空 API key，如 Ollama）；
//! - [`ProviderKind::Anthropic`]：Messages；
//! - [`ProviderKind::Gemini`]：generateContent。
//!
//! 安全约束：[`HttpRequest`] 的 `Debug` 对鉴权头脱敏；错误消息经
//! [`redact`] 处理，永不携带完整 key 或原始响应体中的敏感字段。

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Provider 线协议类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    #[default]
    #[serde(rename = "openai-compatible")]
    OpenAiCompatible,
    Anthropic,
    Gemini,
}

impl ProviderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "openai-compatible",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "OpenAI 兼容",
            Self::Anthropic => "Anthropic",
            Self::Gemini => "Gemini",
        }
    }
    pub const ALL: [Self; 3] = [Self::OpenAiCompatible, Self::Anthropic, Self::Gemini];
}

/// 单个模型档案。`key_ref` 是钥匙串引用名（或降级存储的键名），
/// 不是 key 本身；`settings.json` 只落本结构，永不落明文 key。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AiProfile {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub provider: ProviderKind,
    pub base_url: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_ref: Option<String>,
}

impl AiProfile {
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            provider: ProviderKind::default(),
            base_url: String::new(),
            model: String::new(),
            temperature: None,
            max_tokens: None,
            timeout_secs: None,
            key_ref: None,
        }
    }
    /// 有效超时（秒）：未配置时 60，夹取到 1..=600。
    pub fn effective_timeout_secs(&self) -> u64 {
        self.timeout_secs.unwrap_or(60).clamp(1, 600)
    }
    /// 保存前校验；返回可读错误。空 key 不在此校验（本地运行时允许）。
    pub fn validate(&self) -> Result<(), AiError> {
        if self.name.trim().is_empty() {
            return Err(AiError::invalid_config("档案名称不能为空"));
        }
        let base = self.base_url.trim();
        if !(base.starts_with("https://") || base.starts_with("http://")) {
            return Err(AiError::invalid_config(
                "Base URL 须以 http:// 或 https:// 开头",
            ));
        }
        if self.model.trim().is_empty() {
            return Err(AiError::invalid_config("Model 不能为空（可手填）"));
        }
        if let Some(t) = self.temperature {
            if !(0.0..=2.0).contains(&t) || !t.is_finite() {
                return Err(AiError::invalid_config("Temperature 须在 0–2 之间"));
            }
        }
        if self.max_tokens == Some(0) {
            return Err(AiError::invalid_config("Max tokens 须大于 0"));
        }
        if let Some(s) = self.timeout_secs {
            if s == 0 || s > 600 {
                return Err(AiError::invalid_config("超时须在 1–600 秒之间"));
            }
        }
        Ok(())
    }
}

/// Commit 消息语言选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum CommitLanguage {
    #[default]
    Auto,
    Chinese,
    English,
}
impl CommitLanguage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Chinese => "中文",
            Self::English => "English",
        }
    }
    pub const ALL: [Self; 3] = [Self::Auto, Self::Chinese, Self::English];
}

/// AI 配置段（`settings.json` 的 `ai` 字段）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AiSettings {
    #[serde(default)]
    pub profiles: Vec<AiProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_profile_id: Option<String>,
    #[serde(default)]
    pub commit_language: CommitLanguage,
    #[serde(default = "default_true")]
    pub conventional_commits: bool,
    #[serde(default)]
    pub custom_instructions: String,
    /// 风格参考的最近提交标题条数（0 = 不附带）。
    #[serde(default = "default_recent_titles")]
    pub recent_titles: usize,
}
fn default_true() -> bool {
    true
}
fn default_recent_titles() -> usize {
    5
}
impl Default for AiSettings {
    fn default() -> Self {
        Self {
            profiles: Vec::new(),
            default_profile_id: None,
            commit_language: CommitLanguage::Auto,
            conventional_commits: true,
            custom_instructions: String::new(),
            recent_titles: 5,
        }
    }
}
impl AiSettings {
    /// 默认档案：显式默认优先，缺失/失效时回落到第一个档案。
    pub fn default_profile(&self) -> Option<&AiProfile> {
        if let Some(id) = &self.default_profile_id {
            if let Some(p) = self.profiles.iter().find(|p| &p.id == id) {
                return Some(p);
            }
        }
        self.profiles.first()
    }
    /// 容错清洗：丢弃 id 重复或关键字段为空的档案，默认 id 失效则清空。
    pub fn sanitized(mut self) -> Self {
        let mut seen = std::collections::HashSet::new();
        self.profiles
            .retain(|p| !p.id.trim().is_empty() && seen.insert(p.id.clone()));
        if let Some(id) = &self.default_profile_id {
            if !self.profiles.iter().any(|p| &p.id == id) {
                self.default_profile_id = None;
            }
        }
        self.recent_titles = self.recent_titles.min(20);
        self
    }
}

/// 预设：只预填 base URL 与 model 示例，选后字段仍可改。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AiPreset {
    pub name: &'static str,
    pub provider: ProviderKind,
    pub base_url: &'static str,
    pub model: &'static str,
}
pub const PRESETS: &[AiPreset] = &[
    AiPreset {
        name: "OpenAI",
        provider: ProviderKind::OpenAiCompatible,
        base_url: "https://api.openai.com/v1",
        model: "gpt-4o-mini",
    },
    AiPreset {
        name: "Anthropic",
        provider: ProviderKind::Anthropic,
        base_url: "https://api.anthropic.com",
        model: "claude-sonnet-4-5",
    },
    AiPreset {
        name: "Gemini",
        provider: ProviderKind::Gemini,
        base_url: "https://generativelanguage.googleapis.com",
        model: "gemini-2.5-flash",
    },
    AiPreset {
        name: "Ollama（本地）",
        provider: ProviderKind::OpenAiCompatible,
        base_url: "http://localhost:11434/v1",
        model: "llama3.1",
    },
    AiPreset {
        name: "自定义（OpenAI 兼容）",
        provider: ProviderKind::OpenAiCompatible,
        base_url: "",
        model: "",
    },
];

/// 错误分类（UI 按类给可读提示，不暴露原始响应体）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiErrorKind {
    InvalidConfig,
    Auth,
    RateLimit,
    Timeout,
    Network,
    Server,
    InvalidResponse,
    EmptyResponse,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiError {
    pub kind: AiErrorKind,
    pub message: String,
}
impl AiError {
    pub fn new(kind: AiErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
    pub fn invalid_config(message: impl Into<String>) -> Self {
        Self::new(AiErrorKind::InvalidConfig, message)
    }
    /// HTTP 状态分类；`body` 只提取服务端错误摘要并脱敏、截断。
    pub fn from_http(status: u16, body: &str, secrets: &[&str]) -> Self {
        let kind = match status {
            401 | 403 => AiErrorKind::Auth,
            408 | 504 => AiErrorKind::Timeout,
            429 => AiErrorKind::RateLimit,
            500..=599 => AiErrorKind::Server,
            _ => AiErrorKind::InvalidResponse,
        };
        let detail = extract_error_detail(body);
        let mut message = match kind {
            AiErrorKind::Auth => "鉴权失败：请检查 API key 与端点".to_string(),
            AiErrorKind::RateLimit => "请求被限流（429），请稍后重试".to_string(),
            AiErrorKind::Timeout => "请求超时".to_string(),
            AiErrorKind::Server => format!("服务端错误（{status}）"),
            _ => format!("请求失败（HTTP {status}）"),
        };
        if let Some(d) = detail {
            let d = redact(&d, secrets);
            if !d.trim().is_empty() {
                message.push_str("：");
                message.push_str(&truncate_chars(d.trim(), 200));
            }
        }
        Self::new(kind, message)
    }
}
impl std::fmt::Display for AiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}
impl std::error::Error for AiError {}

fn extract_error_detail(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    for ptr in [
        "/error/message",
        "/error/status",
        "/message",
        "/detail",
        "/error",
    ] {
        if let Some(s) = v.pointer(ptr).and_then(Value::as_str) {
            return Some(s.to_string());
        }
    }
    None
}

/// 脱敏：替换已知 secret、Bearer 令牌与常见 key 形态；不回显完整 key。
pub fn redact(text: &str, secrets: &[&str]) -> String {
    let mut out = text.to_string();
    for s in secrets {
        if s.len() >= 4 {
            out = out.replace(s, "•••");
        }
    }
    // Bearer xxx / sk-xxx / key=xxx 形态的兜底扫描（逐词处理）。
    let mut result = String::with_capacity(out.len());
    let mut rest = out.as_str();
    while let Some(idx) = find_sensitive(rest) {
        let (start, end) = idx;
        result.push_str(&rest[..start]);
        result.push_str("•••");
        rest = &rest[end..];
    }
    result.push_str(rest);
    result
}

fn find_sensitive(s: &str) -> Option<(usize, usize)> {
    let lower = s.to_ascii_lowercase();
    for pat in ["bearer ", "sk-", "api_key=", "apikey=", "key="] {
        if let Some(pos) = lower.find(pat) {
            let val_start = pos + pat.len();
            let mut end = val_start;
            for (i, c) in s[val_start..].char_indices() {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                    end = val_start + i + c.len_utf8();
                } else {
                    break;
                }
            }
            if end > val_start + 3 {
                // Bearer 保留前缀词，只掩令牌；sk- 整体掩掉。
                let start = if pat == "bearer " { val_start } else { pos };
                return Some((start, end));
            }
        }
    }
    None
}

/// key 掩码预览：只露末 4 位（短 key 全掩）。
pub fn mask_key(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if chars.len() <= 8 {
        return "••••••••".to_string();
    }
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("••••••••{tail}")
}

/// 编辑档案时 key 的三态：空输入是保持，不是清除。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyEdit {
    Keep,
    Replace(String),
    Clear,
}
impl KeyEdit {
    /// 由输入框文本推导：空（或全空白）→ Keep；非空 → Replace。
    /// Clear 只能由显式「清除」动作产生。
    pub fn from_input(input: &str) -> Self {
        let t = input.trim();
        if t.is_empty() {
            Self::Keep
        } else {
            Self::Replace(t.to_string())
        }
    }
}

pub fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

fn base_trimmed(profile: &AiProfile) -> String {
    profile.base_url.trim().trim_end_matches('/').to_string()
}

/// 拼端点：`suffix` 以 `/` 开头；base 已含该后缀时不重复拼。
fn join_endpoint(base: &str, suffix: &str) -> String {
    if base.ends_with(suffix) {
        base.to_string()
    } else {
        format!("{base}{suffix}")
    }
}

/// 待发送的 HTTP 请求（app 层用 ureq 执行）。Debug 脱敏鉴权头。
#[derive(Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<String>,
}
impl std::fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let headers: Vec<(&str, &str)> = self
            .headers
            .iter()
            .map(|(k, v)| {
                let sensitive = matches!(
                    k.to_ascii_lowercase().as_str(),
                    "authorization" | "x-api-key" | "x-goog-api-key"
                );
                (k.as_str(), if sensitive { "•••" } else { v.as_str() })
            })
            .collect();
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("headers", &headers)
            .field("body_len", &self.body.as_ref().map(String::len))
            .finish()
    }
}

fn auth_headers(profile: &AiProfile, api_key: Option<&str>) -> Vec<(String, String)> {
    let key = api_key.map(str::trim).filter(|k| !k.is_empty());
    let mut h = vec![("content-type".to_string(), "application/json".to_string())];
    match profile.provider {
        ProviderKind::OpenAiCompatible => {
            if let Some(k) = key {
                h.push(("authorization".into(), format!("Bearer {k}")));
            }
        }
        ProviderKind::Anthropic => {
            if let Some(k) = key {
                h.push(("x-api-key".into(), k.to_string()));
            }
            h.push(("anthropic-version".into(), "2023-06-01".into()));
        }
        ProviderKind::Gemini => {
            if let Some(k) = key {
                // key 走请求头，不进 URL，避免落入日志与错误消息。
                h.push(("x-goog-api-key".into(), k.to_string()));
            }
        }
    }
    h
}

/// 构建聊天补全请求（`stream=true` 时各协议开启 SSE）。
pub fn build_chat_request(
    profile: &AiProfile,
    api_key: Option<&str>,
    system: &str,
    user: &str,
    stream: bool,
) -> Result<HttpRequest, AiError> {
    profile.validate()?;
    let base = base_trimmed(profile);
    let model = profile.model.trim();
    let (url, body) = match profile.provider {
        ProviderKind::OpenAiCompatible => {
            let mut b = json!({
                "model": model,
                "messages": [
                    {"role": "system", "content": system},
                    {"role": "user", "content": user},
                ],
                "stream": stream,
            });
            if let Some(t) = profile.temperature {
                b["temperature"] = json!(t);
            }
            if let Some(m) = profile.max_tokens {
                b["max_tokens"] = json!(m);
            }
            (join_endpoint(&base, "/chat/completions"), b)
        }
        ProviderKind::Anthropic => {
            // base 可为 https://api.anthropic.com 或已含 /v1。
            let url = if base.ends_with("/v1") {
                format!("{base}/messages")
            } else {
                join_endpoint(&base, "/v1/messages")
            };
            let mut b = json!({
                "model": model,
                "max_tokens": profile.max_tokens.unwrap_or(1024),
                "system": system,
                "messages": [{"role": "user", "content": user}],
                "stream": stream,
            });
            if let Some(t) = profile.temperature {
                b["temperature"] = json!(t);
            }
            (url, b)
        }
        ProviderKind::Gemini => {
            let action = if stream {
                "streamGenerateContent?alt=sse"
            } else {
                "generateContent"
            };
            let prefix = if base.ends_with("/v1beta") || base.ends_with("/v1") {
                base.clone()
            } else {
                format!("{base}/v1beta")
            };
            let url = format!("{prefix}/models/{model}:{action}");
            let mut gen = json!({});
            if let Some(t) = profile.temperature {
                gen["temperature"] = json!(t);
            }
            if let Some(m) = profile.max_tokens {
                gen["maxOutputTokens"] = json!(m);
            }
            let b = json!({
                "systemInstruction": {"parts": [{"text": system}]},
                "contents": [{"role": "user", "parts": [{"text": user}]}],
                "generationConfig": gen,
            });
            (url, b)
        }
    };
    Ok(HttpRequest {
        method: "POST",
        url,
        headers: auth_headers(profile, api_key),
        body: Some(body.to_string()),
    })
}

/// 构建模型列表请求（拉取失败时 UI 保留手填，不阻塞保存）。
pub fn build_models_request(
    profile: &AiProfile,
    api_key: Option<&str>,
) -> Result<HttpRequest, AiError> {
    if profile.base_url.trim().is_empty() {
        return Err(AiError::invalid_config("Base URL 不能为空"));
    }
    let base = base_trimmed(profile);
    let url = match profile.provider {
        ProviderKind::OpenAiCompatible => join_endpoint(&base, "/models"),
        ProviderKind::Anthropic => {
            if base.ends_with("/v1") {
                format!("{base}/models")
            } else {
                join_endpoint(&base, "/v1/models")
            }
        }
        ProviderKind::Gemini => {
            if base.ends_with("/v1beta") || base.ends_with("/v1") {
                format!("{base}/models")
            } else {
                format!("{base}/v1beta/models")
            }
        }
    };
    let mut headers = auth_headers(profile, api_key);
    headers.retain(|(k, _)| k != "content-type");
    Ok(HttpRequest {
        method: "GET",
        url,
        headers,
        body: None,
    })
}

/// 解析模型列表响应；顺序保留、去重、空名丢弃。
pub fn parse_models_response(provider: ProviderKind, body: &str) -> Result<Vec<String>, AiError> {
    let v: Value = serde_json::from_str(body)
        .map_err(|_| AiError::new(AiErrorKind::InvalidResponse, "模型列表响应不是合法 JSON"))?;
    if let Some(err) = extract_error_detail(body) {
        let _ = err;
        if v.get("error").is_some() {
            return Err(AiError::new(
                AiErrorKind::InvalidResponse,
                "模型列表端点返回错误",
            ));
        }
    }
    let mut out: Vec<String> = Vec::new();
    let mut push = |name: &str| {
        let name = name.trim();
        if !name.is_empty() && !out.iter().any(|n| n == name) {
            out.push(name.to_string());
        }
    };
    match provider {
        ProviderKind::OpenAiCompatible | ProviderKind::Anthropic => {
            if let Some(data) = v.get("data").and_then(Value::as_array) {
                for item in data {
                    if let Some(id) = item.get("id").and_then(Value::as_str) {
                        push(id);
                    }
                }
            }
        }
        ProviderKind::Gemini => {
            if let Some(models) = v.get("models").and_then(Value::as_array) {
                for item in models {
                    // 只保留支持 generateContent 的模型（字段缺失时保留）。
                    if let Some(methods) = item
                        .get("supportedGenerationMethods")
                        .and_then(Value::as_array)
                    {
                        if !methods
                            .iter()
                            .any(|m| m.as_str() == Some("generateContent"))
                        {
                            continue;
                        }
                    }
                    if let Some(name) = item.get("name").and_then(Value::as_str) {
                        push(name.strip_prefix("models/").unwrap_or(name));
                    }
                }
            }
        }
    }
    Ok(out)
}

/// 解析非流式聊天响应，提取纯文本。
pub fn parse_chat_response(provider: ProviderKind, body: &str) -> Result<String, AiError> {
    let v: Value = serde_json::from_str(body)
        .map_err(|_| AiError::new(AiErrorKind::InvalidResponse, "响应不是合法 JSON"))?;
    if v.get("error").is_some() {
        return Err(AiError::from_http(400, body, &[]));
    }
    let text = extract_text(provider, &v);
    match text {
        Some(t) if !t.trim().is_empty() => Ok(t),
        _ => Err(AiError::new(AiErrorKind::EmptyResponse, "模型返回了空响应")),
    }
}

fn extract_text(provider: ProviderKind, v: &Value) -> Option<String> {
    match provider {
        ProviderKind::OpenAiCompatible => {
            let content = v.pointer("/choices/0/message/content")?;
            match content {
                Value::String(s) => Some(s.clone()),
                Value::Array(parts) => Some(
                    parts
                        .iter()
                        .filter_map(|p| p.get("text").and_then(Value::as_str))
                        .collect(),
                ),
                _ => None,
            }
        }
        ProviderKind::Anthropic => {
            let blocks = v.get("content")?.as_array()?;
            Some(
                blocks
                    .iter()
                    .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                    .filter_map(|b| b.get("text").and_then(Value::as_str))
                    .collect(),
            )
        }
        ProviderKind::Gemini => {
            let parts = v.pointer("/candidates/0/content/parts")?.as_array()?;
            Some(
                parts
                    .iter()
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .collect(),
            )
        }
    }
}

/// SSE 流式事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    TextDelta(String),
    Done,
    Error(AiError),
}

/// SSE 解析器：喂任意字节块（已解码为文本），产出增量事件。
/// 处理跨块断行、CRLF、多行 `data:` 与 `[DONE]`。
pub struct SseParser {
    provider: ProviderKind,
    buffer: String,
    finished: bool,
}
impl SseParser {
    pub fn new(provider: ProviderKind) -> Self {
        Self {
            provider,
            buffer: String::new(),
            finished: false,
        }
    }
    pub fn push(&mut self, chunk: &str) -> Vec<StreamEvent> {
        if self.finished {
            return Vec::new();
        }
        self.buffer.push_str(chunk);
        let mut events = Vec::new();
        // 以空行分隔事件块；保留未完整的尾块在 buffer。
        loop {
            let Some(sep) = find_event_sep(&self.buffer) else {
                break;
            };
            let block: String = self.buffer.drain(..sep.0).collect();
            self.buffer.drain(..sep.1 - sep.0);
            if let Some(ev) = self.parse_block(&block) {
                let done = matches!(ev, StreamEvent::Done | StreamEvent::Error(_));
                events.push(ev);
                if done {
                    self.finished = true;
                    break;
                }
            }
        }
        events
    }
    /// 流结束时冲刷残留块（无尾随空行）。
    pub fn finish(&mut self) -> Vec<StreamEvent> {
        if self.finished || self.buffer.trim().is_empty() {
            return Vec::new();
        }
        let block = std::mem::take(&mut self.buffer);
        self.parse_block(&block).into_iter().collect()
    }
    fn parse_block(&self, block: &str) -> Option<StreamEvent> {
        let mut data_lines: Vec<&str> = Vec::new();
        for line in block.lines() {
            let line = line.trim_end_matches('\r');
            if let Some(rest) = line.strip_prefix("data:") {
                data_lines.push(rest.trim_start());
            }
            // event: / id: / retry: / 注释行忽略，类型以 data 内字段判定。
        }
        if data_lines.is_empty() {
            return None;
        }
        let data = data_lines.join("\n");
        if data.trim() == "[DONE]" {
            return Some(StreamEvent::Done);
        }
        let v: Value = serde_json::from_str(&data).ok()?;
        if v.get("error").is_some() || v.get("type").and_then(Value::as_str) == Some("error") {
            return Some(StreamEvent::Error(AiError::from_http(400, &data, &[])));
        }
        match self.provider {
            ProviderKind::OpenAiCompatible => {
                let delta = v
                    .pointer("/choices/0/delta/content")
                    .and_then(Value::as_str);
                match delta {
                    Some(t) if !t.is_empty() => Some(StreamEvent::TextDelta(t.to_string())),
                    _ => {
                        if v.pointer("/choices/0/finish_reason")
                            .and_then(Value::as_str)
                            .is_some()
                        {
                            Some(StreamEvent::Done)
                        } else {
                            None
                        }
                    }
                }
            }
            ProviderKind::Anthropic => match v.get("type").and_then(Value::as_str) {
                Some("content_block_delta") => v
                    .pointer("/delta/text")
                    .and_then(Value::as_str)
                    .filter(|t| !t.is_empty())
                    .map(|t| StreamEvent::TextDelta(t.to_string())),
                Some("message_stop") => Some(StreamEvent::Done),
                _ => None,
            },
            ProviderKind::Gemini => {
                let parts = v.pointer("/candidates/0/content/parts")?.as_array()?;
                let text: String = parts
                    .iter()
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .collect();
                if text.is_empty() {
                    None
                } else {
                    Some(StreamEvent::TextDelta(text))
                }
            }
        }
    }
}

/// 找事件分隔（空行）：返回 (块结束下标, 分隔后下标)。
fn find_event_sep(s: &str) -> Option<(usize, usize)> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            // \n\n 或 \n\r\n
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                return Some((i, i + 2));
            }
            if i + 2 < bytes.len() && bytes[i + 1] == b'\r' && bytes[i + 2] == b'\n' {
                return Some((i, i + 3));
            }
        }
        i += 1;
    }
    None
}

/// diff 截断结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TruncatedDiff {
    pub text: String,
    pub truncated: bool,
    /// 因预算被整文件省略的文件数。
    pub omitted_files: usize,
}

/// 按文件截断 unified diff 到字符预算：整文件保留优先，单文件超预算
/// 时按行截断并加声明；二进制段只留文件名行。不静默丢弃。
pub fn truncate_diff(diff: &str, max_chars: usize) -> TruncatedDiff {
    let sections = split_diff_sections(diff);
    let mut out = String::new();
    let mut omitted = 0usize;
    let mut truncated = false;
    for (idx, section) in sections.iter().enumerate() {
        let cleaned = strip_binary_section(section);
        let remaining_files = sections.len() - idx;
        if out.chars().count() + cleaned.chars().count() <= max_chars {
            out.push_str(&cleaned);
            continue;
        }
        truncated = true;
        if out.is_empty() {
            // 第一份文件就超预算：按行截到预算内并声明。
            let budget = max_chars.saturating_sub(80);
            let mut taken = String::new();
            for line in cleaned.lines() {
                if taken.chars().count() + line.chars().count() + 1 > budget {
                    break;
                }
                taken.push_str(line);
                taken.push('\n');
            }
            out.push_str(&taken);
            omitted = remaining_files - 1;
        } else {
            omitted = remaining_files;
        }
        break;
    }
    if truncated {
        out.push_str(&format!(
            "\n[diff 已截断：省略 {omitted} 个文件的完整变更，仅基于以上内容生成]\n"
        ));
    }
    TruncatedDiff {
        text: out,
        truncated,
        omitted_files: omitted,
    }
}

fn split_diff_sections(diff: &str) -> Vec<String> {
    let mut sections: Vec<String> = Vec::new();
    for line in diff.lines() {
        if line.starts_with("diff --git ") || sections.is_empty() {
            sections.push(String::new());
        }
        let last = sections.last_mut().expect("sections 非空");
        last.push_str(line);
        last.push('\n');
    }
    sections.retain(|s| !s.trim().is_empty());
    sections
}

fn strip_binary_section(section: &str) -> String {
    let header = section.lines().next().unwrap_or("");
    if section.contains("\nBinary files ") || section.contains("\nGIT binary patch") {
        return format!("{header}\n[二进制文件，仅列文件名]\n");
    }
    if is_generated_section(header) {
        return format!("{header}\n[生成文件，仅列文件名]\n");
    }
    section.to_string()
}

/// 生成文件判定（按 `diff --git` 头的新路径）：锁文件与压缩产物
/// 的 diff 体积大且无语义信息，只列文件名。判定保守：只认已知
/// 锁文件名、`.min.js` / `.min.css` 与 `.generated.` 标记，
/// 普通源码不误伤。
fn is_generated_section(header: &str) -> bool {
    let Some(rest) = header.strip_prefix("diff --git ") else {
        return false;
    };
    let path = rest.rsplit(" b/").next().unwrap_or(rest);
    let base = path.rsplit('/').next().unwrap_or(path);
    matches!(
        base,
        "Cargo.lock"
            | "package-lock.json"
            | "yarn.lock"
            | "pnpm-lock.yaml"
            | "bun.lockb"
            | "Gemfile.lock"
            | "composer.lock"
            | "poetry.lock"
            | "go.sum"
            | "flake.lock"
    ) || base.ends_with(".min.js")
        || base.ends_with(".min.css")
        || base.contains(".generated.")
}

/// Auto 语言推断：最近标题含 CJK 字符则中文，否则英文。
pub fn infer_language(recent_titles: &[String]) -> CommitLanguage {
    let has_cjk = recent_titles
        .iter()
        .any(|t| t.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)));
    if has_cjk {
        CommitLanguage::Chinese
    } else {
        CommitLanguage::English
    }
}

/// 构建 Commit 生成的 (system, user) 提示。`diff` 应已截断；
/// 截断声明由调用方经 `truncated_note` 传入（或已含在 diff 尾部）。
pub fn build_commit_prompt(
    settings: &AiSettings,
    diff: &str,
    recent_titles: &[String],
) -> (String, String) {
    let language = match settings.commit_language {
        CommitLanguage::Auto => infer_language(recent_titles),
        other => other,
    };
    let lang_line = match language {
        CommitLanguage::Chinese => "提交信息使用中文。",
        _ => "Write the commit message in English.",
    };
    let format_line = if settings.conventional_commits {
        "使用 Conventional Commits 格式：type(scope): subject，必要时空行后加 body 说明动机；subject 不超过 72 字符、不用句号结尾。"
    } else {
        "第一行是简洁的标题（不超过 72 字符），必要时空行后加 body 说明动机。"
    };
    let mut system = format!(
        "你根据暂存区 diff 生成 Git 提交信息。只输出提交信息本身，不要解释、不要代码块围栏。{format_line}{lang_line}"
    );
    let custom = settings.custom_instructions.trim();
    if !custom.is_empty() {
        system.push_str("\n项目补充约定：");
        system.push_str(custom);
    }
    let mut user = String::new();
    let titles: Vec<&String> = recent_titles.iter().take(settings.recent_titles).collect();
    if !titles.is_empty() {
        user.push_str("最近提交标题（风格参考）：\n");
        for t in titles {
            user.push_str("- ");
            user.push_str(t.trim());
            user.push('\n');
        }
        user.push('\n');
    }
    user.push_str("暂存区 diff：\n");
    user.push_str(diff);
    (system, user)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(provider: ProviderKind, base: &str) -> AiProfile {
        let mut p = AiProfile::new("p1", "测试");
        p.provider = provider;
        p.base_url = base.into();
        p.model = "m1".into();
        p
    }

    #[test]
    fn openai_request_url_headers_body_and_empty_key() {
        let p = profile(ProviderKind::OpenAiCompatible, "http://localhost:11434/v1/");
        let req = build_chat_request(&p, None, "sys", "hi", true).unwrap();
        assert_eq!(req.url, "http://localhost:11434/v1/chat/completions");
        assert!(!req.headers.iter().any(|(k, _)| k == "authorization"));
        let body: Value = serde_json::from_str(req.body.as_deref().unwrap()).unwrap();
        assert_eq!(body["stream"], json!(true));
        assert_eq!(body["messages"][0]["role"], json!("system"));

        let req = build_chat_request(&p, Some("sk-secret1234"), "s", "u", false).unwrap();
        assert!(req
            .headers
            .iter()
            .any(|(k, v)| k == "authorization" && v == "Bearer sk-secret1234"));
        // Debug 不回显完整 key。
        assert!(!format!("{req:?}").contains("secret1234"));
    }

    #[test]
    fn anthropic_and_gemini_request_shapes() {
        let mut p = profile(ProviderKind::Anthropic, "https://api.anthropic.com");
        p.max_tokens = Some(512);
        let req = build_chat_request(&p, Some("k"), "sys", "hi", false).unwrap();
        assert_eq!(req.url, "https://api.anthropic.com/v1/messages");
        assert!(req.headers.iter().any(|(k, _)| k == "anthropic-version"));
        let body: Value = serde_json::from_str(req.body.as_deref().unwrap()).unwrap();
        assert_eq!(body["max_tokens"], json!(512));
        assert_eq!(body["system"], json!("sys"));

        let p = profile(
            ProviderKind::Gemini,
            "https://generativelanguage.googleapis.com",
        );
        let req = build_chat_request(&p, Some("gk"), "sys", "hi", true).unwrap();
        assert_eq!(
            req.url,
            "https://generativelanguage.googleapis.com/v1beta/models/m1:streamGenerateContent?alt=sse"
        );
        assert!(!req.url.contains("gk"), "key 不得进 URL");
        assert!(req
            .headers
            .iter()
            .any(|(k, v)| k == "x-goog-api-key" && v == "gk"));
    }

    #[test]
    fn models_request_and_parse_all_providers() {
        let p = profile(ProviderKind::OpenAiCompatible, "https://api.openai.com/v1");
        let req = build_models_request(&p, Some("k")).unwrap();
        assert_eq!(req.url, "https://api.openai.com/v1/models");
        assert_eq!(
            parse_models_response(
                ProviderKind::OpenAiCompatible,
                r#"{"data":[{"id":"a"},{"id":"b"},{"id":"a"}]}"#
            )
            .unwrap(),
            vec!["a", "b"]
        );
        assert_eq!(
            parse_models_response(
                ProviderKind::Gemini,
                r#"{"models":[{"name":"models/g1","supportedGenerationMethods":["generateContent"]},{"name":"models/embed","supportedGenerationMethods":["embedContent"]}]}"#
            )
            .unwrap(),
            vec!["g1"]
        );
        assert!(parse_models_response(ProviderKind::Anthropic, "not json").is_err());
    }

    #[test]
    fn chat_response_parse_and_empty() {
        assert_eq!(
            parse_chat_response(
                ProviderKind::OpenAiCompatible,
                r#"{"choices":[{"message":{"content":"feat: x"}}]}"#
            )
            .unwrap(),
            "feat: x"
        );
        assert_eq!(
            parse_chat_response(
                ProviderKind::Anthropic,
                r#"{"content":[{"type":"text","text":"fix: "},{"type":"text","text":"y"}]}"#
            )
            .unwrap(),
            "fix: y"
        );
        assert_eq!(
            parse_chat_response(
                ProviderKind::Gemini,
                r#"{"candidates":[{"content":{"parts":[{"text":"docs: z"}]}}]}"#
            )
            .unwrap(),
            "docs: z"
        );
        let err =
            parse_chat_response(ProviderKind::OpenAiCompatible, r#"{"choices":[]}"#).unwrap_err();
        assert_eq!(err.kind, AiErrorKind::EmptyResponse);
    }

    #[test]
    fn sse_openai_split_chunks_and_done() {
        let mut p = SseParser::new(ProviderKind::OpenAiCompatible);
        let mut ev = p.push("data: {\"choices\":[{\"delta\":{\"content\":\"fe");
        assert!(ev.is_empty(), "断行不应产出事件");
        ev.extend(p.push("at\"}}]}\n\ndata: [DONE]\n\n"));
        assert_eq!(
            ev,
            vec![StreamEvent::TextDelta("feat".into()), StreamEvent::Done]
        );
    }

    #[test]
    fn sse_anthropic_and_gemini_and_error() {
        let mut p = SseParser::new(ProviderKind::Anthropic);
        let ev = p.push(
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        );
        assert_eq!(
            ev,
            vec![StreamEvent::TextDelta("hi".into()), StreamEvent::Done]
        );
        let mut p = SseParser::new(ProviderKind::Gemini);
        let ev = p
            .push("data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"yo\"}]}}]}\r\n\r\n");
        assert_eq!(ev, vec![StreamEvent::TextDelta("yo".into())]);
        let mut p = SseParser::new(ProviderKind::OpenAiCompatible);
        let ev = p.push("data: {\"error\":{\"message\":\"bad sk-abcdef123456\"}}\n\n");
        match &ev[0] {
            StreamEvent::Error(e) => assert!(!e.message.contains("abcdef")),
            other => panic!("应为错误事件: {other:?}"),
        }
    }

    #[test]
    fn error_classify_and_redact() {
        let e = AiError::from_http(
            401,
            r#"{"error":{"message":"invalid key sk-abcdef123456"}}"#,
            &["sk-abcdef123456"],
        );
        assert_eq!(e.kind, AiErrorKind::Auth);
        assert!(!e.message.contains("abcdef"));
        assert_eq!(
            AiError::from_http(429, "", &[]).kind,
            AiErrorKind::RateLimit
        );
        assert_eq!(redact("Bearer abcdef123456", &[]), "Bearer •••");
        assert_eq!(mask_key("sk-1234567890abcd"), "••••••••abcd");
        assert_eq!(mask_key("short"), "••••••••");
    }

    #[test]
    fn key_edit_three_states() {
        assert_eq!(KeyEdit::from_input(""), KeyEdit::Keep);
        assert_eq!(KeyEdit::from_input("  "), KeyEdit::Keep);
        assert_eq!(
            KeyEdit::from_input(" sk-x "),
            KeyEdit::Replace("sk-x".into())
        );
    }

    #[test]
    fn truncate_diff_by_file_and_binary() {
        let diff = "diff --git a/a.rs b/a.rs\n+hello\n\
                    diff --git a/b.bin b/b.bin\nBinary files a/b.bin and b/b.bin differ\n\
                    diff --git a/c.rs b/c.rs\n+world world world\n";
        let full = truncate_diff(diff, 10_000);
        assert!(!full.truncated);
        assert!(full.text.contains("二进制文件"));
        let generated = truncate_diff(
            "diff --git a/Cargo.lock b/Cargo.lock\n+name = \"x\"\n",
            10_000,
        );
        assert!(generated.text.contains("生成文件"));
        assert!(!generated.text.contains("name ="), "生成文件只列文件名");
        let small = truncate_diff(diff, 60);
        assert!(small.truncated);
        assert!(small.text.contains("已截断"));
        assert!(small.omitted_files >= 1);
    }

    #[test]
    fn commit_prompt_language_and_format() {
        let mut s = AiSettings::default();
        let (sys, user) = build_commit_prompt(&s, "diff...", &["修复崩溃".into()]);
        assert!(sys.contains("Conventional Commits"));
        assert!(sys.contains("中文"));
        assert!(user.contains("修复崩溃"));
        s.conventional_commits = false;
        s.commit_language = CommitLanguage::English;
        let (sys, _) = build_commit_prompt(&s, "d", &[]);
        assert!(!sys.contains("Conventional Commits 格式"));
        assert!(sys.contains("English"));
    }

    #[test]
    fn settings_sanitized_and_default_profile() {
        let mut s = AiSettings::default();
        s.profiles = vec![
            profile(ProviderKind::OpenAiCompatible, "https://x/v1"),
            profile(ProviderKind::OpenAiCompatible, "https://x/v1"),
        ];
        s.default_profile_id = Some("missing".into());
        let s = s.sanitized();
        assert_eq!(s.profiles.len(), 1, "重复 id 应去重");
        assert_eq!(s.default_profile().map(|p| p.id.as_str()), Some("p1"));
    }

    #[test]
    fn profile_validate_rejects_bad_fields() {
        let mut p = profile(ProviderKind::OpenAiCompatible, "ftp://x");
        assert!(p.validate().is_err());
        p.base_url = "https://x/v1".into();
        p.temperature = Some(3.0);
        assert!(p.validate().is_err());
        p.temperature = Some(0.2);
        assert!(p.validate().is_ok());
    }
}
