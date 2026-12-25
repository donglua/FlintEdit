//! 内置终端面板（底部抽屉，`Ctrl+\`` 切换）。
//!
//! 三层分工：PTY 与 VT 模拟由 `alacritty_terminal` 承担（`tty` +
//! `event_loop` + `Term` 网格，含 scrollback、alternate screen 与
//! 选区模型），本模块只做 GPUI 侧的网格渲染、键盘编码与事件桥。
//! 键盘 / 鼠标编码不在该 crate 内，编码规则见 [`encode_key`]。
//!
//! 会话懒初始化：面板实体随工作台构造，但 shell 进程只在首次
//! 打开面板时 spawn，未打开时零常驻成本。关闭面板只收起抽屉，
//! 会话继续运行；进程退出后保留输出，面板头提供重启入口。
//!
//! 已知边界（后续里程碑）：单会话（无多页签）、无鼠标上报
//! （拖拽用于文本选区）、IME 组合输入未接入
//! （普通按键走 `on_key_down`，组合文本不进 PTY）。
//! 搜索与链接识别按物理行匹配，跨自动换行的长 URL / 匹配串
//! 不拼接（与多数终端的逐行高亮一致）。

use std::cell::Cell as StdCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use alacritty_terminal::event::{Event, EventListener, Notify, OnResize, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, Msg, Notifier};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point as TermPoint, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::cell::{Cell, Flags};
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::tty;
use alacritty_terminal::vte::ansi::{ClearMode, Color, Handler, NamedColor};

use crate::i18n::tr;
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme;

/// scrollback 上限（行）。与路线图默认值一致，后续可进设置。
const SCROLLBACK_LINES: usize = 10_000;
/// 网格内边距（px），与编辑器内边距量级一致。
const PADDING: f32 = 8.0;

/// 终端尺寸（列 × 行），实现组件层 `Dimensions`。
#[derive(Clone, Copy)]
struct TermSize {
    columns: usize,
    screen_lines: usize,
}

impl Dimensions for TermSize {
    fn total_lines(&self) -> usize {
        self.screen_lines
    }
    fn screen_lines(&self) -> usize {
        self.screen_lines
    }
    fn columns(&self) -> usize {
        self.columns
    }
}

/// 从 IO 线程回 UI 线程的事件。`Wakeup` 只表示网格已变，
/// UI 侧合并后重绘，不逐事件排队。
enum TermUiEvent {
    Wakeup,
    Title(String),
    ResetTitle,
    ClipboardStore(String),
    Exited,
}

/// `Term` 的事件监听器，运行在 PTY IO 线程上：只做通道转发与
/// 必须立即回写 PTY 的应答（`PtyWrite`），不触碰 GPUI 状态。
#[derive(Clone)]
struct Listener {
    tx: mpsc::Sender<TermUiEvent>,
    /// 会话建立后回填的写入端；`PtyWrite` 应答经此回 PTY。
    notifier: Arc<Mutex<Option<Notifier>>>,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        match event {
            Event::Wakeup | Event::MouseCursorDirty | Event::CursorBlinkingChange => {
                let _ = self.tx.send(TermUiEvent::Wakeup);
            }
            Event::Title(title) => {
                let _ = self.tx.send(TermUiEvent::Title(title));
            }
            Event::ResetTitle => {
                let _ = self.tx.send(TermUiEvent::ResetTitle);
            }
            Event::ClipboardStore(_, text) => {
                let _ = self.tx.send(TermUiEvent::ClipboardStore(text));
            }
            Event::PtyWrite(text) => {
                if let Ok(guard) = self.notifier.lock() {
                    if let Some(notifier) = guard.as_ref() {
                        notifier.notify(text.into_bytes());
                    }
                }
            }
            Event::Exit | Event::ChildExit(_) => {
                let _ = self.tx.send(TermUiEvent::Exited);
            }
            // Bell / ClipboardLoad / ColorRequest / TextAreaSizeRequest：
            // 最小版不响应。颜色与尺寸查询无应答时，请求方程序按
            // 超时或默认值继续，不阻塞会话。
            _ => {}
        }
    }
}

/// 一个运行中的 shell 会话。
struct Session {
    term: Arc<FairMutex<Term<Listener>>>,
    notifier: Notifier,
    /// IO 线程句柄；面板销毁时发 Shutdown 并回收，避免孤儿线程。
    io_thread: Option<
        std::thread::JoinHandle<(
            EventLoop<tty::Pty, Listener>,
            alacritty_terminal::event_loop::State,
        )>,
    >,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.notifier.0.send(Msg::Shutdown);
        if let Some(handle) = self.io_thread.take() {
            // IO 线程收到 Shutdown 后退出并 drop PTY（向子进程发
            // SIGHUP）。join 等待其收尾，进程回收不留僵尸。
            let _ = handle.join();
        }
    }
}

/// 终端面板实体。
pub struct TerminalPanel {
    pub(crate) focus: FocusHandle,
    session: Option<Session>,
    /// 事件接收端；UI 侧定时排空（见 `ensure_session` 的轮询任务）。
    events: Option<mpsc::Receiver<TermUiEvent>>,
    /// OSC 标题；无标题时面板头显示 shell 名。
    title: Option<String>,
    shell_label: String,
    exited: bool,
    spawn_error: Option<String>,
    /// 当前网格尺寸与单元格像素尺寸（渲染时按面板 bounds 推导）。
    cols: usize,
    rows: usize,
    cell_w: f32,
    cell_h: f32,
    /// 上一帧面板 bounds（窗口坐标），canvas 预绘制时写入，
    /// 供下一帧 resize 推导与鼠标选区换算。
    bounds: Rc<StdCell<Option<Bounds<Pixels>>>>,
    selecting: bool,
    /// 搜索栏状态：打开时键盘输入进查询串而非 PTY。
    search_open: bool,
    search_query: String,
    search_matches: Vec<SearchMatch>,
    /// 当前匹配下标（`search_matches` 非空时有效）。
    search_current: usize,
    /// 触控板精确滚动的像素余量累计（满一个 cell 高才滚动）。
    scroll_remainder: f32,
    /// 上次 spawn 的工作目录，重启时复用（回车重启/手动重启）。
    last_cwd: Option<PathBuf>,
    /// 轮询任务只启动一次。
    polling: bool,
}

