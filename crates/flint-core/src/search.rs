//! 全局文本搜索（Find in Files）内核。
//!
//! 从 `src-tauri/src/fs/search.rs` 迁移并精简，硬性差异是**零 `tokio` 依赖**：
//! 这里只用 `std::thread::scope` 与 `std::sync` 原语，与 `flint-core`
//! 「不做调度、默认阻塞」的边界一致。上层（GPUI）负责把 [`SearchEngine::search`]
//! 投递到后台执行器。
//!
//! 三个刻意的设计选择：
//!
//! 1. **文件索引走 `git ls-files`**，天然尊重 `.gitignore`，且能同时拿到
//!    已跟踪与未跟踪（但未被忽略）的文件。非 Git 目录退化为目录遍历。
//! 2. **不做 `git grep`**。旧实现有一条 `git grep` 快路径，但它与并行扫描
//!    在「同一行多个匹配」的列号语义上要靠两条独立代码路径对齐。这里只保留
//!    并行扫描一条路径：单个实现、单份语义，[`SearchEngine::search`] 的
//!    每一次结果都可复现。
//! 3. **匹配语义是纯字符串子串**（决策 #33）。`SearchQuery::is_regex` 是
//!    预留字段，当前恒为 `false` 且不暴露 UI；日后接 regex 不必改结构体。

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::error::Result;
use crate::git::repo::{GitRepo, TimeoutClass};

/// 文件索引上限（对齐旧实现）。
///
/// 超大 monorepo 里 `git ls-files` 可能有几十万条；截断到 25k 是
/// 「让搜索仍能工作」与「不把内存和时间花在极少数场景」的折中。
pub const MAX_INDEXED_FILES: usize = 25_000;

/// 文件索引 TTL（决策 #35）。
///
/// watcher 事件可能因文件系统限制而丢失（尤其 macOS FSEvents 在大量写入时），
/// TTL 是兜底：即使一次事件都没收到，最多 30s 后索引也会自我修正。
pub const FILE_INDEX_TTL: Duration = Duration::from_secs(30);

/// 单文件体积上限，超过即跳过。
pub const MAX_SEARCH_FILE_BYTES: u64 = 5 * 1024 * 1024;

/// 二进制探测的头部字节数。
const HEAD_PROBE_BYTES: usize = 8 * 1024;

/// 预览行的截断字符数。
pub const MAX_LINE_TEXT_CHARS: usize = 300;

/// 单次搜索的默认匹配上限。
pub const DEFAULT_MAX_MATCHES: usize = 2_000;

/// 并行扫描的线程上限。
const MAX_SEARCH_THREADS: usize = 8;

/// 一次搜索请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchQuery {
    /// 要查找的子串（纯字符串匹配，非正则）。
    pub pattern: String,
    /// 是否区分大小写。
    pub case_sensitive: bool,
    /// 后缀白名单，如 `["rs", "ts"]`；空表示不限。
    pub ext_filters: Vec<String>,
    /// 匹配条数上限。
    pub max_matches: usize,
    /// 预留：是否按正则解释 `pattern`。
    ///
    /// 当前实现**尚不支持**，任何把它置为 `true` 的请求都会被
    /// [`SearchEngine::search`] 以 [`crate::GitError::Unsupported`] 拒绝。
    /// 保留字段而不是干脆删掉，是因为它参与 `PartialEq`，日后接入 regex
    /// 时不必改结构体、调用点或序列化格式。
    ///
    /// 决策 #33 明确本轮不暴露 regex UI，因此正常路径上恒为 `false`。
    pub is_regex: bool,
}

impl SearchQuery {
    /// 用最少参数构造一个请求，其余取默认值。
    pub fn new(pattern: impl Into<String>) -> Self {
        Self {
            pattern: pattern.into(),
            case_sensitive: false,
            ext_filters: Vec::new(),
            max_matches: DEFAULT_MAX_MATCHES,
            is_regex: false,
        }
    }

    /// 该查询是否必然无结果（空 pattern）。
    ///
    /// 提前判空比让扫描跑完再返回空列表便宜得多：用户清空输入框时
    /// 不应该触发一次全仓扫描。
    pub fn is_empty(&self) -> bool {
        self.pattern.is_empty()
    }
}

