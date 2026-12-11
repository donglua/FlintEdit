//! 多窗口注册表、窗口几何持久化与退出前同步刷盘。
//!
//! 替代旧 Tauri 壳里 1,717 行的 `src-tauri/src/window.rs`，职责收敛为三项
//!：
//!
//! 1. **窗口注册表**：以 `canonicalize` 后的仓库根路径为键。重复打开同一仓库
//!    时激活已有窗口，不重复创建——两个窗口共写同一个 `.git/index` 是
//!    `index.lock` 冲突的直接来源。
//! 2. **无感草稿落盘**：1 秒防抖异步写入，写 `.tmp` → `sync_all` → 原子 `rename`。
//! 3. **退出前同步刷盘**：不弹「是否保存」确认框，直接把脏缓冲、Commit 草稿
//!    与窗口几何落盘后放行。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use flint_core::session::{SessionSnapshot, SessionStore, TabSnapshot, WindowBoundsSnapshot, WindowsSnapshot};

use crate::ui_kit::*;

/// 一个已打开窗口的注册信息。
///
/// 把手柄与几何分成两层：`handle` 只在真正持有窗口时存在（无法在测试里构造），
/// 而全部持久化逻辑只依赖 `bounds`。这样 [`WindowManager`] 的多仓库登记、
/// 几何落盘与最近列表都能在没有 GPUI 上下文的情况下单测。
#[derive(Debug, Clone)]
pub struct WindowEntry {
    /// `canonicalize` 后的仓库根路径，作为注册表键。
    pub repo_root: PathBuf,
    /// GPUI 的窗口句柄；仅真实运行时存在。
    pub handle: Option<AnyWindowHandle>,
    /// 最近一次已知几何，退出时写盘。
    pub bounds: WindowBoundsSnapshot,
}

/// 多窗口注册表。
///
/// 与 GPUI 的 `App::windows()` 的区别：这里按**仓库**索引，而 GPUI 按窗口 id。
/// 用户说「打开这个仓库」时我们要回答的是「它是不是已经开着」，
/// 而不是「这个窗口 id 存在吗」。
#[derive(Default)]
pub struct WindowManager {
    /// 键是归一化后的仓库根路径字符串。
    entries: HashMap<String, WindowEntry>,
    /// 最近打开的仓库，最新在前，供「打开最近」菜单。
    recent: Vec<String>,
    /// 会话存储（windows.json / state.json / drafts）。
    store: Option<SessionStore>,
    /// 目前已知的窗口数量上限（防御性上限，不是产品约束）。
    max_windows: usize,
}

/// 同时打开的窗口数上限。
///
/// 定这个数不是为了限制用户，而是防止「误触打开仓库」把内存吃光：
/// 每窗口一份 GPUI 渲染上下文 + 若干 Tab 缓冲。
pub const MAX_WINDOWS: usize = 16;

