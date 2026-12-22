//! 全局文本搜索模态框（`Cmd/Ctrl+Shift+F`）与底部 Find 工具窗。
//!
//! 形态：居中大模态框，不再整屏盖住编辑器。查询行内嵌大小写 /
//! 全词 / 正则开关，范围与文件掩码、排除 glob 各一行；左侧结果
//! 按文件分组（文件头 + 该文件计数、行号独立列、匹配词高亮），
//! 右侧上下文预览随选中行刷新。Enter 打开文件并把整批结果钉到
//! 底部 Find 工具窗，可逐条遍历；Esc 关闭回编辑器。
//!
//! 取消机制双层：世代号丢弃过期结果，取消令牌真停后台扫描。
//! 输入防抖约 120ms，避免每敲一个字符扫一遍全仓。
//!
//! 匹配语义、文件索引、二进制与超大文件跳过全在内核
//! （`flint_core::search`）；本模块只收输入、投递后台、渲染。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use flint_core::search::{
    expand_replacement, CancelToken, ReplaceItem, SearchEngine, SearchMatch, SearchQuery,
};

use crate::i18n::tr;
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme;
use crate::workbench::dialog_shell as shell;

/// 模态框尺寸。宽度给左右双栏留足，高度容纳约 18 行结果。
pub const MODAL_WIDTH: f32 = 1040.0;
pub const MODAL_HEIGHT: f32 = 620.0;
/// 结果行高（uniform_list 要求固定行高；文件头与匹配行同高）。
const ROW_HEIGHT: f32 = 24.0;
/// 输入防抖。
const DEBOUNCE: Duration = Duration::from_millis(120);
/// 查询历史上限。
pub const HISTORY_LIMIT: usize = 20;
/// 预览上下文行数（匹配行上下各 N 行）。
const PREVIEW_CONTEXT: usize = 6;

/// 搜索模态框事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindInFilesEvent {
    /// Enter / 点击确认：打开该匹配，并把整批结果钉到底部工具窗。
    OpenMatch {
        path: String,
        /// 1-based 行号（内核契约）。
        line_number: usize,
        /// 0-based 字节列偏移（内核契约）。
        column: usize,
        /// 本批全部结果（钉住遍历用）。
        matches: Vec<SearchMatch>,
        /// 当前选中下标。
        active_index: usize,
        /// 查询词（工具窗标题用）。
        query: String,
    },
    /// Esc / 点击遮罩关闭。
    Dismiss,
    /// 替换 Tab 确认：执行勾选条目的替换（调用方走写队列排他区，
    /// 并做脏文件冲突检测；完成后回调 `rerun` 刷新结果）。
    Replace { items: Vec<ReplaceItem> },
}

/// 模态框页签：查找 / 替换。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindTab {
    Search,
    Replace,
}

impl EventEmitter<FindInFilesEvent> for FindInFilesPanel {}

/// 底部 Find 工具窗事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindResultsEvent {
    OpenMatch {
        path: String,
        line_number: usize,
        column: usize,
    },
    Close,
}

impl EventEmitter<FindResultsEvent> for FindResultsPanel {}

/// 一次查询的界面状态。
#[derive(Debug, Default)]
struct SearchState {
    matches: Vec<SearchMatch>,
    truncated: bool,
    files_searched: usize,
    error: Option<String>,
}

/// 左侧列表的一行：文件头或一条匹配。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Row {
    Header { path: String, count: usize },
    Match { index: usize },
}

/// 把匹配结果摊成分组行：文件头后跟该文件全部匹配。
/// 内核结果已按路径排序，分组只需顺序扫描。
pub(crate) fn build_rows(matches: &[SearchMatch]) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut i = 0;
    while i < matches.len() {
        let path = &matches[i].path;
        let mut j = i;
        while j < matches.len() && &matches[j].path == path {
            j += 1;
        }
        rows.push(Row::Header {
            path: path.clone(),
            count: j - i,
        });
        for index in i..j {
            rows.push(Row::Match { index });
        }
        i = j;
    }
    rows
}

/// 匹配下标 → 摊平行下标（滚动定位用）。
fn row_of_match(rows: &[Row], match_index: usize) -> Option<usize> {
    rows.iter()
        .position(|r| matches!(r, Row::Match { index } if *index == match_index))
}

/// 结果行展示窗口：去前导缩进，超长时围绕匹配截断保留上下文。
///
/// 返回 `(展示文本, 高亮起始字符, 高亮字符长)`。截断处以 `…`
/// 标记；高亮区间始终完整落在展示文本内。
pub fn display_window(
    line: &str,
    column_bytes: usize,
    match_byte_len: usize,
    max_chars: usize,
) -> (String, usize, usize) {
    let chars: Vec<char> = line.chars().collect();
    // 字节列 → 字符列。
    let col_chars = line
        .get(..column_bytes.min(line.len()))
        .map(|s| s.chars().count())
        .unwrap_or(0);
    let match_chars = line
        .get(column_bytes..(column_bytes + match_byte_len).min(line.len()))
        .map(|s| s.chars().count())
        .unwrap_or(0);
    // 去前导缩进，但不能越过匹配起点。
    let indent = chars
        .iter()
        .take_while(|c| **c == ' ' || **c == '\t')
        .count()
        .min(col_chars);
    let start0 = indent;
    let end0 = chars.len();
    if end0 - start0 <= max_chars {
        return (
            chars[start0..end0].iter().collect(),
            col_chars - start0,
            match_chars,
        );
    }
    // 超长：以匹配为中心开窗，前后各留上下文。
    let context = max_chars.saturating_sub(match_chars) / 2;
    let mut start = col_chars.saturating_sub(context).max(start0);
    let mut end = (start + max_chars).min(end0);
    if end - start < max_chars {
        start = end.saturating_sub(max_chars).max(start0);
    }
    if end < col_chars + match_chars {
        end = (col_chars + match_chars).min(end0);
    }
    let mut text = String::new();
    let mut hl_start = col_chars - start;
    if start > start0 {
        text.push('…');
        hl_start += 1;
    }
    text.extend(&chars[start..end]);
    if end < end0 {
        text.push('…');
    }
    (text, hl_start, match_chars)
}

