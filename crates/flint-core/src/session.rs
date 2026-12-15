//! 无感会话持久化：草稿、Tab 快照与窗口几何的原子落盘。
//!
//! 目录布局（对齐实施文档 §5.5）：
//!
//! ```text
//! <app_data_dir>/
//! ├── windows.json                # 多窗口注册表
//! └── sessions/
//!     └── <repo_path_sha256>/
//!         ├── state.json          # Tab、激活项、光标、Commit 草稿
//!         └── drafts/
//!             └── <buffer_id>.buf # 未保存内容
//! ```
//!
//! 两个硬性约束：
//! 1. **原子落盘**：所有写入走「`.tmp` → `sync_all()` → `rename`」，
//!    避免崩溃时留下截断文件。
//! 2. **损坏不阻塞启动**：读取失败的 JSON 重命名为 `*.corrupt.<ts>` 后
//!    回退默认值。宁可丢一次会话，也不能让应用打不开。

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{GitError, Result};

/// 单个打开 Tab 的快照。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TabSnapshot {
    /// 文件相对仓库根的路径；Scratch 缓冲区用 `scratch:<id>` 形式。
    pub path: String,
    /// 光标行列号（1-based）。
    pub cursor_line: usize,
    pub cursor_col: usize,
    /// 滚动位置（像素）。
    pub scroll_top: f32,
    /// 是否为未保存草稿。
    pub is_dirty: bool,
}

/// `recent_files` 的容量上限（决策 #41）。
///
/// 每仓库独立计数：`SessionSnapshot` 按仓库分目录存放，天然就是「每仓库 30 条」。
/// 再多用户也不会从 Cmd+E 里挑，只会更依赖 Quick Open。
pub const MAX_RECENT_FILES: usize = 30;

/// 单仓库会话快照，对应 `state.json`。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub tabs: Vec<TabSnapshot>,
    /// 当前激活 Tab 在 `tabs` 中的下标。
    pub active_index: Option<usize>,
    /// 未提交的 Commit 消息草稿。
    pub commit_draft: String,
    /// 最近打开过的文件（仓库相对路径），最新在前，容量 [`MAX_RECENT_FILES`]。
    ///
    /// `#[serde(default)]` 是硬性要求：旧版 `state.json` 没有这个字段，
    /// 缺了默认值会让整份会话反序列化失败并被当作损坏文件隔离，
    /// 用户的 Tab 与草稿会一起消失。
    #[serde(default)]
    pub recent_files: Vec<String>,
    /// 文件树已展开的目录（仓库相对路径，落盘时排序，保证 JSON 可比对）。
    ///
    /// 与 `recent_files` 同理必须 `#[serde(default)]`：旧版 `state.json`
    /// 没有这个字段，缺了默认值整份会话会被当作损坏隔离。
    #[serde(default)]
    pub expanded_dirs: Vec<String>,
    /// 左栏当前面板标识：`"files"` / `"changes"` / `"stash"`。
    ///
    /// 空串表示未记录（旧版 `state.json`），恢复时回退文件面板；
    /// 未知值同样回退，不让手改或未来版本写出的标识把左栏切到
    /// 不存在的面板。`#[serde(default)]` 原因同上。
    #[serde(default)]
    pub left_panel: String,
}

impl SessionSnapshot {
    /// 把 `path` 提到最近文件列表首位，去重并截断到 [`MAX_RECENT_FILES`]。
    ///
    /// 单纯「删旧再插头」而不是「已在首位就跳过」：用户重复打开同一个文件
    /// 恰恰说明它此刻最重要，保持原位置会让 Cmd+E 的顺序与直觉不符。
    pub fn record_recent_file(&mut self, path: &str) {
        if path.is_empty() {
            return;
        }
        self.recent_files.retain(|p| p != path);
        self.recent_files.insert(0, path.to_string());
        self.recent_files.truncate(MAX_RECENT_FILES);
    }
}

