//! 仓库文件监听：双窗口防抖与噪声路径过滤。
//!
//! 三个必须处理的现实问题：
//!
//! 1. **macOS 路径前缀不一致。** `/var` 与 `/private/var` 指向同一位置，
//!    但事件里的路径可能与启动时传入的根路径字面不同，导致相对路径计算失败。
//!    因此启动监听前统一 `canonicalize`。
//! 2. **噪声洪泛。** `.git/objects`、`target`、`node_modules` 在构建或 fetch 时
//!    会产生上万事件，必须过滤，否则状态刷新会被拖垮。
//! 3. **外部 Git 操作感知。** `.git` 内部的标准哨兵文件必须在放行名单内，
//!    否则用户在终端 `checkout` / `commit` / `merge` / `rebase` / `cherry-pick`
//!    / `revert` / 打 tag 后界面不会刷新。完整名单见 [`is_git_state_path`]：
//!    HEAD / index / MERGE_HEAD / CHERRY_PICK_HEAD / REVERT_HEAD / REBASE_HEAD
//!    / ORIG_HEAD / FETCH_HEAD + `rebase-merge` / `rebase-apply` 两个后端目录
//!    + `refs` 命名空间、`packed-refs` 与 `reftable` 目录。
//!
//!    `refs` 是按**目录**放行而不是逐个 ref 文件：ref 名由用户决定，无法穷举；
//!    `reftable` 同理，表文件名不固定，只能整体放行该目录。
//!
//! 防抖采用「静默 250ms + 最长等待 1500ms」双窗口：
//! 持续产生事件时最多等 1.5 秒就必须推一批，避免事件风暴把刷新无限推迟。

use notify::{Event, EventKind, RecursiveMode, Watcher};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// 静默防抖窗口：无新事件后等待该时长再推送。
pub const DEBOUNCE_QUIET: Duration = Duration::from_millis(250);
/// 最长等待：持续有事件时，最迟每隔该时长推一批。
pub const DEBOUNCE_MAX_WAIT: Duration = Duration::from_millis(1500);
/// 单批变更超过该数量时，调用方可降级为全量刷新。
pub const BULK_CHANGE_THRESHOLD: usize = 300;

/// 一批聚合后的变更。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WatchEventBatch {
    /// 相对仓库根、以 `/` 分隔的路径，已去重并排序。
    pub paths: Vec<String>,
    /// 是否涉及 `.git` 内部状态文件（HEAD / index / MERGE_HEAD 等）。
    pub git_state_changed: bool,
    /// 变更规模是否达到降级全量刷新的阈值。
    pub is_bulk: bool,
}

impl WatchEventBatch {
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && !self.git_state_changed
    }
}

/// 仓库监听器。
///
/// 内部持有 `notify` 的 watcher 与接收端；调用 [`Self::next_batch`] 阻塞取批。
///
/// **切仓时必须显式 [`Self::shutdown`] 或 drop。** notify 的后端线程（macOS 是
/// FSEvents 的 runloop、Linux 是 inotify 的 epoll 线程）会一直持有目标目录的
/// 文件描述符；不回收的话，频繁切换仓库会线性累积线程与 fd，最终把进程拖垮，
/// 而且被监控的目录在某些平台上还会因此无法删除。
pub struct RepoWatcher {
    /// `Option` 是为了让 `shutdown()` 能提前把它 drop 掉：仅靠结构体自身的
    /// drop 无法在「还持有 self」时释放内部 watcher。
    watcher: Option<notify::RecommendedWatcher>,
    rx: Receiver<Event>,
    root: PathBuf,
}

