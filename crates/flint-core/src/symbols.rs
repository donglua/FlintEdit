//! Tree-sitter 符号索引，供「跳转到定义」使用。
//!
//! 从 `src-tauri/src/symbols/mod.rs` 下沉而来，两处关键改动：
//!
//! 1. **`tokio::sync::Mutex` → `std::sync::RwLock`**（计划 §3.3）。内核不做
//!    调度，也不该为了一个索引把 tokio 拖进 `flint-core` 的依赖树。
//! 2. **整个模块藏在 `symbols` feature 后**（决策 #37）。默认构建零
//!    tree-sitter 依赖，纯内核测试保持秒级。
//!
//! 两张表的模型保持不变：
//! - `by_file`：每个文件的全部符号 + mtime，单文件编辑只需重解析它；
//! - `defs_by_name`：符号名 → 定义引用倒排表（文件键 + 符号下标，
//!   不克隆整份定义点），`Cmd+Click` 查的就是它。
//!
//! 解析委托给 `tree-sitter-tags`。它给出的 `utf16_column_range` 是 0-based
//! UTF-16 列，正好是 GPUI 编辑器 `Position { line, character }` 需要的坐标，
//! 两边不必做列换算。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use tree_sitter_tags::{TagsConfiguration, TagsContext};

/// 单文件体积上限。生成物（打包产物、vendored 头文件）会主导解析时间，
/// 却几乎不是跳转目标。
pub const MAX_INDEX_FILE_BYTES: u64 = 1024 * 1024;
/// 单文件符号数上限，防止单个病态文件撑爆索引。
pub const MAX_SYMBOLS_PER_FILE: usize = 4_000;
/// 预览片段的最大字符数。
pub const MAX_PREVIEW_CHARS: usize = 200;
/// 单次全量构建的文件数上限，与搜索索引同一量级。
pub const MAX_INDEXED_FILES: usize = 25_000;
/// 并行解析线程上限。
const MAX_PARSE_THREADS: usize = 8;

/// 索引支持的语言。
///
/// 注意「做符号」与「做高亮」是两件事（决策 #7 / #8 / #9）：
/// 只有带 `tags.scm` 的 grammar 能进这个枚举。yaml / bash / markdown /
/// kotlin 只提供 `highlights.scm`，因此它们**不在这里** —— 高亮走
/// `gpui-kit` 的 feature，与本索引无关。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lang {
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Python,
    Java,
    Swift,
}

impl Lang {
    /// 按扩展名判语言。返回 `None` 表示该文件不进符号索引。
    pub fn from_path(path: &str) -> Option<Self> {
        let name = Path::new(path).file_name()?.to_str()?;
        let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
        match ext.as_str() {
            "rs" => Some(Self::Rust),
            "ts" | "mts" | "cts" => Some(Self::TypeScript),
            "tsx" => Some(Self::Tsx),
            "js" | "mjs" | "cjs" | "jsx" => Some(Self::JavaScript),
            // `pyi` 存根与它描述的模块定义相同，因此没有 `.py` 源码时
            // 也能跳转。
            "py" | "pyi" => Some(Self::Python),
            "java" => Some(Self::Java),
            "swift" => Some(Self::Swift),
            _ => None,
        }
    }
}

/// 一个定义点或引用点。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SymbolLocation {
    /// 仓库相对路径，`/` 分隔，与 Tab 路径一致。
    pub file_path: String,
    pub name: String,
    /// `function` / `method` / `class` / `interface` / `module` / …
    pub kind: String,
    pub is_definition: bool,
    /// 0-based 行号。
    pub line: usize,
    /// 0-based UTF-16 列，与 GPUI 编辑器的 `Position.character` 一致。
    pub col_utf16: usize,
    pub end_col_utf16: usize,
    /// 定义所在首行，供候选列表展示。
    pub preview: String,
}

/// 索引状态快照，供 UI 显示「索引就绪了吗」。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SymbolIndexStatus {
    pub ready: bool,
    pub files: usize,
    pub definitions: usize,
}

struct FileEntry {
    mtime_nanos: u128,
    symbols: Vec<SymbolLocation>,
}

/// 倒排表里的一条定义引用：只存文件键与该文件符号表内下标。
///
/// 不再克隆整份 `SymbolLocation`：旧实现里每个定义在 `by_file` 与
/// `defs_by_name` 各存一份，四条 `String`（路径/名字/种类/预览）
/// 全部重复，大仓库索引内存因此翻倍。文件键用 `Arc<str>` 与
/// `by_file` 的键共享同一分配，引用本身只占指针加下标。
#[derive(Clone)]
struct DefRef {
    file: Arc<str>,
    index: u32,
}