impl TerminalPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            session: None,
            events: None,
            title: None,
            shell_label: String::new(),
            exited: false,
            spawn_error: None,
            cols: 80,
            rows: 24,
            cell_w: 8.0,
            cell_h: 18.0,
            bounds: Rc::new(StdCell::new(None)),
            selecting: false,
            search_open: false,
            search_query: String::new(),
            search_matches: Vec::new(),
            search_current: 0,
            scroll_remainder: 0.0,
            last_cwd: None,
            polling: false,
        }
    }

    pub fn panel_title(&self) -> &'static str {
        tr("Terminal", "终端")
    }

    /// 首次打开时 spawn shell；已运行则直接复用。
    /// `cwd` 为仓库根（无仓库时调用方传主目录）。
    pub fn ensure_session(&mut self, cwd: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.session.is_some() && !self.exited {
            return;
        }
        self.spawn(cwd, cx);
    }

    /// 重启会话（进程已退出或用户手动重启）。
    pub fn restart(&mut self, cwd: Option<PathBuf>, cx: &mut Context<Self>) {
        self.session = None;
        self.exited = false;
        self.title = None;
        self.spawn(cwd, cx);
    }

    fn spawn(&mut self, cwd: Option<PathBuf>, cx: &mut Context<Self>) {
        let cwd = cwd.or_else(|| self.last_cwd.clone());
        if cwd.is_some() {
            self.last_cwd = cwd.clone();
        }
        let (program, label) = shell_program();
        self.shell_label = label;
        let (tx, rx) = mpsc::channel();
        let notifier_slot: Arc<Mutex<Option<Notifier>>> = Arc::new(Mutex::new(None));
        let listener = Listener {
            tx,
            notifier: notifier_slot.clone(),
        };
        let size = TermSize {
            columns: self.cols,
            screen_lines: self.rows,
        };
        let config = Config {
            scrolling_history: SCROLLBACK_LINES,
            ..Config::default()
        };
        let term = Arc::new(FairMutex::new(Term::new(config, &size, listener.clone())));
        let mut env = HashMap::new();
        env.insert("TERM".to_string(), "xterm-256color".to_string());
        env.insert("COLORTERM".to_string(), "truecolor".to_string());
        let options = tty::Options {
            shell: Some(tty::Shell::new(program, vec!["-l".to_string()])),
            working_directory: cwd,
            drain_on_exit: true,
            env,
        };
        let window_size = WindowSize {
            num_lines: self.rows as u16,
            num_cols: self.cols as u16,
            cell_width: self.cell_w as u16,
            cell_height: self.cell_h as u16,
        };
        match tty::new(&options, window_size, 0)
            .and_then(|pty| EventLoop::new(term.clone(), listener, pty, false, false))
        {
            Ok(event_loop) => {
                let notifier = Notifier(event_loop.channel());
                if let Ok(mut guard) = notifier_slot.lock() {
                    *guard = Some(Notifier(event_loop.channel()));
                }
                let io_thread = event_loop.spawn();
                self.session = Some(Session {
                    term,
                    notifier,
                    io_thread: Some(io_thread),
                });
                self.events = Some(rx);
                self.exited = false;
                self.spawn_error = None;
            }
            Err(err) => {
                self.session = None;
                self.spawn_error = Some(err.to_string());
            }
        }
        self.start_polling(cx);
        cx.notify();
    }

    /// UI 线程轮询 IO 事件：16ms 一拍排空通道，有 Wakeup 才重绘。
    /// 通道无事件时只做一次 `try_recv`，空闲成本可忽略；面板
    /// 收起后任务继续但只在有输出时通知（会话在后台跑命令时
    /// 重新打开即是最新网格）。
    fn start_polling(&mut self, cx: &mut Context<Self>) {
        if self.polling {
            return;
        }
        self.polling = true;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(16))
                .await;
            let alive = this.update(cx, |panel, cx| {
                panel.drain_events(cx);
            });
            if alive.is_err() {
                break;
            }
        })
        .detach();
    }

    fn drain_events(&mut self, cx: &mut Context<Self>) {
        let Some(rx) = &self.events else {
            return;
        };
        let mut dirty = false;
        while let Ok(event) = rx.try_recv() {
            match event {
                TermUiEvent::Wakeup => dirty = true,
                TermUiEvent::Title(title) => {
                    self.title = Some(title);
                    dirty = true;
                }
                TermUiEvent::ResetTitle => {
                    self.title = None;
                    dirty = true;
                }
                TermUiEvent::ClipboardStore(text) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                TermUiEvent::Exited => {
                    self.exited = true;
                    dirty = true;
                }
            }
        }
        if dirty {
            // 输出滚动会让匹配行号失效；搜索栏打开时随输出重算
            // （上限 SEARCH_MATCH_CAP 截断，成本有界）。
            if self.search_open && !self.search_query.is_empty() {
                self.recompute_search(false);
            }
            cx.notify();
        }
    }

    fn write_input(&self, bytes: Vec<u8>) {
        if let Some(session) = &self.session {
            if !self.exited {
                session.notifier.notify(bytes);
            }
        }
    }

    /// 网格区上方 chrome 总高（面板头 + 可选搜索栏）。
    fn chrome_height(&self) -> f32 {
        HEADER_HEIGHT + if self.search_open { SEARCH_HEIGHT } else { 0.0 }
    }

    /// 按当前 bounds 与单元格尺寸推导列/行，变化时同步网格与 PTY。
    fn sync_size(&mut self, window: &Window, cx: &App) {
        let font_size = theme::editor_font_size();
        self.cell_h = (font_size * 1.35).round().max(14.0);
        let mono = theme::mono_font_family(cx);
        let font_id = window.text_system().resolve_font(&font(mono));
        let width = window
            .text_system()
            .layout_width(font_id, px(font_size), 'M');
        self.cell_w = f32::from(width).max(4.0);
        let Some(bounds) = self.bounds.get() else {
            return;
        };
        // 面板头占一行高（见 render），网格区扣掉头部与内边距。
        let avail_w = f32::from(bounds.size.width) - PADDING * 2.0;
        let avail_h = f32::from(bounds.size.height) - self.chrome_height() - PADDING;
        if avail_w < self.cell_w || avail_h < self.cell_h {
            return;
        }
        let cols = ((avail_w / self.cell_w).floor() as usize).clamp(10, 500);
        let rows = ((avail_h / self.cell_h).floor() as usize).clamp(3, 200);
        if cols == self.cols && rows == self.rows {
            return;
        }
        self.cols = cols;
        self.rows = rows;
        if let Some(session) = &self.session {
            session.term.lock().resize(TermSize {
                columns: cols,
                screen_lines: rows,
            });
            let mut notifier = Notifier(session.notifier.0.clone());
            notifier.on_resize(WindowSize {
                num_lines: rows as u16,
                num_cols: cols as u16,
                cell_width: self.cell_w as u16,
                cell_height: self.cell_h as u16,
            });
        }
    }

    /// 鼠标位置（窗口坐标）换算为网格点（含 scrollback 偏移）。
    fn point_at(&self, position: Point<Pixels>) -> Option<TermPoint> {
        let bounds = self.bounds.get()?;
        let x = f32::from(position.x - bounds.origin.x) - PADDING;
        let y = f32::from(position.y - bounds.origin.y) - self.chrome_height();
        if x < 0.0 || y < 0.0 {
            return None;
        }
        let col = ((x / self.cell_w).floor() as usize).min(self.cols.saturating_sub(1));
        let row = ((y / self.cell_h).floor() as usize).min(self.rows.saturating_sub(1));
        let offset = self
            .session
            .as_ref()
            .map(|s| s.term.lock().grid().display_offset())
            .unwrap_or(0);
        Some(TermPoint::new(
            Line(row as i32 - offset as i32),
            Column(col),
        ))
    }

    /// 复制当前选区到剪贴板（逐行去尾空格、去尾部空行）。
    fn copy_selection(&self, cx: &mut Context<Self>) -> bool {
        if let Some(session) = &self.session {
            if let Some(text) = session.term.lock().selection_to_string() {
                let text = normalize_copy_text(&text);
                if !text.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    return true;
                }
            }
        }
        false
    }

    /// 从剪贴板粘贴进 PTY（bracketed paste 感知）。
    fn paste_clipboard(&self, cx: &mut Context<Self>) {
        if let Some(item) = cx.read_from_clipboard() {
            if let Some(text) = item.text() {
                let bracketed = self
                    .session
                    .as_ref()
                    .is_some_and(|s| s.term.lock().mode().contains(TermMode::BRACKETED_PASTE));
                self.write_input(paste_bytes(&text, bracketed));
            }
        }
    }

    /// 全选 scrollback + 可见区。
    fn select_all(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = &self.session {
            let mut term = session.term.lock();
            let grid = term.grid();
            let history = grid.total_lines() - grid.screen_lines();
            let last_line = grid.screen_lines().saturating_sub(1) as i32;
            let last_col = grid.columns().saturating_sub(1);
            let mut selection = Selection::new(
                SelectionType::Simple,
                TermPoint::new(Line(-(history as i32)), Column(0)),
                Side::Left,
            );
            selection.update(
                TermPoint::new(Line(last_line), Column(last_col)),
                Side::Right,
            );
            term.selection = Some(selection);
            cx.notify();
        }
    }

    fn clear_scrollback(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = &self.session {
            let mut term = session.term.lock();
            Handler::clear_screen(&mut *term, ClearMode::Saved);
            term.scroll_display(Scroll::Bottom);
        }
        self.search_matches.clear();
        self.search_current = 0;
        cx.notify();
    }

    fn toggle_search(&mut self, cx: &mut Context<Self>) {
        self.search_open = !self.search_open;
        if self.search_open {
            self.recompute_search(true);
        }
        cx.notify();
    }

    /// 重算全部匹配。`scroll` 为真时把当前匹配滚到可见区中部；
    /// 输出驱动的重算不滚动，避免用户回看时被拽走。
    fn recompute_search(&mut self, scroll: bool) {
        self.search_matches.clear();
        if !self.search_query.is_empty() {
            if let Some(session) = &self.session {
                let term = session.term.lock();
                let grid = term.grid();
                let history = (grid.total_lines() - grid.screen_lines()) as i32;
                let screen = grid.screen_lines() as i32;
                let query = self.search_query.to_lowercase();
                'outer: for line in -history..screen {
                    let (text, cols) = row_text(grid, line);
                    for (start, end) in find_line_matches(&text, &query) {
                        if self.search_matches.len() >= SEARCH_MATCH_CAP {
                            break 'outer;
                        }
                        self.search_matches.push(SearchMatch {
                            line,
                            start_col: cols[start],
                            end_col: cols[end - 1],
                        });
                    }
                }
            }
        }
        if self.search_current >= self.search_matches.len() {
            self.search_current = self.search_matches.len().saturating_sub(1);
        }
        if scroll {
            self.scroll_to_current_match();
        }
    }

    fn goto_match(&mut self, delta: i32, cx: &mut Context<Self>) {
        if self.search_matches.is_empty() {
            return;
        }
        let n = self.search_matches.len() as i32;
        self.search_current = (self.search_current as i32 + delta).rem_euclid(n) as usize;
        self.scroll_to_current_match();
        cx.notify();
    }

    fn scroll_to_current_match(&self) {
        let Some(m) = self.search_matches.get(self.search_current) else {
            return;
        };
        if let Some(session) = &self.session {
            let mut term = session.term.lock();
            let history = (term.grid().total_lines() - term.grid().screen_lines()) as i32;
            let rows = term.grid().screen_lines() as i32;
            // 可见行区间为 [-offset, -offset+rows)；把匹配行放中部。
            let target = (rows / 2 - m.line).clamp(0, history);
            let current = term.grid().display_offset() as i32;
            if target != current {
                term.scroll_display(Scroll::Delta(target - current));
            }
        }
    }

    /// 网格点处的 URL（Cmd/Ctrl+点击打开用）。
    fn url_at_point(&self, point: TermPoint) -> Option<String> {
        let session = self.session.as_ref()?;
        let term = session.term.lock();
        let (text, cols) = row_text(term.grid(), point.line.0);
        for (start, end, url) in detect_urls(&text) {
            if point.column.0 >= cols[start] && point.column.0 <= cols[end - 1] {
                return Some(url);
            }
        }
        None
    }

    /// 搜索栏打开时的键盘处理；返回 true 表示已消费（不进 PTY）。
    fn handle_search_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let ks = &ev.keystroke;
        match ks.key.as_str() {
            "escape" => {
                self.search_open = false;
                cx.notify();
                true
            }
            "enter" => {
                self.goto_match(if ks.modifiers.shift { -1 } else { 1 }, cx);
                true
            }
            "down" => {
                self.goto_match(1, cx);
                true
            }
            "up" => {
                self.goto_match(-1, cx);
                true
            }
            "backspace" => {
                self.search_query.pop();
                self.search_current = 0;
                self.recompute_search(true);
                cx.notify();
                true
            }
            _ => {
                // 粘贴进查询串（取首行）。
                let paste_mod = if cfg!(target_os = "macos") {
                    ks.modifiers.platform && !ks.modifiers.control
                } else {
                    ks.modifiers.control && ks.modifiers.shift
                };
                if paste_mod && ks.key == "v" {
                    if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) {
                        let first = text.lines().next().unwrap_or("").trim();
                        self.search_query.push_str(first);
                        self.search_current = 0;
                        self.recompute_search(true);
                        cx.notify();
                    }
                    return true;
                }
                if ks.modifiers.control || ks.modifiers.platform {
                    return false;
                }
                match ks.key_char.as_deref() {
                    Some(text) if !text.is_empty() && !text.chars().all(|c| c.is_control()) => {
                        self.search_query.push_str(text);
                        self.search_current = 0;
                        self.recompute_search(true);
                        cx.notify();
                        true
                    }
                    _ => false,
                }
            }
        }
    }

    fn handle_tab_action(&mut self, prev: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.search_open {
            self.goto_match(if prev { -1 } else { 1 }, cx);
            return;
        }
        // 若由终端内子控件触发，写 PTY 前先将焦点归还给终端主体。
        if !self.focus.is_focused(window) {
            self.focus.focus(window, cx);
        }
        if let Some(session) = &self.session {
            session.term.lock().scroll_display(Scroll::Bottom);
        }
        let bytes = if prev {
            b"\x1b[Z".to_vec()
        } else {
            vec![b'\t']
        };
        self.write_input(bytes);
    }

    fn handle_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        // 复制 / 粘贴：macOS Cmd+C/V，其它平台 Ctrl+Shift+C/V
        // （Ctrl+C/V 本身是 shell 的中断与字面引用，不占用）。
        let copy_paste_mod = if cfg!(target_os = "macos") {
            ks.modifiers.platform && !ks.modifiers.control
        } else {
            ks.modifiers.control && ks.modifiers.shift
        };
        // 搜索开关主入口是上下文绑定的 ToggleTerminalSearch
        // action（Cmd/Ctrl+F）；此处兜底处理未走 action 的路径。
        let search_mod = if cfg!(target_os = "macos") {
            ks.modifiers.platform && !ks.modifiers.control
        } else {
            ks.modifiers.control && !ks.modifiers.shift
        };
        if search_mod && ks.key == "f" {
            self.toggle_search(cx);
            cx.stop_propagation();
            return;
        }
        if self.search_open && self.handle_search_key(ev, cx) {
            cx.stop_propagation();
            return;
        }
        if copy_paste_mod && ks.key == "c" {
            self.copy_selection(cx);
            cx.stop_propagation();
            return;
        }
        if copy_paste_mod && ks.key == "v" {
            self.paste_clipboard(cx);
            cx.stop_propagation();
            return;
        }
        // 全选：macOS Cmd+A，其它平台 Ctrl+Shift+A。
        if copy_paste_mod && ks.key == "a" {
            self.select_all(cx);
            cx.stop_propagation();
            return;
        }
        if cfg!(target_os = "macos")
            && ks.modifiers.platform
            && !ks.modifiers.control
            && !ks.modifiers.alt
            && ks.key == "k"
        {
            self.clear_scrollback(cx);
            cx.stop_propagation();
            return;
        }
        if cfg!(target_os = "macos") {
            if let Some(bytes) = encode_macos_shortcut(
                &ks.key,
                ks.modifiers.control,
                ks.modifiers.alt,
                ks.modifiers.platform,
            ) {
                if let Some(session) = &self.session {
                    session.term.lock().scroll_display(Scroll::Bottom);
                }
                self.write_input(bytes);
                cx.stop_propagation();
                return;
            }
        }
        // 进程已退出时回车重启，与面板头重启按钮同一入口。
        if self.exited && ks.key == "enter" {
            self.restart(None, cx);
            cx.stop_propagation();
            return;
        }
        // Shift+PageUp/PageDown 滚动回看，不进 PTY。
        if ks.modifiers.shift && (ks.key == "pageup" || ks.key == "pagedown") {
            if let Some(session) = &self.session {
                let scroll = if ks.key == "pageup" {
                    Scroll::PageUp
                } else {
                    Scroll::PageDown
                };
                session.term.lock().scroll_display(scroll);
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        let app_cursor = self
            .session
            .as_ref()
            .is_some_and(|s| s.term.lock().mode().contains(TermMode::APP_CURSOR));
        if let Some(bytes) = encode_key(
            &ks.key,
            ks.key_char.as_deref(),
            ks.modifiers.control,
            ks.modifiers.alt,
            ks.modifiers.platform,
            ks.modifiers.shift,
            app_cursor,
        ) {
            // 输入即回到底部（主流终端行为），避免在 scrollback
            // 位置敲命令却看不到输出。
            if let Some(session) = &self.session {
                session.term.lock().scroll_display(Scroll::Bottom);
            }
            self.write_input(bytes);
            cx.stop_propagation();
        }
    }
}