impl RepoWatcher {
    /// 在 `root` 上启动递归监听。
    ///
    /// `root` 会被 `canonicalize`；若路径不存在则返回 IO 错误。
    pub fn new(root: impl AsRef<Path>) -> std::io::Result<Self> {
        let root = std::fs::canonicalize(root.as_ref())?;
        let (tx, rx) = channel::<Event>();

        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            if let Ok(event) = res {
                // 接收端被丢弃后 send 会失败，属正常退出。
                let _ = tx.send(event);
            }
        })
        .map_err(std::io::Error::other)?;

        watcher
            .watch(&root, RecursiveMode::Recursive)
            .map_err(std::io::Error::other)?;

        Ok(Self {
            watcher: Some(watcher),
            rx,
            root,
        })
    }

    /// 立即停止监听并释放后端线程与文件句柄。
    ///
    /// 幂等：重复调用只会在第一次真正释放。切仓时应当显式调用，
    /// 而不是依赖 drop —— 上层往往把 watcher 放进 `Arc` 共享给读线程，
    /// 最后一个引用消失的时机不可控，显式关闭能让回收时机确定下来。
    pub fn shutdown(&mut self) {
        self.watcher = None;
    }

    /// 监听是否仍然生效（用于上层断言回收完成）。
    pub fn is_active(&self) -> bool {
        self.watcher.is_some()
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 阻塞等待下一批变更；超时返回 `None`。
    ///
    /// 实现双窗口防抖：收到首个有效事件后，等待静默或达到最长等待即返回。
    pub fn next_batch(&self, idle_timeout: Duration) -> Option<WatchEventBatch> {
        let first = match self.rx.recv_timeout(idle_timeout) {
            Ok(event) => event,
            Err(RecvTimeoutError::Timeout) => return None,
            Err(RecvTimeoutError::Disconnected) => return None,
        };

        let mut batch = BatchAccumulator::default();
        batch.push(&first, &self.root);

        let started = Instant::now();
        loop {
            let elapsed = started.elapsed();
            if elapsed >= DEBOUNCE_MAX_WAIT {
                break;
            }
            let remaining = DEBOUNCE_MAX_WAIT.saturating_sub(elapsed);
            let wait = DEBOUNCE_QUIET.min(remaining);

            match self.rx.recv_timeout(wait) {
                Ok(event) => {
                    batch.push(&event, &self.root);
                }
                Err(RecvTimeoutError::Timeout) => {
                    // 静默窗口到期或已达最长等待上限时推送本批。
                    if wait >= DEBOUNCE_QUIET || started.elapsed() >= DEBOUNCE_MAX_WAIT {
                        break;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }

        let batch = batch.finish();
        if batch.is_empty() {
            None
        } else {
            Some(batch)
        }
    }
}

impl Drop for RepoWatcher {
    fn drop(&mut self) {
        // 显式置空而不是什么都不做：notify 的 watcher 在 drop 时会停止监听，
        // 这里先置空只是为了把「回收」这件事写成明确的意图，并保证
        // `is_active()` 在 drop 前被观测到时语义一致。
        self.watcher = None;
    }
}

#[derive(Default)]
struct BatchAccumulator {
    paths: std::collections::BTreeSet<String>,
    git_state_changed: bool,
}

impl BatchAccumulator {
    fn push(&mut self, event: &Event, root: &Path) {
        // 仅关注内容变更；Access 类事件在多数平台无意义且量极大。
        match event.kind {
            EventKind::Access(_) | EventKind::Other => return,
            _ => {}
        }

        for path in &event.paths {
            let rel = match normalize_relative(path, root) {
                Some(rel) => rel,
                None => continue,
            };

            // 锁文件必须在白名单判断**之前**拦掉，顺序不能反。
            // `.git/index.lock` 不匹配 `is_git_state_path`（白名单里只有
            // `.git/index`），会落到 `is_noise` 被过滤 —— 但那是「碰巧被挡住」，
            // 依赖 `.git/` 前缀规则。一旦将来为了别的需求放宽 `.git` 前缀过滤，
            // 放行名单里的 `.git/HEAD` 与 `.git/index` 就会让携带 `.lock` 后缀的
            // 兄弟路径一并漏过。这里显式判定，把这个不变量从巧合变成契约。
            //
            // 为什么 `.git/*.lock` 绝对不能放行：我们自己的 `git apply` /
            // `git add` 每次都会短暂创建 `.git/index.lock`。若它触发事件 →
            // 界面刷新 → 又发起写操作 → 再创建 `.git/index.lock`，
            // 就形成自激循环，CPU 与事件洪泛会一起爆掉。
            if is_git_lock_file(&rel) {
                continue;
            }

            if is_git_state_path(&rel) {
                self.git_state_changed = true;
                continue;
            }
            if is_noise(&rel) {
                continue;
            }
            self.paths.insert(rel);
        }
    }

    fn finish(self) -> WatchEventBatch {
        let is_bulk = self.paths.len() > BULK_CHANGE_THRESHOLD;
        WatchEventBatch {
            paths: self.paths.into_iter().collect(),
            git_state_changed: self.git_state_changed,
            is_bulk,
        }
    }
}

/// 把绝对路径转成相对仓库根、以 `/` 分隔的字符串。
///
/// 路径不在 `root` 下时返回 `None`（例如符号链接逃逸到外部）。
fn normalize_relative(path: &Path, root: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => parts.push(seg.to_string_lossy().into_owned()),
            // 越界或异常分量直接放弃该事件。
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
            Component::CurDir => {}
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

/// `.git` 内部需要「放行感知」的状态文件。
///
/// 这些文件变化意味着外部完成了 checkout / commit / merge / rebase / stash，
/// 界面必须刷新，但又不该走常规文件变更路径。
fn is_git_state_path(rel: &str) -> bool {
    const WATCHED: &[&str] = &[
        ".git/HEAD",
        ".git/index",
        ".git/MERGE_HEAD",
        ".git/CHERRY_PICK_HEAD",
        ".git/REVERT_HEAD",
        ".git/REBASE_HEAD",
        ".git/ORIG_HEAD",
        ".git/FETCH_HEAD",
        // rebase 的两个后端目录：`rebase-merge`（交互式 / 重写提交信息）与
        // `rebase-apply`（`git am` 与传统 rebase）。它们**是目录**，git 在
        // 进入与退出 rebase 时整体增删，因此事件路径可能落在目录本身或其
        // 内部文件上（如 `rebase-merge/git-rebase-todo`）；前缀匹配已覆盖两者。
        //
        // 没有这两条时，用户在终端 `git rebase` 后界面不会刷新，状态栏会一直
        // 停在旧分支上，直到下一次无关的文件改动把 watcher 撞醒。
        ".git/rebase-merge",
        ".git/rebase-apply",
        // 引用命名空间整体放行：分支切换、tag 增删、远端更新都落在这些目录下。
        // 放行目录（而非逐个 ref 文件）是因为 ref 名由用户决定，无法穷举。
        ".git/refs",
        ".git/packed-refs",
        // reftable 后端把引用存放在该目录的表文件与 `tables.list` 中，
        // 纯引用变更（建 / 删分支、打 tag、fetch 更新远端引用）只落在这里，
        // 不触碰 HEAD / index。不放行的话，终端做完这些操作界面不会刷新。
        // 目录前缀匹配覆盖内部文件；`*.lock` 已在上层先行过滤，不会误报。
        ".git/reftable",
    ];
    WATCHED.iter().any(|p| {
        rel == *p
            || rel
                .strip_prefix(p)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// 是否为 git 的临时锁文件（`.git/index.lock`、`.git/refs/heads/main.lock` 等）。
///
/// 覆盖 `.git` 下**任意深度**的 `*.lock`，而不是只匹配 `.git/index.lock`：
/// 不同的 git 子命令会锁在不同的引用上（`git commit` 锁 `HEAD.lock`，
/// `git branch -D` 锁 `refs/heads/<name>.lock`），只列固定几个必然漏。
fn is_git_lock_file(rel: &str) -> bool {
    rel.starts_with(".git/") && rel.ends_with(".lock")
}

/// 噪声路径：构建产物、依赖缓存与 `.git` 大对象目录。
fn is_noise(rel: &str) -> bool {
    // 锁文件优先判定：`.git` 深层也可能出现锁（`refs/heads/main.lock`
    // 由 `git branch`/`git commit` 创建），一律不算用户可见变更。
    if is_git_lock_file(rel) {
        return true;
    }

    // `.git` 下除已知状态文件外的内容一律忽略（objects、logs 等量极大）。
    if rel == ".git" || rel.starts_with(".git/") {
        return true;
    }

    const NOISE_DIRS: &[&str] = &[
        "target",
        "node_modules",
        "dist",
        "build",
        ".next",
        ".venv",
        "vendor",
        "__pycache__",
    ];

    for seg in rel.split('/') {
        if NOISE_DIRS.contains(&seg) {
            return true;
        }
    }

    // 编辑器临时文件。
    let name = rel.rsplit('/').next().unwrap_or(rel);
    name.ends_with('~') || name.ends_with(".swp") || name.ends_with(".tmp") || name == ".DS_Store"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(p: &str) -> Option<String> {
        normalize_relative(Path::new(p), Path::new("/repo"))
    }

    #[test]
    fn normalizes_relative_paths() {
        assert_eq!(rel("/repo/src/main.rs").as_deref(), Some("src/main.rs"));
        assert_eq!(rel("/repo/文档/说明.md").as_deref(), Some("文档/说明.md"));
        assert_eq!(rel("/repo/a/b/c.txt").as_deref(), Some("a/b/c.txt"));
    }

    #[test]
    fn rejects_paths_outside_root() {
        assert_eq!(rel("/other/place.rs"), None);
        assert_eq!(rel("/repo"), None);
    }

    #[test]
    fn git_state_files_are_flagged() {
        for p in [
            ".git/HEAD",
            ".git/index",
            ".git/MERGE_HEAD",
            ".git/refs/heads/main",
            ".git/packed-refs",
        ] {
            assert!(is_git_state_path(p), "{p} 应被识别为状态文件");
        }
        assert!(!is_git_state_path("src/main.rs"));
        assert!(!is_git_state_path(".git/objects/ab/cdef"));
    }

    /// rebase 的两个后端目录（本身与内部文件）都必须被放行。
    ///
    /// 这两条是 P1 补的缺口：缺了它们，用户在终端 `git rebase` 后界面
    /// 不会刷新，会一直停在旧状态。
    #[test]
    fn rebase_backend_directories_are_flagged() {
        for p in [
            // 目录本身（git 进入 / 退出 rebase 时增删）
            ".git/rebase-merge",
            ".git/rebase-apply",
            // 目录内部文件（rebase 进行中 git 会反复改写这些）
            ".git/rebase-merge/git-rebase-todo",
            ".git/rebase-merge/done",
            ".git/rebase-apply/applying",
            ".git/rebase-apply/patch",
        ] {
            assert!(is_git_state_path(p), "{p} 应被识别为 rebase 状态文件");
        }

        // 反例：只是名字以 rebase 开头，但不是那两个目录。
        for p in [".git/rebase-merge-notes", ".git/rebase", "rebase-merge"] {
            assert!(!is_git_state_path(p), "{p} 不应被识别为 rebase 状态文件");
        }
    }

    /// `refs/` 下的任意深度都是状态文件，但 `refs` 之外的相似名不是。
    #[test]
    fn refs_namespace_is_flagged_but_similar_names_are_not() {
        for p in [
            ".git/refs",
            ".git/refs/heads/main",
            ".git/refs/remotes/origin/feature/x",
            ".git/refs/tags/v1.0.0",
        ] {
            assert!(is_git_state_path(p), "{p} 应被识别为 refs 状态文件");
        }
        for p in [".git/refs-backup", ".git/refstash"] {
            assert!(!is_git_state_path(p), "{p} 不应被识别为 refs 状态文件");
        }
    }

    /// reftable 目录（本身与内部表文件）必须被放行，相似名不能误放。
    ///
    /// reftable 后端下纯引用变更只改写该目录，不触碰 HEAD / index；
    /// 缺了这条，终端建 / 删分支、打 tag、fetch 后界面不会自动刷新。
    #[test]
    fn reftable_directory_is_flagged_but_similar_names_are_not() {
        for p in [
            ".git/reftable",
            ".git/reftable/tables.list",
            ".git/reftable/0x0000000000000001-0x0000000000000002-12345678.ref",
        ] {
            assert!(is_git_state_path(p), "{p} 应被识别为 reftable 状态文件");
        }
        for p in [
            ".git/reftable-backup",
            ".git/reftables",
            "reftable/tables.list",
        ] {
            assert!(!is_git_state_path(p), "{p} 不应被识别为 reftable 状态文件");
        }

        // 批次层面：表文件置位状态变更，同目录的锁文件仍被先行过滤，
        // 不能因为目录放行就把 `tables.list.lock` 一并当成状态变更。
        let mut acc = BatchAccumulator::default();
        let ev = Event {
            kind: EventKind::Modify(notify::event::ModifyKind::Any),
            paths: vec![
                PathBuf::from("/repo/.git/reftable/tables.list"),
                PathBuf::from("/repo/.git/reftable/tables.list.lock"),
            ],
            ..Event::default()
        };
        acc.push(&ev, Path::new("/repo"));

        let batch = acc.finish();
        assert!(batch.git_state_changed, "reftable 表文件应置位状态变更");
        assert!(
            batch.paths.is_empty(),
            "reftable 走状态通道，锁文件应被丢弃: {:?}",
            batch
        );
    }

    #[test]
    fn noise_paths_are_filtered() {
        for p in [
            "target/debug/flint",
            "node_modules/react/index.js",
            "dist/bundle.js",
            ".git/objects/ab/cdef",
            ".git/logs/HEAD",
            "src/main.rs.swp",
            "notes.txt~",
            ".DS_Store",
            "build/output.bin",
        ] {
            assert!(is_noise(p), "{p} 应被过滤");
        }

        for p in ["src/main.rs", "README.md", "docs/a.md", "src/target.rs"] {
            assert!(!is_noise(p), "{p} 不应被过滤");
        }
    }

    #[test]
    fn batch_dedups_and_sorts() {
        let root = Path::new("/repo");
        let mut acc = BatchAccumulator::default();

        let ev = Event {
            kind: EventKind::Modify(notify::event::ModifyKind::Any),
            paths: vec![
                PathBuf::from("/repo/b.rs"),
                PathBuf::from("/repo/a.rs"),
                PathBuf::from("/repo/b.rs"),
            ],
            ..Event::default()
        };
        acc.push(&ev, root);

        let batch = acc.finish();
        assert_eq!(batch.paths, vec!["a.rs".to_string(), "b.rs".to_string()]);
        assert!(!batch.git_state_changed);
        assert!(!batch.is_bulk);
    }

    #[test]
    fn access_events_are_ignored() {
        let root = Path::new("/repo");
        let mut acc = BatchAccumulator::default();

        let ev = Event {
            kind: EventKind::Access(notify::event::AccessKind::Read),
            paths: vec![PathBuf::from("/repo/a.rs")],
            ..Event::default()
        };
        acc.push(&ev, root);

        assert!(acc.finish().is_empty());
    }

    #[test]
    fn bulk_threshold_triggers() {
        let root = Path::new("/repo");
        let mut acc = BatchAccumulator::default();

        let ev = Event {
            kind: EventKind::Create(notify::event::CreateKind::File),
            paths: (0..BULK_CHANGE_THRESHOLD + 5)
                .map(|i| PathBuf::from(format!("/repo/f{i}.txt")))
                .collect(),
            ..Event::default()
        };
        acc.push(&ev, root);

        assert!(acc.finish().is_bulk);
    }

    /// `.git` 下的锁文件必须被完全过滤掉，且不能置位 `git_state_changed`。
    ///
    /// 这是一个自激循环风险点：`git apply` / `git add` 自身会
    /// 创建 `.git/index.lock`，若该事件被当成「git 状态变了」推给界面，
    /// 界面刷新又会触发下一次写操作，如此往复。
    #[test]
    fn git_lock_files_are_filtered_and_do_not_flag_state() {
        let root = Path::new("/repo");
        let mut acc = BatchAccumulator::default();

        let ev = Event {
            kind: EventKind::Create(notify::event::CreateKind::File),
            paths: vec![
                PathBuf::from("/repo/.git/index.lock"),
                PathBuf::from("/repo/.git/HEAD.lock"),
                PathBuf::from("/repo/.git/refs/heads/main.lock"),
                PathBuf::from("/repo/.git/packed-refs.lock"),
            ],
            ..Event::default()
        };
        acc.push(&ev, root);

        let batch = acc.finish();
        assert!(
            !batch.git_state_changed,
            "锁文件不应被当成 git 状态变更 -> {:?}",
            batch
        );
        assert!(
            batch.paths.is_empty(),
            "锁文件不应进入 paths -> {:?}",
            batch
        );
        assert!(batch.is_empty(), "整批应当是空的");
    }

    /// drop / `shutdown()` 之后必须真正停掉后端监听。
    ///
    /// 为什么用「临时目录能否立刻删除」这个可观测性质来验证：`next_batch`
    /// 需要 `&self`（结构体仍活着），无法在 drop 之后再调用它断言收不到事件。
    /// 而文件句柄/后端线程是否残留，最直接的外部表现就是目录还能不能被删除 ——
    /// macOS FSEvents 在仍有监听者持有目录时，删除会偶发失败或残留空目录。
    ///
    /// 该断言在「监听已正确回收」时必然成立；若 notify 的后端线程泄漏，
    /// 反复创建/销毁 watcher 会累积 fd 与线程，这里也会更早暴露。
    #[test]
    fn drop_releases_watcher_and_allows_directory_removal() {
        let dir = std::env::temp_dir().join(format!(
            "flint_watcher_drop_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create watch dir");
        std::fs::write(dir.join("seed.txt"), "seed\n").expect("write seed");

        {
            let mut watcher = RepoWatcher::new(&dir).expect("start watcher");
            assert!(watcher.is_active(), "刚创建时应处于监听状态");
            // 先消费掉创建 watcher 时可能产生的事件，避免干扰后续判断。
            let _ = watcher.next_batch(Duration::from_millis(150));

            watcher.shutdown();
            assert!(!watcher.is_active(), "shutdown 后不应再是监听状态");
        }

        // drop 之后目录必须可以删除：这是「没有遗留句柄」的直接证据。
        std::fs::remove_dir_all(&dir).expect("drop 后目录应可立即删除");
        assert!(!dir.exists());
    }

    /// 反复创建 / 销毁 watcher 不应累积泄漏（回归：切仓场景）。
    #[test]
    fn repeated_watcher_lifecycle_does_not_leak() {
        let dir = std::env::temp_dir().join(format!(
            "flint_watcher_leak_{}_{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create watch dir");

        for i in 0..8 {
            let mut w = RepoWatcher::new(&dir).expect("start watcher");
            assert!(w.is_active());
            std::fs::write(dir.join(format!("f{i}.txt")), b"x").expect("write");
            // 给后端一点时间投递事件，模拟真实的短暂使用。
            let _ = w.next_batch(Duration::from_millis(80));
            w.shutdown();
        }

        std::fs::remove_dir_all(&dir).expect("多次创建销毁后目录仍应可删除");
    }

    #[test]
    fn git_lock_file_predicate_covers_nested_and_root_level() {
        for p in [
            ".git/index.lock",
            ".git/HEAD.lock",
            ".git/MERGE_HEAD.lock",
            ".git/refs/heads/main.lock",
            ".git/refs/tags/v1.lock",
            ".git/config.lock",
        ] {
            assert!(is_git_lock_file(p), "{p} 应被识别为 git 锁文件");
        }

        // 反例：非 `.git` 目录下的 `.lock`（如 Cargo.lock 派生文件）不是 git 锁。
        for p in ["src/a.lock", "Cargo.lock", ".gitignore", ".git/index"] {
            assert!(!is_git_lock_file(p), "{p} 不应被识别为 git 锁文件");
        }
    }

    /// 状态文件与它的锁文件出现在同一事件里：只有状态文件生效。
    ///
    /// 关键断言是「一次真实写入产生的 index + index.lock 事件对，最终只记一个
    /// 状态变更位」—— 若锁文件也参与，UI 会看到两次刷新信号。
    #[test]
    fn state_file_and_its_lock_in_same_event_are_merged() {
        let mut acc = BatchAccumulator::default();

        let ev = Event {
            kind: EventKind::Modify(notify::event::ModifyKind::Any),
            paths: vec![
                PathBuf::from("/repo/.git/index"),
                PathBuf::from("/repo/.git/index.lock"),
            ],
            ..Event::default()
        };
        acc.push(&ev, Path::new("/repo"));

        let batch = acc.finish();
        assert!(batch.git_state_changed, "index 本身应置位状态变更");
        assert!(
            batch.paths.is_empty(),
            "状态文件走独立通道，锁文件应被丢弃: {:?}",
            batch
        );
    }

    #[test]
    fn git_state_change_is_kept_even_with_noise() {
        let root = Path::new("/repo");
        let mut acc = BatchAccumulator::default();

        let ev = Event {
            kind: EventKind::Modify(notify::event::ModifyKind::Any),
            paths: vec![
                PathBuf::from("/repo/.git/index"),
                PathBuf::from("/repo/target/debug/x"),
            ],
            ..Event::default()
        };
        acc.push(&ev, root);

        let batch = acc.finish();
        assert!(batch.git_state_changed);
        assert!(batch.paths.is_empty(), "噪声不应进入 paths");
    }
}