#[derive(Default)]
struct IndexState {
    by_file: HashMap<Arc<str>, FileEntry>,
    defs_by_name: HashMap<String, Vec<DefRef>>,
}

impl IndexState {
    fn definition_count(&self) -> usize {
        self.defs_by_name.values().map(Vec::len).sum()
    }
}

/// 单仓库符号索引。
///
/// 用 `std::sync::RwLock` 而不是 `tokio::sync::Mutex`：没有异步等待的
/// 需求，读多写少，`RwLock` 让 `goto_definition` 这类高频读不互斥。
pub struct SymbolIndex {
    root: PathBuf,
    state: RwLock<IndexState>,
    /// 串行化 watcher 驱动的增量更新与全量重建。
    ///
    /// 与 `state` 的写锁分开是必要的：解析文件是毫秒级动作，若在持有
    /// `state` 写锁期间解析，所有读取都会被卡住。这里只保护「谁可以
    /// 动索引」这个决定。
    refresh_lock: Mutex<()>,
}

/// 每个语言的 tags 配置全进程只编译一次。
///
/// `TagsConfiguration::new` 要编译 query，属百毫秒级开销；
/// 每次索引重建都重编译会明显拖慢切仓。
fn tags_configs() -> &'static HashMap<Lang, TagsConfiguration> {
    static CONFIGS: OnceLock<HashMap<Lang, TagsConfiguration>> = OnceLock::new();
    CONFIGS.get_or_init(|| {
        let mut map = HashMap::new();

        if let Some(cfg) = build_config(
            tree_sitter_rust::LANGUAGE.into(),
            tree_sitter_rust::TAGS_QUERY,
            "",
        ) {
            map.insert(Lang::Rust, cfg);
        }

        // JavaScript 的 tags query 拿不到 `const store = create(...)` 这种
        // 「调用结果绑定」，而那正是模块级 store / hook / factory 的常见写法。
        let js_tags = format!(
            "{}\n{}",
            tree_sitter_javascript::TAGS_QUERY,
            CALL_BINDING_TAGS
        );
        if let Some(cfg) = build_config(
            tree_sitter_javascript::LANGUAGE.into(),
            &js_tags,
            tree_sitter_javascript::LOCALS_QUERY,
        ) {
            map.insert(Lang::JavaScript, cfg);
        }

        // TypeScript 的 query 只覆盖 TS 独有节点（interface、type alias、
        // 签名）。不并进 JavaScript 的话，`.ts` 里普通的 `function f()` 与
        // `class C` 根本不会进索引。
        let ts_tags = format!(
            "{}\n{}\n{}",
            tree_sitter_javascript::TAGS_QUERY,
            tree_sitter_typescript::TAGS_QUERY,
            CALL_BINDING_TAGS
        );
        // TypeScript 的 locals query 不认识变量声明，必须与 JavaScript 的
        // 合并；否则 `#is-not? local` 守卫在 `.ts` 里根本不生效。
        let ts_locals = format!(
            "{}\n{}",
            tree_sitter_javascript::LOCALS_QUERY,
            tree_sitter_typescript::LOCALS_QUERY
        );

        if let Some(cfg) = build_config(
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            &ts_tags,
            &ts_locals,
        )
        .or_else(|| {
            build_config(
                tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
                &ts_tags,
                "",
            )
        }) {
            map.insert(Lang::TypeScript, cfg);
        }
        if let Some(cfg) = build_config(
            tree_sitter_typescript::LANGUAGE_TSX.into(),
            &ts_tags,
            &ts_locals,
        )
        .or_else(|| build_config(tree_sitter_typescript::LANGUAGE_TSX.into(), &ts_tags, ""))
        {
            map.insert(Lang::Tsx, cfg);
        }

        // 类方法模式必须排在 upstream query **之前**：同一节点被两条
        // 模式捕获时 `tree-sitter-tags` 取 pattern 下标小的那条，
        // upstream 会把每个方法都标成普通 `function`。
        let py_tags = format!("{}\n{}", PYTHON_EXTRA_TAGS, tree_sitter_python::TAGS_QUERY);
        if let Some(cfg) = build_config(tree_sitter_python::LANGUAGE.into(), &py_tags, "") {
            map.insert(Lang::Python, cfg);
        }

        if let Some(cfg) = build_config(
            tree_sitter_java::LANGUAGE.into(),
            tree_sitter_java::TAGS_QUERY,
            "",
        ) {
            map.insert(Lang::Java, cfg);
        }

        if let Some(cfg) = build_config(
            tree_sitter_swift::LANGUAGE.into(),
            tree_sitter_swift::TAGS_QUERY,
            "",
        ) {
            map.insert(Lang::Swift, cfg);
        }

        map
    })
}

