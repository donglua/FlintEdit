//! AI 服务层（app 侧）：HTTP 执行与 API key 存储。
//!
//! 纯编解码在 `flint_core::ai`；这里只做有副作用的两件事：
//! - 用 ureq 同步发送请求（调用方负责放后台线程）；流式逐块读 SSE。
//! - API key 存取：优先系统钥匙串（macOS Keychain / Linux Secret
//!   Service），不可用时降级为 `0600` 权限文件并明确报告降级，
//!   UI 据此提示明文风险与一键清除。`settings.json` 只存引用名。
//!
//! 懒初始化：本模块无全局状态、无常驻线程；未配置档案时不构造
//! Agent、不访问钥匙串。Linux 钥匙串的 async 调用在每次操作时
//! 以 block_on 同步等待，随操作结束销毁。

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use flint_core::ai::{
    build_chat_request, build_models_request, parse_chat_response, parse_models_response, AiError,
    AiErrorKind, AiProfile, HttpRequest, KeyEdit, SseParser, StreamEvent,
};

use crate::ui_kit::app_data_dir;

/// 钥匙串服务名（macOS service / Linux attributes）。
pub const KEY_SERVICE: &str = "io.github.donglua.flintedit.ai";

/// key 存储后端抽象（单测用假实现注入）。
pub trait KeyStore: Send + Sync {
    fn get(&self, key_ref: &str) -> Result<Option<String>, String>;
    fn set(&self, key_ref: &str, key: &str) -> Result<(), String>;
    fn delete(&self, key_ref: &str) -> Result<(), String>;
    /// 是否为系统钥匙串（false = 明文降级，UI 必须明示）。
    fn is_secure(&self) -> bool;
}

/// 系统钥匙串后端（平台实现见下方 cfg 分支）。
pub struct SystemKeyStore;

impl KeyStore for SystemKeyStore {
    fn get(&self, key_ref: &str) -> Result<Option<String>, String> {
        system_get(key_ref)
    }
    fn set(&self, key_ref: &str, key: &str) -> Result<(), String> {
        system_set(key_ref, key)
    }
    fn delete(&self, key_ref: &str) -> Result<(), String> {
        system_delete(key_ref)
    }
    fn is_secure(&self) -> bool {
        true
    }
}

#[cfg(target_os = "macos")]
fn system_get(key_ref: &str) -> Result<Option<String>, String> {
    match security_framework::passwords::get_generic_password(KEY_SERVICE, key_ref) {
        Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
        // errSecItemNotFound = -25300：不存在不是错误。
        Err(e) if e.code() == -25300 => Ok(None),
        Err(e) => Err(format!("Keychain 读取失败（{}）", e.code())),
    }
}
#[cfg(target_os = "macos")]
fn system_set(key_ref: &str, key: &str) -> Result<(), String> {
    security_framework::passwords::set_generic_password(KEY_SERVICE, key_ref, key.as_bytes())
        .map_err(|e| format!("Keychain 写入失败（{}）", e.code()))
}
#[cfg(target_os = "macos")]
fn system_delete(key_ref: &str) -> Result<(), String> {
    match security_framework::passwords::delete_generic_password(KEY_SERVICE, key_ref) {
        Ok(()) => Ok(()),
        Err(e) if e.code() == -25300 => Ok(()),
        Err(e) => Err(format!("Keychain 删除失败（{}）", e.code())),
    }
}