impl WindowManager {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
            recent: Vec::new(),
            store: None,
            max_windows: MAX_WINDOWS,
        }
    }

    /// 绑定会话存储目录。
    pub fn with_store(mut self, store: SessionStore) -> Self {
        self.store = Some(store);
        self
    }

    pub fn store(&self) -> Option<&SessionStore> {
        self.store.as_ref()
    }

    /// 仓库路径归一化成注册表键。
    ///
    /// `canonicalize` 解决 macOS 上 `/var` 与 `/private/var` 指向同一位置
    /// 但字面不同的问题；失败时退回原路径（仓库可能已被删除，
    /// 此时仍要能识别出「这个键曾存在」）。
    pub fn key_for(path: impl AsRef<Path>) -> String {
        std::fs::canonicalize(path.as_ref())
            .unwrap_or_else(|_| path.as_ref().to_path_buf())
            .to_string_lossy()
            .into_owned()
    }

    /// 该仓库是否已有窗口。
    pub fn existing(&self, repo_root: impl AsRef<Path>) -> Option<&WindowEntry> {
        self.entries.get(&Self::key_for(repo_root))
    }

    /// 注册一个窗口。重复注册同一仓库会覆盖旧句柄（旧窗口已被替换）。
    ///
    /// 返回 `false` 表示已达窗口上限且这是一个新仓库——调用方应提示用户
    /// 先关掉一个窗口，而不是静默建出第 17 个。
    pub fn register(&mut self, entry: WindowEntry) -> bool {
        // 键必须与 `existing` / `unregister` 用同一套归一化，
        // 否则 macOS 上 `/var/...` 与 `/private/var/...` 会登记成两条记录，
        // 「重复打开同一仓库」检测就会失效。这是登记失败过一次的教训。
        let key = Self::key_for(&entry.repo_root);
        let is_new = !self.entries.contains_key(&key);
        if is_new && self.entries.len() >= self.max_windows {
            return false;
        }
        self.recent.retain(|r| r != &key);
        self.recent.insert(0, key.clone());
        if self.recent.len() > 20 {
            self.recent.truncate(20);
        }
        self.entries.insert(key, entry);
        true
    }

    /// 更新窗口几何（用户拖动 / 缩放窗口时调用）。
    pub fn update_bounds(&mut self, repo_root: impl AsRef<Path>, bounds: WindowBoundsSnapshot) {
        if let Some(entry) = self.entries.get_mut(&Self::key_for(repo_root)) {
            entry.bounds = bounds;
        }
    }

    /// 注销一个窗口（窗口关闭时调用）。
    pub fn unregister(&mut self, repo_root: impl AsRef<Path>) {
        self.entries.remove(&Self::key_for(repo_root));
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn recent(&self) -> &[String] {
        &self.recent
    }

    pub fn entries(&self) -> impl Iterator<Item = &WindowEntry> {
        self.entries.values()
    }

    /// 把当前所有窗口几何写成 `windows.json`。
    ///
    /// 写盘失败**不阻塞退出**：窗口几何丢一次无所谓，卡住退出才是灾难。
    pub fn save_geometry(&self) -> Result<(), String> {
        let Some(store) = self.store.as_ref() else {
            return Ok(());
        };
        let mut windows: Vec<WindowBoundsSnapshot> = self
            .entries
            .values()
            .map(|e| e.bounds.clone())
            .collect();
        // HashMap 迭代顺序不稳定，排序保证写出的 JSON 可比对。
        windows.sort_by(|a, b| a.repo_path.cmp(&b.repo_path));

        let snapshot = WindowsSnapshot {
            windows,
            recent_repos: self.recent.clone(),
        };
        store.save_windows(&snapshot).map_err(|e| e.to_string())
    }

    /// 启动时读回窗口几何与最近仓库。
    pub fn load_geometry(&mut self) -> WindowsSnapshot {
        match self.store.as_ref() {
            Some(store) => store.load_windows(),
            None => WindowsSnapshot::default(),
        }
    }
}

/// 把 Tab 列表拍成可持久化的快照。
///
/// `cursor_*` 与 `scroll_top` 目前由 `Tab` 的编辑器状态提供；
/// 传入闭包而不是直接读 `App`，是为了让这个函数可单测——
/// 构造一个真的 `EditorState` 需要完整的 GPUI 上下文。
pub fn snapshot_tabs(
    tabs: &[(String, bool)],
    active_index: Option<usize>,
    commit_draft: String,
    recent_files: Vec<String>,
    cursor_of: impl Fn(usize) -> (usize, usize, f32),
) -> SessionSnapshot {
    let tab_snapshots = tabs
        .iter()
        .enumerate()
        .map(|(i, (path, is_dirty))| {
            let (cursor_line, cursor_col, scroll_top) = cursor_of(i);
            TabSnapshot {
                path: path.clone(),
                cursor_line,
                cursor_col,
                scroll_top,
                is_dirty: *is_dirty,
            }
        })
        .collect();

    SessionSnapshot {
        tabs: tab_snapshots,
        active_index,
        commit_draft,
        recent_files,
    }
}