/// 单个匹配点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchMatch {
    /// 仓库相对路径，`/` 分隔。
    pub path: String,
    /// 1-based 行号。
    pub line_number: usize,
    /// 0-based 字节偏移（列）。
    pub column: usize,
    /// 匹配长度（按字符计）。
    pub match_length: usize,
    /// 该行文本，截断至 [`MAX_LINE_TEXT_CHARS`] 字符。
    pub line_text: String,
}

/// 一次搜索的完整结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchResponse {
    pub matches: Vec<SearchMatch>,
    /// 是否因达到 `max_matches` 而提前结束。
    pub truncated: bool,
    /// 实际读取并扫描过的文件数。
    pub files_searched: usize,
    /// 是否被取消令牌中断。
    ///
    /// 与 `truncated` 分开：取消是「用户又敲了一个字」，截断是「结果太多」，
    /// UI 对这两者的提示完全不同。
    pub cancelled: bool,
}

/// 取消令牌（决策 #36 的「真中断线程」那一层）。
///
/// 用 `Arc<AtomicBool>` 而不是 channel：搜索线程在逐行扫描里最需要的是
/// 「轻量、无锁、可随时轮询」的检查，`Relaxed` 读足够——它只控制是否继续
/// 干活，不承担跨线程数据同步职责。
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    flag: Arc<AtomicBool>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// 请求取消。可重复调用。
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }
}

/// 一份带 TTL 的仓库文件索引。
#[derive(Debug)]
struct CachedIndex {
    files: Vec<String>,
    built_at: Instant,
}

impl CachedIndex {
    fn is_fresh(&self, now: Instant, ttl: Duration) -> bool {
        now.duration_since(self.built_at) < ttl
    }
}

/// 单仓库的搜索门面。
///
/// 持有一份 `RwLock` 包起来的文件索引缓存。索引的失效有两条路：
/// 1. TTL 到期（[`FILE_INDEX_TTL`]）——兜住丢失的 watcher 事件；
/// 2. 上层在 `RepoWatcher` 报告路径增删时调 [`SearchEngine::invalidate_index`]。
pub struct SearchEngine {
    root: PathBuf,
    cache: RwLock<Option<CachedIndex>>,
    /// 索引构建锁：并发搜索不该同时跑两次 `git ls-files`。
    build_lock: Mutex<()>,
}

impl SearchEngine {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            cache: RwLock::new(None),
            build_lock: Mutex::new(()),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 主动作废文件索引。
    pub fn invalidate_index(&self) {
        let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
        *cache = None;
    }

    /// 取仓库文件列表（仓库相对路径，`/` 分隔），命中缓存则直接返回。
    ///
    /// `git ls-files --cached --others --exclude-standard -z` 同时给出
    /// 已跟踪与未跟踪但未被忽略的文件；用 `-z` 而不是按行切，是为了让
    /// 含空格、换行、引号的文件名原样通过。
    pub fn files(&self) -> Vec<String> {
        let now = Instant::now();
        {
            let cache = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = cache.as_ref() {
                if entry.is_fresh(now, FILE_INDEX_TTL) {
                    return entry.files.clone();
                }
            }
        }

        // 双检：先放开读锁再抢构建锁，避免所有并发调用者串行在写锁上。
        let _guard = self.build_lock.lock().unwrap_or_else(|e| e.into_inner());
        {
            let cache = self.cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = cache.as_ref() {
                if entry.is_fresh(now, FILE_INDEX_TTL) {
                    return entry.files.clone();
                }
            }
        }

        let files = self.build_index();
        let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
        *cache = Some(CachedIndex {
            files: files.clone(),
            built_at: Instant::now(),
        });
        files
    }

    fn build_index(&self) -> Vec<String> {
        match self.ls_files() {
            Some(files) => files,
            // 非 Git 目录：退化为目录遍历。这不是错误路径——
            // 「打开一个还没 init 的目录」是支持的（决策 #50）。
            None => walk_directory(&self.root),
        }
    }