#[cfg(target_os = "linux")]
fn linux_block_on<F: std::future::Future>(fut: F) -> Result<F::Output, String> {
    // oo7 在现有依赖树中以 async-std 后端进入（GPUI 平台层），
    // 沿用同一后端零新增包；block_on 只在钥匙串操作期间存在。
    Ok(futures_lite::future::block_on(fut))
}
#[cfg(target_os = "linux")]
fn linux_attrs(key_ref: &str) -> std::collections::HashMap<&str, &str> {
    std::collections::HashMap::from([
        ("service", KEY_SERVICE),
        ("account", key_ref),
        ("xdg:schema", "io.github.donglua.flintedit.ai"),
    ])
}
#[cfg(target_os = "linux")]
fn system_get(key_ref: &str) -> Result<Option<String>, String> {
    linux_block_on(async {
        let keyring = oo7::Keyring::new()
            .await
            .map_err(|e| format!("Secret Service 不可用：{e}"))?;
        let items = keyring
            .search_items(&linux_attrs(key_ref))
            .await
            .map_err(|e| format!("Secret Service 查询失败：{e}"))?;
        match items.first() {
            None => Ok(None),
            Some(item) => {
                let secret = item
                    .secret()
                    .await
                    .map_err(|e| format!("Secret Service 读取失败：{e}"))?;
                Ok(Some(String::from_utf8_lossy(&secret).into_owned()))
            }
        }
    })?
}
#[cfg(target_os = "linux")]
fn system_set(key_ref: &str, key: &str) -> Result<(), String> {
    linux_block_on(async {
        let keyring = oo7::Keyring::new()
            .await
            .map_err(|e| format!("Secret Service 不可用：{e}"))?;
        keyring
            .create_item(
                &format!("FlintEdit AI ({key_ref})"),
                &linux_attrs(key_ref),
                key,
                true,
            )
            .await
            .map_err(|e| format!("Secret Service 写入失败：{e}"))
    })?
}
#[cfg(target_os = "linux")]
fn system_delete(key_ref: &str) -> Result<(), String> {
    linux_block_on(async {
        let keyring = oo7::Keyring::new()
            .await
            .map_err(|e| format!("Secret Service 不可用：{e}"))?;
        keyring
            .delete(&linux_attrs(key_ref))
            .await
            .map_err(|e| format!("Secret Service 删除失败：{e}"))
    })?
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn system_get(_key_ref: &str) -> Result<Option<String>, String> {
    Err("当前平台无系统钥匙串支持".into())
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn system_set(_key_ref: &str, _key: &str) -> Result<(), String> {
    Err("当前平台无系统钥匙串支持".into())
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn system_delete(_key_ref: &str) -> Result<(), String> {
    Err("当前平台无系统钥匙串支持".into())
}

/// 降级文件存储：`app_data_dir()/ai-keys.json`，权限 `0600`，
/// 原子写（临时文件先设权限再 rename，避免明文短暂可读）。
pub struct FileKeyStore {
    path: PathBuf,
}
impl FileKeyStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
    pub fn default_path() -> PathBuf {
        app_data_dir().join("ai-keys.json")
    }
    fn load_map(&self) -> BTreeMap<String, String> {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }
    fn save_map(&self, map: &BTreeMap<String, String>) -> Result<(), String> {
        if map.is_empty() {
            let _ = std::fs::remove_file(&self.path);
            return Ok(());
        }
        let text = serde_json::to_string(map).map_err(|e| e.to_string())?;
        write_atomic_0600(&self.path, text.as_bytes()).map_err(|e| e.to_string())
    }
    /// 是否存在明文降级存储的 key（UI 提示与一键清除的依据）。
    pub fn has_any(&self) -> bool {
        !self.load_map().is_empty()
    }
    pub fn clear_all(&self) -> Result<(), String> {
        self.save_map(&BTreeMap::new())
    }
}
impl KeyStore for FileKeyStore {
    fn get(&self, key_ref: &str) -> Result<Option<String>, String> {
        Ok(self.load_map().get(key_ref).cloned())
    }
    fn set(&self, key_ref: &str, key: &str) -> Result<(), String> {
        let mut map = self.load_map();
        map.insert(key_ref.to_string(), key.to_string());
        self.save_map(&map)
    }
    fn delete(&self, key_ref: &str) -> Result<(), String> {
        let mut map = self.load_map();
        map.remove(key_ref);
        self.save_map(&map)
    }
    fn is_secure(&self) -> bool {
        false
    }
}

/// 原子写 + `0600`：临时文件创建后立即收紧权限、sync、rename。
pub fn write_atomic_0600(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!(
        "{}.tmp{}",
        path.extension().and_then(|e| e.to_str()).unwrap_or("dat"),
        std::process::id()
    ));
    {
        let mut file = std::fs::File::create(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// key 实际落点（UI 明示用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyStorageKind {
    SystemKeychain,
    PlainFileFallback,
    None,
}

/// 组合存储：写入优先系统钥匙串，失败降级文件并报告；
/// 读取系统优先、文件兜底；删除两处都清。
pub struct KeyVault {
    system: Box<dyn KeyStore>,
    file: FileKeyStore,
}
impl KeyVault {
    pub fn new() -> Self {
        Self {
            system: Box::new(SystemKeyStore),
            file: FileKeyStore::new(FileKeyStore::default_path()),
        }
    }
    #[cfg(test)]
    fn with_stores(system: Box<dyn KeyStore>, file: FileKeyStore) -> Self {
        Self { system, file }
    }
    pub fn get(&self, key_ref: &str) -> Option<String> {
        if let Ok(Some(k)) = self.system.get(key_ref) {
            return Some(k);
        }
        self.file.get(key_ref).ok().flatten()
    }
    /// 返回实际落点；系统钥匙串失败时降级文件（不静默，调用方提示）。
    pub fn set(&self, key_ref: &str, key: &str) -> Result<KeyStorageKind, String> {
        match self.system.set(key_ref, key) {
            Ok(()) => {
                // 升级回钥匙串后清掉旧明文副本。
                let _ = self.file.delete(key_ref);
                Ok(KeyStorageKind::SystemKeychain)
            }
            Err(_) => {
                self.file.set(key_ref, key)?;
                Ok(KeyStorageKind::PlainFileFallback)
            }
        }
    }
    pub fn delete(&self, key_ref: &str) {
        let _ = self.system.delete(key_ref);
        let _ = self.file.delete(key_ref);
    }
    pub fn has_plain_fallback(&self) -> bool {
        self.file.has_any()
    }
    pub fn clear_plain_fallback(&self) -> Result<(), String> {
        self.file.clear_all()
    }
    /// 某引用当前落点（不读取 key 内容本身之外的信息）。
    pub fn storage_kind(&self, key_ref: &str) -> KeyStorageKind {
        if matches!(self.system.get(key_ref), Ok(Some(_))) {
            KeyStorageKind::SystemKeychain
        } else if matches!(self.file.get(key_ref), Ok(Some(_))) {
            KeyStorageKind::PlainFileFallback
        } else {
            KeyStorageKind::None
        }
    }
}
impl Default for KeyVault {
    fn default() -> Self {
        Self::new()
    }
}

/// 按三态编辑应用 key 变更，返回新的 key_ref（None = 无 key）。
/// `profile_id` 作引用名；Keep 原样返回，空输入不会误清。
pub fn apply_key_edit(
    vault: &KeyVault,
    profile_id: &str,
    current_ref: Option<&str>,
    edit: &KeyEdit,
) -> Result<(Option<String>, KeyStorageKind), String> {
    match edit {
        KeyEdit::Keep => Ok((
            current_ref.map(str::to_string),
            current_ref
                .map(|r| vault.storage_kind(r))
                .unwrap_or(KeyStorageKind::None),
        )),
        KeyEdit::Replace(key) => {
            let key_ref = profile_id.to_string();
            let kind = vault.set(&key_ref, key)?;
            Ok((Some(key_ref), kind))
        }
        KeyEdit::Clear => {
            if let Some(r) = current_ref {
                vault.delete(r);
            }
            vault.delete(profile_id);
            Ok((None, KeyStorageKind::None))
        }
    }
}

fn install_ring_provider() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // ring provider 在 rustls 0.23.49 被标 deprecated（无后量子
        // 密钥交换），但这是体积门禁下的明确取舍：aws-lc-rs 更大。
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

fn agent(timeout: Duration) -> ureq::Agent {
    install_ring_provider();
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        // 不跟随重定向：避免鉴权头被带到另一主机；端点应填最终地址。
        .max_redirects(0)
        .user_agent("FlintEdit")
        .build()
        .into()
}

fn map_ureq_error(e: ureq::Error, secrets: &[&str]) -> AiError {
    let msg = flint_core::ai::redact(&e.to_string(), secrets);
    let lower = msg.to_ascii_lowercase();
    let kind = if lower.contains("timed out") || lower.contains("timeout") {
        AiErrorKind::Timeout
    } else {
        AiErrorKind::Network
    };
    let message = match kind {
        AiErrorKind::Timeout => "请求超时，请检查网络或调大档案超时".to_string(),
        _ => format!(
            "网络请求失败：{}",
            flint_core::ai::truncate_chars(&msg, 200)
        ),
    };
    AiError::new(kind, message)
}

/// 同步执行请求，返回 (状态码, 响应体)。阻塞，须在后台线程调用。
pub fn execute(
    request: &HttpRequest,
    timeout: Duration,
    secrets: &[&str],
) -> Result<(u16, String), AiError> {
    let agent = agent(timeout);
    let mut resp = match request.method {
        "GET" => {
            let mut builder = agent.get(&request.url);
            for (k, v) in &request.headers {
                builder = builder.header(k, v);
            }
            builder.call()
        }
        _ => {
            let mut builder = agent.post(&request.url);
            for (k, v) in &request.headers {
                builder = builder.header(k, v);
            }
            builder.send(request.body.as_deref().unwrap_or(""))
        }
    }
    .map_err(|e| map_ureq_error(e, secrets))?;
    let status = resp.status().as_u16();
    let body = resp
        .body_mut()
        .with_config()
        .limit(2 * 1024 * 1024)
        .read_to_string()
        .map_err(|e| map_ureq_error(e, secrets))?;
    Ok((status, body))
}

/// 拉取模型列表（阻塞，后台线程调用）。失败返回分类错误，
/// UI 保留手填 model，不阻塞保存。
pub fn fetch_models(profile: &AiProfile, api_key: Option<&str>) -> Result<Vec<String>, AiError> {
    let request = build_models_request(profile, api_key)?;
    let secrets: Vec<&str> = api_key.into_iter().collect();
    let (status, body) = execute(
        &request,
        Duration::from_secs(profile.effective_timeout_secs()),
        &secrets,
    )?;
    if !(200..300).contains(&status) {
        return Err(AiError::from_http(status, &body, &secrets));
    }
    parse_models_response(profile.provider, &body)
}

/// 非流式聊天（阻塞，后台线程调用）。
pub fn chat_once(
    profile: &AiProfile,
    api_key: Option<&str>,
    system: &str,
    user: &str,
) -> Result<String, AiError> {
    let request = build_chat_request(profile, api_key, system, user, false)?;
    let secrets: Vec<&str> = api_key.into_iter().collect();
    let (status, body) = execute(
        &request,
        Duration::from_secs(profile.effective_timeout_secs()),
        &secrets,
    )?;
    if !(200..300).contains(&status) {
        return Err(AiError::from_http(status, &body, &secrets));
    }
    parse_chat_response(profile.provider, &body)
}

/// 流式聊天（阻塞，后台线程调用）：逐段回调文本增量，
/// `cancel` 置位后在下一块边界停止并返回 Cancelled（已回调部分保留）。
pub fn chat_stream<F: FnMut(&str)>(
    profile: &AiProfile,
    api_key: Option<&str>,
    system: &str,
    user: &str,
    cancel: &AtomicBool,
    mut on_delta: F,
) -> Result<String, AiError> {
    let request = build_chat_request(profile, api_key, system, user, true)?;
    let secrets: Vec<&str> = api_key.into_iter().collect();
    let agent = agent(Duration::from_secs(profile.effective_timeout_secs()));
    let mut builder = agent.post(&request.url);
    for (k, v) in &request.headers {
        builder = builder.header(k, v);
    }
    let mut resp = builder
        .send(request.body.as_deref().unwrap_or(""))
        .map_err(|e| map_ureq_error(e, &secrets))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        let body = resp
            .body_mut()
            .with_config()
            .limit(256 * 1024)
            .read_to_string()
            .unwrap_or_default();
        return Err(AiError::from_http(status, &body, &secrets));
    }
    let reader = resp.body_mut().as_reader();
    let mut lines = BufReader::new(reader);
    let mut parser = SseParser::new(profile.provider);
    let mut full = String::new();
    let mut line = String::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(AiError::new(AiErrorKind::Cancelled, "已取消生成"));
        }
        line.clear();
        let n = lines
            .read_line(&mut line)
            .map_err(|e| AiError::new(AiErrorKind::Network, format!("读取流失败：{e}")))?;
        if n == 0 {
            break;
        }
        for event in parser.push(&line) {
            match event {
                StreamEvent::TextDelta(t) => {
                    full.push_str(&t);
                    on_delta(&t);
                }
                StreamEvent::Done => return finish_stream(full),
                StreamEvent::Error(e) => return Err(e),
            }
        }
    }
    for event in parser.finish() {
        match event {
            StreamEvent::TextDelta(t) => {
                full.push_str(&t);
                on_delta(&t);
            }
            StreamEvent::Error(e) => return Err(e),
            StreamEvent::Done => {}
        }
    }
    finish_stream(full)
}

