//! 符号索引的 app 侧持有者。
//!
//! 内核的 [`flint_core::symbols::SymbolIndex`] 是**同步**的：`rebuild_from_files`
//! 会把整个仓库的语法树解析一遍，`update_files` 会把变更文件重解析一遍。
//! 这两件事都绝不能发生在 UI 线程——一次全量重建在中等仓库上就是几百毫秒到
//! 数秒，放在 UI 线程等于整窗卡死。
//!
//! 因此本模块只做三件事，且都不含解析逻辑：
//!
//! 1. **惰性建索引**（决策 #38：不在启动路径上付这笔代价）。用户在第一次按
//!    F12 / Cmd+Click 时才触发首轮 `rebuild_from_files`。
//! 2. **后台线程执行**。`std::thread` 而不是 `cx.background_executor()`：
//!    索引不产生任何 UI 副作用，也不需要跟 GPUI 调度器共享队列；用裸线程
//!    还能让「一个索引任务跑着的时候不阻塞别的后台任务」这件事天然成立。
//! 3. **世代号丢弃过期结果**。连按几次 F12 会连开几次重建；只有最后一次的
//!    结果允许回写状态，否则状态栏会显示一个更早的、更小的计数。
//!
//! 并发模型刻意做得比 `SearchEngine` 简单：`SymbolIndex` 内部已经是
//! `RwLock`（读多写少），`rebuild_lock` 只串行化「谁可以动索引」，因此本模块
//! 不需要再持一把大锁，`Arc<SymbolIndex>` 直接共享给后台线程即可。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use flint_core::symbols::{SymbolIndex, SymbolIndexStatus, SymbolLocation};

/// 索引是否已建好（供 UI 显示状态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexPhase {
    /// 尚未触发过任何建索引动作。首次跳转时会触发。
    Idle,
    /// 后台正在解析。
    Building,
    /// 已就绪，可直接查询。
    Ready,
}

/// 一次 `goto_definition` 的结果，外加「索引当时是什么状态」。
///
/// 把 `phase` 一起带回来是为了区分两种**完全不同**的空结果：
/// - `Ready` + 空 = 索引查过了，确实没有这个符号（应报「未找到定义」）；
/// - `Building` + 空 = 索引还没建好，此刻查不到属正常（不该报「未找到」，
///   应提示索引构建中且结果到达后自动重试）。
///
/// 混为一谈会让用户在冷启动后第一次按 F12 时看到「未找到定义」的假否定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefinitionQuery {
    pub candidates: Vec<SymbolLocation>,
    pub phase: IndexPhase,
    /// 索引覆盖的文件数与定义数，用于状态栏与排错。
    pub status: SymbolIndexStatus,
}

/// 单仓库符号索引持有者。
///
/// 生命周期与 `Workbench` 里的一次仓库绑定相同：切仓时丢弃旧实例、建新实例，
/// 旧实例的后台线程因 `generation` 不再匹配而自行放弃回写。
pub struct SymbolsHost {
    root: PathBuf,
    index: Arc<SymbolIndex>,
    phase: IndexPhase,
    /// 后台构建的世代计数器。每次 `ensure_built` 取一个新世代，
    /// 只有该世代的结果允许回写状态。
    generation: IndexGeneration,
    /// 是否有后台任务正在跑（避免重复发起）。
    building: Arc<AtomicBool>,
    /// 进行中的后台构建接收端；`None` 表示当前没有在等结果。
    pending: Option<std::sync::mpsc::Receiver<(u64, SymbolIndexStatus)>>,
    /// 最近一次回写的索引状态。
    status: SymbolIndexStatus,
}

impl SymbolsHost {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            index: Arc::new(SymbolIndex::new(&root)),
            root,
            phase: IndexPhase::Idle,
            generation: IndexGeneration::default(),
            building: Arc::new(AtomicBool::new(false)),
            pending: None,
            status: SymbolIndexStatus {
                ready: false,
                files: 0,
                definitions: 0,
            },
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn phase(&self) -> IndexPhase {
        self.phase
    }

    pub fn status(&self) -> SymbolIndexStatus {
        self.status.clone()
    }

    /// 同步查询定义。**不触发索引构建**——调用方应先用 [`Self::ensure_built`]。
    ///
    /// 这是本模块唯一一处同步的索引调用，但它只读 `RwLock`，不解析任何文件，
    /// 因此可以在 UI 线程调用。
    pub fn goto_definition(&self, symbol: &str, current_file: Option<&str>) -> DefinitionQuery {
        DefinitionQuery {
            candidates: self.index.goto_definition(symbol, current_file),
            phase: self.phase,
            status: self.status.clone(),
        }
    }

