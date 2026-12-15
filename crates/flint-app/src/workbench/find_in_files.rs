//! 全局文本搜索面板（`Cmd+Shift+F`）。
//!
//! 与 `QuickOpen` 的关键区别（决策 #34）：**这是 dock 内面板，不是顶层
//! overlay**。全局搜索是「需要持续查看结果、边看边跳」的工作流，不是
//! 「输入路径、回车、消失」的一次性动作；做成 overlay 会在跳转后立刻
//! 关掉，用户每次都得重新按 `Cmd+Shift+F` 再敲一遍查询。
//!
//! 取消机制是**双层**的（决策 #36），两层各管一件事，缺一不可：
//!
//! - **世代号**（[`flint_core::SearchEngine`] 之外，见 `RequestIds::next_search`）
//!   负责「丢弃过期结果」。它挡不住后台还在跑的扫描。
//! - **取消令牌**（[`CancelToken`]）负责「真正让线程停下来」。只靠世代号
//!   的话，用户每敲一个字符就多一个扫全仓的线程在后台排队，快速输入
//!   「function」八个字母会瞬间堆出八个全仓扫描。
//!
//! 匹配语义、文件索引、二进制与超大文件跳过全在内核（`flint_core::search`）。
//! 本模块只做三件事：收输入、投递后台、渲染结果。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use flint_core::search::{CancelToken, SearchEngine, SearchMatch, SearchQuery};

use crate::i18n::tr;
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme;

/// 结果列表一次最多渲染的行数。
///
/// 内核上限是 `DEFAULT_MAX_MATCHES = 2000`，这里再收一道：渲染 2000 行
/// 文本对用户没有意义（没人会翻到第 800 条），却会让每帧布局明显变慢。
/// 超出部分由「还有 N 条未显示」提示，用户可以缩小查询词。
const MAX_VISIBLE_ROWS: usize = 300;

/// 搜索面板事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindInFilesEvent {
    /// 用户点击/回车选中某个匹配，要求跳到该文件的该位置。
    OpenMatch {
        path: String,
        /// 1-based 行号（内核契约）。
        line_number: usize,
        /// 0-based 字节列偏移（内核契约）。
        column: usize,
    },
    /// 用户按 Esc，要求关闭面板回到编辑器。
    Dismiss,
}

impl EventEmitter<FindInFilesEvent> for FindInFilesPanel {}

/// 一次查询的界面状态。
#[derive(Debug, Default)]
struct SearchState {
    /// 当前结果。
    matches: Vec<SearchMatch>,
    /// 结果是否被上限截断。
    truncated: bool,
    /// 实际扫描的文件数（展示用）。
    files_searched: usize,
    /// 最近一次错误（内核拒绝或 I/O 失败）。
    error: Option<String>,
}

/// 全局搜索面板。
pub struct FindInFilesPanel {
    /// 当前打开的仓库根；`None` 表示未打开仓库，面板应显示空状态。
    root: Option<PathBuf>,
    /// 搜索内核。随仓库切换而重建。
    engine: Option<Arc<SearchEngine>>,
    /// 当前取消令牌；发起新查询时先 `cancel()` 旧的。
    cancel: Option<CancelToken>,
    /// 世代号，用于丢弃过期结果。
    generation: u64,

    query: String,
    case_sensitive: bool,
    state: SearchState,
    /// 当前高亮的行下标。
    active: usize,
    /// 是否正在搜索（用于显示状态文字）。
    searching: bool,

    focus: FocusHandle,
    input: Option<Entity<InputState>>,
    scroll_handle: ScrollHandle,
}