    fn ls_files(&self) -> Option<Vec<String>> {
        let repo = GitRepo::open(&self.root).ok()?;
        let args = [
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ];
        // 用 `run_command` 而不是 `run_logged`：后者把 stdout 转成 `String`
        // 并 `trim_end`，而 `-z` 的输出必须以原始字节处理才不丢文件名里的
        // 非 UTF-8 字节。
        let output = repo
            .run_command(repo.git_command(), TimeoutClass::Read, &args)
            .ok()?;
        if !output.status.success() {
            return None;
        }

        let mut set = BTreeSet::new();
        for chunk in output.stdout.split(|b| *b == 0) {
            if chunk.is_empty() {
                continue;
            }
            let Ok(text) = std::str::from_utf8(chunk) else {
                continue;
            };
            set.insert(text.to_string());
            if set.len() >= MAX_INDEXED_FILES {
                break;
            }
        }
        Some(set.into_iter().collect())
    }

    /// 执行一次搜索，阻塞直到完成或令牌触发取消。
    ///
    /// `ext_filters` 在扫描前就裁掉候选文件：少读一个文件比扫完再过滤便宜得多。
    pub fn search(&self, query: &SearchQuery, cancel: &CancelToken) -> Result<SearchResponse> {
        if query.is_empty() {
            return Ok(SearchResponse::default());
        }
        let files = self.files();
        self.search_files(&files, query, cancel)
    }

    /// 在给定的候选文件集上搜索。
    ///
    /// 抽出来是为了让单测能锁定索引之外的匹配语义，也便于上层复用
    /// 已缓存的文件列表（例如刚在 Find in Files 里打开过文件）。
    pub fn search_files(
        &self,
        files: &[String],
        query: &SearchQuery,
        cancel: &CancelToken,
    ) -> Result<SearchResponse> {
        if query.is_empty() {
            return Ok(SearchResponse::default());
        }
        // 显式拒绝而不是当成子串处理：静默降级会给出「看起来对但语义错」的结果。
        if query.is_regex {
            return Err(crate::GitError::Unsupported {
                what: "SearchQuery::is_regex（正则搜索尚未实现，本轮仅支持子串匹配）".to_string(),
            });
        }
        let limit = if query.max_matches == 0 {
            DEFAULT_MAX_MATCHES
        } else {
            query.max_matches
        };

        let candidates: Vec<&String> = files
            .iter()
            .filter(|p| ext_matches(p, &query.ext_filters))
            .collect();
        if candidates.is_empty() || cancel.is_cancelled() {
            return Ok(SearchResponse {
                cancelled: cancel.is_cancelled(),
                ..Default::default()
            });
        }

        let matcher = Matcher::new(&query.pattern, query.case_sensitive);
        let worker_count = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, MAX_SEARCH_THREADS)
            .min(candidates.len());
        let found = AtomicUsize::new(0);
        let root = &self.root;
        // 用全局原子下标按文件序领任务，而不是预先静态切大块：
        // 静态切块时第 4 块可能抢在第 1 块第二个文件之前跑完并触发 `limit`，
        // 导致前面路径的文件被跳过、截断结果随线程调度漂移。
        let next = AtomicUsize::new(0);

        let per_thread: Vec<FileScan> = std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(worker_count);
            for _ in 0..worker_count {
                let matcher = &matcher;
                let found = &found;
                let next = &next;
                let candidates = &candidates;
                handles.push(scope.spawn(move || {
                    let mut scan = FileScan::default();
                    loop {
                        // 双层取消检查：令牌负责「用户又敲字了」，
                        // 计数负责「结果已经够多了」。
                        if cancel.is_cancelled() || found.load(Ordering::Relaxed) >= limit {
                            break;
                        }
                        let idx = next.fetch_add(1, Ordering::Relaxed);
                        let Some(rel) = candidates.get(idx) else {
                            break;
                        };
                        let Some(content) = read_searchable(root, rel) else {
                            continue;
                        };
                        scan.files_searched += 1;
                        let before = scan.matches.len();
                        scan_hits(&content, rel, matcher, &mut scan.matches, limit);
                        let added = scan.matches.len() - before;
                        if added > 0 {
                            found.fetch_add(added, Ordering::Relaxed);
                        }
                    }
                    scan
                }));
            }
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_default())
                .collect()
        });

        let mut matches = Vec::new();
        let mut files_searched = 0usize;
        for scan in per_thread {
            files_searched += scan.files_searched;
            matches.extend(scan.matches);
        }

        // 先按路径与行列排回稳定顺序再截断：否则多线程达到 limit 时，
        // 哪几个匹配被留下来取决于线程调度顺序。
        matches.sort_by(|a, b| {
            a.path
                .cmp(&b.path)
                .then_with(|| a.line_number.cmp(&b.line_number))
                .then_with(|| a.column.cmp(&b.column))
        });

        // 恰好等于上限时也算截断：UI 需要提示「结果被截断」，
        // 否则用户会以为仓库里真的只有这么多。
        let truncated = matches.len() >= limit;
        if matches.len() > limit {
            matches.truncate(limit);
        }

        Ok(SearchResponse {
            matches,
            truncated,
            files_searched,
            cancelled: cancel.is_cancelled(),
        })
    }
}