    /// 单文件符号列表（大纲视图用）。
    pub fn file_outline(&self, rel_file: &str) -> Vec<SymbolLocation> {
        self.index.file_outline(rel_file)
    }

    /// 取底层索引的可共享句柄，供后台线程使用。
    pub fn index_handle(&self) -> Arc<SymbolIndex> {
        self.index.clone()
    }

    /// 惰性建索引：仅当从未建过或上一轮失败时发起。
    ///
    /// 返回 `true` 表示**本次调用发起了构建**（结果异步到达，UI 应收起
    /// 「未找到定义」并等一轮）；`false` 表示已有索引或已有构建在跑，
    /// 此时应直接用 [`Self::goto_definition`] 查询。
    ///
    /// `files` 由调用方（通常是 `git ls-files` 的缓存结果）提供，
    /// 索引本身不跑 git 子进程。
    pub fn ensure_built(&mut self, files: Vec<String>) -> bool {
        if self.phase == IndexPhase::Ready || self.building.load(Ordering::SeqCst) {
            return false;
        }
        struct ResetFlag(Arc<AtomicBool>);
        impl Drop for ResetFlag {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }

        let index = self.index.clone();
        let flag = self.building.clone();
        let this_gen = self.generation.next();
        self.phase = IndexPhase::Building;
        flag.store(true, Ordering::SeqCst);

        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("flint-symbols-build".to_string())
            .spawn(move || {
                let _guard = ResetFlag(flag);
                index.rebuild_from_files(files);
                let status = index.status();
                // 只有最新一代允许回写；旧代的计数已无意义（由调用方判定）。
                let _ = tx.send((this_gen, status));
            });

        if spawned.is_err() {
            self.building.store(false, Ordering::SeqCst);
            self.phase = IndexPhase::Idle;
            self.pending = None;
            return false;
        }

        // 把接收端交给调用方轮询（见 `poll_build`）。
        self.pending = Some(rx);
        true
    }

    /// 轮询后台构建是否完成。返回 `Some(状态)` 表示刚好完成。
    ///
    /// 用 `try_recv` 而不是阻塞等待：本函数在 UI 线程的 `spawn` 循环里被
    /// 周期性调用，必须立即返回。
    pub fn poll_build(&mut self) -> Option<SymbolIndexStatus> {
        let rx = self.pending.take()?;
        match rx.try_recv() {
            Ok((gen, status)) => {
                if !self.generation.is_current(gen) {
                    // 过期结果：丢弃。它对应的那次构建已被更新的一次取代。
                    self.phase = IndexPhase::Idle;
                    return None;
                }
                self.status = status.clone();
                self.phase = IndexPhase::Ready;
                Some(status)
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                // 还没完成，把接收端放回去继续等。
                self.pending = Some(rx);
                None
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                // 线程 panic 或退出：复位 building 并退回 Idle 以便下次重试。
                self.building.store(false, Ordering::SeqCst);
                self.phase = IndexPhase::Idle;
                None
            }
        }
    }

    /// 应用一批 watcher 变更路径，做增量重解析。
    ///
    /// 与 [`Self::ensure_built`] 一样在后台线程执行，且不阻塞调用方。
    /// 索引**尚未建好时直接跳过**：增量更新没法给空索引补上别的文件，
    /// 那种情况应由 `ensure_built` 的全量重建来覆盖。
    ///
    /// 返回实际送进后台的路径数（0 表示没有需要重解析的源码）。
    pub fn apply_changes(&mut self, changed: &[String]) -> usize {
        if self.phase != IndexPhase::Ready {
            return 0;
        }
        let paths = source_paths_for_index(changed);
        if paths.is_empty() {
            return 0;
        }
        let count = paths.len();
        let index = self.index.clone();
        std::thread::Builder::new()
            .name("flint-symbols-update".to_string())
            .spawn(move || {
                index.update_files(&paths);
            })
            .ok();
        count
    }
}

/// 把 watcher 报来的变更路径过滤成「值得重新解析的源码路径」。
///
/// 与 `SymbolIndex::update_files` 的内置跳过规则**部分重叠**，这里不省这一步：
/// 后台线程每次启动都有成本，先过滤能把「保存了一个 .md」这种常见事件挡掉。
/// 判定用内核的 `Lang::from_path`，不另写一份后缀表——两份表必然会漂移。
pub fn source_paths_for_index(paths: &[String]) -> Vec<String> {
    paths
        .iter()
        .filter(|p| flint_core::symbols::Lang::from_path(p).is_some())
        .cloned()
        .collect()
}

/// 索引增量的世代号，供丢弃过期结果。
///
/// 单独抽出来是为了可单测：`SymbolsHost::ensure_built` 要真起线程，而
/// 「旧世代结果必须被丢弃」这条逻辑本身与线程无关。
#[derive(Debug, Default)]
pub struct IndexGeneration(AtomicU64);