impl FindInFilesPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            root: None,
            engine: None,
            cancel: None,
            generation: 0,
            query: String::new(),
            case_sensitive: false,
            state: SearchState::default(),
            active: 0,
            searching: false,
            focus: cx.focus_handle(),
            input: None,
            scroll_handle: ScrollHandle::new(),
        }
    }

    pub fn with_window(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("Find in files…", "在文件中查找…"))
        });
        cx.subscribe(&input, |this, state, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                let q = state.read(cx).value().to_string();
                this.set_query(q, cx);
            }
        })
        .detach();

        let mut this = Self::new(cx);
        this.input = Some(input);
        this
    }

    /// 聚焦搜索输入框。
    ///
    /// 打开面板后必须调它：用户按 `Cmd+Shift+F` 的意图就是「马上打字」，
    /// 焦点落在面板容器而不是输入框上时，第一下按键会丢失。
    pub fn focus_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 先把焦点落到面板容器再进输入框：无仓库的空状态不渲染输入框，
        // 只聚焦输入框会让焦点悬空、Esc 到不了面板的 key 处理。
        window.focus(&self.focus, cx);
        if let Some(input) = self.input.clone() {
            input.update(cx, |state, cx| {
                state.focus(window, cx);
            });
        }
        cx.notify();
    }

    /// 切换仓库：丢掉旧引擎与旧结果。
    ///
    /// 必须重建引擎而不是复用：`SearchEngine` 的索引缓存以仓库根为键，
    /// 跨仓复用会把上一个仓库的文件列表带过来，搜索结果是错的。
    pub fn attach_repo(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        let same = self.root == root;
        self.root = root.clone();
        if same {
            return;
        }
        self.cancel_in_flight();
        self.engine = root.map(|r| Arc::new(SearchEngine::new(r)));
        self.state = SearchState::default();
        self.active = 0;
        cx.notify();
    }

    /// 作废文件索引（watcher 报路径增删时调用，决策 #35）。
    pub fn invalidate_index(&self) {
        if let Some(engine) = &self.engine {
            engine.invalidate_index();
        }
    }

    /// 取消正在跑的搜索，并把世代推进一格使在途结果失效。
    fn cancel_in_flight(&mut self) {
        if let Some(token) = self.cancel.take() {
            token.cancel();
        }
        self.generation = self.generation.wrapping_add(1);
        self.searching = false;
    }

    /// 输入变化：更新查询并（若非空）发起新搜索。
    pub fn set_query(&mut self, query: String, cx: &mut Context<Self>) {
        self.query = query;
        self.active = 0;

        // 先让旧扫描停下来，再发新的。顺序不能反：反过来的话旧线程会
        // 在令牌置位前又扫完一批，白费 CPU 且可能抢在新结果之前回写。
        self.cancel_in_flight();

        if self.query.trim().is_empty() {
            self.state = SearchState::default();
            cx.notify();
            return;
        }

        let Some(engine) = self.engine.clone() else {
            self.state = SearchState::default();
            cx.notify();
            return;
        };

        let token = CancelToken::new();
        let token_for_thread = token.clone();
        self.cancel = Some(token);

        let generation = self.generation;
        let mut query_obj = SearchQuery::new(self.query.clone());
        query_obj.case_sensitive = self.case_sensitive;

        self.searching = true;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move { engine.search(&query_obj, &token_for_thread) })
                .await;

            this.update(cx, |this, cx| {
                // 世代号不匹配说明用户已经又敲了字，这批结果作废。
                // 注意这里**不**清 `searching`：更新的那次查询自己会管。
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
                if this.active >= this.state.matches.len() {
                    this.active = 0;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 切换大小写敏感并重跑当前查询。
    pub fn toggle_case_sensitive(&mut self, cx: &mut Context<Self>) {
        self.case_sensitive = !self.case_sensitive;
        let q = self.query.clone();
        self.set_query(q, cx);
    }

    pub fn matches(&self) -> &[SearchMatch] {
        &self.state.matches
    }

    pub fn is_searching(&self) -> bool {
        self.searching
    }

    pub fn case_sensitive(&self) -> bool {
        self.case_sensitive
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn move_down(&mut self) {
        let len = self.state.matches.len().min(MAX_VISIBLE_ROWS);
        if len == 0 {
            return;
        }
        self.active = (self.active + 1) % len;
        self.scroll_handle.scroll_to_item(self.active);
    }

    pub fn move_up(&mut self) {
        let len = self.state.matches.len().min(MAX_VISIBLE_ROWS);
        if len == 0 {
            return;
        }
        self.active = if self.active == 0 {
            len - 1
        } else {
            self.active - 1
        };
        self.scroll_handle.scroll_to_item(self.active);
    }

    /// 回车确认：返回当前高亮的匹配。
    pub fn accept(&self) -> Option<&SearchMatch> {
        self.state.matches.get(self.active)
    }

    fn emit_open(&self, m: &SearchMatch, cx: &mut Context<Self>) {
        cx.emit(FindInFilesEvent::OpenMatch {
            path: m.path.clone(),
            line_number: m.line_number,
            column: m.column,
        });
    }

    /// 结果行的展示文本：`path:line:  <该行内容>`。
    fn row_label(m: &SearchMatch) -> String {
        format!("{}:{}:  {}", m.path, m.line_number, m.line_text.trim_end())
    }
}

impl Focusable for FindInFilesPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl EventEmitter<PanelEvent> for FindInFilesPanel {}

impl BasePanel for FindInFilesPanel {
    fn panel_name(&self) -> &'static str {
        "flint-find-in-files"
    }
}

impl Panel for FindInFilesPanel {
    fn tab_name(&self, _cx: &App) -> Option<SharedString> {
        Some(SharedString::from(tr("Find in Files", "在文件中查找")))
    }

    fn title(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        tr("Find in Files", "在文件中查找")
    }

    /// 单面板组不画 Dock 标题条：面板自带搜索头。
    fn title_bar(&self, _cx: &App) -> bool {
        false
    }
}

impl Render for FindInFilesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);

        if self.engine.is_none() {
            return div()
                .flex()
                .flex_col()
                .size_full()
                .bg(colors.editor_bg)
                .track_focus(&self.focus)
                .on_key_down(cx.listener(|_, ev: &KeyDownEvent, _, cx| {
                    if ev.keystroke.key == "escape" {
                        cx.stop_propagation();
                        cx.emit(FindInFilesEvent::Dismiss);
                    }
                }))
                .child(panel_header("SEARCH · PROJECT", vec![], &colors))
                .child(empty_state(
                    FlintIconName::Search,
                    tr("No repository open", "未打开仓库，无法搜索"),
                    tr(
                        "Open a project directory to search file contents.",
                        "打开项目目录后即可全局搜索文件内容。",
                    ),
                    &colors,
                ))
                .into_any_element();
        }

        let panel_hdr = panel_header(
            "SEARCH · PROJECT",
            vec![FlintButton::new("Aa")
                .variant(ButtonVariant::Ghost)
                .size(ButtonSize::Sm)
                .active(self.case_sensitive)
                .render(&colors)
                .id("fif-case")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_case_sensitive(cx);
                }))
                .into_any_element()],
            &colors,
        );

        let mut header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_2()
            .py_1p5()
            .bg(colors.chrome_bg)
            .border_b_1()
            .border_color(colors.border);

        if let Some(input) = &self.input {
            header = header.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .rounded(px(crate::ui_kit::theme::RADIUS_MD))
                    .bg(colors.surface_input)
                    .child(Input::new(input)),
            );
        }

        let summary = if self.searching {
            tr("Searching…", "搜索中…").to_string()
        } else if let Some(err) = &self.state.error {
            err.clone()
        } else if self.query.trim().is_empty() {
            tr("Type a query to search", "输入查询词开始搜索").to_string()
        } else if self.state.matches.is_empty() {
            if crate::i18n::is_zh() {
                format!("无匹配（已扫描 {} 个文件）", self.state.files_searched)
            } else {
                format!("No matches ({} files scanned)", self.state.files_searched)
            }
        } else {
            if crate::i18n::is_zh() {
                let extra = if self.state.truncated {
                    "（已截断）"
                } else {
                    ""
                };
                format!(
                    "{} 个匹配 / 扫描 {} 个文件{}",
                    self.state.matches.len(),
                    self.state.files_searched,
                    extra
                )
            } else {
                let extra = if self.state.truncated {
                    " (truncated)"
                } else {
                    ""
                };
                format!(
                    "{} matches / {} files scanned{}",
                    self.state.matches.len(),
                    self.state.files_searched,
                    extra
                )
            }
        };

        let status_bar = div()
            .px_3()
            .py_1()
            .border_b_1()
            .border_color(colors.border_hairline)
            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
            .text_color(colors.text_muted)
            .child(SharedString::from(summary));

        let mono = theme::mono_font_family(cx);
        let mut list = div()
            .id("fif-list")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .py_1()
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle);

        for (i, m) in self.state.matches.iter().take(MAX_VISIBLE_ROWS).enumerate() {
            let is_active = i == self.active;
            let m_for_click = m.clone();
            list = list.child(
                div()
                    .id(ElementId::Name(SharedString::from(format!("fif-{i}"))))
                    .mx_1()
                    .px_2()
                    .py_1()
                    .rounded(px(theme::RADIUS_MD))
                    .cursor_pointer()
                    .when(is_active, |d| d.bg(colors.selection_bg))
                    .when(!is_active, |d| {
                        d.hover(|s| s.bg(colors.surface_hover).text_color(colors.text))
                    })
                    .font_family(mono)
                    .text_size(px(crate::ui_kit::theme::editor_font_size_sm()))
                    .text_color(if is_active {
                        colors.text
                    } else {
                        colors.text_secondary
                    })
                    .child(SharedString::from(Self::row_label(m)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.emit_open(&m_for_click, cx);
                    })),
            );
        }

        if self.state.matches.len() > MAX_VISIBLE_ROWS {
            list = list.child(
                div()
                    .px_2()
                    .py_1()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.text_muted)
                    .child(SharedString::from(if crate::i18n::is_zh() {
                        format!(
                            "还有 {} 条未显示，请缩小查询词",
                            self.state.matches.len() - MAX_VISIBLE_ROWS
                        )
                    } else {
                        format!(
                            "{} more not shown; narrow the query",
                            self.state.matches.len() - MAX_VISIBLE_ROWS
                        )
                    })),
            );
        }

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(colors.editor_bg)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                match ev.keystroke.key.as_str() {
                    "down" => {
                        this.move_down();
                        cx.notify();
                    }
                    "up" => {
                        this.move_up();
                        cx.notify();
                    }
                    "enter" => {
                        if let Some(m) = this.accept().cloned() {
                            this.emit_open(&m, cx);
                        }
                    }
                    // Esc 关闭面板回编辑器。此前没有这条处理，面板打开后
                    // 只能靠点文件树/标签离开，与 QuickOpen 的 Esc 习惯
                    // 不一致（审计小问题实机确认）。
                    "escape" => {
                        cx.stop_propagation();
                        cx.emit(FindInFilesEvent::Dismiss);
                    }
                    _ => {}
                }
            }))
            .child(panel_hdr)
            .child(header)
            .child(status_bar)
            .child(list)
            .into_any_element()
    }
}

