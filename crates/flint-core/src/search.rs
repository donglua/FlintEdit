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
//! 3. **匹配语义**：默认纯字符串子串；`is_regex` 时按正则匹配
//!    （无效正则显式报错，绝不静默降级为子串）。全词匹配与
//!    包含 / 排除 glob 在同一层判定，UI 只负责收集开关。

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
    /// 是否按正则解释 `pattern`。无效正则由
    /// [`SearchEngine::search`] 以
    /// [`crate::GitError::InvalidSearchPattern`] 拒绝。
    pub is_regex: bool,
    /// 全词匹配：命中两侧不得是单词字符（字母 / 数字 / 下划线）。
    pub whole_word: bool,
    /// 包含 glob（如 `src/**/*.rs`、`*.toml`）；空表示不限。
    pub include_globs: Vec<String>,
    /// 排除 glob（如 `target/**`、`**/*.min.js`）；命中即跳过。
    pub exclude_globs: Vec<String>,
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
            whole_word: false,
            include_globs: Vec::new(),
            exclude_globs: Vec::new(),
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
    /// 匹配长度（按字节计，替换写回定位用）。
    pub match_byte_length: usize,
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

/// 一条待执行的替换（UI 勾选后生成）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplaceItem {
    /// 仓库相对路径。
    pub path: String,
    /// 1-based 行号。
    pub line_number: usize,
    /// 0-based 字节列。
    pub column: usize,
    /// 匹配字节长。
    pub match_byte_length: usize,
    /// 搜索时该位置的原文；写回前逐条校验，不符即跳过
    /// （文件在搜索后被改过，宁可少替换也不错位写）。
    pub expected: String,
    /// 替换文本（正则模式已展开捕获组）。
    pub replacement: String,
}

/// 一批替换的执行结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplaceOutcome {
    pub replaced: usize,
    /// 因原文校验不符跳过的条数。
    pub skipped_stale: usize,
    /// 因文件在编辑器中有未保存修改而整文件跳过的条数。
    pub skipped_dirty: usize,
    pub files_changed: usize,
}

/// 计算一条匹配的替换文本。正则模式支持 `$1` / `${name}`
/// 捕获组展开；子串模式原样使用模板。
pub fn expand_replacement(query: &SearchQuery, m: &SearchMatch, template: &str) -> Result<String> {
    if !query.is_regex {
        return Ok(template.to_string());
    }
    let Matcher::Regex(re) = Matcher::build(query)? else {
        return Ok(template.to_string());
    };
    // line_text 可能被截断；捕获只在匹配所在行内判定，
    // 截断行上找不到捕获时退回字面模板。
    let Some(caps) = re
        .captures_iter(&m.line_text)
        .find(|c| c.get(0).is_some_and(|g| g.start() == m.column))
    else {
        return Ok(template.to_string());
    };
    let mut out = String::new();
    caps.expand(template, &mut out);
    Ok(out)
}