/// 解析文件掩码输入：逗号 / 空格分隔的 token。
/// `*.rs` 与裸 `rs` 走后缀过滤；含 `/` 或 `*` 的其余 token
/// 走包含 glob。返回 `(ext_filters, include_globs)`。
pub fn parse_mask(input: &str) -> (Vec<String>, Vec<String>) {
    let mut exts = Vec::new();
    let mut globs = Vec::new();
    for token in input.split([',', ' ', ';']).filter(|t| !t.is_empty()) {
        if let Some(ext) = token.strip_prefix("*.") {
            if !ext.contains(['*', '/', '?']) {
                exts.push(ext.to_string());
                continue;
            }
        }
        if token.contains(['/', '*', '?']) {
            globs.push(token.to_string());
        } else {
            exts.push(token.trim_start_matches('.').to_string());
        }
    }
    (exts, globs)
}

/// 解析排除输入：裸目录名展开为 `**/<name>/**`，
/// 其余按 glob 原样使用。
pub fn parse_exclude(input: &str) -> Vec<String> {
    input
        .split([',', ' ', ';'])
        .filter(|t| !t.is_empty())
        .map(|token| {
            if token.contains(['/', '*', '?', '.']) {
                token.to_string()
            } else {
                format!("**/{token}/**")
            }
        })
        .collect()
}

/// 查询历史：去重、最新在前、上限 [`HISTORY_LIMIT`]。
pub fn push_history(history: &mut Vec<String>, query: &str) {
    let query = query.trim();
    if query.is_empty() {
        return;
    }
    history.retain(|h| h != query);
    history.insert(0, query.to_string());
    history.truncate(HISTORY_LIMIT);
}

fn history_path() -> PathBuf {
    crate::ui_kit::app_data_dir().join("search-history.json")
}

/// 读回的历史做规范化：去空白、去空、去重（保最新序）、截上限。
/// 手改或旧版本写坏的文件不能把脏数据带进下拉。
pub fn normalize_history(raw: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for entry in raw {
        let entry = entry.trim().to_string();
        if entry.is_empty() || out.contains(&entry) {
            continue;
        }
        out.push(entry);
        if out.len() >= HISTORY_LIMIT {
            break;
        }
    }
    out
}

fn load_history_from(path: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let raw: Vec<String> = serde_json::from_str(&text).unwrap_or_default();
    normalize_history(raw)
}

fn load_history() -> Vec<String> {
    load_history_from(&history_path())
}