impl IndexGeneration {
    pub fn next(&self) -> u64 {
        self.0.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn is_current(&self, candidate: u64) -> bool {
        self.0.load(Ordering::SeqCst) == candidate
    }
}

/// 从一行文本里取出 `column` 处的标识符。
///
/// **`column` 是 0-based UTF-16 码元偏移**（GPUI 的 `Position.character`），
/// 但本函数内部按 `chars()` 下标工作，因此**必须先换算**。直接拿 UTF-16
/// 列当 chars 下标，含 emoji 等 4 字节字符的行会偏。
///
/// 返回 `None` 表示光标没有落在可跳转的标识符上——空白、标点、行尾都算。
/// 光标位置按编辑器习惯处理：点在标识符**末尾之后**也算命中前一个标识符
/// （用户在词尾按 F12 是最常见的姿势）。
///
/// 判定「标识符」用 Unicode 字母数字 + `_` + `$`，并额外接受
/// Rust/JS 常见的作用域分隔（`::`、`.`）之外的纯符号名本身——分隔符不纳入，
/// 否则 `a::b` 会整体去查索引，永远查不到。
pub fn word_at(line: &str, column: usize) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    if chars.is_empty() {
        return None;
    }
    fn is_ident(c: char) -> bool {
        c.is_alphanumeric() || c == '_' || c == '$'
    }

    // UTF-16 码元偏移 → chars 下标。两者对纯 ASCII 相同，对含 emoji 的行
    // 相差一格以上，混用会让 `word_at` 取到相邻字符。
    let column = {
        let mut units = 0usize;
        let mut idx = chars.len();
        for (i, ch) in chars.iter().enumerate() {
            if units >= column {
                idx = i;
                break;
            }
            units += ch.len_utf16();
        }
        idx
    };

    // 光标落在行尾之后：退一格，支持「词尾按 F12」。
    let start = column.min(chars.len());
    let idx = if start >= chars.len() {
        chars.len() - 1
    } else if is_ident(chars[start]) {
        start
    } else if start > 0 && is_ident(chars[start - 1]) {
        start - 1
    } else {
        return None;
    };
    if !is_ident(chars[idx]) {
        return None;
    }

    let mut lo = idx;
    while lo > 0 && is_ident(chars[lo - 1]) {
        lo -= 1;
    }
    let mut hi = idx;
    while hi + 1 < chars.len() && is_ident(chars[hi + 1]) {
        hi += 1;
    }
    let word: String = chars[lo..=hi].iter().collect();
    // 纯数字（`123`）不是符号；但 `_1`、`v2` 这类是。
    if word.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(word)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_at_extracts_identifier_under_cursor() {
        let line = "    let needle = compute(1);";
        // `needle` 从第 8 列开始。
        assert_eq!(word_at(line, 8).as_deref(), Some("needle"));
        assert_eq!(word_at(line, 10).as_deref(), Some("needle"));
        assert_eq!(word_at(line, 13).as_deref(), Some("needle"));
    }

    /// 词尾（光标紧跟在标识符之后）也算命中——那是按 F12 最常见的姿势。
    #[test]
    fn word_at_handles_cursor_just_past_the_word() {
        let line = "let abc = 1;";
        assert_eq!(word_at(line, 7).as_deref(), Some("abc"));
    }

    #[test]
    fn word_at_returns_none_on_non_identifier() {
        assert_eq!(word_at("", 0), None);
        assert_eq!(word_at("    ", 2), None);
        assert_eq!(word_at("a + b", 2), None);
        assert_eq!(word_at("123", 1), None, "纯数字不是符号");
    }

    /// `::` 与 `.` 不纳入标识符，否则 `a::b` 会整体去查索引，永远查不到。
    #[test]
    fn word_at_stops_at_scope_separators() {
        // "std::io::Result" 的列：0..3 = std, 3..5 = ::, 5..7 = io
        assert_eq!(word_at("std::io::Result", 1).as_deref(), Some("std"));
        assert_eq!(word_at("std::io::Result", 6).as_deref(), Some("io"));
        // 正好点在 `::` 上：两侧都不是标识符字符，如实返回 None。
        // 切到「相邻的某个符号」会让用户在分隔符上按 F12 时跳到
        // 一个他没指的东西，比什么都不做更意外。
        assert_eq!(word_at("std::io::Result", 4), None);
        // 列 3 是 `std` 的最后一个字符 `d`，仍是标识符。
        assert_eq!(word_at("std::io::Result", 3).as_deref(), Some("std"));
        assert_eq!(word_at("a.b.c", 2).as_deref(), Some("b"));
    }

