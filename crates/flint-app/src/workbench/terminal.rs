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
//! （拖拽用于文本选区）、无链接识别、IME 组合输入未接入
//! （普通按键走 `on_key_down`，组合文本不进 PTY）。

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
use alacritty_terminal::vte::ansi::{Color, NamedColor};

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
        let avail_h = f32::from(bounds.size.height) - HEADER_HEIGHT - PADDING;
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
        let y = f32::from(position.y - bounds.origin.y) - HEADER_HEIGHT;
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

    fn handle_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        // 复制 / 粘贴：macOS Cmd+C/V，其它平台 Ctrl+Shift+C/V
        // （Ctrl+C/V 本身是 shell 的中断与字面引用，不占用）。
        let copy_paste_mod = if cfg!(target_os = "macos") {
            ks.modifiers.platform && !ks.modifiers.control
        } else {
            ks.modifiers.control && ks.modifiers.shift
        };
        if copy_paste_mod && ks.key == "c" {
            if let Some(session) = &self.session {
                if let Some(text) = session.term.lock().selection_to_string() {
                    if !text.is_empty() {
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                    }
                }
            }
            cx.stop_propagation();
            return;
        }
        if copy_paste_mod && ks.key == "v" {
            if let Some(item) = cx.read_from_clipboard() {
                if let Some(text) = item.text() {
                    let bracketed = self
                        .session
                        .as_ref()
                        .is_some_and(|s| s.term.lock().mode().contains(TermMode::BRACKETED_PASTE));
                    self.write_input(paste_bytes(&text, bracketed));
                }
            }
            cx.stop_propagation();
            return;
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

/// 面板头高度（px）：标题 + 重启/关闭按钮行。
const HEADER_HEIGHT: f32 = 30.0;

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
    app_cursor: bool,
) -> Option<Vec<u8>> {
    if platform {
        return None;
    }
    let mut bytes: Vec<u8> = match key {
        "enter" => b"\r".to_vec(),
        "backspace" => vec![0x7f],
        "tab" => vec![b'\t'],
        "escape" => vec![0x1b],
        "space" if control => vec![0],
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
            ch: char,
            fg: Color,
            bg: Color,
            flags: Flags,
            selected: bool,
            is_cursor: bool,
        }
        let mut snap_rows: Vec<Vec<CellSnap>> = Vec::new();
        if let Some(session) = &self.session {
            let term = session.term.lock();
            let content = term.renderable_content();
            let selection = content.selection;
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
            let mut row_runs: Vec<Run> = Vec::new();
            for cell in snap_row {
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
                let underline = cell.flags.intersects(Flags::ALL_UNDERLINES);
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
            .h(px(HEADER_HEIGHT))
            .px_2()
            .bg(colors.chrome_bg)
            .border_b_1()
            .border_color(colors.border)
            .child(
                div()
                    .text_size(px(theme::ui_font_size_xs()))
                    .text_color(colors.text_secondary)
                    .child(SharedString::from(title)),
            )
            .child(
                div()
                    .id("terminal-restart")
                    .px_2()
                    .rounded(px(theme::RADIUS_SM))
                    .cursor_pointer()
                    .text_size(px(theme::ui_font_size_xs()))
                    .text_color(colors.text_muted)
                    .hover(|s| s.bg(colors.surface_hover))
                    .child(tr("Restart", "重启"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.restart(None, cx);
                    })),
            );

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
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _window, cx| {
                this.handle_key(ev, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    if let (Some(session), Some(point)) =
                        (&this.session, this.point_at(ev.position))
                    {
                        let mut term = session.term.lock();
                        term.selection =
                            Some(Selection::new(SelectionType::Simple, point, Side::Left));
                        this.selecting = true;
                        cx.notify();
                    }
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
            encode_key("enter", None, false, false, false, false),
            Some(b"\r".to_vec())
        );
        assert_eq!(
            encode_key("c", Some("c"), true, false, false, false),
            Some(vec![3])
        );
        assert_eq!(
            encode_key("up", None, false, false, false, false),
            Some(b"\x1b[A".to_vec())
        );
        // APP_CURSOR 模式方向键走 SS3。
        assert_eq!(
            encode_key("up", None, false, false, false, true),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(
            encode_key("x", Some("x"), false, true, false, false),
            Some(b"\x1bx".to_vec())
        );
        // Cmd 组合不进 PTY。
        assert_eq!(encode_key("c", Some("c"), false, false, true, false), None);
        assert_eq!(
            encode_key("a", Some("a"), false, false, false, false),
            Some(b"a".to_vec())
        );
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