/// 原子写：先写同目录临时文件再 rename，崩溃/断电不留半截 JSON。
fn save_history_to(path: &Path, history: &[String]) {
    let Ok(text) = serde_json::to_string(history) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn save_history(history: &[String]) {
    save_history_to(&history_path(), history);
}

/// 全局搜索模态框。
pub struct FindInFilesPanel {
    root: Option<PathBuf>,
    engine: Option<Arc<SearchEngine>>,
    cancel: Option<CancelToken>,
    generation: u64,

    pub open: bool,
    tab: FindTab,
    query: String,
    replacement: String,
    /// 替换 Tab 逐条勾选（与 matches 等长，新结果默认全选）。
    checked: Vec<bool>,
    mask: String,
    exclude: String,
    case_sensitive: bool,
    whole_word: bool,
    is_regex: bool,
    state: SearchState,
    rows: Vec<Row>,
    /// 当前选中的匹配下标。
    active: usize,
    searching: bool,
    history: Vec<String>,
    history_open: bool,
    /// 右侧上下文预览。
    preview: Option<Preview>,
    preview_generation: u64,

    focus: FocusHandle,
    input: Option<Entity<InputState>>,
    replace_input: Option<Entity<InputState>>,
    mask_input: Option<Entity<InputState>>,
    exclude_input: Option<Entity<InputState>>,
    overlay_focus: OverlayFocus,
    scroll_handle: UniformListScrollHandle,
}

impl FindInFilesPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            root: None,
            engine: None,
            cancel: None,
            generation: 0,
            open: false,
            tab: FindTab::Search,
            query: String::new(),
            replacement: String::new(),
            checked: Vec::new(),
            mask: String::new(),
            exclude: String::new(),
            case_sensitive: false,
            whole_word: false,
            is_regex: false,
            state: SearchState::default(),
            rows: Vec::new(),
            active: 0,
            searching: false,
            history: Vec::new(),
            history_open: false,
            preview: None,
            preview_generation: 0,
            focus: cx.focus_handle(),
            input: None,
            replace_input: None,
            mask_input: None,
            exclude_input: None,
            overlay_focus: OverlayFocus::new(),
            scroll_handle: UniformListScrollHandle::new(),
        }
    }

    pub fn with_window(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("Find in path…", "在路径中查找…"))
        });
        cx.subscribe(&input, |this, state, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                let q = state.read(cx).value().to_string();
                this.query = q;
                this.schedule_search(cx);
            }
        })
        .detach();
        let replace_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                "Replace with… ($1 for regex groups)",
                "替换为…（正则可用 $1）",
            ))
        });
        cx.subscribe(&replace_input, |this, state, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                this.replacement = state.read(cx).value().to_string();
                cx.notify();
            }
        })
        .detach();
        let mask_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("File mask: *.rs, src/**", "文件掩码：*.rs"))
        });
        cx.subscribe(&mask_input, |this, state, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                this.mask = state.read(cx).value().to_string();
                this.schedule_search(cx);
            }
        })
        .detach();
        let exclude_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("Exclude: target, **/*.min.js", "排除：target, .git"))
        });
        cx.subscribe(&exclude_input, |this, state, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                this.exclude = state.read(cx).value().to_string();
                this.schedule_search(cx);
            }
        })
        .detach();

        let mut this = Self::new(cx);
        this.input = Some(input);
        this.replace_input = Some(replace_input);
        this.mask_input = Some(mask_input);
        this.exclude_input = Some(exclude_input);
        this.history = load_history();
        this
    }

    /// 打开模态框：记录焦点、预填选中词（非空时）、聚焦查询框。
    pub fn show_and_focus(
        &mut self,
        prefill: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_tab_and_focus(FindTab::Search, prefill, window, cx);
    }

    /// 打开模态框并定位到指定页签。
    pub fn show_tab_and_focus(
        &mut self,
        tab: FindTab,
        prefill: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlay_focus.capture_from(window, &*cx);
        self.open = true;
        self.tab = tab;
        self.history_open = false;
        if let Some(text) = prefill.filter(|t| !t.trim().is_empty() && !t.contains('\n')) {
            self.query = text.trim().to_string();
            if let Some(input) = self.input.clone() {
                let value = self.query.clone();
                input.update(cx, |state, cx| state.set_value(value, window, cx));
            }
            self.schedule_search(cx);
        } else if !self.query.is_empty() && self.state.matches.is_empty() {
            self.schedule_search(cx);
        }
        self.focus_input(window, cx);
        cx.notify();
    }

    /// 把当前查询词记入历史并持久化（去重、最新在前、上限 20）。
    /// 打开结果、执行替换、关闭模态都走这里：查过就留痕，
    /// 不必非得 Enter 打开一条匹配才算数。
    fn record_history(&mut self) {
        let before = self.history.clone();
        push_history(&mut self.history, &self.query);
        if self.history != before {
            save_history(&self.history);
        }
    }

    pub fn hide(&mut self) {
        self.record_history();
        self.open = false;
        self.history_open = false;
        self.cancel_in_flight();
    }

    pub fn hide_and_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hide();
        self.overlay_focus.restore_to(window, cx);
    }

    pub fn focus_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        if let Some(input) = self.input.clone() {
            input.update(cx, |state, cx| state.focus(window, cx));
        }
        cx.notify();
    }

    /// 切换仓库：丢掉旧引擎与旧结果。
    pub fn attach_repo(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.root == root {
            return;
        }
        self.root = root.clone();
        self.cancel_in_flight();
        self.engine = root.map(|r| Arc::new(SearchEngine::new(r)));
        self.state = SearchState::default();
        self.rows.clear();
        self.checked.clear();
        self.active = 0;
        self.preview = None;
        cx.notify();
    }

    pub fn invalidate_index(&self) {
        if let Some(engine) = &self.engine {
            engine.invalidate_index();
        }
    }

    fn cancel_in_flight(&mut self) {
        if let Some(token) = self.cancel.take() {
            token.cancel();
        }
        self.generation = self.generation.wrapping_add(1);
        self.searching = false;
    }

    /// 防抖调度：120ms 内连续输入只跑最后一次。
    fn schedule_search(&mut self, cx: &mut Context<Self>) {
        self.cancel_in_flight();
        self.active = 0;
        if self.query.trim().is_empty() {
            self.state = SearchState::default();
            self.rows.clear();
            self.checked.clear();
            self.preview = None;
            cx.notify();
            return;
        }
        let generation = self.generation;
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            executor.timer(DEBOUNCE).await;
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation && this.open {
                    this.run_search(cx);
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.engine.clone() else {
            self.state = SearchState::default();
            self.rows.clear();
            self.checked.clear();
            cx.notify();
            return;
        };
        let token = CancelToken::new();
        let token_for_thread = token.clone();
        self.cancel = Some(token);
        let generation = self.generation;
        let (ext_filters, include_globs) = parse_mask(&self.mask);
        let mut query_obj = SearchQuery::new(self.query.clone());
        query_obj.case_sensitive = self.case_sensitive;
        query_obj.whole_word = self.whole_word;
        query_obj.is_regex = self.is_regex;
        query_obj.ext_filters = ext_filters;
        query_obj.include_globs = include_globs;
        query_obj.exclude_globs = parse_exclude(&self.exclude);
        self.searching = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move { engine.search(&query_obj, &token_for_thread) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.searching = false;
                match outcome {
                    Ok(res) => {
                        this.state = SearchState {
                            matches: res.matches,
                            truncated: res.truncated,
                            files_searched: res.files_searched,
                            error: None,
                        };
                    }
                    Err(e) => {
                        this.state = SearchState {
                            matches: Vec::new(),
                            truncated: false,
                            files_searched: 0,
                            error: Some(crate::state::humanize_error(&e)),
                        };
                    }
                }
                this.rows = build_rows(&this.state.matches);
                this.checked = vec![true; this.state.matches.len()];
                if this.active >= this.state.matches.len() {
                    this.active = 0;
                }
                this.load_preview(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle(&mut self, which: Toggle, cx: &mut Context<Self>) {
        match which {
            Toggle::Case => self.case_sensitive = !self.case_sensitive,
            Toggle::WholeWord => self.whole_word = !self.whole_word,
            Toggle::Regex => self.is_regex = !self.is_regex,
        }
        self.schedule_search(cx);
    }

    pub fn matches(&self) -> &[SearchMatch] {
        &self.state.matches
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// 移动选中（步长可为 PageUp/PageDown 的整页）。
    pub fn move_by(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.state.matches.len();
        if len == 0 {
            return;
        }
        let next = (self.active as isize + delta).rem_euclid(len as isize);
        self.set_active(next as usize, cx);
    }

    fn set_active(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.state.matches.len() || index == self.active {
            if index < self.state.matches.len() {
                self.active = index;
            }
            return;
        }
        self.active = index;
        if let Some(row) = row_of_match(&self.rows, index) {
            self.scroll_handle
                .scroll_to_item(row, ScrollStrategy::Nearest);
        }
        self.load_preview(cx);
        cx.notify();
    }

    /// 后台加载选中匹配的上下文预览。
    fn load_preview(&mut self, cx: &mut Context<Self>) {
        let Some(m) = self.state.matches.get(self.active).cloned() else {
            self.preview = None;
            return;
        };
        let Some(root) = self.root.clone() else {
            return;
        };
        self.preview_generation = self.preview_generation.wrapping_add(1);
        let generation = self.preview_generation;
        let path = resolve_match_path(&root, &m.path);
        let display_path = m.path.clone();
        let line_number = m.line_number;
        cx.spawn(async move |this, cx| {
            let lines = cx
                .background_executor()
                .spawn(async move { read_context(&path, line_number, PREVIEW_CONTEXT) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.preview_generation != generation {
                    return;
                }
                this.preview = Some(Preview {
                    path: display_path,
                    lines,
                    match_line: line_number,
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// Enter 确认：记录历史并发出打开事件（调用方关模态、钉结果）。
    fn accept(&mut self, cx: &mut Context<Self>) {
        let Some(m) = self.state.matches.get(self.active).cloned() else {
            return;
        };
        self.record_history();
        cx.emit(FindInFilesEvent::OpenMatch {
            path: m.path,
            line_number: m.line_number,
            column: m.column,
            matches: self.state.matches.clone(),
            active_index: self.active,
            query: self.query.clone(),
        });
    }

    /// 当前查询对象（替换展开捕获组用）。
    fn query_object(&self) -> SearchQuery {
        let mut q = SearchQuery::new(self.query.clone());
        q.case_sensitive = self.case_sensitive;
        q.whole_word = self.whole_word;
        q.is_regex = self.is_regex;
        q
    }

    /// 一条匹配的替换后行文本（预览用）：原文行把匹配段换成展开文本。
    fn replaced_line(&self, m: &SearchMatch) -> String {
        let expanded = expand_replacement(&self.query_object(), m, &self.replacement)
            .unwrap_or_else(|_| self.replacement.clone());
        let start = m.column.min(m.line_text.len());
        let end = (m.column + m.match_byte_length).min(m.line_text.len());
        if !m.line_text.is_char_boundary(start) || !m.line_text.is_char_boundary(end) {
            return m.line_text.clone();
        }
        format!(
            "{}{}{}",
            &m.line_text[..start],
            expanded,
            &m.line_text[end..]
        )
    }

    fn checked_count(&self) -> usize {
        self.checked.iter().filter(|c| **c).count()
    }

    /// 发出替换请求：只含勾选条目，expected 取搜索时原文段。
    fn emit_replace(&mut self, cx: &mut Context<Self>) {
        let query = self.query_object();
        let mut items = Vec::new();
        for (i, m) in self.state.matches.iter().enumerate() {
            if !self.checked.get(i).copied().unwrap_or(false) {
                continue;
            }
            let start = m.column.min(m.line_text.len());
            let end = (m.column + m.match_byte_length).min(m.line_text.len());
            if !m.line_text.is_char_boundary(start) || !m.line_text.is_char_boundary(end) {
                continue;
            }
            let replacement = expand_replacement(&query, m, &self.replacement)
                .unwrap_or_else(|_| self.replacement.clone());
            items.push(ReplaceItem {
                path: m.path.clone(),
                line_number: m.line_number,
                column: m.column,
                match_byte_length: m.match_byte_length,
                expected: m.line_text[start..end].to_string(),
                replacement,
            });
        }
        if items.is_empty() {
            return;
        }
        self.record_history();
        cx.emit(FindInFilesEvent::Replace { items });
    }

    /// 替换写回完成后刷新结果（已替换条目自然消失）。
    pub fn rerun(&mut self, cx: &mut Context<Self>) {
        self.schedule_search(cx);
    }

    fn summary(&self) -> String {
        if self.engine.is_none() {
            return tr("No repository open", "未打开仓库，无法搜索").to_string();
        }
        if self.searching {
            return tr("Searching…", "搜索中…").to_string();
        }
        if let Some(err) = &self.state.error {
            return err.clone();
        }
        if self.query.trim().is_empty() {
            return tr("Type a query to search", "输入查询词开始搜索").to_string();
        }
        let files = self
            .rows
            .iter()
            .filter(|r| matches!(r, Row::Header { .. }))
            .count();
        if self.state.matches.is_empty() {
            return if crate::i18n::is_zh() {
                format!("无匹配（已扫描 {} 个文件）", self.state.files_searched)
            } else {
                format!("No matches ({} files scanned)", self.state.files_searched)
            };
        }
        // 截断口径明示：只显示前 N 条、总数更多。
        if self.state.truncated {
            if crate::i18n::is_zh() {
                format!(
                    "仅显示前 {} 个匹配 · {} 个文件（共更多，缩小查询词）",
                    self.state.matches.len(),
                    files
                )
            } else {
                format!(
                    "Showing first {} matches · {} files (more exist; narrow the query)",
                    self.state.matches.len(),
                    files
                )
            }
        } else if crate::i18n::is_zh() {
            format!("{} 个匹配 · {} 个文件", self.state.matches.len(), files)
        } else {
            format!("{} matches · {} files", self.state.matches.len(), files)
        }
    }
}

/// 右侧上下文预览数据。
struct Preview {
    path: String,
    lines: Vec<(usize, String)>,
    match_line: usize,
}

#[derive(Clone, Copy)]
enum Toggle {
    Case,
    WholeWord,
    Regex,
}

/// 读文件在匹配行附近的上下文（后台线程调用）。
fn read_context(path: &Path, line_number: usize, context: usize) -> Vec<(usize, String)> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let start = line_number.saturating_sub(context + 1);
    text.lines()
        .enumerate()
        .skip(start)
        .take(context * 2 + 1)
        .map(|(i, line)| (i + 1, line.trim_end().to_string()))
        .collect()
}

impl Focusable for FindInFilesPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// 高亮行：前缀 / 匹配 / 后缀三段，匹配段用强调底色。
fn highlighted_line(
    text: &str,
    hl_start: usize,
    hl_len: usize,
    colors: &theme::FlintEditColors,
    mono: &'static str,
) -> Div {
    let chars: Vec<char> = text.chars().collect();
    let hl_end = (hl_start + hl_len).min(chars.len());
    let before: String = chars[..hl_start.min(chars.len())].iter().collect();
    let hit: String = chars[hl_start.min(chars.len())..hl_end].iter().collect();
    let after: String = chars[hl_end..].iter().collect();
    div()
        .flex()
        .flex_row()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .font_family(mono)
        .text_size(px(theme::editor_font_size_sm()))
        .child(
            div()
                .text_color(colors.text_secondary)
                .child(SharedString::from(before)),
        )
        .child(
            div()
                .rounded(px(2.))
                .bg(colors.diff_hunk_bg)
                .text_color(colors.text)
                .child(SharedString::from(hit)),
        )
        .child(
            div()
                .text_color(colors.text_secondary)
                .child(SharedString::from(after)),
        )
}

impl Render for FindInFilesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);
        if !self.open {
            return div().into_any_element();
        }
        let mono = theme::mono_font_family(cx);

        let toggle_btn = |label: &'static str,
                          active: bool,
                          id: &'static str,
                          which: Toggle,
                          colors: &theme::FlintEditColors,
                          cx: &mut Context<Self>| {
            FlintButton::new(label)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
                .active(active)
                .render(colors)
                .id(id)
                .on_click(cx.listener(move |this, _, _, cx| this.toggle(which, cx)))
        };

        // 页签行：查找 / 替换。
        let tab_btn = |label: &'static str,
                       tab: FindTab,
                       id: &'static str,
                       colors: &theme::FlintEditColors,
                       cx: &mut Context<Self>| {
            FlintButton::new(label)
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
                .active(self.tab == tab)
                .render(colors)
                .id(id)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.tab = tab;
                    cx.notify();
                }))
        };
        let tabs_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .child(tab_btn(
                tr("Find", "查找"),
                FindTab::Search,
                "fif-tab-search",
                &colors,
                cx,
            ))
            .child(tab_btn(
                tr("Replace", "替换"),
                FindTab::Replace,
                "fif-tab-replace",
                &colors,
                cx,
            ));

        // 替换行（仅替换页签）：替换文本 + 全选/全不选 + 执行。
        let replace_row = (self.tab == FindTab::Replace).then(|| {
            let mut row = div().flex().flex_row().items_center().gap_2();
            if let Some(input) = &self.replace_input {
                row = row.child(div().flex_1().min_w_0().child(Input::new(input)));
            }
            row.child(
                FlintButton::new(tr("Select all", "全选"))
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Sm)
                    .render(&colors)
                    .id("fif-check-all")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.checked.iter_mut().for_each(|c| *c = true);
                        cx.notify();
                    })),
            )
            .child(
                FlintButton::new(tr("Select none", "全不选"))
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Sm)
                    .render(&colors)
                    .id("fif-check-none")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.checked.iter_mut().for_each(|c| *c = false);
                        cx.notify();
                    })),
            )
            .child(
                FlintButton::new(SharedString::from(if crate::i18n::is_zh() {
                    format!("替换已选 {} 条", self.checked_count())
                } else {
                    format!("Replace {} selected", self.checked_count())
                }))
                .variant(ButtonVariant::Primary)
                .size(ButtonSize::Sm)
                .render(&colors)
                .id("fif-replace-selected")
                .on_click(cx.listener(|this, _, _, cx| this.emit_replace(cx))),
            )
        });

        // 查询行：输入框内嵌开关组。
        // 输入框自带边框与焦点环，外层只排开关组，不再套第二层框。
        let mut query_row = div().flex().flex_row().items_center().gap_1();
        if let Some(input) = &self.input {
            query_row = query_row.child(div().flex_1().min_w_0().child(Input::new(input)));
        }
        query_row = query_row
            .child(
                FlintButton::new(tr("History", "历史"))
                    .icon(if self.history_open {
                        FlintIconName::ChevronUp
                    } else {
                        FlintIconName::ChevronDown
                    })
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Sm)
                    .active(self.history_open)
                    .render(&colors)
                    .id("fif-history-toggle")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.history_open = !this.history_open;
                        cx.notify();
                    })),
            )
            .child(toggle_btn(
                "Aa",
                self.case_sensitive,
                "fif-case",
                Toggle::Case,
                &colors,
                cx,
            ))
            .child(toggle_btn(
                tr("Whole word", "全词"),
                self.whole_word,
                "fif-whole",
                Toggle::WholeWord,
                &colors,
                cx,
            ))
            .child(toggle_btn(
                ".*",
                self.is_regex,
                "fif-regex",
                Toggle::Regex,
                &colors,
                cx,
            ));

        // 范围 / 掩码 / 排除 / 历史行。
        let mut scope_row = div().flex().flex_row().items_center().gap_2();
        scope_row = scope_row.child(
            div()
                .px_2()
                .py_1()
                .rounded(px(theme::RADIUS_MD))
                .bg(colors.chrome_bg)
                .text_size(px(theme::ui_font_size_xs()))
                .text_color(colors.text_muted)
                .child(SharedString::from(if crate::i18n::is_zh() {
                    "范围：项目".to_string()
                } else {
                    "Scope: Project".to_string()
                })),
        );
        if let Some(input) = &self.mask_input {
            scope_row = scope_row.child(div().flex_1().min_w_0().child(Input::new(input)));
        }
        if let Some(input) = &self.exclude_input {
            scope_row = scope_row.child(div().flex_1().min_w_0().child(Input::new(input)));
        }

        let history_list = self.history_open.then(|| {
            let mut list = div()
                .id("fif-history-list")
                .flex()
                .flex_col()
                .max_h(px(200.))
                .overflow_y_scroll()
                .rounded(px(theme::RADIUS_MD))
                .border_1()
                .border_color(colors.border_hairline)
                .bg(colors.surface_overlay)
                .p_1();
            if self.history.is_empty() {
                list = list.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_size(px(theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(tr("No search history", "暂无搜索历史")),
                );
            }
            let has_history = !self.history.is_empty();
            for (i, entry) in self.history.clone().into_iter().enumerate() {
                let value = entry.clone();
                list = list.child(
                    div()
                        .id(ElementId::Name(SharedString::from(format!("fif-hist-{i}"))))
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .px_2()
                        .py_1()
                        .rounded(px(theme::RADIUS_MD))
                        .cursor_pointer()
                        .text_size(px(theme::ui_font_size()))
                        .text_color(colors.text)
                        .hover(|s| s.bg(colors.surface_hover))
                        .active(|s| s.bg(colors.surface_active))
                        .child(SharedString::from(entry))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.history_open = false;
                            this.query = value.clone();
                            this.record_history();
                            if let Some(input) = this.input.clone() {
                                let v = value.clone();
                                input.update(cx, |state, cx| state.set_value(v, window, cx));
                            }
                            this.schedule_search(cx);
                            this.focus_input(window, cx);
                        })),
                );
            }
            if has_history {
                list = list.child(
                    div()
                        .id("fif-history-clear")
                        .px_2()
                        .py_1()
                        .rounded(px(theme::RADIUS_MD))
                        .cursor_pointer()
                        .text_size(px(theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .hover(|s| s.bg(colors.surface_hover))
                        .child(tr("Clear history", "清空历史"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.history.clear();
                            this.history_open = false;
                            save_history(&this.history);
                            cx.notify();
                        })),
                );
            }
            list
        });

        // 左侧分组结果（虚拟列表）。
        let row_count = self.rows.len();
        let list = uniform_list(
            "fif-rows",
            row_count,
            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                let colors = theme::colors(cx);
                let mono = theme::mono_font_family(cx);
                let mut out = Vec::with_capacity(range.len());
                for row_idx in range {
                    let Some(row) = this.rows.get(row_idx) else {
                        continue;
                    };
                    out.push(match row {
                        Row::Header { path, count } => div()
                            .id(ElementId::Name(SharedString::from(format!(
                                "fif-head-{row_idx}"
                            ))))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .h(px(ROW_HEIGHT))
                            .px_2()
                            .text_size(px(theme::ui_font_size_xs()))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(colors.text)
                                    .child(SharedString::from(path.clone())),
                            )
                            .child(
                                div()
                                    .text_color(colors.text_muted)
                                    .child(SharedString::from(format!("({count})"))),
                            )
                            .into_any_element(),
                        Row::Match { index } => {
                            let index = *index;
                            let Some(m) = this.state.matches.get(index) else {
                                continue;
                            };
                            let is_active = index == this.active;
                            let (text, hl_start, hl_len) =
                                display_window(&m.line_text, m.column, m.match_byte_length, 90);
                            let checked = this.checked.get(index).copied().unwrap_or(false);
                            let in_replace = this.tab == FindTab::Replace;
                            div()
                                .id(ElementId::Name(SharedString::from(format!(
                                    "fif-row-{index}"
                                ))))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .h(px(ROW_HEIGHT))
                                .mx_1()
                                .px_2()
                                .rounded(px(theme::RADIUS_MD))
                                .cursor_pointer()
                                .when(is_active, |d| d.bg(colors.selection_bg))
                                .when(!is_active, |d| d.hover(|s| s.bg(colors.surface_hover)))
                                .children(in_replace.then(|| {
                                    div()
                                        .id(ElementId::Name(SharedString::from(format!(
                                            "fif-check-{index}"
                                        ))))
                                        .cursor_pointer()
                                        .child(checkbox_box(checked, &colors))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(slot) = this.checked.get_mut(index) {
                                                *slot = !*slot;
                                            }
                                            cx.stop_propagation();
                                            cx.notify();
                                        }))
                                }))
                                .child(
                                    div()
                                        .w(px(44.))
                                        .flex_shrink_0()
                                        .text_right()
                                        .font_family(mono)
                                        .text_size(px(theme::ui_font_size_xs()))
                                        .text_color(colors.text_muted)
                                        .child(SharedString::from(m.line_number.to_string())),
                                )
                                .child(highlighted_line(&text, hl_start, hl_len, &colors, mono))
                                .on_mouse_move(cx.listener(
                                    move |this, _: &MouseMoveEvent, _, cx| {
                                        if this.active != index {
                                            this.set_active(index, cx);
                                        }
                                    },
                                ))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.active = index;
                                    this.accept(cx);
                                }))
                                .into_any_element()
                        }
                    });
                }
                out
            }),
        )
        .track_scroll(&self.scroll_handle)
        .size_full();

        let left = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .rounded(px(theme::RADIUS_MD))
            .border_1()
            .border_color(colors.border_hairline)
            .child(list);

        // 右侧上下文预览。
        let mut preview = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .rounded(px(theme::RADIUS_MD))
            .border_1()
            .border_color(colors.border_hairline)
            .overflow_hidden();
        match &self.preview {
            Some(Preview {
                path,
                lines,
                match_line,
            }) => {
                preview = preview.child(
                    div()
                        .px_3()
                        .py_2()
                        .border_b_1()
                        .border_color(colors.border_hairline)
                        .text_size(px(theme::ui_font_size_xs()))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.text_secondary)
                        .child(SharedString::from(format!("{path}:{match_line}"))),
                );
                let active_match = self.state.matches.get(self.active).cloned();
                let mut body = div().flex().flex_col().py_2().overflow_hidden();
                for (num, text) in lines {
                    let is_match = num == match_line;
                    let content = if is_match {
                        if let Some(m) = &active_match {
                            let (t, hs, hl) =
                                display_window(text, m.column, m.match_byte_length, 110);
                            highlighted_line(&t, hs, hl, &colors, mono).into_any_element()
                        } else {
                            div()
                                .font_family(mono)
                                .text_size(px(theme::editor_font_size_sm()))
                                .text_color(colors.text)
                                .child(SharedString::from(text.clone()))
                                .into_any_element()
                        }
                    } else {
                        div()
                            .min_w_0()
                            .font_family(mono)
                            .text_size(px(theme::editor_font_size_sm()))
                            .text_color(colors.text_secondary)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(SharedString::from(text.clone()))
                            .into_any_element()
                    };
                    body = body.child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_3()
                            .px_3()
                            .py_0p5()
                            .when(is_match, |d| d.bg(colors.selection_bg))
                            .child(
                                div()
                                    .w(px(36.))
                                    .flex_shrink_0()
                                    .text_right()
                                    .font_family(mono)
                                    .text_size(px(theme::ui_font_size_xs()))
                                    .text_color(colors.text_muted)
                                    .child(SharedString::from(num.to_string())),
                            )
                            .child(content),
                    );
                }
                preview = preview.child(body);
                if self.tab == FindTab::Replace {
                    if let Some(m) = &active_match {
                        let after = self.replaced_line(m);
                        preview = preview.child(
                            div()
                                .px_3()
                                .py_2()
                                .border_t_1()
                                .border_color(colors.border_hairline)
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(px(theme::ui_font_size_xs()))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(colors.text_secondary)
                                        .child(tr("After replacement", "替换后")),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .font_family(mono)
                                        .text_size(px(theme::editor_font_size_sm()))
                                        .text_color(colors.text)
                                        .whitespace_nowrap()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .child(SharedString::from(after)),
                                ),
                        );
                    }
                }
            }
            None => {
                preview = preview.child(empty_state(
                    FlintIconName::Search,
                    tr("No preview", "暂无预览"),
                    tr(
                        "Select a match to preview its context.",
                        "选中一条匹配后在此预览上下文。",
                    ),
                    &colors,
                ));
            }
        }

        let summary = self.summary();
        let mut card = shell::card("find-in-files-card", MODAL_WIDTH, cx)
            .h(px(MODAL_HEIGHT))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                match ev.keystroke.key.as_str() {
                    "down" if ev.keystroke.modifiers.alt => {
                        this.history_open = !this.history_open;
                        cx.stop_propagation();
                        cx.notify();
                    }
                    "down" => {
                        this.move_by(1, cx);
                        cx.stop_propagation();
                    }
                    "up" => {
                        this.move_by(-1, cx);
                        cx.stop_propagation();
                    }
                    "pagedown" => {
                        this.move_by(15, cx);
                        cx.stop_propagation();
                    }
                    "pageup" => {
                        this.move_by(-15, cx);
                        cx.stop_propagation();
                    }
                    "enter" => {
                        this.accept(cx);
                        cx.stop_propagation();
                    }
                    "escape" => {
                        cx.stop_propagation();
                        if this.history_open {
                            this.history_open = false;
                            cx.notify();
                        } else {
                            this.hide_and_restore(window, cx);
                            cx.emit(FindInFilesEvent::Dismiss);
                            cx.notify();
                        }
                    }
                    _ => {}
                }
            }))
            .child(shell::header(
                tr("Find in Path", "在路径中查找"),
                tr(
                    "↑↓ select · Enter open · Alt+↓ history · Esc close",
                    "↑↓ 选择 · Enter 打开 · Alt+↓ 历史 · Esc 关闭",
                ),
                cx,
            ))
            .child(tabs_row)
            .child(query_row)
            .children(replace_row)
            .child(scope_row)
            .children(history_list)
            .child(
                div()
                    .text_size(px(theme::ui_font_size_xs()))
                    .text_color(if self.state.error.is_some() {
                        colors.danger
                    } else {
                        colors.text_muted
                    })
                    .child(SharedString::from(summary)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_3()
                    .flex_1()
                    .min_h_0()
                    .child(left)
                    .child(preview),
            )
            .child(
                div()
                    .text_size(px(theme::ui_font_size_xs()))
                    .text_color(colors.text_muted)
                    .child(if self.tab == FindTab::Replace {
                        tr(
                            "Checked matches are replaced on disk; files with unsaved changes are skipped",
                            "勾选条目写回磁盘；有未保存修改的文件整文件跳过并在结果中说明",
                        )
                    } else {
                        tr(
                            "Enter opens the file and pins results to the Find tool window",
                            "Enter 打开文件，结果保留在底部 Find 工具窗可逐条跳转",
                        )
                    }),
            );
        let _ = window;
        card = card.occlude();
        card.into_any_element()
    }
}