#[derive(Default)]
struct FileScan {
    matches: Vec<SearchMatch>,
    files_searched: usize,
}

/// 后缀过滤。`ext_filters` 为空时全部放行。
///
/// 比较时统一去掉前导 `.` 并忽略大小写：用户在 UI 里写 `rs` 还是 `.rs`
/// 都该生效，`MAIN.RS` 也不该漏掉。
fn ext_matches(path: &str, ext_filters: &[String]) -> bool {
    if ext_filters.is_empty() {
        return true;
    }
    let Some(name) = path.rsplit('/').next() else {
        return false;
    };
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    ext_filters.iter().any(|want| {
        let want = want.trim_start_matches('.');
        want.eq_ignore_ascii_case(ext)
    })
}

/// 子串匹配器。
///
/// `needle_lower` 只在非大小写敏感时才填，避免敏感路径上白做一次 `to_lowercase`。
struct Matcher {
    needle: String,
    needle_lower: String,
    match_len: usize,
    case_sensitive: bool,
    ascii_only: bool,
}

impl Matcher {
    fn new(needle: &str, case_sensitive: bool) -> Self {
        let needle_lower = if case_sensitive {
            String::new()
        } else {
            needle.to_lowercase()
        };
        let match_len = if case_sensitive {
            needle.chars().count()
        } else {
            needle_lower.chars().count()
        };
        Self {
            needle: needle.to_string(),
            ascii_only: needle.is_ascii() && needle_lower.is_ascii(),
            needle_lower,
            match_len,
            case_sensitive,
        }
    }
}

/// 在文件内容里扫一行一行地找，命中即追加到 `out`。
///
/// 返回 `true` 表示已经到达 `limit`，调用方应停止读这个文件的后续行。
fn scan_hits(
    content: &str,
    rel_path: &str,
    matcher: &Matcher,
    out: &mut Vec<SearchMatch>,
    limit: usize,
) -> bool {
    for (idx, raw_line) in content.lines().enumerate() {
        let mut line_text_cache: Option<String> = None;
        // CRLF 文件里 `lines()` 已去掉 `\r`，但 `column` 是按去 `\r` 后的
        // 字符串算的，与编辑器列号一致。
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);

        if matcher.case_sensitive {
            for (byte_idx, _) in line.match_indices(&matcher.needle) {
                let preview = line_text_cache.get_or_insert_with(|| truncate_line(line));
                out.push(SearchMatch {
                    path: rel_path.to_string(),
                    line_number: idx + 1,
                    column: byte_idx,
                    match_length: matcher.match_len,
                    line_text: preview.clone(),
                });
                if out.len() >= limit {
                    return true;
                }
            }
        } else if matcher.ascii_only && line.is_ascii() {
            // ASCII 快路径：直接在字节上做大小写无关比较，避免为每行
            // 分配一个小写副本。全仓扫描时这是主要热点。
            let needle = matcher.needle_lower.as_bytes();
            let hay = line.as_bytes();
            let mut i = 0usize;
            while i + needle.len() <= hay.len() {
                if hay[i..i + needle.len()].eq_ignore_ascii_case(needle) {
                    let preview = line_text_cache.get_or_insert_with(|| truncate_line(line));
                    out.push(SearchMatch {
                        path: rel_path.to_string(),
                        line_number: idx + 1,
                        column: i,
                        match_length: matcher.match_len,
                        line_text: preview.clone(),
                    });
                        if out.len() >= limit {
                        return true;
                    }
                    i += needle.len();
                } else {
                    i += 1;
                }
            }
        } else {
            // 非 ASCII：必须走 `to_lowercase`。注意 `column` 仍按**原行**
            // 的字节偏移给出，所以这里用原行的小写副本长度去定位是不行的
            // —— 小写可能改变字节长度（如 `İ`）。因此逐字符比较。
            let lower = line.to_lowercase();
            for (byte_idx, _) in lower.match_indices(&matcher.needle_lower) {
                // `lower[..byte_idx]` 里有多少字符，原行就跳到第几个字符。
                let offset = lower[..byte_idx].chars().count();
                let column = line
                    .char_indices()
                    .nth(offset)
                    .map(|(b, _)| b)
                    .unwrap_or(line.len());
                let preview = line_text_cache.get_or_insert_with(|| truncate_line(line));
                out.push(SearchMatch {
                    path: rel_path.to_string(),
                    line_number: idx + 1,
                    column,
                    match_length: matcher.match_len,
                    line_text: preview.clone(),
                });
                if out.len() >= limit {
                    return true;
                }
            }
        }
    }
    false
}