/// 执行一批替换。调用方负责串行化（写队列排他区内调用）。
///
/// 安全口径：
/// - `dirty_paths` 中的文件整文件跳过（编辑器未保存内容与
///   磁盘不一致，写回会与用户未保存编辑冲突）；
/// - 每条替换写前校验偏移处原文与搜索时一致，不符跳过；
/// - 同文件多条按偏移降序应用，互不移位；
/// - 写回走同目录临时文件 + rename，并保留原文件权限。
pub fn apply_replacements(
    root: &Path,
    items: &[ReplaceItem],
    dirty_paths: &BTreeSet<String>,
) -> Result<ReplaceOutcome> {
    let mut outcome = ReplaceOutcome::default();
    let mut by_file: std::collections::BTreeMap<&str, Vec<&ReplaceItem>> =
        std::collections::BTreeMap::new();
    for item in items {
        by_file.entry(item.path.as_str()).or_default().push(item);
    }
    for (path, mut file_items) in by_file {
        if dirty_paths.contains(path) {
            outcome.skipped_dirty += file_items.len();
            continue;
        }
        // 路径边界：只写仓库内相对路径，拒绝绝对路径与 `..` 逃逸。
        let rel = Path::new(path);
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            outcome.skipped_stale += file_items.len();
            continue;
        }
        let full = root.join(rel);
        let meta = match std::fs::symlink_metadata(&full) {
            Ok(meta) if meta.file_type().is_file() => meta,
            _ => {
                outcome.skipped_stale += file_items.len();
                continue;
            }
        };
        let content = match std::fs::read_to_string(&full) {
            Ok(content) => content,
            Err(_) => {
                outcome.skipped_stale += file_items.len();
                continue;
            }
        };
        // 行起始字节偏移表（保留原始换行符，CRLF 不被改写）。
        let mut line_starts = vec![0usize];
        for (i, b) in content.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i + 1);
            }
        }
        // 偏移降序应用。
        file_items.sort_by_key(|item| std::cmp::Reverse((item.line_number, item.column)));
        let mut updated = content;
        let mut applied = 0usize;
        for item in &file_items {
            let Some(line_start) = line_starts.get(item.line_number.saturating_sub(1)) else {
                outcome.skipped_stale += 1;
                continue;
            };
            let start = line_start + item.column;
            let end = start + item.match_byte_length;
            if end > updated.len()
                || !updated.is_char_boundary(start)
                || !updated.is_char_boundary(end)
                || &updated[start..end] != item.expected.as_str()
            {
                outcome.skipped_stale += 1;
                continue;
            }
            updated.replace_range(start..end, &item.replacement);
            applied += 1;
        }
        if applied == 0 {
            continue;
        }
        // 原子写：同目录临时文件 + rename，保留权限。
        let tmp = full.with_extension(format!("flint-replace-{}.tmp", std::process::id()));
        std::fs::write(&tmp, &updated)?;
        let _ = std::fs::set_permissions(&tmp, meta.permissions());
        if let Err(e) = std::fs::rename(&tmp, &full) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        outcome.replaced += applied;
        outcome.files_changed += 1;
    }
    Ok(outcome)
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
            // 系统垃圾（.DS_Store 等）不进搜索索引，与文件树同口径。
            if crate::os_junk::is_os_junk_path(text) {
                continue;
            }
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
        // 正则先编译再扫：语法错误立即报错，不让用户等一次全仓扫描
        // 才发现模式写错，更不静默降级为子串。
        let matcher = Matcher::build(query)?;
        let limit = if query.max_matches == 0 {
            DEFAULT_MAX_MATCHES
        } else {
            query.max_matches
        };

        let candidates: Vec<&String> = files
            .iter()
            .filter(|p| ext_matches(p, &query.ext_filters))
            .filter(|p| path_included(p, &query.include_globs, &query.exclude_globs))
            .collect();
        if candidates.is_empty() || cancel.is_cancelled() {
            return Ok(SearchResponse {
                cancelled: cancel.is_cancelled(),
                ..Default::default()
            });
        }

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

/// 路径是否通过包含 / 排除 glob。包含为空表示不限；
/// 排除命中任意一条即跳过（排除优先于包含）。
pub fn path_included(path: &str, include: &[String], exclude: &[String]) -> bool {
    if exclude.iter().any(|g| glob_match(g, path)) {
        return false;
    }
    include.is_empty() || include.iter().any(|g| glob_match(g, path))
}

/// 轻量 glob 匹配：`*` 匹配段内任意字符，`?` 匹配单个字符，
/// `**` 匹配零个或多个路径段。无 `/` 的模式匹配任意深度的
/// 文件名（如 `*.rs`）。
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pattern = pattern.trim().trim_start_matches("./");
    if pattern.is_empty() {
        return false;
    }
    if !pattern.contains('/') {
        let name = path.rsplit('/').next().unwrap_or(path);
        return segment_match(pattern, name);
    }
    let pat: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    glob_segments(&pat, &segs)
}