/// 底部 Find 工具窗：钉住的一批搜索结果，可逐条遍历。
pub struct FindResultsPanel {
    pub focus: FocusHandle,
    query: String,
    matches: Vec<SearchMatch>,
    rows: Vec<Row>,
    active: usize,
    scroll_handle: UniformListScrollHandle,
}

impl FindResultsPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            query: String::new(),
            matches: Vec::new(),
            rows: Vec::new(),
            active: 0,
            scroll_handle: UniformListScrollHandle::new(),
        }
    }

    pub fn pin(
        &mut self,
        query: String,
        matches: Vec<SearchMatch>,
        active: usize,
        cx: &mut Context<Self>,
    ) {
        self.query = query;
        self.rows = build_rows(&matches);
        self.matches = matches;
        self.active = active.min(self.matches.len().saturating_sub(1));
        cx.notify();
    }

    pub fn is_empty(&self) -> bool {
        self.matches.is_empty()
    }

    /// 下一个 / 上一个匹配（回绕），返回要打开的匹配。
    pub fn step(&mut self, delta: isize, cx: &mut Context<Self>) -> Option<SearchMatch> {
        if self.matches.is_empty() {
            return None;
        }
        let len = self.matches.len() as isize;
        self.active = (self.active as isize + delta).rem_euclid(len) as usize;
        if let Some(row) = row_of_match(&self.rows, self.active) {
            self.scroll_handle
                .scroll_to_item(row, ScrollStrategy::Nearest);
        }
        cx.notify();
        self.matches.get(self.active).cloned()
    }

    fn emit_open(&self, m: &SearchMatch, cx: &mut Context<Self>) {
        cx.emit(FindResultsEvent::OpenMatch {
            path: m.path.clone(),
            line_number: m.line_number,
            column: m.column,
        });
    }
}