fn truncate_line(line: &str) -> String {
    line.chars().take(MAX_LINE_TEXT_CHARS).collect()
}

/// 读一个文件并判断是否值得搜索。
///
/// 三重过滤：符号链接/非普通文件、超大文件、二进制（前 8KB 含 NUL）。
/// 全部在读完整文件之前完成，盘上 1GB 的日志不会被读进内存。
fn read_searchable(root: &Path, rel: &str) -> Option<String> {
    let full = root.join(rel);
    let meta = std::fs::symlink_metadata(&full).ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_SEARCH_FILE_BYTES {
        return None;
    }

    let mut file = std::fs::File::open(&full).ok()?;
    let mut head = vec![0u8; HEAD_PROBE_BYTES];
    let mut filled = 0usize;
    let mut eof = false;
    while filled < head.len() {
        match file.read(&mut head[filled..]) {
            Ok(0) => {
                eof = true;
                break;
            }
            Ok(n) => filled += n,
            Err(_) => return None,
        }
    }
    head.truncate(filled);
    if head.contains(&0) {
        return None;
    }

    let mut buf = head;
    if !eof {
        file.read_to_end(&mut buf).ok()?;
        if buf.len() as u64 > MAX_SEARCH_FILE_BYTES {
            return None;
        }
    }
    String::from_utf8(buf).ok()
}