/// 面板头高度（px）：标题 + 搜索/复制/重启按钮行。
const HEADER_HEIGHT: f32 = 30.0;
/// 搜索栏高度（px），打开时位于面板头下方。
const SEARCH_HEIGHT: f32 = 30.0;
/// 搜索匹配上限：单字符查询在满 scrollback 上可达数十万，
/// 截断后计数显示带 `+`，避免每帧高亮集过大。
const SEARCH_MATCH_CAP: usize = 10_000;

/// 一处搜索匹配（物理行 + 列区间，闭区间）。
#[derive(Clone, Copy)]
struct SearchMatch {
    line: i32,
    start_col: usize,
    end_col: usize,
}

/// shell 选择：`$SHELL` 优先，缺失时按平台回退；以登录 shell
/// 启动（`-l`，zsh/bash/fish/sh 均支持）。
fn shell_program() -> (String, String) {
    let fallback = if cfg!(target_os = "macos") {
        "/bin/zsh"
    } else {
        "/bin/bash"
    };
    let program = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| fallback.to_string());
    let label = program
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("shell")
        .to_string();
    (program, label)
}

/// 粘贴字节：bracketed paste 模式下包裹标记；统一换行转 CR
/// （PTY 行规程按 CR 触发回车语义）。
pub fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
    if bracketed {
        format!("\x1b[200~{normalized}\x1b[201~").into_bytes()
    } else {
        normalized.into_bytes()
    }
}