fn glob_segments(pat: &[&str], segs: &[&str]) -> bool {
    match pat.split_first() {
        None => segs.is_empty(),
        Some((&"**", rest)) => {
            // `**` 吃掉 0..=n 段；模式以 `**` 结尾时其余全部命中。
            (0..=segs.len()).any(|skip| glob_segments(rest, &segs[skip..]))
        }
        Some((head, rest)) => match segs.split_first() {
            Some((seg, tail)) => segment_match(head, seg) && glob_segments(rest, tail),
            None => false,
        },
    }
}

/// 单段 fnmatch：`*` 任意长、`?` 单字符，其余字面比较。
fn segment_match(pattern: &str, text: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let txt: Vec<char> = text.chars().collect();
    // 经典双指针 + 星号回溯，避免递归指数爆炸。
    let (mut p, mut t) = (0usize, 0usize);
    let (mut star, mut retry) = (None::<usize>, 0usize);
    while t < txt.len() {
        if p < pat.len() && (pat[p] == '?' || pat[p] == txt[t]) {
            p += 1;
            t += 1;
        } else if p < pat.len() && pat[p] == '*' {
            star = Some(p);
            retry = t;
            p += 1;
        } else if let Some(sp) = star {
            p = sp + 1;
            retry += 1;
            t = retry;
        } else {
            return false;
        }
    }
    while p < pat.len() && pat[p] == '*' {
        p += 1;
    }
    p == pat.len()
}

/// 单词字符：字母 / 数字 / 下划线（Unicode 口径）。
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// 命中区间 `[start, end)`（字节）是否满足全词边界。
pub fn is_whole_word(line: &str, start: usize, end: usize) -> bool {
    let before_ok = line[..start]
        .chars()
        .next_back()
        .is_none_or(|c| !is_word_char(c));
    let after_ok = line[end..].chars().next().is_none_or(|c| !is_word_char(c));
    before_ok && after_ok
}

/// 匹配器：子串（含大小写与 ASCII 快路径）或正则。
enum Matcher {
    Substring {
        needle: String,
        needle_lower: String,
        case_sensitive: bool,
        ascii_only: bool,
        whole_word: bool,
    },
    Regex(regex::Regex),
}

impl Matcher {
    fn build(query: &SearchQuery) -> Result<Self> {
        if query.is_regex {
            // 全词正则用 \b 包裹；模式以非单词字符开头时
            // \b 语义由正则引擎按 Unicode 边界判定。
            let pattern = if query.whole_word {
                format!(r"\b(?:{})\b", query.pattern)
            } else {
                query.pattern.clone()
            };
            return regex::RegexBuilder::new(&pattern)
                .case_insensitive(!query.case_sensitive)
                .build()
                .map(Matcher::Regex)
                .map_err(|e| crate::GitError::InvalidSearchPattern {
                    message: e.to_string(),
                });
        }
        let needle_lower = if query.case_sensitive {
            String::new()
        } else {
            query.pattern.to_lowercase()
        };
        Ok(Matcher::Substring {
            ascii_only: query.pattern.is_ascii() && needle_lower.is_ascii(),
            needle: query.pattern.clone(),
            needle_lower,
            case_sensitive: query.case_sensitive,
            whole_word: query.whole_word,
        })
    }