/// 非 Git 目录的退化索引：广度优先遍历，跳过构建产物。
fn walk_directory(root: &Path) -> Vec<String> {
    const SKIP_DIRS: &[&str] = &[
        ".git",
        "node_modules",
        "target",
        "build",
        "dist",
        ".next",
        ".turbo",
        ".gradle",
        ".idea",
        ".venv",
        "__pycache__",
        ".pnpm-store",
        "Pods",
        "DerivedData",
    ];

    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if out.len() >= MAX_INDEXED_FILES {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file() {
                if let Ok(rel) = entry.path().strip_prefix(root) {
                    out.push(rel.to_string_lossy().replace('\\', "/"));
                }
                if out.len() >= MAX_INDEXED_FILES {
                    break;
                }
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "flint_search_{tag}_{}_{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn write(&self, rel: &str, content: &str) {
            let full = self.path.join(rel);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(full, content).unwrap();
        }

        fn write_bytes(&self, rel: &str, content: &[u8]) {
            let full = self.path.join(rel);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(full, content).unwrap();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn engine(dir: &TempDir) -> SearchEngine {
        SearchEngine::new(&dir.path)
    }

    #[test]
    fn finds_substring_and_reports_line_and_column() {
        let dir = TempDir::new("basic");
        dir.write("a.rs", "fn main() {\n    let needle = 1;\n}\n");
        let res = engine(&dir)
            .search(&SearchQuery::new("needle"), &CancelToken::new())
            .unwrap();

        assert_eq!(res.matches.len(), 1);
        let m = &res.matches[0];
        assert_eq!(m.path, "a.rs");
        assert_eq!(m.line_number, 2);
        assert_eq!(m.column, 8, "0-based 字节偏移");
        assert_eq!(m.match_length, 6);
        assert!(m.line_text.contains("let needle"));
        assert!(!res.truncated);
        assert!(!res.cancelled);
    }

    #[test]
    fn case_sensitivity_is_respected() {
        let dir = TempDir::new("case");
        dir.write("a.rs", "Hello\nhello\nHELLO\n");

        let insensitive = engine(&dir)
            .search(&SearchQuery::new("hello"), &CancelToken::new())
            .unwrap();
        assert_eq!(insensitive.matches.len(), 3);

        let mut q = SearchQuery::new("Hello");
        q.case_sensitive = true;
        let sensitive = engine(&dir).search(&q, &CancelToken::new()).unwrap();
        assert_eq!(sensitive.matches.len(), 1, "只有第一行匹配");
        assert_eq!(sensitive.matches[0].line_number, 1);
    }

    #[test]
    fn multiple_matches_on_one_line_each_get_an_entry() {
        let dir = TempDir::new("multi");
        dir.write("a.rs", "abc abc abc\n");
        let res = engine(&dir)
            .search(&SearchQuery::new("abc"), &CancelToken::new())
            .unwrap();
        assert_eq!(res.matches.len(), 3);
        assert_eq!(
            res.matches.iter().map(|m| m.column).collect::<Vec<_>>(),
            vec![0, 4, 8]
        );
    }

    #[test]
    fn ext_filters_narrow_candidates() {
        let dir = TempDir::new("ext");
        dir.write("a.rs", "needle\n");
        dir.write("b.ts", "needle\n");
        dir.write("c.md", "needle\n");

        let mut q = SearchQuery::new("needle");
        q.ext_filters = vec!["rs".into(), ".TS".into()];
        let res = engine(&dir).search(&q, &CancelToken::new()).unwrap();

        let mut paths: Vec<_> = res.matches.iter().map(|m| m.path.as_str()).collect();
        paths.sort();
        assert_eq!(paths, vec!["a.rs", "b.ts"], "md 应被排除，.TS 应命中 ts");
    }

    #[test]
    fn binary_files_are_skipped() {
        let dir = TempDir::new("binary");
        dir.write_bytes("bin.dat", b"\x00needle\x00");
        dir.write("text.txt", "needle\n");

        let res = engine(&dir)
            .search(&SearchQuery::new("needle"), &CancelToken::new())
            .unwrap();
        assert_eq!(res.matches.len(), 1);
        assert_eq!(res.matches[0].path, "text.txt");
    }

    #[test]
    fn oversized_files_are_skipped() {
        let dir = TempDir::new("oversize");
        // 略过 5MB 上限：内容全在同一行，命中会很明显。
        let big = "needle".repeat(MAX_SEARCH_FILE_BYTES as usize / 6 + 1000);
        dir.write("big.txt", &big);
        dir.write("small.txt", "needle\n");

        let res = engine(&dir)
            .search(&SearchQuery::new("needle"), &CancelToken::new())
            .unwrap();
        assert!(
            res.matches.iter().all(|m| m.path == "small.txt"),
            "超大文件必须整体跳过"
        );
    }

    #[test]
    fn truncation_is_reported_at_the_limit() {
        let dir = TempDir::new("limit");
        dir.write("a.rs", "needle\nneedle\nneedle\nneedle\n");

        let mut q = SearchQuery::new("needle");
        q.max_matches = 2;
        let res = engine(&dir).search(&q, &CancelToken::new()).unwrap();
        assert_eq!(res.matches.len(), 2);
        assert!(res.truncated, "到上限必须标记截断");
    }

    #[test]
    fn empty_pattern_returns_nothing_without_scanning() {
        let dir = TempDir::new("empty");
        dir.write("a.rs", "needle\n");
        let res = engine(&dir)
            .search(&SearchQuery::new(""), &CancelToken::new())
            .unwrap();
        assert!(res.matches.is_empty());
        assert_eq!(res.files_searched, 0, "空 pattern 不应读任何文件");
    }

    #[test]
    fn cancel_token_stops_the_scan() {
        let dir = TempDir::new("cancel");
        for i in 0..50 {
            dir.write(&format!("f{i}.rs"), "needle\n");
        }
        let token = CancelToken::new();
        token.cancel();
        let res = engine(&dir)
            .search(&SearchQuery::new("needle"), &token)
            .unwrap();
        assert!(res.cancelled, "已取消应体现在结果里");
        assert!(res.matches.is_empty(), "取消后不应产出匹配");
    }

    #[test]
    fn line_text_is_truncated_to_the_char_cap() {
        let dir = TempDir::new("truncate");
        let long = format!("needle {}\n", "x".repeat(MAX_LINE_TEXT_CHARS * 2));
        dir.write("a.rs", &long);
        let res = engine(&dir)
            .search(&SearchQuery::new("needle"), &CancelToken::new())
            .unwrap();
        assert_eq!(
            res.matches[0].line_text.chars().count(),
            MAX_LINE_TEXT_CHARS
        );
    }

    /// 非 ASCII 大小写折叠时，`column` 必须是**原行**的字节偏移。
    ///
    /// 用 `lower[..idx].chars().count()` 反推字符序号再映射回原行，
    /// 而不是直接用下半部分的字节偏移——`İ` 这类字符小写后会改变字节长度。
    #[test]
    fn non_ascii_match_maps_column_back_to_original_line() {
        let dir = TempDir::new("unicode");
        dir.write("a.rs", "中文 HELLO 结尾\n");
        let res = engine(&dir)
            .search(&SearchQuery::new("hello"), &CancelToken::new())
            .unwrap();
        assert_eq!(res.matches.len(), 1);
        let m = &res.matches[0];
        // "中文 " 是 3+3+1 = 7 字节，所以 HELLO 从字节 7 开始。
        assert_eq!(m.column, 7);
        assert_eq!(m.match_length, 5);
    }

    #[test]
    fn matches_are_sorted_stably_across_runs() {
        let dir = TempDir::new("stable");
        for i in (0..8).rev() {
            dir.write(&format!("f{i}.rs"), "needle\nneedle\n");
        }
        let eng = engine(&dir);
        let first = eng
            .search(&SearchQuery::new("needle"), &CancelToken::new())
            .unwrap();
        let second = eng
            .search(&SearchQuery::new("needle"), &CancelToken::new())
            .unwrap();
        assert_eq!(first.matches, second.matches, "并行分片后必须重排成稳定顺序");
        assert_eq!(first.matches.len(), 16);
    }

    #[test]
    fn non_git_directory_falls_back_to_walk_and_skips_build_dirs() {
        let dir = TempDir::new("walk");
        dir.write("src/main.rs", "needle\n");
        dir.write("node_modules/pkg/index.js", "needle\n");
        dir.write("target/debug/bin.rs", "needle\n");

        let res = engine(&dir)
            .search(&SearchQuery::new("needle"), &CancelToken::new())
            .unwrap();
        let paths: Vec<_> = res.matches.iter().map(|m| m.path.as_str()).collect();
        assert_eq!(paths, vec!["src/main.rs"], "构建产物目录应被跳过");
    }

    /// 索引缓存必须真的生效，且 `invalidate_index` 必须真的丢弃它。
    ///
    /// 这是决策 #35 的回归护栏：TTL 是兜底、watcher 是实时性，
    /// 但两者都要求「能主动作废」这条路通畅。
    #[test]
    fn index_cache_is_reused_and_invalidatable() {
        let dir = TempDir::new("index_cache");
        dir.write("a.rs", "needle\n");
        let eng = engine(&dir);

        let first = eng.files();
        assert!(first.contains(&"a.rs".to_string()));

        // 新增文件后，未作废的索引不应看到它。
        dir.write("b.rs", "needle\n");
        assert_eq!(
            eng.files(),
            first,
            "TTL 内应复用缓存，而不是每次重新扫描"
        );

        eng.invalidate_index();
        let refreshed = eng.files();
        assert!(
            refreshed.contains(&"b.rs".to_string()),
            "作废后必须重建索引: {refreshed:?}"
        );
    }

    /// 已跟踪文件被删除后，`ls-files` 不再列出它——索引必须跟随。
    #[test]
    fn index_reflects_deletions_after_invalidation() {
        let dir = TempDir::new("index_delete");
        dir.write("keep.rs", "needle\n");
        dir.write("gone.rs", "needle\n");
        let eng = engine(&dir);

        let before = eng.files();
        assert!(before.contains(&"gone.rs".to_string()));

        std::fs::remove_file(dir.path.join("gone.rs")).unwrap();
        eng.invalidate_index();
        let after = eng.files();
        assert!(
            !after.contains(&"gone.rs".to_string()),
            "删除的文件不应留在索引里: {after:?}"
        );
    }

    #[test]
    fn files_searched_counts_only_readable_files() {
        let dir = TempDir::new("count");
        dir.write("a.rs", "needle\n");
        dir.write("b.rs", "nothing here\n");
        dir.write_bytes("c.bin", b"\x00\x01\x02");

        let res = engine(&dir)
            .search(&SearchQuery::new("needle"), &CancelToken::new())
            .unwrap();
        assert_eq!(res.files_searched, 2, "二进制文件不该计入已搜索");
    }

    #[test]
    fn crlf_lines_do_not_shift_columns() {
        let dir = TempDir::new("crlf");
        dir.write("a.rs", "one\r\nneedle\r\n");
        let res = engine(&dir)
            .search(&SearchQuery::new("needle"), &CancelToken::new())
            .unwrap();
        assert_eq!(res.matches.len(), 1);
        assert_eq!(res.matches[0].line_number, 2);
        assert_eq!(res.matches[0].column, 0);
        assert_eq!(res.matches[0].line_text, "needle", "不应残留 \\r");
    }

    /// `is_regex` 是预留字段，必须显式拒绝而不是静默按子串处理。
    ///
    /// 静默降级会让用户以为自己在按正则搜索，实际拿到子串结果——
    /// 「看起来成功但语义错」比直接失败危险得多。
    #[test]
    fn regex_query_is_rejected_not_silently_degraded() {
        let dir = TempDir::new("regex");
        dir.write("a.rs", "needle\n");
        let mut q = SearchQuery::new("ne+dle");
        q.is_regex = true;

        let err = engine(&dir)
            .search(&q, &CancelToken::new())
            .expect_err("regex 请求必须报错");
        assert!(
            matches!(err, crate::GitError::Unsupported { .. }),
            "应为 Unsupported，实际 {err:?}"
        );
    }

    #[test]
    fn ext_matches_handles_dot_prefix_and_case() {
        assert!(ext_matches("a/b.rs", &["rs".into()]));
        assert!(ext_matches("a/b.rs", &[".rs".into()]));
        assert!(ext_matches("a/B.RS", &["rs".into()]));
        assert!(!ext_matches("a/b.rs", &["ts".into()]));
        assert!(!ext_matches("noext", &["rs".into()]));
        assert!(ext_matches("noext", &[]), "空过滤放行全部");
    }

    #[test]
    fn truncated_results_are_deterministic_across_runs() {
        let dir = TempDir::new("trunc_det");
        for i in 0..16 {
            dir.write(&format!("f{i:02}.rs"), "needle\nneedle\n");
        }
        let eng = engine(&dir);
        let mut q = SearchQuery::new("needle");
        q.max_matches = 5;

        let first = eng.search(&q, &CancelToken::new()).unwrap();
        let second = eng.search(&q, &CancelToken::new()).unwrap();
        assert!(first.truncated);
        assert_eq!(first.matches.len(), 5);
        assert_eq!(first.matches, second.matches);
        assert_eq!(first.matches[0].path, "f00.rs");
    }

    #[test]
    fn multi_line_matches_in_same_file_report_distinct_line_texts() {
        let dir = TempDir::new("multiline_preview");
        dir.write(
            "demo.rs",
            "first_line needle alpha\nsecond_line needle beta\n第三行 NEEDLE gamma\n",
        );
        let eng = engine(&dir);

        // Case-insensitive (hits ASCII fast path + non-ASCII path)
        let res = eng
            .search(&SearchQuery::new("needle"), &CancelToken::new())
            .unwrap();
        assert_eq!(res.matches.len(), 3);
        assert_eq!(res.matches[0].line_text, "first_line needle alpha");
        assert_eq!(res.matches[1].line_text, "second_line needle beta");
        assert_eq!(res.matches[2].line_text, "第三行 NEEDLE gamma");

        // Case-sensitive
        let mut q = SearchQuery::new("needle");
        q.case_sensitive = true;
        let res = eng.search(&q, &CancelToken::new()).unwrap();
        assert_eq!(res.matches.len(), 2);
        assert_eq!(res.matches[0].line_text, "first_line needle alpha");
        assert_eq!(res.matches[1].line_text, "second_line needle beta");
    }
}