/// macOS 终端专用快捷键到 PTY 字节的映射。
///
/// - `Cmd+Backspace` → `Ctrl+U`（`0x15`），删除到行首（zsh / bash / readline 惯例）。
/// - `Cmd+Left` → `Ctrl+A`（`0x01`），跳到行首。
/// - `Cmd+Right` → `Ctrl+E`（`0x05`），跳到行尾。
pub fn encode_macos_shortcut(
    key: &str,
    control: bool,
    alt: bool,
    platform: bool,
) -> Option<Vec<u8>> {
    if platform && !control && !alt {
        match key {
            "backspace" => return Some(vec![0x15]),
            "left" => return Some(vec![0x01]),
            "right" => return Some(vec![0x05]),
            _ => {}
        }
    }
    None
}

/// 键盘编码：GPUI keystroke → PTY 字节。返回 `None` 表示不进
/// PTY（纯修饰键、平台组合键留给全局快捷键）。
///
/// - 方向键在 APP_CURSOR（DECCKM）模式下用 SS3 前缀，否则 CSI。
/// - Ctrl+字母/符号映射 C0 控制码；Alt 前缀 ESC。
/// - 平台修饰（Cmd）组合一律不进 PTY，留给应用快捷键。
pub fn encode_key(
    key: &str,
    key_char: Option<&str>,
    control: bool,
    alt: bool,
    platform: bool,
    shift: bool,
    app_cursor: bool,
) -> Option<Vec<u8>> {
    if platform {
        return None;
    }
    let mut bytes: Vec<u8> = match key {
        "enter" => b"\r".to_vec(),
        "backspace" => vec![0x7f],
        "tab" => {
            if shift {
                b"\x1b[Z".to_vec()
            } else {
                vec![b'\t']
            }
        }
        "escape" => vec![0x1b],
        "space" if control => vec![0],
        "left" if alt && !control => return Some(b"\x1bb".to_vec()),
        "right" if alt && !control => return Some(b"\x1bf".to_vec()),
        "up" | "down" | "right" | "left" => {
            let final_byte = match key {
                "up" => b'A',
                "down" => b'B',
                "right" => b'C',
                _ => b'D',
            };
            if app_cursor {
                vec![0x1b, b'O', final_byte]
            } else {
                vec![0x1b, b'[', final_byte]
            }
        }
        "home" => b"\x1b[H".to_vec(),
        "end" => b"\x1b[F".to_vec(),
        "pageup" => b"\x1b[5~".to_vec(),
        "pagedown" => b"\x1b[6~".to_vec(),
        "delete" => b"\x1b[3~".to_vec(),
        "insert" => b"\x1b[2~".to_vec(),
        "f1" => b"\x1bOP".to_vec(),
        "f2" => b"\x1bOQ".to_vec(),
        "f3" => b"\x1bOR".to_vec(),
        "f4" => b"\x1bOS".to_vec(),
        "f5" => b"\x1b[15~".to_vec(),
        "f6" => b"\x1b[17~".to_vec(),
        "f7" => b"\x1b[18~".to_vec(),
        "f8" => b"\x1b[19~".to_vec(),
        "f9" => b"\x1b[20~".to_vec(),
        "f10" => b"\x1b[21~".to_vec(),
        "f11" => b"\x1b[23~".to_vec(),
        "f12" => b"\x1b[24~".to_vec(),
        _ => {
            if control {
                let c = key.chars().next()?;
                let code = match c {
                    'a'..='z' => c as u8 - b'a' + 1,
                    '[' => 0x1b,
                    '\\' => 0x1c,
                    ']' => 0x1d,
                    '^' => 0x1e,
                    '_' => 0x1f,
                    '?' => 0x7f,
                    _ => return None,
                };
                vec![code]
            } else {
                let text = key_char.filter(|s| !s.is_empty())?;
                // 纯修饰键的 key_char 为空或控制字符，不进 PTY。
                if text.chars().all(|c| c.is_control()) {
                    return None;
                }
                text.as_bytes().to_vec()
            }
        }
    };
    if alt && !bytes.starts_with(&[0x1b]) {
        bytes.insert(0, 0x1b);
    }
    Some(bytes)
}