/// 补齐 upstream JS/TS tags query 漏掉的「调用结果绑定」定义。
///
/// `(program ...)` 锚定到文件顶层，因此只有**模块级**的
/// `const x = call()` 会被收进来；函数内部的局部绑定仍被排除。
/// 这里不能用 `#is-not? local` 守卫——`tree-sitter-tags` 把模块作用域
/// 也算作 local，那个守卫会恰好把本模式想加的绑定全都滤掉。
const CALL_BINDING_TAGS: &str = r#"
(program
  (lexical_declaration
    (variable_declarator
      name: (identifier) @name
      value: (call_expression))) @definition.constant)

(program
  (export_statement
    (lexical_declaration
      (variable_declarator
        name: (identifier) @name
        value: (call_expression)))) @definition.constant)

(program
  (variable_declaration
    (variable_declarator
      name: (identifier) @name
      value: (call_expression))) @definition.constant)

(program
  (export_statement
    (variable_declaration
      (variable_declarator
        name: (identifier) @name
        value: (call_expression)))) @definition.constant)
"#;

/// 纠正 Python 的符号类型，并补齐 upstream 漏掉的定义。
///
/// upstream 把每个 `def` 都标成 `function`，于是类方法在候选列表里会显示
/// 错误的徽章；类属性与 PEP 695 type alias 则完全不进索引。
/// 每条模式都锚定在 `class_definition` 的 body 上，因此只有**直接**定义在
/// 类体里的 `def` 会被改标，嵌套在函数里的 `def` 仍是 `function`。
const PYTHON_EXTRA_TAGS: &str = r#"
(class_definition
  body: (block
    (function_definition
      name: (identifier) @name))) @definition.method

(class_definition
  body: (block
    (decorated_definition
      definition: (function_definition
        name: (identifier) @name)) @definition.method))

(class_definition
  body: (block
    (expression_statement
      (assignment
        left: (identifier) @name)))) @definition.constant

(type_alias_statement
  left: (type
    (identifier) @name)) @definition.type
"#;

fn build_config(
    language: tree_sitter::Language,
    tags_query: &str,
    locals_query: &str,
) -> Option<TagsConfiguration> {
    TagsConfiguration::new(language, tags_query, locals_query).ok()
}

impl SymbolIndex {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            state: RwLock::new(IndexState::default()),
            refresh_lock: Mutex::new(()),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn status(&self) -> SymbolIndexStatus {
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        SymbolIndexStatus {
            ready: !state.by_file.is_empty(),
            files: state.by_file.len(),
            definitions: state.definition_count(),
        }
    }

    /// 全量重建。文件列表由调用方给（通常是搜索索引的 `git ls-files` 结果），
    /// 因此 `.gitignore` 规则天然生效、已删除文件不会进索引。
    ///
    /// 返回索引到的定义总数。
    pub fn rebuild_from_files(&self, files: Vec<String>) -> usize {
        self.rebuild_from_files_filtered(files, |_| true)
    }

    /// 全量重建，并可附加一层过滤（例如只要当前 UI 打开过的目录）。
    pub fn rebuild_from_files_filtered(
        &self,
        files: Vec<String>,
        keep: impl Fn(&str) -> bool,
    ) -> usize {
        let _guard = self.refresh_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut candidates: Vec<String> = files
            .into_iter()
            .filter(|p| Lang::from_path(p).is_some() && keep(p))
            .collect();
        candidates.truncate(MAX_INDEXED_FILES);

        let parsed = parse_many(&self.root, candidates);
        let mut next = IndexState::default();
        for (rel, entry) in parsed {
            index_entry(&mut next, rel, entry);
        }
        let definitions = next.definition_count();
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        *state = next;
        definitions
    }