/// 浏览器窗口几何，供 `window_manager` 恢复。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowBoundsSnapshot {
    pub repo_path: String,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// 多窗口注册表，对应 `windows.json`。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowsSnapshot {
    pub windows: Vec<WindowBoundsSnapshot>,
    /// 最近打开的仓库路径，最新在前。
    pub recent_repos: Vec<String>,
}

/// 会话存储句柄。
#[derive(Debug, Clone)]
pub struct SessionStore {
    root: PathBuf,
}

impl SessionStore {
    /// 以应用数据目录为根创建存储。
    pub fn new(app_data_dir: impl Into<PathBuf>) -> Self {
        Self {
            root: app_data_dir.into(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn sessions_dir(&self) -> PathBuf {
        self.root.join("sessions")
    }

    fn windows_path(&self) -> PathBuf {
        self.root.join("windows.json")
    }

    /// 单仓库会话目录。
    pub fn repo_dir(&self, repo_path: &str) -> PathBuf {
        self.sessions_dir().join(repo_dir_name(repo_path))
    }

    fn state_path(&self, repo_path: &str) -> PathBuf {
        self.repo_dir(repo_path).join("state.json")
    }

    fn drafts_dir(&self, repo_path: &str) -> PathBuf {
        self.repo_dir(repo_path).join("drafts")
    }

    /// 保存单仓库会话。
    pub fn save_snapshot(&self, repo_path: &str, snapshot: &SessionSnapshot) -> Result<()> {
        fs::create_dir_all(self.repo_dir(repo_path))?;
        let json = serde_json::to_vec_pretty(snapshot)
            .map_err(|e| GitError::Io(std::io::Error::other(e.to_string())))?;
        write_atomic(&self.state_path(repo_path), &json)
    }

    /// 读取单仓库会话。文件缺失或损坏时返回 `None`，不报错。
    ///
    /// 损坏文件会被改名为 `state.json.corrupt.<ts>` 留档。
    pub fn load_snapshot(&self, repo_path: &str) -> Option<SessionSnapshot> {
        read_json_or_quarantine(&self.state_path(repo_path))
    }

    /// 写入未保存草稿内容。
    pub fn save_draft(&self, repo_path: &str, buffer_id: &str, content: &str) -> Result<()> {
        let dir = self.drafts_dir(repo_path);
        fs::create_dir_all(&dir)?;
        write_atomic(
            &dir.join(format!("{}.buf", sanitize_buffer_id(buffer_id))),
            content.as_bytes(),
        )
    }

    /// 读取草稿内容。
    pub fn load_draft(&self, repo_path: &str, buffer_id: &str) -> Option<String> {
        let path = self
            .drafts_dir(repo_path)
            .join(format!("{}.buf", sanitize_buffer_id(buffer_id)));
        fs::read_to_string(path).ok()
    }

    /// 删除草稿（文件保存后清理）。
    pub fn remove_draft(&self, repo_path: &str, buffer_id: &str) -> Result<()> {
        let path = self
            .drafts_dir(repo_path)
            .join(format!("{}.buf", sanitize_buffer_id(buffer_id)));
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(GitError::Io(e)),
        }
    }

    /// 保存窗口注册表。
    pub fn save_windows(&self, snapshot: &WindowsSnapshot) -> Result<()> {
        fs::create_dir_all(&self.root)?;
        let json = serde_json::to_vec_pretty(snapshot)
            .map_err(|e| GitError::Io(std::io::Error::other(e.to_string())))?;
        write_atomic(&self.windows_path(), &json)
    }

    /// 读取窗口注册表，缺失或损坏时返回默认空状态。
    pub fn load_windows(&self) -> WindowsSnapshot {
        read_json_or_quarantine(&self.windows_path()).unwrap_or_default()
    }
}

/// 仓库路径 → 稳定的目录名。
///
/// 用简单的 FNV-1a 而不是引入 sha2 依赖：这里只需要「同一路径得到同一目录名、
/// 不同路径极少碰撞」，不需要密码学强度。目录名同时保留路径尾部便于人工排查。
fn fnv1a64(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn repo_dir_name(repo_path: &str) -> String {
    let hash = fnv1a64(repo_path);
    let tail: String = repo_path
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("repo")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_' || *c == '.')
        .take(24)
        .collect();
    if tail.is_empty() {
        format!("{hash:016x}")
    } else {
        format!("{hash:016x}-{tail}")
    }
}

/// 缓冲区 ID 只保留安全字符并附带原始 ID 的 FNV-1a 哈希后缀，
/// 既避免路径穿越，又防止斜杠或等长非 ASCII 文件名映射碰撞。
fn sanitize_buffer_id(id: &str) -> String {
    let hash = fnv1a64(id);
    let cleaned: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    if cleaned.is_empty() {
        format!("buffer-{hash:016x}")
    } else {
        format!("{cleaned}-{hash:016x}")
    }
}

/// 原子写入：写唯一 `.tmp` → sync → rename。
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    static ATOMIC_TMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let stem = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let seq = ATOMIC_TMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{stem}.{}.{seq}.tmp", std::process::id()));

    {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        // 落盘后再 rename，否则断电可能留下空文件。
        file.sync_all()?;
    }

    match fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(GitError::Io(e))
        }
    }
}