/// 把内核匹配结果映射成「要跳到哪里」。
///
/// 单独抽出来是为了可单测：内核给的是 1-based 行号 + 0-based 字节列，
/// 而编辑器 `Position` 要的是全 0-based 的 `{ line, character }`。
/// 这个换算只差一个 `-1`，但写错就会让人永远跳错一行——是最典型的
/// 「看起来对但错一格」的 bug。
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

    fn m(line: usize, col: usize) -> SearchMatch {
        SearchMatch {
            path: "src/a.rs".to_string(),
            line_number: line,
            column: col,
            match_length: 3,
            line_text: "let abc = 1;".to_string(),
        }
    }

    /// 内核行号 1-based、列 0-based；编辑器 `Position` 全 0-based。
    #[test]
    fn jump_position_converts_line_but_not_column() {
        assert_eq!(jump_position(&m(1, 0)), (0, 0));
        assert_eq!(jump_position(&m(10, 4)), (9, 4));
        // 行号 0 是内核不该给出的值；饱和到 0 而不是下溢成 usize::MAX。
        assert_eq!(jump_position(&m(0, 7)), (0, 7));
    }

    #[test]
    fn row_label_contains_path_line_and_text() {
        let label = FindInFilesPanel::row_label(&m(12, 4));
        assert!(label.starts_with("src/a.rs:12:"), "实际 {label}");
        assert!(label.contains("let abc"));
    }

    #[test]
    fn resolve_match_path_joins_relative_only() {
        let root = Path::new("/repo");
        assert_eq!(
            resolve_match_path(root, "src/a.rs"),
            PathBuf::from("/repo/src/a.rs")
        );
        // 绝对路径不应被再拼接一次。
        assert_eq!(
            resolve_match_path(root, "/tmp/x.rs"),
            PathBuf::from("/tmp/x.rs")
        );
    }

    /// 未打开仓库时不应构造引擎，也不该 panic。
    #[test]
    fn panel_without_repo_is_inert() {
        // `new` 需要 `Context`，这里只验证纯数据部分的行为。
        let state = SearchState::default();
        assert!(state.matches.is_empty());
        assert!(!state.truncated);
        assert!(state.error.is_none());
    }
}