impl Focusable for FindResultsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl EventEmitter<PanelEvent> for FindResultsPanel {}

impl BasePanel for FindResultsPanel {
    fn panel_name(&self) -> &'static str {
        "flint-find-results"
    }
}

impl Panel for FindResultsPanel {
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from("Find"))
    }
    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        "Find"
    }
    fn title_bar(&self, _cx: &App) -> bool {
        false
    }
}

impl Render for FindResultsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);
        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_3()
            .py_1p5()
            .border_b_1()
            .border_color(colors.border_hairline)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(theme::ui_font_size_xs()))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.text_secondary)
                    .child(SharedString::from(if crate::i18n::is_zh() {
                        format!(
                            "Find · {}（{} / {}）",
                            self.query,
                            if self.matches.is_empty() {
                                0
                            } else {
                                self.active + 1
                            },
                            self.matches.len()
                        )
                    } else {
                        format!(
                            "Find · {} ({}/{})",
                            self.query,
                            if self.matches.is_empty() {
                                0
                            } else {
                                self.active + 1
                            },
                            self.matches.len()
                        )
                    })),
            )
            .child(
                FlintButton::new(tr("Previous", "上一个"))
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .render(&colors)
                    .id("find-results-prev")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(m) = this.step(-1, cx) {
                            this.emit_open(&m, cx);
                        }
                    })),
            )
            .child(
                FlintButton::new(tr("Next", "下一个"))
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .render(&colors)
                    .id("find-results-next")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(m) = this.step(1, cx) {
                            this.emit_open(&m, cx);
                        }
                    })),
            )
            .child(
                FlintButton::icon_only(FlintIconName::X)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .muted(true)
                    .render(&colors)
                    .id("find-results-close")
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(FindResultsEvent::Close);
                    })),
            );

        let list = uniform_list(
            "find-results-rows",
            self.rows.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                let colors = theme::colors(cx);
                let mono = theme::mono_font_family(cx);
                let mut out = Vec::with_capacity(range.len());
                for row_idx in range {
                    let Some(row) = this.rows.get(row_idx) else {
                        continue;
                    };
                    out.push(match row {
                        Row::Header { path, count } => div()
                            .id(ElementId::Name(SharedString::from(format!(
                                "fr-head-{row_idx}"
                            ))))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .h(px(ROW_HEIGHT))
                            .px_3()
                            .text_size(px(theme::ui_font_size_xs()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text)
                            .child(SharedString::from(format!("{path} ({count})")))
                            .into_any_element(),
                        Row::Match { index } => {
                            let index = *index;
                            let Some(m) = this.matches.get(index) else {
                                continue;
                            };
                            let is_active = index == this.active;
                            let (text, hl_start, hl_len) =
                                display_window(&m.line_text, m.column, m.match_byte_length, 120);
                            div()
                                .id(ElementId::Name(SharedString::from(format!(
                                    "fr-row-{index}"
                                ))))
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .h(px(ROW_HEIGHT))
                                .mx_1()
                                .px_2()
                                .rounded(px(theme::RADIUS_MD))
                                .cursor_pointer()
                                .when(is_active, |d| d.bg(colors.selection_bg))
                                .when(!is_active, |d| {
                                    d.hover(|s| s.bg(colors.surface_hover))
                                        .active(|s| s.bg(colors.surface_active))
                                })
                                .child(
                                    div()
                                        .w(px(44.))
                                        .flex_shrink_0()
                                        .text_right()
                                        .font_family(mono)
                                        .text_size(px(theme::ui_font_size_xs()))
                                        .text_color(colors.text_muted)
                                        .child(SharedString::from(m.line_number.to_string())),
                                )
                                .child(highlighted_line(&text, hl_start, hl_len, &colors, mono))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.active = index;
                                    if let Some(m) = this.matches.get(index).cloned() {
                                        this.emit_open(&m, cx);
                                    }
                                    cx.notify();
                                }))
                                .into_any_element()
                        }
                    });
                }
                out
            }),
        )
        .track_scroll(&self.scroll_handle)
        .size_full();

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(colors.editor_bg)
            .track_focus(&self.focus)
            .child(header)
            .child(div().flex_1().min_h_0().child(list))
            .into_any_element()
    }
}