/// 一行网格的文本与逐字符列号（宽字符占两列、spacer 跳过，
/// 故字符下标与列号需映射表对齐）。
fn row_text(grid: &alacritty_terminal::grid::Grid<Cell>, line: i32) -> (String, Vec<usize>) {
    let row = &grid[Line(line)];
    let mut text = String::new();
    let mut cols = Vec::new();
    for col in 0..grid.columns() {
        let cell = &row[Column(col)];
        if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
            continue;
        }
        text.push(if cell.c == '\0' { ' ' } else { cell.c });
        cols.push(col);
    }
    (text, cols)
}

/// 行内大小写不敏感子串匹配，返回字符下标区间 `[start, end)`。
/// `query_lower` 须已小写化；不重叠推进。
pub fn find_line_matches(text: &str, query_lower: &str) -> Vec<(usize, usize)> {
    if query_lower.is_empty() {
        return Vec::new();
    }
    let lower = text.to_lowercase();
    let qchars = query_lower.chars().count();
    let mut out = Vec::new();
    let mut from_byte = 0;
    while let Some(rel) = lower[from_byte..].find(query_lower) {
        let start_byte = from_byte + rel;
        let start = lower[..start_byte].chars().count();
        out.push((start, start + qchars));
        from_byte = start_byte + query_lower.len();
    }
    out
}

/// 行内 URL 识别：`http://` / `https://` / `www.` 开头，
/// 返回字符下标区间与可打开的 URL（`www.` 补 `https://`）。
/// 尾部标点与未配对的右括号不算入 URL（日志/报错文本常见）。
pub fn detect_urls(text: &str) -> Vec<(usize, usize, String)> {
    let lower = text.to_lowercase();
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut from_byte = 0;
    loop {
        // 找下一个候选起点（三种前缀取最早者）。
        let mut best: Option<(usize, usize)> = None; // (byte, prefix_len)
        for prefix in ["https://", "http://", "www."] {
            if let Some(rel) = lower[from_byte..].find(prefix) {
                let at = from_byte + rel;
                if best.is_none_or(|(b, _)| at < b) {
                    best = Some((at, prefix.len()));
                }
            }
        }
        let Some((start_byte, prefix_len)) = best else {
            break;
        };
        let start = lower[..start_byte].chars().count();
        // 向右扩展到空白或定界符。
        let mut end = start;
        while end < chars.len() {
            let c = chars[end];
            if c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '`' | '|') {
                break;
            }
            end += 1;
        }
        // 尾部标点剥离；右括号仅在未配对时剥离。
        while end > start {
            let c = chars[end - 1];
            let strip = matches!(c, '.' | ',' | ';' | ':' | '!' | '?')
                || (c == ')'
                    && chars[start..end].iter().filter(|&&x| x == '(').count()
                        < chars[start..end].iter().filter(|&&x| x == ')').count())
                || (c == ']'
                    && chars[start..end].iter().filter(|&&x| x == '[').count()
                        < chars[start..end].iter().filter(|&&x| x == ']').count())
                || (c == '}'
                    && chars[start..end].iter().filter(|&&x| x == '{').count()
                        < chars[start..end].iter().filter(|&&x| x == '}').count());
            if !strip {
                break;
            }
            end -= 1;
        }
        let raw: String = chars[start..end].iter().collect();
        if raw.len() <= prefix_len {
            from_byte = start_byte + prefix_len;
            continue;
        }
        // 主机部分须含点且非空，避免把 "www." 或裸 scheme 当链接。
        let host = raw[prefix_len..]
            .split(['/', '?', '#', ':'])
            .next()
            .unwrap_or("");
        if (host.contains('.') || host == "localhost")
            && !host.starts_with('.')
            && !host.ends_with('.')
        {
            let url = if prefix_len == 4 {
                format!("https://{raw}")
            } else {
                raw
            };
            out.push((start, end, url));
        }
        from_byte = start_byte + prefix_len;
    }
    out
}