/// 退出前同步刷盘。
///
/// 刻意**不弹**「是否保存未保存更改」：
/// 这是 Notepad++ 风格的顺手体验，关窗即走，草稿下次开还在。
///
/// 顺序有意为之：先写草稿（数据），再写会话快照（索引），最后写窗口几何。
/// 反过来的话，若中途崩溃，`state.json` 会指向还不存在的草稿文件。
pub struct ExitFlush<'a> {
    pub store: &'a SessionStore,
    pub repo_root: &'a str,
    pub snapshot: SessionSnapshot,
    /// 需要落盘的脏缓冲：`(buffer_id, content)`。
    pub drafts: Vec<(String, String)>,
}

impl<'a> ExitFlush<'a> {
    /// 执行刷盘，返回每一步失败的描述（可能多条）。
    ///
    /// 返回错误列表而不是 `Result<()>`：一项失败不应妨碍其余项落盘。
    /// 调用方把列表打到日志即可放行退出。
    pub fn run(self) -> Vec<String> {
        let mut failures = Vec::new();

        for (buffer_id, content) in &self.drafts {
            if let Err(e) = self.store.save_draft(self.repo_root, buffer_id, content) {
                failures.push(format!("草稿 {buffer_id} 落盘失败：{e}"));
            }
        }

        if let Err(e) = self.store.save_snapshot(self.repo_root, &self.snapshot) {
            failures.push(format!("会话快照落盘失败：{e}"));
        }

        failures
    }
}

/// 启动时决定「是否恢复上次会话」。
///
/// 三种情况都返回 `None`，因为恢复的前提是仓库还在且快照可读：
/// - 会话文件不存在（首次打开）
/// - 会话文件损坏（已被内核改名为 `*.corrupt.<ts>`，`load_snapshot` 返回 None）
/// - 快照里的 Tab 全部指向已不存在的文件
///
/// 返回 `Some` 时，`tabs` 只包含仍然存在的文件——已删除文件的 Tab
/// 静默丢弃比弹「文件找不到了」更符合「无感恢复」的定位。
pub fn restore_session(
    store: &SessionStore,
    repo_root: &Path,
    repo_root_str: &str,
) -> Option<SessionSnapshot> {
    let mut snapshot = store.load_snapshot(repo_root_str)?;

    // **必须在 retain 之前**记下被激活 Tab 的路径。retain 之后下标含义就变了，
    // 再读 `tabs[old_index]` 拿到的是「下标碰巧相同的另一个文件」。
    // 这是实际踩过的坑：先 retain 后取路径，恢复后激活的是错误的 Tab。
    let active_path: Option<String> = snapshot
        .active_index
        .and_then(|i| snapshot.tabs.get(i))
        .map(|t| t.path.clone());

    snapshot.tabs.retain(|tab| {
        // Scratch 缓冲没有对应文件，永远保留。
        if tab.path.starts_with("scratch:") {
            return true;
        }
        repo_root.join(&tab.path).is_file()
    });

    if snapshot.tabs.is_empty() {
        return None;
    }

    snapshot.active_index = match active_path {
        // 被激活的 Tab 还在：用它的新下标。
        Some(path) => snapshot
            .tabs
            .iter()
            .position(|t| t.path == path)
            .or(Some(0)),
        // 被激活的 Tab 已删：回退到首项。
        None => Some(0),
    };

    Some(snapshot)
}

/// 一次退出刷盘所需的应用级数据。
///
/// 用结构体而不是一长串参数：`main.rs` 里组装一次，退出路径上原样传递，
/// 少一个参数错位的坑。
pub struct AppExitState {
    pub session_store: Arc<SessionStore>,
    pub window_manager: WindowManager,
    /// 每个仓库的会话快照与草稿，键为仓库根路径。
    pub per_repo: HashMap<String, (SessionSnapshot, Vec<(String, String)>)>,
}

impl AppExitState {
    pub fn new(session_store: Arc<SessionStore>) -> Self {
        Self {
            window_manager: WindowManager::new().with_store((*session_store).clone()),
            session_store,
            per_repo: HashMap::new(),
        }
    }