    /// 应用一批变更路径，只重解析真正变了的文件。返回实际动过的文件数。
    ///
    /// 跳过规则分三类：
    /// 1. `.git/` 下的路径——永远不含源码符号；
    /// 2. 非本索引支持的语言，且从未被索引过——不可能有东西要删；
    /// 3. mtime 没变的文件——一次保存常常产生多条重复事件，`touch` 也是。
    pub fn update_files(&self, changed: &[String]) -> usize {
        let _guard = self.refresh_lock.lock().unwrap_or_else(|e| e.into_inner());

        let mut candidates: Vec<String> = Vec::new();
        let mut removals: Vec<String> = Vec::new();
        let mut existing_dirs: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        for raw in changed {
            if raw.starts_with(".git/") || raw == ".git" || raw.contains('\0') {
                continue;
            }
            let rel = raw.trim_start_matches("./").replace('\\', "/");
            if rel.is_empty() || !seen.insert(rel.clone()) {
                continue;
            }
            let full = self.root.join(&rel);
            if full.is_dir() {
                existing_dirs.push(rel);
            } else if Lang::from_path(&rel).is_some() && full.is_file() {
                candidates.push(rel);
            } else {
                removals.push(rel);
            }
        }

        {
            let state = self.state.read().unwrap_or_else(|e| e.into_inner());

            // 递归 watcher 报的是目录本身而不是目录里的文件，因此目录事件
            // 要展开成它下面所有已索引文件。但必须区分「目录仍存在」和「目录已删除」：
            // 目录仍存在（如 macOS FSEvents 报上层目录变动）时，只移除不再存在的子文件，
            // 否则会把整个目录下的已索引符号全部清空。
            let mut expanded = Vec::new();
            for removal in &removals {
                if state.by_file.contains_key(removal.as_str()) {
                    expanded.push(removal.clone());
                    continue;
                }
                let prefix = format!("{removal}/");
                expanded.extend(
                    state
                        .by_file
                        .keys()
                        .filter(|path| path.starts_with(&prefix))
                        .map(|path| path.to_string()),
                );
            }
            for dir in &existing_dirs {
                let prefix = format!("{dir}/");
                expanded.extend(
                    state
                        .by_file
                        .keys()
                        .filter(|path| path.starts_with(&prefix))
                        .filter(|path| !self.root.join(path.as_ref()).is_file())
                        .map(|path| path.to_string()),
                );
            }
            removals = expanded;
            removals.retain(|rel| state.by_file.contains_key(rel.as_str()));
            removals.sort();
            removals.dedup();
            candidates.retain(|rel| match state.by_file.get(rel.as_str()) {
                Some(entry) => file_mtime_nanos(&self.root.join(rel))
                    .is_some_and(|now| now != entry.mtime_nanos),
                None => true,
            });
        }

        if candidates.is_empty() && removals.is_empty() {
            return 0;
        }

        let attempted = candidates.clone();
        let parsed = parse_many(&self.root, candidates);
        let parsed_set: HashSet<&str> = parsed.iter().map(|(rel, _)| rel.as_str()).collect();
        let unparsed_candidates: Vec<String> = attempted
            .into_iter()
            .filter(|rel| !parsed_set.contains(rel.as_str()))
            .collect();

        let mut touched = parsed.len() + removals.len();

        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        for rel in removals {
            remove_entry(&mut state, &rel);
        }
        for rel in unparsed_candidates {
            if state.by_file.contains_key(rel.as_str()) {
                remove_entry(&mut state, &rel);
                touched += 1;
            }
        }
        for (rel, entry) in parsed {
            remove_entry(&mut state, &rel);
            index_entry(&mut state, rel, entry);
        }
        touched
    }

    /// 查 `symbol` 的定义点，最佳候选在前：同文件 → 同目录 → 仓库其它位置。
    ///
    /// 同文件优先不是审美问题：重名符号（`new`、`default`、`Config`）
    /// 遍地都是，把当前文件的定义排在最前，用户按 F12 才不会被弹到
    /// 另一个模块去。
    pub fn goto_definition(&self, symbol: &str, current_file: Option<&str>) -> Vec<SymbolLocation> {
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        let Some(refs) = state.defs_by_name.get(symbol) else {
            return Vec::new();
        };
        let current = current_file.map(|f| f.replace('\\', "/"));
        let current_dir = current.as_deref().and_then(|f| Path::new(f).parent());

        let mut results: Vec<SymbolLocation> = refs
            .iter()
            .filter_map(|r| {
                state
                    .by_file
                    .get(&r.file)
                    .and_then(|entry| entry.symbols.get(r.index as usize))
                    .cloned()
            })
            .collect();
        results.sort_by(|a, b| {
            rank(a, current.as_deref(), current_dir)
                .cmp(&rank(b, current.as_deref(), current_dir))
                .then_with(|| a.file_path.cmp(&b.file_path))
                .then_with(|| a.line.cmp(&b.line))
                .then_with(|| a.col_utf16.cmp(&b.col_utf16))
        });
        results
    }