    /// 一行内的全部命中：`(字节列, 字节长)`，按列升序、不重叠。
    fn find_in_line(&self, line: &str) -> Vec<(usize, usize)> {
        match self {
            Matcher::Regex(re) => re
                .find_iter(line)
                .filter(|m| m.end() > m.start())
                .map(|m| (m.start(), m.end() - m.start()))
                .collect(),
            Matcher::Substring {
                needle,
                needle_lower,
                case_sensitive,
                ascii_only,
                whole_word,
            } => {
                let mut hits: Vec<(usize, usize)> = Vec::new();
                if *case_sensitive {
                    hits.extend(
                        line.match_indices(needle.as_str())
                            .map(|(i, m)| (i, m.len())),
                    );
                } else if *ascii_only && line.is_ascii() {
                    // ASCII 快路径：字节级大小写无关比较，避免每行
                    // 分配小写副本；全仓扫描时这是主要热点。
                    let n = needle_lower.as_bytes();
                    let hay = line.as_bytes();
                    let mut i = 0usize;
                    while i + n.len() <= hay.len() {
                        if hay[i..i + n.len()].eq_ignore_ascii_case(n) {
                            hits.push((i, n.len()));
                            i += n.len();
                        } else {
                            i += 1;
                        }
                    }
                } else {
                    // 非 ASCII：小写可能改变字节长度（如 `İ`），
                    // 列号必须映射回原行，按字符序号定位。
                    let lower = line.to_lowercase();
                    for (byte_idx, m) in lower.match_indices(needle_lower.as_str()) {
                        let offset = lower[..byte_idx].chars().count();
                        let column = line
                            .char_indices()
                            .nth(offset)
                            .map(|(b, _)| b)
                            .unwrap_or(line.len());
                        let char_len = m.chars().count();
                        let byte_len = line[column..]
                            .char_indices()
                            .nth(char_len)
                            .map(|(b, _)| b)
                            .unwrap_or(line.len() - column);
                        hits.push((column, byte_len));
                    }
                }
                if *whole_word {
                    hits.retain(|(start, len)| is_whole_word(line, *start, start + len));
                }
                hits
            }
        }
    }
}

