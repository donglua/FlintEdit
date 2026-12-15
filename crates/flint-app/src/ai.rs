//! AI 服务层（app 侧）：HTTP 执行与 API key 存储。
//!
//! 纯编解码在 `flint_core::ai`；这里只做有副作用的两件事：
//! - 用 ureq 同步发送请求（调用方负责放后台线程）；流式逐块读 SSE。
//! - API key 存取：只存本地文件（`ai-keys.json`，权限收紧为
//!   仅当前用户可读写）；`settings.json` 只存引用名。旧版本
//!   存入系统钥匙串的 key 在首次读取时迁移到本地并删除旧副本，
//!   此后不再访问钥匙串。
//!
//! 懒初始化：本模块无全局状态、无常驻线程；未配置档案时不构造
//! Agent、不访问钥匙串。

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
    fn delete(&self, key_ref: &str) -> Result<(), String>;
    /// 只查存在性（属性），不读取 key 值本身：
    /// 钥匙串后端不得因此触发授权弹窗。
    fn exists(&self, key_ref: &str) -> bool;
}

/// 系统钥匙串后端（平台实现见下方 cfg 分支）。
pub struct SystemKeyStore;

impl KeyStore for SystemKeyStore {
    fn get(&self, key_ref: &str) -> Result<Option<String>, String> {
        system_get(key_ref)
    }
    fn delete(&self, key_ref: &str) -> Result<(), String> {
        system_delete(key_ref)
    }
    fn exists(&self, key_ref: &str) -> bool {
        system_exists(key_ref)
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
fn system_delete(key_ref: &str) -> Result<(), String> {
    match security_framework::passwords::delete_generic_password(KEY_SERVICE, key_ref) {
        Ok(()) => Ok(()),
        Err(e) if e.code() == -25300 => Ok(()),
        Err(e) => Err(format!("Keychain 删除失败（{}）", e.code())),
    }
}

#[cfg(target_os = "macos")]
fn system_exists(key_ref: &str) -> bool {
    // 只查属性（kSecReturnAttributes），不请求数据
    // （kSecReturnData），避免触发钥匙串授权弹窗。
    let mut options = security_framework::item::ItemSearchOptions::new();
    options
        .class(security_framework::item::ItemClass::generic_password())
        .service(KEY_SERVICE)
        .account(key_ref)
        .load_attributes(true)
        .load_data(false);
    matches!(options.search(), Ok(items) if !items.is_empty())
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

#[cfg(target_os = "linux")]
fn system_exists(key_ref: &str) -> bool {
    // 只按属性搜索条目，不调用 secret() 读取值。
    linux_block_on(async {
        let keyring = oo7::Keyring::new().await.ok()?;
        let items = keyring.search_items(&linux_attrs(key_ref)).await.ok()?;
        Some(!items.is_empty())
    })
    .ok()
    .flatten()
    .unwrap_or(false)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn system_get(_key_ref: &str) -> Result<Option<String>, String> {
    Err("当前平台无系统钥匙串支持".into())
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn system_delete(_key_ref: &str) -> Result<(), String> {
    Err("当前平台无系统钥匙串支持".into())
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn system_exists(_key_ref: &str) -> bool {
    false
}

/// 本地文件存储：`app_data_dir()/ai-keys.json`，权限仅当前用户可读写，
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
    pub fn set(&self, key_ref: &str, key: &str) -> Result<(), String> {
        let mut map = self.load_map();
        map.insert(key_ref.to_string(), key.to_string());
        self.save_map(&map)
    }
}
impl KeyStore for FileKeyStore {
    fn get(&self, key_ref: &str) -> Result<Option<String>, String> {
        Ok(self.load_map().get(key_ref).cloned())
    }
    fn delete(&self, key_ref: &str) -> Result<(), String> {
        let mut map = self.load_map();
        map.remove(key_ref);
        self.save_map(&map)
    }
    fn exists(&self, key_ref: &str) -> bool {
        // 只解析对象键名，不取用值。
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| v.as_object().map(|o| o.contains_key(key_ref)))
            .unwrap_or(false)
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

/// API key 存储：只落本地文件。系统钥匙串仅作旧版本数据的
/// 一次性迁移来源——本地未命中时读取旧副本、写回本地并删除
/// 旧副本；写入与删除同样顺带清掉旧副本。本地命中时完全
/// 不访问钥匙串。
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
        if let Ok(Some(k)) = self.file.get(key_ref) {
            return Some(k);
        }
        // 旧版本钥匙串副本：迁移到本地后删除，之后不再访问。
        // 迁移失败不影响本次使用。
        let key = self.system.get(key_ref).ok().flatten()?;
        if self.file.set(key_ref, &key).is_ok() {
            let _ = self.system.delete(key_ref);
        }
        Some(key)
    }
    pub fn set(&self, key_ref: &str, key: &str) -> Result<(), String> {
        self.file.set(key_ref, key)?;
        // 清掉旧钥匙串副本，避免两处不一致；只在属性查询确认
        // 存在时才删，失败忽略（读取以本地为准）。
        if self.system.exists(key_ref) {
            let _ = self.system.delete(key_ref);
        }
        Ok(())
    }
    pub fn delete(&self, key_ref: &str) {
        let _ = self.file.delete(key_ref);
        if self.system.exists(key_ref) {
            let _ = self.system.delete(key_ref);
        }
    }
    /// 是否已有本地存储的 key（只查存在性，不读值）。
    pub fn has_key(&self, key_ref: &str) -> bool {
        self.file.exists(key_ref)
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
) -> Result<Option<String>, String> {
    match edit {
        KeyEdit::Keep => Ok(current_ref.map(str::to_string)),
        KeyEdit::Replace(key) => {
            vault.set(profile_id, key)?;
            Ok(Some(profile_id.to_string()))
        }
        KeyEdit::Clear => {
            if let Some(r) = current_ref {
                vault.delete(r);
            }
            vault.delete(profile_id);
            Ok(None)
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
        gets: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }
    impl KeyStore for FakeStore {
        fn get(&self, key_ref: &str) -> Result<Option<String>, String> {
            self.gets.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.fail {
                return Err("unavailable".into());
            }
            Ok(self.map.lock().unwrap().get(key_ref).cloned())
        }
        fn delete(&self, key_ref: &str) -> Result<(), String> {
            self.map.lock().unwrap().remove(key_ref);
            Ok(())
        }
        fn exists(&self, key_ref: &str) -> bool {
            !self.fail && self.map.lock().unwrap().contains_key(key_ref)
        }
    }

    fn temp_file_store(tag: &str) -> FileKeyStore {
        let path =
            std::env::temp_dir().join(format!("flint_ai_keys_{tag}_{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        FileKeyStore::new(path)
    }

    #[test]
    fn vault_stores_key_in_local_file_only() {
        let file = temp_file_store("local");
        let path = file.path.clone();
        let system = FakeStore::default();
        let gets = system.gets.clone();
        let vault = KeyVault::with_stores(Box::new(system), file);
        vault.set("p1", "sk-abc").unwrap();
        assert!(vault.has_key("p1"));
        assert_eq!(vault.get("p1").as_deref(), Some("sk-abc"));
        // 本地命中不访问钥匙串。
        assert_eq!(gets.load(std::sync::atomic::Ordering::SeqCst), 0);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "本地 key 文件权限须仅当前用户可读写");
        }
        vault.delete("p1");
        assert!(!vault.has_key("p1"));
        assert!(!path.exists());
    }

    #[test]
    fn vault_migrates_legacy_keychain_key_once() {
        let system = FakeStore::default();
        system
            .map
            .lock()
            .unwrap()
            .insert("p1".into(), "sk-old".into());
        let vault = KeyVault::with_stores(Box::new(system), temp_file_store("migrate"));
        // 首次读取迁移到本地；旧副本删除，之后本地命中。
        assert_eq!(vault.get("p1").as_deref(), Some("sk-old"));
        assert!(vault.has_key("p1"));
        assert_eq!(vault.get("p1").as_deref(), Some("sk-old"));
        // 写入新 key 后旧副本不复活。
        vault.set("p1", "sk-new").unwrap();
        assert_eq!(vault.get("p1").as_deref(), Some("sk-new"));
    }

    #[test]
    fn key_edit_keep_replace_clear() {
        let vault = KeyVault::with_stores(Box::new(FakeStore::default()), temp_file_store("edit"));
        let r = apply_key_edit(&vault, "p1", None, &KeyEdit::Replace("sk-1".into())).unwrap();
        assert_eq!(r.as_deref(), Some("p1"));
        // 空输入 = Keep，不清除。
        let r = apply_key_edit(&vault, "p1", r.as_deref(), &KeyEdit::from_input("")).unwrap();
        assert_eq!(r.as_deref(), Some("p1"));
        assert_eq!(vault.get("p1").as_deref(), Some("sk-1"));
        let r = apply_key_edit(&vault, "p1", r.as_deref(), &KeyEdit::Clear).unwrap();
        assert_eq!(r, None);
        assert_eq!(vault.get("p1"), None);
    }

    /// 本地 mock HTTP 服务（TcpListener 假服务）：接受一个连接，
    /// 读完请求后回放固定响应。返回 (端口, 请求接收端)。
    fn mock_server(response: String) -> (u16, std::sync::mpsc::Receiver<String>) {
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
        let err = chat_stream(
            &mock_profile(port),
            Some("sk-mockkey123456"),
            "s",
            "u",
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert_eq!(err.kind, AiErrorKind::Auth);
        assert!(
            !err.message.contains("mockkey123456"),
            "不得回显 key: {}",
            err.message
        );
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