    /// 单个文件的定义列表，按位置排序，供大纲视图使用。
    pub fn file_outline(&self, rel_file: &str) -> Vec<SymbolLocation> {
        let key = rel_file.replace('\\', "/");
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = state.by_file.get(key.as_str()) else {
            return Vec::new();
        };
        let mut symbols: Vec<SymbolLocation> = entry
            .symbols
            .iter()
            .filter(|s| s.is_definition)
            .cloned()
            .collect();
        symbols.sort_by(|a, b| {
            a.line
                .cmp(&b.line)
                .then_with(|| a.col_utf16.cmp(&b.col_utf16))
        });
        symbols
    }
}

fn rank(location: &SymbolLocation, current: Option<&str>, current_dir: Option<&Path>) -> u8 {
    if current == Some(location.file_path.as_str()) {
        return 0;
    }
    if current_dir.is_some() && Path::new(&location.file_path).parent() == current_dir {
        return 1;
    }
    2
}

fn index_entry(state: &mut IndexState, rel_path: String, entry: FileEntry) {
    let file: Arc<str> = Arc::from(rel_path.as_str());
    for (index, symbol) in entry.symbols.iter().enumerate() {
        if symbol.is_definition {
            state
                .defs_by_name
                .entry(symbol.name.clone())
                .or_default()
                .push(DefRef {
                    file: Arc::clone(&file),
                    index: index as u32,
                });
        }
    }
    state.by_file.insert(file, entry);
}

fn remove_entry(state: &mut IndexState, rel_path: &str) {
    let Some(previous) = state.by_file.remove(rel_path) else {
        return;
    };
    // 同一名字可能在该文件里定义多次，去重后再清理倒排表。
    let names: HashSet<&str> = previous
        .symbols
        .iter()
        .filter(|s| s.is_definition)
        .map(|s| s.name.as_str())
        .collect();
    for name in names {
        if let Some(list) = state.defs_by_name.get_mut(name) {
            list.retain(|def_ref| &*def_ref.file != rel_path);
            if list.is_empty() {
                state.defs_by_name.remove(name);
            }
        }
    }
}

/// 有限线程池并行解析。每个 worker 各自持一个 `TagsContext`，
/// 避免每文件重建 parser 与 query cursor。
fn parse_many(root: &Path, files: Vec<String>) -> Vec<(String, FileEntry)> {
    if files.is_empty() {
        return Vec::new();
    }
    let workers = std::thread::available_parallelism()
        .map(|v| v.get())
        .unwrap_or(4)
        .clamp(1, MAX_PARSE_THREADS)
        .min(files.len());

    if workers == 1 {
        let mut ctx = TagsContext::new();
        return files
            .into_iter()
            .filter_map(|rel| parse_file(&mut ctx, root, &rel))
            .collect();
    }

    let next = AtomicUsize::new(0);
    let collected: Mutex<Vec<(String, FileEntry)>> = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let mut ctx = TagsContext::new();
                let mut local = Vec::new();
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(rel) = files.get(i) else { break };
                    if let Some(parsed) = parse_file(&mut ctx, root, rel) {
                        local.push(parsed);
                    }
                }
                if !local.is_empty() {
                    collected
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .extend(local);
                }
            });
        }
    });
    collected.into_inner().unwrap_or_else(|e| e.into_inner())
}

fn parse_file(ctx: &mut TagsContext, root: &Path, rel_path: &str) -> Option<(String, FileEntry)> {
    let lang = Lang::from_path(rel_path)?;
    let config = tags_configs().get(&lang)?;
    let absolute = root.join(rel_path);
    let metadata = std::fs::metadata(&absolute).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_INDEX_FILE_BYTES {
        return None;
    }
    let bytes = std::fs::read(&absolute).ok()?;
    // 前 8KB 有 NUL 就当二进制：minified bundle 之类的文件解析起来
    // 极慢且没有跳转价值。
    if bytes.iter().take(8192).any(|b| *b == 0) {
        return None;
    }
    let source = String::from_utf8(bytes).ok()?;

    let (tags, _) = ctx.generate_tags(config, source.as_bytes(), None).ok()?;

    let mut symbols = Vec::new();
    for tag in tags.flatten() {
        // 引用点不是定义，进表只会让倒排表膨胀。
        if !tag.is_definition {
            continue;
        }
        let Some(name) = source.get(tag.name_range.clone()) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let preview = source
            .get(tag.line_range.clone())
            .and_then(|l| l.lines().next())
            .map(|l| l.trim())
            .unwrap_or("")
            .chars()
            .take(MAX_PREVIEW_CHARS)
            .collect::<String>();

        symbols.push(SymbolLocation {
            file_path: rel_path.replace('\\', "/"),
            name: name.to_string(),
            kind: config.syntax_type_name(tag.syntax_type_id).to_string(),
            is_definition: true,
            line: tag.span.start.row,
            col_utf16: tag.utf16_column_range.start,
            end_col_utf16: tag.utf16_column_range.end,
            preview,
        });
        if symbols.len() >= MAX_SYMBOLS_PER_FILE {
            break;
        }
    }

    Some((
        rel_path.replace('\\', "/"),
        FileEntry {
            mtime_nanos: file_mtime_nanos(&absolute).unwrap_or(0),
            symbols,
        },
    ))
}