/// 在文件内容里逐行查找，命中即追加到 `out`。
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
        // CRLF 文件里 `lines()` 已去掉 `\r`，列号与编辑器一致。
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let hits = matcher.find_in_line(line);
        if hits.is_empty() {
            continue;
        }
        let preview = truncate_line(line);
        for (column, byte_len) in hits {
            out.push(SearchMatch {
                path: rel_path.to_string(),
                line_number: idx + 1,
                column,
                match_length: line[column..column + byte_len].chars().count(),
                match_byte_length: byte_len,
                line_text: preview.clone(),
            });
            if out.len() >= limit {
                return true;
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
            if SKIP_DIRS.contains(&name.as_str()) || crate::os_junk::is_os_junk_name(&name) {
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
            let path =
                std::env::temp_dir().join(format!("flint_search_{tag}_{}_{n}", std::process::id()));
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
        assert_eq!(
            first.matches, second.matches,
            "并行分片后必须重排成稳定顺序"
        );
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
        assert_eq!(eng.files(), first, "TTL 内应复用缓存，而不是每次重新扫描");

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

    /// 无效正则必须显式报错，绝不静默按子串处理。
    #[test]
    fn invalid_regex_is_rejected_not_silently_degraded() {
        let dir = TempDir::new("regex_bad");
        dir.write("a.rs", "needle\n");
        let mut q = SearchQuery::new("ne+dle(");
        q.is_regex = true;
        let err = engine(&dir)
            .search(&q, &CancelToken::new())
            .expect_err("无效正则必须报错");
        assert!(
            matches!(err, crate::GitError::InvalidSearchPattern { .. }),
            "应为 InvalidSearchPattern，实际 {err:?}"
        );
    }

    #[test]
    fn regex_search_reports_variable_match_lengths() {
        let dir = TempDir::new("regex_ok");
        dir.write("a.rs", "id=42 and id=7\nID=100\n");
        let mut q = SearchQuery::new(r"id=\d+");
        q.is_regex = true;
        let res = engine(&dir).search(&q, &CancelToken::new()).unwrap();
        assert_eq!(res.matches.len(), 3, "默认大小写不敏感");
        assert_eq!(res.matches[0].match_byte_length, 5);
        assert_eq!(res.matches[1].column, 10);
        q.case_sensitive = true;
        let res = engine(&dir).search(&q, &CancelToken::new()).unwrap();
        assert_eq!(res.matches.len(), 2);
    }

    #[test]
    fn whole_word_excludes_embedded_matches() {
        let dir = TempDir::new("whole");
        dir.write("a.rs", "search searching research search.\n");
        let mut q = SearchQuery::new("search");
        q.whole_word = true;
        let res = engine(&dir).search(&q, &CancelToken::new()).unwrap();
        assert_eq!(res.matches.len(), 2);
        assert_eq!(res.matches[0].column, 0);
        assert!(is_whole_word("a search b", 2, 8));
        assert!(!is_whole_word("searching", 0, 6));
        assert!(!is_whole_word("my_search", 3, 9), "下划线是单词字符");
    }

    #[test]
    fn include_and_exclude_globs_filter_paths() {
        let dir = TempDir::new("glob");
        dir.write("src/a.rs", "needle\n");
        dir.write("src/b.ts", "needle\n");
        dir.write("target/c.rs", "needle\n");
        dir.write("docs/d.md", "needle\n");
        let mut q = SearchQuery::new("needle");
        q.include_globs = vec!["src/**".into()];
        let res = engine(&dir).search(&q, &CancelToken::new()).unwrap();
        assert_eq!(res.matches.len(), 2);
        q.include_globs.clear();
        q.exclude_globs = vec!["target/**".into(), "*.md".into()];
        let res = engine(&dir).search(&q, &CancelToken::new()).unwrap();
        assert_eq!(res.matches.len(), 2);
        assert!(glob_match("**/*.rs", "a/b/c.rs"));
        assert!(glob_match("*.rs", "a/b/c.rs"), "无斜杠模式匹配文件名");
        assert!(!glob_match("src/*.rs", "src/sub/c.rs"));
        assert!(glob_match("src/**/c.rs", "src/c.rs"), "** 可吃零段");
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

    fn replace_item(
        path: &str,
        line: usize,
        col: usize,
        expected: &str,
        repl: &str,
    ) -> ReplaceItem {
        ReplaceItem {
            path: path.to_string(),
            line_number: line,
            column: col,
            match_byte_length: expected.len(),
            expected: expected.to_string(),
            replacement: repl.to_string(),
        }
    }

    #[test]
    fn apply_replacements_rewrites_checked_items_only() {
        let dir = TempDir::new("replace_basic");
        dir.write("a.txt", "foo bar foo\nfoo baz\n");
        let items = vec![
            replace_item("a.txt", 1, 0, "foo", "qux"),
            replace_item("a.txt", 1, 8, "foo", "qux"),
            // 原文校验不符（偏移处不是 foo）：跳过不写。
            replace_item("a.txt", 2, 0, "zzz", "qux"),
        ];
        let outcome = apply_replacements(dir.path.as_path(), &items, &BTreeSet::new()).unwrap();
        assert_eq!(outcome.replaced, 2);
        assert_eq!(outcome.skipped_stale, 1);
        assert_eq!(outcome.files_changed, 1);
        assert_eq!(
            std::fs::read_to_string(dir.path.join("a.txt")).unwrap(),
            "qux bar qux\nfoo baz\n"
        );
    }

    #[test]
    fn apply_replacements_skips_dirty_files_and_escapes() {
        let dir = TempDir::new("replace_dirty");
        dir.write("a.txt", "foo\n");
        let dirty: BTreeSet<String> = ["a.txt".to_string()].into_iter().collect();
        let items = vec![
            replace_item("a.txt", 1, 0, "foo", "bar"),
            replace_item("../outside.txt", 1, 0, "foo", "bar"),
            replace_item("/etc/passwd", 1, 0, "root", "bar"),
        ];
        let outcome = apply_replacements(dir.path.as_path(), &items, &dirty).unwrap();
        assert_eq!(outcome.replaced, 0);
        assert_eq!(outcome.skipped_dirty, 1);
        assert_eq!(outcome.skipped_stale, 2);
        assert_eq!(
            std::fs::read_to_string(dir.path.join("a.txt")).unwrap(),
            "foo\n"
        );
    }

    #[test]
    fn expand_replacement_supports_regex_capture_groups() {
        let mut q = SearchQuery::new(r"(\w+)@(\w+)");
        q.is_regex = true;
        let m = SearchMatch {
            path: "a.txt".to_string(),
            line_number: 1,
            column: 5,
            match_length: 7,
            match_byte_length: 7,
            line_text: "mail user@host end".to_string(),
        };
        assert_eq!(expand_replacement(&q, &m, "$2/$1").unwrap(), "host/user");
        let plain = SearchQuery::new("user");
        assert_eq!(expand_replacement(&plain, &m, "$1").unwrap(), "$1");
    }
}