/// 复制文本规范化：逐行去尾空格、去掉尾部空行。
/// 选区常带网格填充空格，直接粘贴会污染目标文本。
pub fn normalize_copy_text(text: &str) -> String {
    let mut lines: Vec<&str> = text.lines().map(|l| l.trim_end()).collect();
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

/// ANSI 16 色 + 前景/背景/光标：从主题深浅派生两套固定色板，
/// 与编辑器语义色同源（深色低饱和、浅色高对比），不新增设置。
struct Palette {
    fg: Hsla,
    bg: Hsla,
    cursor: Hsla,
    ansi: [Hsla; 16],
}

fn palette(colors: &theme::FlintEditColors) -> Palette {
    let dark = colors.editor_bg.l < 0.5;
    let ansi_hex: [u32; 16] = if dark {
        [
            0x3a3f4b, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xd7dae0,
            0x5c6370, 0xff7a85, 0xb5e48c, 0xffd479, 0x82c4ff, 0xe2a6ff, 0x7ce7f4, 0xffffff,
        ]
    } else {
        [
            0x383a42, 0xe45649, 0x50a14f, 0xc18401, 0x4078f2, 0xa626a4, 0x0184bc, 0x696c77,
            0x9ca0a8, 0xdf6c75, 0x7cb342, 0xd19a00, 0x5a8def, 0xc04bc0, 0x2aa8c9, 0x1f2328,
        ]
    };
    Palette {
        fg: colors.text,
        bg: colors.editor_bg,
        cursor: colors.text,
        ansi: ansi_hex.map(|hex| rgb(hex).into()),
    }
}

fn resolve_color(color: Color, palette: &Palette) -> Hsla {
    match color {
        Color::Named(named) => match named {
            NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::DimForeground => {
                palette.fg
            }
            NamedColor::Background => palette.bg,
            NamedColor::Cursor => palette.cursor,
            other => {
                let idx = other as usize;
                if idx < 16 {
                    palette.ansi[idx]
                } else {
                    palette.fg
                }
            }
        },
        Color::Spec(spec) => {
            rgb(((spec.r as u32) << 16) | ((spec.g as u32) << 8) | spec.b as u32).into()
        }
        Color::Indexed(idx) => {
            if idx < 16 {
                palette.ansi[idx as usize]
            } else if idx < 232 {
                // 6×6×6 色立方。
                let n = idx - 16;
                let level = |v: u8| -> u32 {
                    if v == 0 {
                        0
                    } else {
                        55 + 40 * v as u32
                    }
                };
                rgb((level(n / 36) << 16) | (level((n / 6) % 6) << 8) | level(n % 6)).into()
            } else {
                let gray = 8 + 10 * (idx - 232) as u32;
                rgb((gray << 16) | (gray << 8) | gray).into()
            }
        }
    }
}

/// 一行渲染片段：同色同属性的连续单元格合并为一个文本节点。
struct Run {
    text: String,
    fg: Hsla,
    bg: Hsla,
    bold: bool,
    italic: bool,
    underline: bool,
}

impl Render for TerminalPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_size(window, cx);
        let colors = theme::colors(cx);
        let palette = palette(&colors);
        let mono = theme::mono_font_family(cx);
        let font_size = theme::editor_font_size();

        // 网格快照：锁内只拷贝单元格原始数据（字符/颜色/标志/
        // 选中/光标），颜色解析与 Run 合并在锁外做，避免重输出
        // 时 UI 线程持锁拖慢 PTY IO 线程。
        struct CellSnap {
            line: i32,
            col: usize,
            ch: char,
            fg: Color,
            bg: Color,
            flags: Flags,
            selected: bool,
            is_cursor: bool,
        }
        let mut snap_rows: Vec<Vec<CellSnap>> = Vec::new();
        let mut has_selection = false;
        if let Some(session) = &self.session {
            let term = session.term.lock();
            let content = term.renderable_content();
            let selection = content.selection;
            has_selection = selection.is_some();
            let display_offset = content.display_offset as i32;
            let mut current_row: Option<i32> = None;
            for indexed in content.display_iter {
                let point = indexed.point;
                let row = point.line.0 + display_offset;
                if row < 0 {
                    continue;
                }
                if current_row != Some(row) {
                    current_row = Some(row);
                    snap_rows.push(Vec::new());
                }
                let cell: &Cell = indexed.cell;
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                let selected =
                    selection.is_some_and(|range| point >= range.start && point <= range.end);
                let is_cursor = content.cursor.point == point
                    && content.mode.contains(TermMode::SHOW_CURSOR)
                    && !self.exited;
                snap_rows
                    .last_mut()
                    .expect("row pushed above")
                    .push(CellSnap {
                        line: point.line.0,
                        col: point.column.0,
                        ch: if cell.c == '\0' { ' ' } else { cell.c },
                        fg: cell.fg,
                        bg: cell.bg,
                        flags: cell.flags,
                        selected,
                        is_cursor,
                    });
            }
        }
        // 锁外：颜色解析 + 同属性连续单元格合并为 Run。
        let mut rows: Vec<Vec<Run>> = Vec::with_capacity(snap_rows.len());
        for snap_row in snap_rows {
            // 本行 URL 列区间（下划线 + 强调色，Cmd/Ctrl+点击打开）。
            let row_line = snap_row.first().map(|c| c.line);
            let row_string: String = snap_row.iter().map(|c| c.ch).collect();
            let row_cols: Vec<usize> = snap_row.iter().map(|c| c.col).collect();
            let url_ranges: Vec<(usize, usize)> = detect_urls(&row_string)
                .into_iter()
                .filter(|(a, b, _)| *b > *a && *b <= row_cols.len())
                .map(|(a, b, _)| (row_cols[a], row_cols[b - 1]))
                .collect();
            // 本行搜索匹配（预过滤，避免逐单元格扫全部匹配）。
            let row_matches: Vec<(usize, usize, bool)> = if self.search_open {
                self.search_matches
                    .iter()
                    .enumerate()
                    .filter(|(_, m)| Some(m.line) == row_line)
                    .map(|(i, m)| (m.start_col, m.end_col, i == self.search_current))
                    .collect()
            } else {
                Vec::new()
            };
            let mut row_runs: Vec<Run> = Vec::new();
            for cell in snap_row {
                let is_url = url_ranges
                    .iter()
                    .any(|(a, b)| cell.col >= *a && cell.col <= *b);
                // 搜索匹配：当前匹配强高亮，其余弱高亮。
                let match_kind = row_matches
                    .iter()
                    .find(|(a, b, _)| cell.col >= *a && cell.col <= *b)
                    .map(|(_, _, current)| *current);
                let mut fg = resolve_color(cell.fg, &palette);
                let mut bg = resolve_color(cell.bg, &palette);
                if cell.flags.contains(Flags::INVERSE) {
                    std::mem::swap(&mut fg, &mut bg);
                }
                if cell.flags.contains(Flags::DIM) {
                    fg = fg.opacity(0.6);
                }
                if cell.flags.contains(Flags::HIDDEN) {
                    fg = bg;
                }
                if is_url && !cell.selected {
                    fg = colors.accent_text;
                }
                match match_kind {
                    Some(true) => {
                        bg = colors.accent;
                        fg = colors.accent_fg;
                    }
                    Some(false) => {
                        bg = colors.warning.opacity(0.4);
                    }
                    None => {}
                }
                if cell.selected {
                    bg = colors.selection_bg;
                }
                if cell.is_cursor {
                    std::mem::swap(&mut fg, &mut bg);
                    if bg == palette.bg {
                        bg = palette.cursor;
                        fg = palette.bg;
                    }
                }
                let bold = cell.flags.contains(Flags::BOLD);
                let italic = cell.flags.contains(Flags::ITALIC);
                let underline = cell.flags.intersects(Flags::ALL_UNDERLINES) || is_url;
                match row_runs.last_mut() {
                    Some(run)
                        if run.fg == fg
                            && run.bg == bg
                            && run.bold == bold
                            && run.italic == italic
                            && run.underline == underline =>
                    {
                        run.text.push(cell.ch);
                    }
                    _ => row_runs.push(Run {
                        text: cell.ch.to_string(),
                        fg,
                        bg,
                        bold,
                        italic,
                        underline,
                    }),
                }
            }
            rows.push(row_runs);
        }

        let title = self
            .title
            .clone()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| {
                if self.shell_label.is_empty() {
                    tr("Terminal", "终端").to_string()
                } else {
                    self.shell_label.clone()
                }
            });
        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap_2()
            .h(px(HEADER_HEIGHT))
            .px_2()
            .bg(colors.chrome_bg)
            .border_b_1()
            .border_color(colors.border)
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(theme::ui_font_size_xs()))
                    .text_color(colors.text_secondary)
                    .child(SharedString::from(title)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_shrink_0()
                    .gap_1()
                    .child(
                        FlintButton::icon_only(FlintIconName::Search)
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Xs)
                            .muted(true)
                            .active(self.search_open)
                            .tooltip(tr("Search", "搜索"))
                            .render(&colors)
                            .id("terminal-search")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_search(cx);
                                this.focus.focus(window, cx);
                            })),
                    )
                    .when(has_selection, |row| {
                        row.child(
                            FlintButton::icon_only(FlintIconName::Copy)
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Xs)
                                .muted(true)
                                .tooltip(tr("Copy", "复制"))
                                .render(&colors)
                                .id("terminal-copy")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.copy_selection(cx);
                                })),
                        )
                    })
                    .child(
                        FlintButton::icon_only(FlintIconName::RefreshCw)
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Xs)
                            .muted(true)
                            .tooltip(tr("Restart", "重启"))
                            .render(&colors)
                            .id("terminal-restart")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.restart(None, cx);
                            })),
                    ),
            );

        // 搜索栏：查询串 + 计数 + 上/下一个 + 关闭。键盘输入由
        // handle_search_key 消费，焦点仍在终端面板上。
        let search_bar = self.search_open.then(|| {
            let count = if self.search_query.is_empty() {
                String::new()
            } else if self.search_matches.is_empty() {
                tr("No results", "无结果").to_string()
            } else if self.search_matches.len() >= SEARCH_MATCH_CAP {
                format!("{}/{}+", self.search_current + 1, SEARCH_MATCH_CAP)
            } else {
                format!("{}/{}", self.search_current + 1, self.search_matches.len())
            };
            let query_display = if self.search_query.is_empty() {
                tr("Search terminal…", "搜索终端内容…").to_string()
            } else {
                format!("{}▌", self.search_query)
            };
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .h(px(SEARCH_HEIGHT))
                .px_2()
                .bg(colors.chrome_bg)
                .border_b_1()
                .border_color(colors.border)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .px_2()
                        .py(px(2.0))
                        .rounded(px(theme::RADIUS_SM))
                        .bg(colors.surface_input)
                        .border_1()
                        .border_color(colors.border)
                        .font_family(mono)
                        .text_size(px(theme::ui_font_size_xs()))
                        .text_color(if self.search_query.is_empty() {
                            colors.text_muted
                        } else {
                            colors.text
                        })
                        .child(SharedString::from(query_display)),
                )
                .child(
                    div()
                        .text_size(px(theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(SharedString::from(count)),
                )
                .child(
                    FlintButton::new(tr("Prev", "上一个"))
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .muted(true)
                        .render(&colors)
                        .id("terminal-search-prev")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.goto_match(-1, cx);
                        })),
                )
                .child(
                    FlintButton::new(tr("Next", "下一个"))
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .muted(true)
                        .render(&colors)
                        .id("terminal-search-next")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.goto_match(1, cx);
                        })),
                )
                .child(
                    FlintButton::new(tr("Close", "关闭"))
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .muted(true)
                        .render(&colors)
                        .id("terminal-search-close")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.search_open = false;
                            cx.notify();
                        })),
                )
        });

        let mut grid = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .px(px(PADDING))
            .bg(palette.bg);
        if let Some(err) = &self.spawn_error {
            grid = grid.child(
                div()
                    .text_size(px(font_size))
                    .text_color(colors.danger)
                    .child(SharedString::from(format!(
                        "{}: {err}",
                        tr("Failed to start shell", "启动 shell 失败")
                    ))),
            );
        } else if self.session.is_none() {
            grid = grid.child(
                div()
                    .text_size(px(font_size))
                    .text_color(colors.text_muted)
                    .child(tr("Terminal not started", "终端未启动")),
            );
        } else {
            for row in rows {
                let mut line = div()
                    .flex()
                    .flex_row()
                    .h(px(self.cell_h))
                    .whitespace_nowrap()
                    .overflow_hidden();
                for run in row {
                    let mut span = div()
                        .font_family(mono)
                        .text_size(px(font_size))
                        .line_height(px(self.cell_h))
                        .text_color(run.fg)
                        .bg(run.bg)
                        .child(SharedString::from(run.text));
                    if run.bold {
                        span = span.font_weight(FontWeight::BOLD);
                    }
                    if run.italic {
                        span = span.italic();
                    }
                    if run.underline {
                        span = span.underline();
                    }
                    line = line.child(span);
                }
                grid = grid.child(line);
            }
            if self.exited {
                grid = grid.child(
                    div()
                        .text_size(px(font_size))
                        .text_color(colors.text_muted)
                        .child(tr(
                            "[process exited — press Enter to restart]",
                            "[进程已退出 — 按回车重启]",
                        )),
                );
            }
        }

        let bounds_cell = self.bounds.clone();
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .bg(palette.bg)
            .track_focus(&self.focus)
            .key_context("Terminal")
            .on_action(cx.listener(
                |this,
                 _: &crate::platform::menus::app_actions::ToggleTerminalSearch,
                 _window,
                 cx| {
                    this.toggle_search(cx);
                },
            ))
            .on_action(cx.listener(
                |this, _: &crate::platform::menus::app_actions::ClearTerminal, _window, cx| {
                    this.clear_scrollback(cx);
                },
            ))
            .on_action(cx.listener(
                |this, _: &crate::platform::menus::app_actions::TerminalTab, window, cx| {
                    this.handle_tab_action(false, window, cx);
                },
            ))
            .on_action(cx.listener(
                |this, _: &crate::platform::menus::app_actions::TerminalTabPrev, window, cx| {
                    this.handle_tab_action(true, window, cx);
                },
            ))
            .on_action(
                cx.listener(|this, _: &crate::ui_kit::prelude::Copy, _window, cx| {
                    this.copy_selection(cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::ui_kit::prelude::Paste, _window, cx| {
                    if this.search_open {
                        if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) {
                            let first = text.lines().next().unwrap_or("").trim();
                            this.search_query.push_str(first);
                            this.search_current = 0;
                            this.recompute_search(true);
                            cx.notify();
                        }
                    } else {
                        this.paste_clipboard(cx);
                    }
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::ui_kit::prelude::SelectAll, _window, cx| {
                    this.select_all(cx);
                }),
            )
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _window, cx| {
                this.handle_key(ev, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    let Some(point) = this.point_at(ev.position) else {
                        return;
                    };
                    // Cmd（macOS）/ Ctrl（其它）+ 点击打开 URL，
                    // 普通点击仍是选区，不抢。
                    let link_mod = if cfg!(target_os = "macos") {
                        ev.modifiers.platform
                    } else {
                        ev.modifiers.control
                    };
                    if link_mod {
                        if let Some(url) = this.url_at_point(point) {
                            cx.open_url(&url);
                            cx.stop_propagation();
                            return;
                        }
                    }
                    if let Some(session) = &this.session {
                        // 双击选词、三击选行（主流终端行为）。
                        let ty = match ev.click_count {
                            2 => SelectionType::Semantic,
                            n if n >= 3 => SelectionType::Lines,
                            _ => SelectionType::Simple,
                        };
                        let mut term = session.term.lock();
                        term.selection = Some(Selection::new(ty, point, Side::Left));
                        this.selecting = true;
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _ev: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    // 右键：有选区复制、无选区粘贴（Windows
                    // Terminal 式），省一次快捷键往返。
                    if !this.copy_selection(cx) {
                        this.paste_clipboard(cx);
                    }
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _window, cx| {
                if this.selecting {
                    if let (Some(session), Some(point)) =
                        (&this.session, this.point_at(ev.position))
                    {
                        let mut term = session.term.lock();
                        if let Some(selection) = term.selection.as_mut() {
                            selection.update(point, Side::Right);
                        }
                        cx.notify();
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _ev: &MouseUpEvent, _window, _cx| {
                    this.selecting = false;
                }),
            )
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _window, cx| {
                if let Some(session) = &this.session {
                    let delta = match ev.delta {
                        ScrollDelta::Lines(lines) => lines.y as i32,
                        ScrollDelta::Pixels(pixels) => {
                            // 累计像素余量：触控板单事件常小于一个
                            // cell 高，逐事件截断会让慢速滑动无滚动。
                            this.scroll_remainder += f32::from(pixels.y);
                            let cell_h = this.cell_h.max(1.0);
                            let lines = (this.scroll_remainder / cell_h) as i32;
                            this.scroll_remainder -= lines as f32 * cell_h;
                            lines
                        }
                    };
                    if delta != 0 {
                        // 滚轮向上（delta 为正）看历史，与 GPUI
                        // ScrollDelta 方向一致时取正。
                        session.term.lock().scroll_display(Scroll::Delta(delta));
                        cx.notify();
                        cx.stop_propagation();
                    }
                }
            }))
            .child(header)
            .when_some(search_bar, |el, bar| el.child(bar))
            .child(grid)
            .child(
                canvas(
                    move |bounds, _window, _cx| {
                        bounds_cell.set(Some(bounds));
                    },
                    |_bounds, _prepaint, _window, _cx| {},
                )
                .absolute()
                .inset_0(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_key_covers_control_and_navigation() {
        assert_eq!(
            encode_key("enter", None, false, false, false, false, false),
            Some(b"\r".to_vec())
        );
        assert_eq!(
            encode_key("c", Some("c"), true, false, false, false, false),
            Some(vec![3])
        );
        assert_eq!(
            encode_key("up", None, false, false, false, false, false),
            Some(b"\x1b[A".to_vec())
        );
        // APP_CURSOR 模式方向键走 SS3。
        assert_eq!(
            encode_key("up", None, false, false, false, false, true),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(
            encode_key("x", Some("x"), false, true, false, false, false),
            Some(b"\x1bx".to_vec())
        );
        // Opt+Left / Opt+Right 按词移动（ESC b / ESC f）。
        assert_eq!(
            encode_key("left", None, false, true, false, false, false),
            Some(b"\x1bb".to_vec())
        );
        assert_eq!(
            encode_key("right", None, false, true, false, false, false),
            Some(b"\x1bf".to_vec())
        );
        // Cmd+Backspace 删除到行首（Ctrl+U / 0x15）。
        assert_eq!(
            encode_macos_shortcut("backspace", false, false, true),
            Some(vec![0x15])
        );
        assert_eq!(
            encode_macos_shortcut("backspace", false, false, false),
            None
        );
        // Cmd+Left / Cmd+Right 跳到行首 / 行尾（Ctrl+A / Ctrl+E）。
        assert_eq!(
            encode_macos_shortcut("left", false, false, true),
            Some(vec![0x01])
        );
        assert_eq!(
            encode_macos_shortcut("right", false, false, true),
            Some(vec![0x05])
        );
        assert_eq!(encode_macos_shortcut("left", false, false, false), None);
        // Cmd 组合不进 PTY。
        assert_eq!(
            encode_key("c", Some("c"), false, false, true, false, false),
            None
        );
        assert_eq!(
            encode_key("a", Some("a"), false, false, false, false, false),
            Some(b"a".to_vec())
        );
    }

    #[test]
    fn encode_key_tab_shift_tab_ctrl_i_and_escape() {
        assert_eq!(
            encode_key("tab", None, false, false, false, false, false),
            Some(vec![b'\t'])
        );
        assert_eq!(
            encode_key("tab", None, false, false, false, true, false),
            Some(b"\x1b[Z".to_vec())
        );
        assert_eq!(
            encode_key("i", Some("i"), true, false, false, false, false),
            Some(vec![0x09])
        );
        assert_eq!(
            encode_key("escape", None, false, false, false, false, false),
            Some(vec![0x1b])
        );
    }

    #[test]
    fn detect_urls_trims_punctuation_and_adds_scheme() {
        let urls = detect_urls("see https://example.com/a(b), and www.rust-lang.org/x.");
        assert_eq!(urls.len(), 2);
        assert_eq!(urls[0].2, "https://example.com/a(b)");
        assert_eq!(urls[1].2, "https://www.rust-lang.org/x");
        // 裸 scheme / 无点主机不当链接。
        assert_eq!(
            detect_urls("http://localhost:8080/x")[0].2,
            "http://localhost:8080/x"
        );
        assert!(detect_urls("www. foo").is_empty());
        let bracketed = detect_urls("[docs](https://example.com/guide)");
        assert_eq!(bracketed[0].2, "https://example.com/guide");
    }

    #[test]
    fn find_line_matches_case_insensitive_non_overlapping() {
        assert_eq!(find_line_matches("Error error ERROR", "error").len(), 3);
        assert_eq!(find_line_matches("aaa", "aa"), vec![(0, 2)]);
        assert!(find_line_matches("abc", "").is_empty());
        assert!(find_line_matches("abc", "d").is_empty());
    }

    #[test]
    fn normalize_copy_text_trims_padding() {
        assert_eq!(
            normalize_copy_text("ls -la   \nfoo\t \n\n  \n"),
            "ls -la\nfoo"
        );
        assert_eq!(normalize_copy_text(""), "");
        assert_eq!(normalize_copy_text("a\n\nb"), "a\n\nb");
    }

    #[test]
    fn paste_bytes_bracketed_and_newlines() {
        assert_eq!(paste_bytes("a\nb", false), b"a\rb".to_vec());
        assert_eq!(
            paste_bytes("a\r\nb", true),
            b"\x1b[200~a\rb\x1b[201~".to_vec()
        );
    }
}