fn file_mtime_nanos(path: &Path) -> Option<u128> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_nanos())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct TempTree {
        path: PathBuf,
    }

    impl TempTree {
        fn new(tag: &str) -> Self {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let path =
                std::env::temp_dir().join(format!("flint_sym_{tag}_{}_{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn write(&self, rel: &str, content: &str) {
            let full = self.path.join(rel);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(full, content).unwrap();
        }

        fn index(&self) -> SymbolIndex {
            SymbolIndex::new(&self.path)
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn names(index: &SymbolIndex, symbol: &str) -> Vec<(String, usize)> {
        index
            .goto_definition(symbol, None)
            .into_iter()
            .map(|l| (l.file_path, l.line))
            .collect()
    }

    #[test]
    fn lang_mapping_covers_supported_and_rejects_highlight_only() {
        assert_eq!(Lang::from_path("a.rs"), Some(Lang::Rust));
        assert_eq!(Lang::from_path("a.ts"), Some(Lang::TypeScript));
        assert_eq!(Lang::from_path("a.tsx"), Some(Lang::Tsx));
        assert_eq!(Lang::from_path("a.jsx"), Some(Lang::JavaScript));
        assert_eq!(Lang::from_path("a.py"), Some(Lang::Python));
        assert_eq!(Lang::from_path("a.pyi"), Some(Lang::Python));
        assert_eq!(Lang::from_path("A.java"), Some(Lang::Java));
        assert_eq!(Lang::from_path("A.swift"), Some(Lang::Swift));

        // 只有 highlights.scm、没有 tags.scm 的语言不进符号索引。
        assert_eq!(Lang::from_path("a.yaml"), None);
        assert_eq!(Lang::from_path("a.sh"), None);
        assert_eq!(Lang::from_path("a.md"), None);
        assert_eq!(Lang::from_path("a.kt"), None);
    }

    #[test]
    fn indexes_rust_definitions() {
        let tree = TempTree::new("rust");
        tree.write(
            "src/lib.rs",
            "pub fn alpha() {}\n\nstruct Beta { x: u8 }\n\nimpl Beta {\n    fn gamma(&self) {}\n}\n",
        );
        let idx = tree.index();
        let n = idx.rebuild_from_files(vec!["src/lib.rs".into()]);
        assert!(n >= 3, "应至少索引 alpha/beta/gamma，实际 {n}");

        assert_eq!(names(&idx, "alpha"), vec![("src/lib.rs".to_string(), 0)]);
        assert_eq!(names(&idx, "Beta"), vec![("src/lib.rs".to_string(), 2)]);
    }

    #[test]
    fn indexes_python_including_class_methods() {
        let tree = TempTree::new("python");
        tree.write(
            "app.py",
            "def top_level():\n    pass\n\n\nclass Service:\n    def handle(self):\n        pass\n",
        );
        let idx = tree.index();
        idx.rebuild_from_files(vec!["app.py".into()]);

        let defs = idx.goto_definition("top_level", None);
        assert_eq!(defs.len(), 1);
        assert_eq!(defs[0].line, 0);

        let method = idx.goto_definition("handle", None);
        assert_eq!(method.len(), 1);
        assert_eq!(method[0].line, 5);
        // PYTHON_EXTRA_TAGS 应把类里定义的 def 标成 method 而不是 function。
        assert_eq!(
            method[0].kind, "method",
            "类方法应被改标为 method，实际 {}",
            method[0].kind
        );
    }

    #[test]
    fn indexes_java_and_swift() {
        let tree = TempTree::new("jvm");
        tree.write(
            "Main.java",
            "package a;\n\npublic class Main {\n    void run() {}\n}\n",
        );
        tree.write("App.swift", "class Controller {\n    func start() {}\n}\n");
        let idx = tree.index();
        idx.rebuild_from_files(vec!["Main.java".into(), "App.swift".into()]);

        assert!(
            !idx.goto_definition("Main", None).is_empty(),
            "Java 类应可索引"
        );
        assert!(
            !idx.goto_definition("Controller", None).is_empty(),
            "Swift 类应可索引"
        );
    }

    /// 只高亮的语法绝不能被当成「支持符号」而进索引——
    /// 那会让 `status()` 虚高，也会让用户以为跳转坏了。
    #[test]
    fn highlight_only_languages_are_excluded_from_index() {
        let tree = TempTree::new("highlight_only");
        tree.write("a.yaml", "key: value\n");
        tree.write("b.sh", "foo() { :; }\n");
        tree.write("c.md", "# Title\n");
        tree.write("ok.rs", "fn real() {}\n");
        let idx = tree.index();
        idx.rebuild_from_files(vec![
            "a.yaml".into(),
            "b.sh".into(),
            "c.md".into(),
            "ok.rs".into(),
        ]);

        let status = idx.status();
        assert_eq!(status.files, 1, "只有 .rs 应进索引，实际 {:?}", status);
    }

    #[test]
    fn same_file_definition_ranks_first() {
        let tree = TempTree::new("rank");
        tree.write("a/first.rs", "pub fn dup() {}\n");
        tree.write("b/second.rs", "pub fn dup() {}\n");
        let idx = tree.index();
        idx.rebuild_from_files(vec!["a/first.rs".into(), "b/second.rs".into()]);

        let from_b = idx.goto_definition("dup", Some("b/second.rs"));
        assert_eq!(from_b.len(), 2);
        assert_eq!(
            from_b[0].file_path, "b/second.rs",
            "当前文件的定义必须排第一"
        );

        // 同目录次之。
        let from_b_other = idx.goto_definition("dup", Some("b/other.rs"));
        assert_eq!(from_b_other[0].file_path, "b/second.rs");
    }

    #[test]
    fn incremental_update_reparses_changed_file_only() {
        let tree = TempTree::new("incremental");
        tree.write("a.rs", "pub fn alpha() {}\n");
        let idx = tree.index();
        idx.rebuild_from_files(vec!["a.rs".into()]);
        assert!(!idx.goto_definition("alpha", None).is_empty());
        assert!(idx.goto_definition("beta", None).is_empty());

        tree.write("a.rs", "pub fn alpha() {}\n\npub fn beta() {}\n");
        // update_files decides reparsing by mtime; under full-suite parallel
        // load the rewrite can land within the recorded mtime granularity and
        // be skipped. Advance the mtime explicitly by 2s so the "file changed"
        // precondition does not depend on scheduling timing.
        let file = tree.path.join("a.rs");
        let mtime = std::fs::metadata(&file).unwrap().modified().unwrap();
        let times =
            std::fs::FileTimes::new().set_modified(mtime + std::time::Duration::from_secs(2));
        std::fs::set_times(&file, times).unwrap();
        let touched = idx.update_files(&["a.rs".into()]);
        assert_eq!(touched, 1);
        assert!(
            !idx.goto_definition("beta", None).is_empty(),
            "增量更新后新符号应可查"
        );
    }

    #[test]
    fn deleted_file_symbols_are_dropped() {
        let tree = TempTree::new("delete");
        tree.write("a.rs", "pub fn only_here() {}\n");
        let idx = tree.index();
        idx.rebuild_from_files(vec!["a.rs".into()]);
        assert!(!idx.goto_definition("only_here", None).is_empty());

        std::fs::remove_file(tree.path.join("a.rs")).unwrap();
        idx.update_files(&["a.rs".into()]);
        assert!(
            idx.goto_definition("only_here", None).is_empty(),
            "删除文件后符号必须消失，否则会跳到不存在的行"
        );
    }

    /// watcher 报的是目录事件；目录删除必须连带清掉它下面所有已索引文件。
    #[test]
    fn directory_deletion_removes_all_nested_symbols() {
        let tree = TempTree::new("deldir");
        tree.write("pkg/a.rs", "pub fn in_pkg_a() {}\n");
        tree.write("pkg/b.rs", "pub fn in_pkg_b() {}\n");
        let idx = tree.index();
        idx.rebuild_from_files(vec!["pkg/a.rs".into(), "pkg/b.rs".into()]);
        assert!(!idx.goto_definition("in_pkg_a", None).is_empty());

        std::fs::remove_dir_all(tree.path.join("pkg")).unwrap();
        idx.update_files(&["pkg".into()]);
        assert!(idx.goto_definition("in_pkg_a", None).is_empty());
        assert!(idx.goto_definition("in_pkg_b", None).is_empty());
    }

    #[test]
    fn zero_byte_files_and_binaries_are_skipped_not_fatal() {
        let tree = TempTree::new("binary");
        tree.write("empty.rs", "");
        std::fs::write(tree.path.join("bin.rs"), b"\x00\x01\x02fn x(){}").unwrap();
        tree.write("ok.rs", "pub fn ok() {}\n");
        let idx = tree.index();
        idx.rebuild_from_files(vec!["empty.rs".into(), "bin.rs".into(), "ok.rs".into()]);

        assert!(!idx.goto_definition("ok", None).is_empty());
        // 二进制文件被跳过，但整个构建不该失败。
        assert_eq!(idx.status().files, 2, "empty.rs 与 ok.rs 计入，bin.rs 跳过");
    }

    #[test]
    fn file_outline_is_position_ordered_definitions_only() {
        let tree = TempTree::new("outline");
        tree.write(
            "m.rs",
            "pub struct First;\n\npub fn second() {}\n\npub enum Third { A }\n",
        );
        let idx = tree.index();
        idx.rebuild_from_files(vec!["m.rs".into()]);

        let outline = idx.file_outline("m.rs");
        let lines: Vec<usize> = outline.iter().map(|s| s.line).collect();
        let mut sorted = lines.clone();
        sorted.sort_unstable();
        assert_eq!(lines, sorted, "大纲必须按行号升序");
        assert!(outline.iter().all(|s| s.is_definition));
        assert!(outline.len() >= 3);
    }

    #[test]
    fn unknown_symbol_returns_empty() {
        let tree = TempTree::new("unknown");
        tree.write("a.rs", "pub fn known() {}\n");
        let idx = tree.index();
        idx.rebuild_from_files(vec!["a.rs".into()]);
        assert!(idx
            .goto_definition("does_not_exist_anywhere", None)
            .is_empty());
    }

    /// mtime 未变的重复事件应被忽略，否则一次保存要重解析好几遍。
    #[test]
    fn unchanged_mtime_is_not_reparsed() {
        let tree = TempTree::new("mtime");
        tree.write("a.rs", "pub fn alpha() {}\n");
        let idx = tree.index();
        idx.rebuild_from_files(vec!["a.rs".into()]);

        let touched = idx.update_files(&["a.rs".into()]);
        assert_eq!(touched, 0, "mtime 未变不该重解析");
    }

    /// `.git/` 内部路径永远不含源码符号，必须被跳过。
    #[test]
    fn git_internal_paths_are_ignored() {
        let tree = TempTree::new("gitpaths");
        tree.write("a.rs", "pub fn alpha() {}\n");
        let idx = tree.index();
        idx.rebuild_from_files(vec!["a.rs".into()]);
        assert_eq!(idx.update_files(&[".git/HEAD".into(), ".git".into()]), 0);
    }

    #[test]
    fn existing_directory_event_preserves_present_files_and_drops_deleted_ones() {
        let tree = TempTree::new("existing_dir_event");
        tree.write("src/a.rs", "pub fn keep_a() {}\n");
        tree.write("src/b.rs", "pub fn drop_b() {}\n");
        let idx = tree.index();
        idx.rebuild_from_files(vec!["src/a.rs".into(), "src/b.rs".into()]);

        // Directory still exists and no files deleted -> symbols stay intact.
        assert_eq!(idx.update_files(&["src".into()]), 0);
        assert!(!idx.goto_definition("keep_a", None).is_empty());
        assert!(!idx.goto_definition("drop_b", None).is_empty());

        // Delete only src/b.rs and report directory event "src" -> only drop_b removed.
        std::fs::remove_file(tree.path.join("src/b.rs")).unwrap();
        idx.update_files(&["src".into()]);
        assert!(!idx.goto_definition("keep_a", None).is_empty());
        assert!(idx.goto_definition("drop_b", None).is_empty());
    }

    #[test]
    fn overwriting_indexed_file_with_binary_removes_stale_symbols() {
        let tree = TempTree::new("become_binary");
        tree.write("src/a.rs", "pub fn old_sym() {}\n");
        let idx = tree.index();
        idx.rebuild_from_files(vec!["src/a.rs".into()]);
        assert!(!idx.goto_definition("old_sym", None).is_empty());

        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(tree.path.join("src/a.rs"), b"\x00\x01\x02not utf8").unwrap();
        idx.update_files(&["src/a.rs".into()]);
        assert!(
            idx.goto_definition("old_sym", None).is_empty(),
            "变成二进制不可解析文件后，旧符号应被清理"
        );
    }
}