/// 读取 JSON；成功返回 `Some`，缺失或损坏返回 `None`。
fn read_json_or_quarantine<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    let bytes = fs::read(path).ok()?;
    match serde_json::from_slice::<T>(&bytes) {
        Ok(value) => Some(value),
        Err(_) => {
            quarantine(path);
            None
        }
    }
}

/// 把损坏文件改名留档，不删除，便于事后排查。
fn quarantine(path: &Path) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("state.json");
    let backup = path.with_file_name(format!("{file_name}.corrupt.{ts}"));
    let _ = fs::rename(path, backup);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir()
                .join(format!("flint_session_{tag}_{}_{n}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn sample() -> SessionSnapshot {
        SessionSnapshot {
            tabs: vec![
                TabSnapshot {
                    path: "src/main.rs".into(),
                    cursor_line: 12,
                    cursor_col: 5,
                    scroll_top: 128.0,
                    is_dirty: true,
                },
                TabSnapshot {
                    path: "README.md".into(),
                    cursor_line: 1,
                    cursor_col: 1,
                    scroll_top: 0.0,
                    is_dirty: false,
                },
            ],
            active_index: Some(0),
            commit_draft: "feat: 中文提交草稿".into(),
            recent_files: vec!["src/main.rs".into()],
            expanded_dirs: vec!["src".into(), "src/git".into()],
            left_panel: "changes".into(),
        }
    }

    #[test]
    fn snapshot_roundtrip() {
        let dir = TempDir::new("roundtrip");
        let store = SessionStore::new(&dir.path);
        let snap = sample();

        store.save_snapshot("/repo/a", &snap).unwrap();
        let loaded = store.load_snapshot("/repo/a").expect("snapshot exists");
        assert_eq!(loaded, snap);
    }

    #[test]
    fn missing_snapshot_returns_none() {
        let dir = TempDir::new("missing");
        let store = SessionStore::new(&dir.path);
        assert!(store.load_snapshot("/repo/none").is_none());
    }

    #[test]
    fn corrupt_snapshot_is_quarantined_not_fatal() {
        let dir = TempDir::new("corrupt");
        let store = SessionStore::new(&dir.path);
        let state = store.state_path("/repo/x");
        fs::create_dir_all(state.parent().unwrap()).unwrap();
        fs::write(&state, b"{ this is not valid json").unwrap();

        assert!(store.load_snapshot("/repo/x").is_none(), "损坏应回退 None");
        assert!(!state.exists(), "损坏文件应被移走");

        let quarantined: Vec<_> = fs::read_dir(state.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt."))
            .collect();
        assert_eq!(quarantined.len(), 1, "应留下一份 corrupt 备份");
    }

    #[test]
    fn drafts_roundtrip_and_remove() {
        let dir = TempDir::new("drafts");
        let store = SessionStore::new(&dir.path);

        store
            .save_draft("/repo/a", "scratch_1", "未保存草稿\n第二行")
            .unwrap();
        assert_eq!(
            store.load_draft("/repo/a", "scratch_1").as_deref(),
            Some("未保存草稿\n第二行")
        );

        store.remove_draft("/repo/a", "scratch_1").unwrap();
        assert!(store.load_draft("/repo/a", "scratch_1").is_none());
        // 重复删除不应报错。
        store.remove_draft("/repo/a", "scratch_1").unwrap();
    }

    #[test]
    fn different_repos_get_different_dirs() {
        let dir = TempDir::new("repodirs");
        let store = SessionStore::new(&dir.path);
        let a = store.repo_dir("/work/alpha");
        let b = store.repo_dir("/work/beta");
        assert_ne!(a, b);

        // 同一路径必须稳定。
        assert_eq!(a, store.repo_dir("/work/alpha"));
    }

    #[test]
    fn windows_registry_roundtrip() {
        let dir = TempDir::new("windows");
        let store = SessionStore::new(&dir.path);
        let snap = WindowsSnapshot {
            windows: vec![WindowBoundsSnapshot {
                repo_path: "/work/alpha".into(),
                x: 10.0,
                y: 20.0,
                width: 1280.0,
                height: 820.0,
            }],
            recent_repos: vec!["/work/alpha".into(), "/work/beta".into()],
        };

        store.save_windows(&snap).unwrap();
        assert_eq!(store.load_windows(), snap);
    }

    #[test]
    fn corrupt_windows_falls_back_to_default() {
        let dir = TempDir::new("windows_corrupt");
        let store = SessionStore::new(&dir.path);
        fs::write(store.windows_path(), b"not json").unwrap();
        let loaded = store.load_windows();
        assert!(loaded.windows.is_empty());
        assert!(loaded.recent_repos.is_empty());
    }

    #[test]
    fn atomic_write_leaves_no_tmp_file() {
        let dir = TempDir::new("atomic");
        let store = SessionStore::new(&dir.path);
        store.save_snapshot("/repo/a", &sample()).unwrap();

        let leftovers: Vec<_> = fs::read_dir(store.repo_dir("/repo/a"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "不应残留 .tmp 文件");
    }

    #[test]
    fn buffer_id_is_sanitized() {
        let sanitized = sanitize_buffer_id("../../etc/passwd");
        assert!(sanitized.starts_with(".._.._etc_passwd-"));
        assert!(!sanitized.contains('/'));
        assert!(sanitize_buffer_id("").starts_with("buffer-"));
        assert_ne!(
            sanitize_buffer_id("src/a/b.rs"),
            sanitize_buffer_id("src/a_b.rs")
        );
        assert_ne!(
            sanitize_buffer_id("文档/说明.md"),
            sanitize_buffer_id("图片/测试.md")
        );
    }

    #[test]
    fn equal_length_non_ascii_and_slash_drafts_do_not_collide() {
        let dir = TempDir::new("draft_collision");
        let store = SessionStore::new(&dir.path);

        store
            .save_draft("/repo/a", "文档/说明.md", "doc content")
            .unwrap();
        store
            .save_draft("/repo/a", "图片/测试.md", "img content")
            .unwrap();
        store.save_draft("/repo/a", "src/a/b.rs", "slash").unwrap();
        store
            .save_draft("/repo/a", "src/a_b.rs", "underscore")
            .unwrap();

        assert_eq!(
            store.load_draft("/repo/a", "文档/说明.md").as_deref(),
            Some("doc content")
        );
        assert_eq!(
            store.load_draft("/repo/a", "图片/测试.md").as_deref(),
            Some("img content")
        );
        assert_eq!(
            store.load_draft("/repo/a", "src/a/b.rs").as_deref(),
            Some("slash")
        );
        assert_eq!(
            store.load_draft("/repo/a", "src/a_b.rs").as_deref(),
            Some("underscore")
        );
    }

    /// 旧版 `state.json` 没有 `recent_files`，必须能读成空列表而不是整份损坏。
    ///
    /// 这条是 `#[serde(default)]` 的回归护栏：去掉那个属性后，
    /// 反序列化失败会让 `load_snapshot` 返回 `None` 并把用户的 Tab 与草稿
    /// 一起当作 corrupt 文件隔离掉。
    #[test]
    fn old_snapshot_without_recent_files_still_loads() {
        let dir = TempDir::new("recent_compat");
        let store = SessionStore::new(&dir.path);
        let state = store.state_path("/repo/legacy");
        fs::create_dir_all(state.parent().unwrap()).unwrap();
        fs::write(
            &state,
            r#"{"tabs":[{"path":"a.rs","cursor_line":3,"cursor_col":1,"scroll_top":0.0,"is_dirty":false}],"active_index":0,"commit_draft":"老草稿"}"#,
        )
        .unwrap();

        let loaded = store
            .load_snapshot("/repo/legacy")
            .expect("旧格式必须仍可读");
        assert_eq!(loaded.tabs.len(), 1);
        assert_eq!(loaded.commit_draft, "老草稿");
        assert!(loaded.recent_files.is_empty(), "缺失字段应回退空列表");
        assert!(loaded.expanded_dirs.is_empty(), "缺失展开目录应回退空列表");
        assert!(loaded.left_panel.is_empty(), "缺失左栏面板应回退空串");
        assert!(state.exists(), "旧格式不应被判定为损坏");
    }

    /// 展开目录与左栏面板随会话往返落盘，重启恢复靠这两项还原布局。
    #[test]
    fn expanded_dirs_and_left_panel_roundtrip() {
        let dir = TempDir::new("layout_roundtrip");
        let store = SessionStore::new(&dir.path);
        let mut snap = sample();
        snap.expanded_dirs = vec!["crates".into(), "crates/flint-app/src".into()];
        snap.left_panel = "stash".into();

        store.save_snapshot("/repo/a", &snap).unwrap();
        let loaded = store.load_snapshot("/repo/a").expect("snapshot exists");
        assert_eq!(loaded.expanded_dirs, snap.expanded_dirs);
        assert_eq!(loaded.left_panel, "stash");
    }

    #[test]
    fn record_recent_file_moves_to_front_and_dedupes() {
        let mut snap = SessionSnapshot::default();
        snap.record_recent_file("a.rs");
        snap.record_recent_file("b.rs");
        assert_eq!(snap.recent_files, vec!["b.rs", "a.rs"], "最新在前");

        // 重新打开旧项应提到首位，而不是留在原位。
        snap.record_recent_file("a.rs");
        assert_eq!(snap.recent_files, vec!["a.rs", "b.rs"]);
        assert_eq!(snap.recent_files.len(), 2, "不应产生重复项");
    }

    #[test]
    fn record_recent_file_caps_at_max_and_ignores_empty() {
        let mut snap = SessionSnapshot::default();
        snap.record_recent_file("");
        assert!(snap.recent_files.is_empty(), "空路径不入表");

        for i in 0..MAX_RECENT_FILES + 10 {
            snap.record_recent_file(&format!("f{i}.rs"));
        }
        assert_eq!(snap.recent_files.len(), MAX_RECENT_FILES);
        // 淘汰的是最老的，保留的是最新的。
        assert_eq!(
            snap.recent_files[0],
            format!("f{}.rs", MAX_RECENT_FILES + 9)
        );
        assert!(!snap.recent_files.contains(&"f0.rs".to_string()));
    }

    /// 每仓库独立：同一存储里两个仓库的最近文件互不影响。
    #[test]
    fn recent_files_are_per_repo() {
        let dir = TempDir::new("recent_per_repo");
        let store = SessionStore::new(&dir.path);

        let mut alpha = SessionSnapshot::default();
        alpha.record_recent_file("only_in_alpha.rs");
        store.save_snapshot("/repo/alpha", &alpha).unwrap();

        let mut beta = SessionSnapshot::default();
        beta.record_recent_file("only_in_beta.rs");
        store.save_snapshot("/repo/beta", &beta).unwrap();

        assert_eq!(
            store.load_snapshot("/repo/alpha").unwrap().recent_files,
            vec!["only_in_alpha.rs"]
        );
        assert_eq!(
            store.load_snapshot("/repo/beta").unwrap().recent_files,
            vec!["only_in_beta.rs"]
        );
    }
}