fn finish_stream(full: String) -> Result<String, AiError> {
    if full.trim().is_empty() {
        Err(AiError::new(AiErrorKind::EmptyResponse, "模型返回了空响应"))
    } else {
        Ok(full)
    }
}

// 保证 Read trait 在 as_reader 路径下可用（BufReader 泛型推断）。
#[allow(dead_code)]
fn _assert_read<T: Read>(_: T) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct FakeStore {
        map: Mutex<BTreeMap<String, String>>,
        fail: bool,
    }
    impl KeyStore for FakeStore {
        fn get(&self, key_ref: &str) -> Result<Option<String>, String> {
            if self.fail {
                return Err("unavailable".into());
            }
            Ok(self.map.lock().unwrap().get(key_ref).cloned())
        }
        fn set(&self, key_ref: &str, key: &str) -> Result<(), String> {
            if self.fail {
                return Err("unavailable".into());
            }
            self.map.lock().unwrap().insert(key_ref.into(), key.into());
            Ok(())
        }
        fn delete(&self, key_ref: &str) -> Result<(), String> {
            self.map.lock().unwrap().remove(key_ref);
            Ok(())
        }
        fn is_secure(&self) -> bool {
            true
        }
    }

    fn temp_file_store(tag: &str) -> FileKeyStore {
        let path =
            std::env::temp_dir().join(format!("flint_ai_keys_{tag}_{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        FileKeyStore::new(path)
    }

    #[test]
    fn vault_prefers_system_and_falls_back_to_0600_file() {
        let vault = KeyVault::with_stores(Box::new(FakeStore::default()), temp_file_store("ok"));
        let kind = vault.set("p1", "sk-abc").unwrap();
        assert_eq!(kind, KeyStorageKind::SystemKeychain);
        assert_eq!(vault.get("p1").as_deref(), Some("sk-abc"));
        assert!(!vault.has_plain_fallback());

        let file = temp_file_store("fallback");
        let path = file.path.clone();
        let vault = KeyVault::with_stores(
            Box::new(FakeStore {
                fail: true,
                ..Default::default()
            }),
            file,
        );
        let kind = vault.set("p1", "sk-xyz").unwrap();
        assert_eq!(kind, KeyStorageKind::PlainFileFallback);
        assert!(vault.has_plain_fallback());
        assert_eq!(vault.get("p1").as_deref(), Some("sk-xyz"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "降级文件必须 0600");
        }
        vault.clear_plain_fallback().unwrap();
        assert!(!vault.has_plain_fallback());
        assert!(!path.exists());
    }

    #[test]
    fn key_edit_keep_replace_clear() {
        let vault = KeyVault::with_stores(Box::new(FakeStore::default()), temp_file_store("edit"));
        let (r, _) = apply_key_edit(&vault, "p1", None, &KeyEdit::Replace("sk-1".into())).unwrap();
        assert_eq!(r.as_deref(), Some("p1"));
        // 空输入 = Keep，不清除。
        let (r, _) = apply_key_edit(&vault, "p1", r.as_deref(), &KeyEdit::from_input("")).unwrap();
        assert_eq!(r.as_deref(), Some("p1"));
        assert_eq!(vault.get("p1").as_deref(), Some("sk-1"));
        let (r, kind) = apply_key_edit(&vault, "p1", r.as_deref(), &KeyEdit::Clear).unwrap();
        assert_eq!(r, None);
        assert_eq!(kind, KeyStorageKind::None);
        assert_eq!(vault.get("p1"), None);
    }

    /// 本地 mock HTTP 服务（TcpListener 假服务）：接受一个连接，
    /// 读完请求后回放固定响应。返回 (端口, 请求接收端)。
    fn mock_server(
        response: String,
    ) -> (u16, std::sync::mpsc::Receiver<String>) {
        use std::io::Read as _;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    content_length = v.trim().parse().unwrap_or(0);
                }
                request.push_str(&line);
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0u8; content_length];
            reader.read_exact(&mut body).unwrap();
            request.push_str(&String::from_utf8_lossy(&body));
            let _ = tx.send(request);
            stream.write_all(response.as_bytes()).unwrap();
            stream.flush().unwrap();
        });
        (port, rx)
    }

    fn mock_profile(port: u16) -> AiProfile {
        let mut p = AiProfile::new("mock", "Mock");
        p.base_url = format!("http://127.0.0.1:{port}/v1");
        p.model = "mock-model".into();
        p.timeout_secs = Some(10);
        p
    }

    #[test]
    fn chat_stream_against_local_mock_sse() {
        let sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"feat: \"}}]}

",
            "data: {\"choices\":[{\"delta\":{\"content\":\"mock draft\"}}]}

",
            "data: [DONE]

"
        );
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{sse}"
        );
        let (port, request_rx) = mock_server(response);
        let cancel = AtomicBool::new(false);
        let mut deltas = Vec::new();
        let full = chat_stream(
            &mock_profile(port),
            Some("sk-mockkey"),
            "sys",
            "staged diff here",
            &cancel,
            |d| deltas.push(d.to_string()),
        )
        .unwrap();
        assert_eq!(full, "feat: mock draft");
        assert_eq!(deltas, vec!["feat: ", "mock draft"]);
        let request = request_rx.recv().unwrap();
        assert!(request.contains("/v1/chat/completions"));
        assert!(request.contains("staged diff here"));
    }

    #[test]
    fn chat_stream_auth_failure_is_classified_and_redacted() {
        let body = r#"{"error":{"message":"bad key sk-mockkey123456"}}"#;
        let response = format!(
            "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        let (port, _) = mock_server(response);
        let cancel = AtomicBool::new(false);
        let err = chat_stream(&mock_profile(port), Some("sk-mockkey123456"), "s", "u", &cancel, |_| {})
            .unwrap_err();
        assert_eq!(err.kind, AiErrorKind::Auth);
        assert!(!err.message.contains("mockkey123456"), "不得回显 key: {}", err.message);
    }

    #[test]
    fn chat_stream_empty_response_is_error() {
        let response = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: [DONE]\n\n".to_string();
        let (port, _) = mock_server(response);
        let cancel = AtomicBool::new(false);
        let err = chat_stream(&mock_profile(port), None, "s", "u", &cancel, |_| {}).unwrap_err();
        assert_eq!(err.kind, AiErrorKind::EmptyResponse);
    }
}