    #[test]
    fn word_at_supports_unicode_and_dollar() {
        assert_eq!(word_at("名字变量 = 1", 1).as_deref(), Some("名字变量"));
        assert_eq!(word_at("let $x = 1", 5).as_deref(), Some("$x"));
        assert_eq!(word_at("let v2 = 1", 5).as_deref(), Some("v2"));
    }

    #[test]
    fn fresh_host_is_idle_and_empty() {
        let host = SymbolsHost::new(std::env::temp_dir());
        assert_eq!(host.phase(), IndexPhase::Idle);
        assert!(!host.status().ready);
        assert_eq!(host.status().definitions, 0);
    }

    /// 惰性：新建的 host 不会自己开始解析。
    #[test]
    fn new_host_does_not_build_eagerly() {
        let host = SymbolsHost::new(std::env::temp_dir());
        assert_eq!(
            host.phase(),
            IndexPhase::Idle,
            "首帧不该付解析代价（决策 #38）"
        );
    }

    /// 空索引查定义应返回空，且 phase 如实反映「未就绪」。
    ///
    /// 这条守的是「假否定」：Idle 状态下的空结果不等于「没有这个符号」。
    #[test]
    fn empty_index_reports_phase_not_absence() {
        let host = SymbolsHost::new(std::env::temp_dir());
        let q = host.goto_definition("anything", None);
        assert!(q.candidates.is_empty());
        assert_eq!(q.phase, IndexPhase::Idle);
        assert!(!q.status.ready);
    }

    /// 只把源码后缀送进索引，且与内核的语言表一致。
    #[test]
    fn only_source_paths_reach_the_index() {
        let paths = vec![
            "src/main.rs".to_string(),
            "web/app.ts".to_string(),
            "scripts/build.py".to_string(),
            "README.md".to_string(),
            "config.yaml".to_string(),
            "run.sh".to_string(),
            "Main.kt".to_string(),
            "notes.txt".to_string(),
        ];
        let kept = source_paths_for_index(&paths);
        assert_eq!(
            kept,
            vec![
                "src/main.rs".to_string(),
                "web/app.ts".to_string(),
                "scripts/build.py".to_string(),
            ],
            "只高亮的语言（md/yaml/sh/kt）不该进符号索引（决策 #7/#8）"
        );
    }

    /// 世代号必须单调递增，且只有最新一代算「当前」。
    #[test]
    fn only_latest_generation_is_current() {
        let gen = IndexGeneration::default();
        let a = gen.next();
        let b = gen.next();
        assert!(b > a);
        assert!(!gen.is_current(a), "旧世代必须被判定为过期");
        assert!(gen.is_current(b));
    }

    /// 全量构建真跑一遍（小仓库），确认线程路径通、状态回写正确。
    #[test]
    fn build_reports_ready_with_definition_count() {
        let root = std::env::temp_dir().join(format!(
            "flint-symbols-host-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("src/a.rs"),
            "pub fn alpha() {}\npub struct Beta;\n",
        )
        .unwrap();

        let mut host = SymbolsHost::new(&root);
        let started = host.ensure_built(vec!["src/a.rs".to_string()]);
        assert!(started, "首次调用必须发起构建");

        // 构建是异步的：轮询到完成或超时。
        let mut done = None;
        for _ in 0..200 {
            if let Some(status) = host.poll_build() {
                done = Some(status);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let status = done.expect("索引构建应在 2 秒内完成");
        assert!(status.ready, "建完后应标记 ready");
        assert_eq!(status.files, 1);
        assert!(status.definitions >= 2, "alpha 与 Beta 都应被索引");
        assert_eq!(host.phase(), IndexPhase::Ready);

        // 就绪后查询命中。
        let q = host.goto_definition("alpha", Some("src/a.rs"));
        assert_eq!(q.phase, IndexPhase::Ready);
        assert_eq!(q.candidates.len(), 1);
        assert_eq!(q.candidates[0].file_path, "src/a.rs");

        // 已就绪后再次 ensure_built 不应重复发起。
        assert!(!host.ensure_built(vec!["src/a.rs".to_string()]));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn disconnected_build_clears_building_flag_and_allows_retry() {
        let root = std::env::temp_dir().join(format!(
            "flint-symbols-host-disc-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let mut host = SymbolsHost::new(&root);
        let (tx, rx) = std::sync::mpsc::channel();
        drop(tx);
        host.building.store(true, Ordering::SeqCst);
        host.phase = IndexPhase::Building;
        host.pending = Some(rx);

        assert!(host.poll_build().is_none());
        assert_eq!(host.phase(), IndexPhase::Idle);
        assert!(!host.building.load(Ordering::SeqCst));
        assert!(host.ensure_built(Vec::new()));

        // Wait briefly for empty build to finish before removing root.
        for _ in 0..50 {
            if host.poll_build().is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