/// 内核匹配 → 编辑器位置（1-based 行转 0-based，列不变）。
pub fn jump_position(m: &SearchMatch) -> (usize, usize) {
    (m.line_number.saturating_sub(1), m.column)
}

/// 仓库相对路径 → 绝对路径。绝对路径原样返回。
pub fn resolve_match_path(root: &Path, rel: &str) -> PathBuf {
    let p = Path::new(rel);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(path: &str, line: usize, col: usize) -> SearchMatch {
        SearchMatch {
            path: path.to_string(),
            line_number: line,
            column: col,
            match_length: 3,
            match_byte_length: 3,
            line_text: "let abc = 1;".to_string(),
        }
    }

    #[test]
    fn jump_position_converts_line_but_not_column() {
        assert_eq!(jump_position(&m("a.rs", 1, 0)), (0, 0));
        assert_eq!(jump_position(&m("a.rs", 10, 4)), (9, 4));
        assert_eq!(jump_position(&m("a.rs", 0, 7)), (0, 7));
    }

    #[test]
    fn resolve_match_path_joins_relative_only() {
        let root = Path::new("/repo");
        assert_eq!(
            resolve_match_path(root, "src/a.rs"),
            PathBuf::from("/repo/src/a.rs")
        );
        assert_eq!(
            resolve_match_path(root, "/tmp/x.rs"),
            PathBuf::from("/tmp/x.rs")
        );
    }

    #[test]
    fn build_rows_groups_by_file_with_counts() {
        let matches = vec![m("a.rs", 1, 0), m("a.rs", 2, 0), m("b.rs", 1, 0)];
        let rows = build_rows(&matches);
        assert_eq!(
            rows,
            vec![
                Row::Header {
                    path: "a.rs".into(),
                    count: 2
                },
                Row::Match { index: 0 },
                Row::Match { index: 1 },
                Row::Header {
                    path: "b.rs".into(),
                    count: 1
                },
                Row::Match { index: 2 },
            ]
        );
        assert_eq!(row_of_match(&rows, 2), Some(4));
    }

    #[test]
    fn display_window_strips_indent_and_keeps_highlight() {
        let (text, start, len) = display_window("    let search = 1;", 8, 6, 90);
        assert_eq!(text, "let search = 1;");
        assert_eq!(&text[start..start + len], "search");
    }

    #[test]
    fn display_window_truncates_long_lines_around_match() {
        let line = format!("{}search{}", "x".repeat(200), "y".repeat(200));
        let (text, start, len) = display_window(&line, 200, 6, 60);
        assert!(text.chars().count() <= 62);
        let chars: Vec<char> = text.chars().collect();
        let hit: String = chars[start..start + len].iter().collect();
        assert_eq!(hit, "search");
        assert!(text.starts_with('…') && text.ends_with('…'));
    }

    #[test]
    fn parse_mask_splits_ext_and_globs() {
        let (exts, globs) = parse_mask("*.rs, toml src/**");
        assert_eq!(exts, vec!["rs", "toml"]);
        assert_eq!(globs, vec!["src/**"]);
        assert_eq!(parse_mask(""), (vec![], vec![]));
    }

    #[test]
    fn parse_exclude_expands_bare_dirs() {
        assert_eq!(
            parse_exclude("target, **/*.min.js"),
            vec!["**/target/**", "**/*.min.js"]
        );
    }

    #[test]
    fn history_normalize_filters_dedupes_and_caps() {
        let raw = vec![
            "  alpha ".to_string(),
            String::new(),
            "beta".to_string(),
            "alpha".to_string(),
            "  ".to_string(),
        ];
        assert_eq!(normalize_history(raw), vec!["alpha", "beta"]);
        let many: Vec<String> = (0..30).map(|i| format!("q{i}")).collect();
        assert_eq!(normalize_history(many).len(), HISTORY_LIMIT);
    }

    #[test]
    fn history_save_load_roundtrip() {
        let dir =
            std::env::temp_dir().join(format!("flint-search-history-test-{}", std::process::id()));
        let path = dir.join("search-history.json");
        let history = vec!["最新".to_string(), "older".to_string()];
        save_history_to(&path, &history);
        assert_eq!(load_history_from(&path), history);
        // 原子写不留临时文件；坏 JSON 读回为空而不是崩。
        assert!(!path.with_extension("json.tmp").exists());
        std::fs::write(&path, "not json").unwrap();
        assert!(load_history_from(&path).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_dedupes_and_caps() {
        let mut h = Vec::new();
        for i in 0..25 {
            push_history(&mut h, &format!("q{i}"));
        }
        assert_eq!(h.len(), HISTORY_LIMIT);
        assert_eq!(h[0], "q24");
        push_history(&mut h, "q20");
        assert_eq!(h[0], "q20");
        assert_eq!(h.iter().filter(|x| *x == "q20").count(), 1);
    }
}