    /// Cmd+Q / 窗口关闭时调用。返回失败项描述。
    pub fn flush_all(&self) -> Vec<String> {
        let mut failures = Vec::new();

        for (repo_root, (snapshot, drafts)) in &self.per_repo {
            let flush = ExitFlush {
                store: &self.session_store,
                repo_root,
                snapshot: snapshot.clone(),
                drafts: drafts.clone(),
            };
            failures.extend(flush.run());
        }

        if let Err(e) = self.window_manager.save_geometry() {
            failures.push(format!("窗口几何落盘失败：{e}"));
        }

        failures
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "flint_wm_{tag}_{}_{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn bounds(path: &str, w: f32) -> WindowBoundsSnapshot {
        WindowBoundsSnapshot {
            repo_path: path.to_string(),
            x: 10.0,
            y: 20.0,
            width: w,
            height: 800.0,
        }
    }

    #[test]
    fn register_and_lookup_by_repo() {
        let dir = TempDir::new("lookup");
        let mut wm = WindowManager::new();
        // 用真实存在的路径，canonicalize 才能成功。

        assert!(wm.register(WindowEntry {
            repo_root: dir.path.clone(),
            handle: None,
            bounds: bounds(&dir.path.to_string_lossy(), 1200.0),
        }));

        assert!(wm.existing(&dir.path).is_some());
        assert_eq!(wm.len(), 1);
    }

    #[test]
    fn recent_repos_are_most_recent_first_and_deduped() {
        let dir = TempDir::new("recent");
        let mut wm = WindowManager::new();

        for _ in 0..3 {
            assert!(wm.register(WindowEntry {
                repo_root: dir.path.clone(),
                handle: None,
                bounds: bounds("x", 1.0),
            }));
        }
        // 同一仓库反复注册只应留一条。
        assert_eq!(wm.recent().len(), 1);
    }

    #[test]
    fn key_normalizes_to_absolute_path() {
        let dir = TempDir::new("keynorm");
        let key = WindowManager::key_for(&dir.path);
        assert!(Path::new(&key).is_absolute(), "键应为绝对路径: {key}");
    }

    #[test]
    fn unregister_removes_entry() {
        let dir = TempDir::new("unreg");
        let mut wm = WindowManager::new();
        assert!(wm.register(WindowEntry {
            repo_root: dir.path.clone(),
            handle: None,
            bounds: bounds("x", 1.0),
        }));
        wm.unregister(&dir.path);
        assert!(wm.is_empty());
    }

    #[test]
    fn register_refuses_past_max_windows() {
        let mut wm = WindowManager::new();
        wm.max_windows = 2;

        for i in 0..2 {
            assert!(
                wm.register(WindowEntry {
                    repo_root: PathBuf::from(format!("/repo/{i}")),
                    handle: None,
                    bounds: bounds(&format!("/repo/{i}"), 800.0),
                }),
                "前 {i} 个应允许注册"
            );
        }

        let refused = wm.register(WindowEntry {
            repo_root: PathBuf::from("/repo/third"),
            handle: None,
            bounds: bounds("/repo/third", 800.0),
        });
        assert!(!refused, "超出上限应拒绝");
        assert_eq!(wm.len(), 2);

        // 但「重复注册已有仓库」不应被上限拦住——那是刷新几何，不是新开窗口。
        assert!(
            wm.register(WindowEntry {
                repo_root: PathBuf::from("/repo/0"),
                handle: None,
                bounds: bounds("/repo/0", 900.0),
            }),
            "已存在的仓库应允许重复注册"
        );
    }

    #[test]
    fn update_bounds_replaces_geometry_in_place() {
        let dir = TempDir::new("bounds");
        let mut wm = WindowManager::new();
        assert!(wm.register(WindowEntry {
            repo_root: dir.path.clone(),
            handle: None,
            bounds: bounds("x", 800.0),
        }));

        wm.update_bounds(&dir.path, bounds("x", 1600.0));
        assert_eq!(wm.existing(&dir.path).unwrap().bounds.width, 1600.0);
    }

    // ---- 会话快照 ----

    #[test]
    fn snapshot_tabs_carries_cursor_and_dirty_flags() {
        let tabs = vec![
            ("src/main.rs".to_string(), true),
            ("README.md".to_string(), false),
        ];
        let snap = snapshot_tabs(
            &tabs,
            Some(1),
            "feat: 草稿".into(),
            vec!["src/main.rs".into()],
            |i| {
                if i == 0 {
                    (12, 5, 128.0)
                } else {
                    (1, 1, 0.0)
                }
            },
        );

        assert_eq!(snap.tabs.len(), 2);
        assert_eq!(snap.tabs[0].cursor_line, 12);
        assert_eq!(snap.tabs[0].cursor_col, 5);
        assert_eq!(snap.tabs[0].scroll_top, 128.0);
        assert!(snap.tabs[0].is_dirty);
        assert!(!snap.tabs[1].is_dirty);
        assert_eq!(snap.active_index, Some(1));
        assert_eq!(snap.commit_draft, "feat: 草稿");
    }

    // ---- 退出刷盘 ----

    #[test]
    fn exit_flush_writes_drafts_then_snapshot() {
        let dir = TempDir::new("flush");
        let store = SessionStore::new(&dir.path);
        let repo = "/work/alpha";

        let flush = ExitFlush {
            store: &store,
            repo_root: repo,
            snapshot: SessionSnapshot {
                tabs: vec![TabSnapshot {
                    path: "src/main.rs".into(),
                    cursor_line: 3,
                    cursor_col: 1,
                    scroll_top: 0.0,
                    is_dirty: true,
                }],
                active_index: Some(0),
                commit_draft: "wip".into(),
                recent_files: Vec::new(),
            },
            drafts: vec![("src_main_rs".to_string(), "未保存内容".to_string())],
        };

        let failures = flush.run();
        assert!(failures.is_empty(), "不应有失败: {failures:?}");

        assert_eq!(
            store.load_draft(repo, "src_main_rs").as_deref(),
            Some("未保存内容")
        );
        let snap = store.load_snapshot(repo).unwrap();
        assert_eq!(snap.commit_draft, "wip");
    }

    #[test]
    fn restore_session_drops_tabs_for_deleted_files() {
        let dir = TempDir::new("restore");
        let store = SessionStore::new(&dir.path);
        let repo = dir.path.join("repo");
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join("src/main.rs"), "fn main() {}").unwrap();
        let repo_str = repo.to_string_lossy().into_owned();

        store
            .save_snapshot(
                &repo_str,
                &SessionSnapshot {
                    tabs: vec![
                        TabSnapshot {
                            path: "src/main.rs".into(),
                            cursor_line: 1,
                            cursor_col: 1,
                            scroll_top: 0.0,
                            is_dirty: false,
                        },
                        TabSnapshot {
                            path: "src/gone.rs".into(),
                            cursor_line: 1,
                            cursor_col: 1,
                            scroll_top: 0.0,
                            is_dirty: false,
                        },
                        TabSnapshot {
                            path: "scratch:1".into(),
                            cursor_line: 1,
                            cursor_col: 1,
                            scroll_top: 0.0,
                            is_dirty: true,
                        },
                    ],
                    active_index: Some(2),
                    commit_draft: String::new(),
                    recent_files: Vec::new(),
                },
            )
            .unwrap();

        let restored = restore_session(&store, &repo, &repo_str).expect("应能恢复");
        let paths: Vec<&str> = restored.tabs.iter().map(|t| t.path.as_str()).collect();
        assert_eq!(paths, vec!["src/main.rs", "scratch:1"], "已删除文件应被丢弃");
        // 原 active_index 是 2（scratch:1），删掉 gone.rs 后它在第 1 位。
        // 若沿用旧下标 2 就会越界，改成 0 又会跳到错误的 Tab，
        // 因此必须按路径跟踪到新位置。
        assert_eq!(
            restored.tabs[restored.active_index.unwrap()].path,
            "scratch:1",
            "激活的 Tab 必须仍是原来那个，而不是下标碰巧相同的别的文件"
        );
    }

    #[test]
    fn restore_session_returns_none_when_no_tabs_survive() {
        let dir = TempDir::new("restore_empty");
        let store = SessionStore::new(&dir.path);
        let repo = dir.path.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let repo_str = repo.to_string_lossy().into_owned();

        store
            .save_snapshot(
                &repo_str,
                &SessionSnapshot {
                    tabs: vec![TabSnapshot {
                        path: "gone.rs".into(),
                        cursor_line: 1,
                        cursor_col: 1,
                        scroll_top: 0.0,
                        is_dirty: false,
                    }],
                    active_index: Some(0),
                    commit_draft: String::new(),
                    recent_files: Vec::new(),
                },
            )
            .unwrap();

        assert!(restore_session(&store, &repo, &repo_str).is_none());
    }

    #[test]
    fn restore_session_returns_none_for_corrupt_state() {
        let dir = TempDir::new("restore_corrupt");
        let store = SessionStore::new(&dir.path);
        let repo = dir.path.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let repo_str = repo.to_string_lossy().into_owned();

        // 损坏的 state.json 必须回退到「空会话」而不是崩溃。
        let state = store.repo_dir(&repo_str).join("state.json");
        fs::create_dir_all(state.parent().unwrap()).unwrap();
        fs::write(&state, b"{ not json").unwrap();

        assert!(restore_session(&store, &repo, &repo_str).is_none());
    }

    #[test]
    fn active_index_is_clamped_after_retain() {
        let dir = TempDir::new("clamp");
        let store = SessionStore::new(&dir.path);
        let repo = dir.path.join("repo");
        fs::create_dir_all(&repo).unwrap();
        fs::write(repo.join("keep.rs"), "x").unwrap();
        let repo_str = repo.to_string_lossy().into_owned();

        store
            .save_snapshot(
                &repo_str,
                &SessionSnapshot {
                    tabs: vec![
                        TabSnapshot {
                            path: "keep.rs".into(),
                            cursor_line: 1,
                            cursor_col: 1,
                            scroll_top: 0.0,
                            is_dirty: false,
                        },
                        TabSnapshot {
                            path: "gone.rs".into(),
                            cursor_line: 1,
                            cursor_col: 1,
                            scroll_top: 0.0,
                            is_dirty: false,
                        },
                    ],
                    active_index: Some(1), // 指向即将被丢弃的 Tab
                    commit_draft: String::new(),
                    recent_files: Vec::new(),
                },
            )
            .unwrap();

        let restored = restore_session(&store, &repo, &repo_str).unwrap();
        assert_eq!(restored.tabs.len(), 1);
        assert_eq!(
            restored.active_index,
            Some(0),
            "越界的 active_index 必须夹回首项"
        );
    }

    // ---- 几何持久化 ----

    #[test]
    fn geometry_roundtrips_through_session_store() {
        let dir = TempDir::new("geom");
        let store = SessionStore::new(&dir.path);
        let mut wm = WindowManager::new().with_store(store.clone());

        assert!(wm.register(WindowEntry {
            repo_root: dir.path.clone(),
            handle: None,
            bounds: bounds("/work/alpha", 1440.0),
        }));

        wm.save_geometry().unwrap();
        let loaded = store.load_windows();
        assert_eq!(loaded.windows.len(), 1);
        assert_eq!(loaded.windows[0].width, 1440.0);
        assert_eq!(loaded.windows[0].repo_path, "/work/alpha");
    }

    #[test]
    fn exit_state_flushes_every_repo() {
        let dir = TempDir::new("exitall");
        let store = Arc::new(SessionStore::new(&dir.path));
        let mut state = AppExitState::new(store.clone());

        state.per_repo.insert(
            "/repo/one".into(),
            (
                SessionSnapshot {
                    tabs: vec![],
                    active_index: None,
                    commit_draft: "a".into(),
                    recent_files: Vec::new(),
                },
                vec![("b1".into(), "content1".into())],
            ),
        );
        state.per_repo.insert(
            "/repo/two".into(),
            (
                SessionSnapshot {
                    tabs: vec![],
                    active_index: None,
                    commit_draft: "b".into(),
                    recent_files: Vec::new(),
                },
                vec![("b2".into(), "content2".into())],
            ),
        );

        let failures = state.flush_all();
        assert!(failures.is_empty(), "不应有失败: {failures:?}");
        assert_eq!(store.load_draft("/repo/one", "b1").as_deref(), Some("content1"));
        assert_eq!(store.load_draft("/repo/two", "b2").as_deref(), Some("content2"));
    }
}
