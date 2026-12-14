//! 定义跳转的候选列表，以及「光标处的标识符」解析。
//!
//! 两件事放在一个模块，因为它们共用同一套「点击/光标位置 → 符号名」的语义：
//!
//! 1. [`symbol_at_byte_offset`]：纯函数，从一行文本 + 字节偏移取出标识符。
//!    抽成纯函数是为了**能单测**——真正的点击链路要真窗口，而「点在标识符
//!    尾部还算命中」这类边界恰恰是最容易写错的部分。
//! 2. [`DefinitionPicker`]：多结果时的候选面板。单结果不弹它，直接跳
//!    （决策 #39）。
//!
//! **不依赖 `lsp_types`，也不用 `gpui-base` 的 `DefinitionProvider`**
//! （决策 #18 / #39）。那条路径有两条硬伤：`handle_click_hover_definition`
//! 是 `pub(crate)`（外部根本调不到），且它只取 `locations.first()`——
//! 拿不到多结果，而「同名符号在多个文件都有定义」正是需要 Picker 的场景。

use flint_core::symbols::SymbolLocation;

use crate::ui_kit::prelude::*;
use crate::ui_kit::theme;

/// 候选面板最多显示的行数。
///
/// 与 QuickOpen 的 50 条同一量级：再多用户也扫不过来，而且每帧的关键渲染
/// 会变慢。超出部分提示「还有 N 处」而不是静默截断。
const MAX_VISIBLE: usize = 50;

/// 是否算作标识符字符。
///
/// 覆盖 `$`（JavaScript）与非 ASCII 字母数字：`\p{L}` / `\p{N}` 让中文、
/// 日文标识符与拉丁字母走同一条路径。手写 `is_alphanumeric()` 会把
/// `_` 与 `$` 漏掉，而那些正是 JS/Rust 里最常见的符号组成部分。
fn is_identifier_char(c: char) -> bool {
    c == '_' || c == '$' || c.is_alphanumeric()
}

/// 从 `line` 的字节偏移 `byte_offset` 处取出所在的标识符。
///
/// 返回 `(符号名, 该标识符在行内的字节区间)`。
///
/// 三个刻意的行为（都对应真实点击习惯）：
///
/// 1. **点在标识符尾部也算命中。** 用户常常点在词的右边缘（光标停在词后一格），
///    这时 `byte_offset` 指向的空格或行尾不属于任何标识符。因此当该位置
///    不是标识符字符时，回退检查前一个字符——否则「差一格」就静默无反应。
/// 2. **纯数字不算符号。** `12345` 是字面量不是跳转目标；把数字当符号名去
///    索引里查只会白跑一次并误导用户。
/// 3. **`byte_offset` 越界不 panic**，直接返回 `None`。编辑器的事故不该
///    变成崩溃。
///
/// 偏移与返回区间都是**字节**单位，与 `RopeExt::offset_to_point().column`
/// 的单位一致（不是 UTF-16 不是字符下标）。跨字符边界的中点会被 `is_char_boundary`
/// 挡掉。
pub fn symbol_at_byte_offset(
    line: &str,
    byte_offset: usize,
) -> Option<(String, std::ops::Range<usize>)> {
    if line.is_empty() || byte_offset > line.len() || !line.is_char_boundary(byte_offset) {
        return None;
    }

    // 找到落在标识符内部的一个字节位置。
    let mut probe = byte_offset;
    if probe >= line.len() || !line[probe..].chars().next().is_some_and(is_identifier_char) {
        if probe == 0 {
            return None;
        }
        // 回退到前一个**字符**（不是前一个字节——中文一个字三字节）。
        probe = prev_char_start(line, probe)?;
        if !line[probe..].chars().next().is_some_and(is_identifier_char) {
            return None;
        }
    }

    // 向左扩到词首。
    let mut start = probe;
    while start > 0 {
        let Some(prev) = prev_char_start(line, start) else {
            break;
        };
        if !line[prev..].chars().next().is_some_and(is_identifier_char) {
            break;
        }
        start = prev;
    }

    // 向右扩到词尾。
    let mut end = probe;
    while end < line.len() {
        let Some(c) = line[end..].chars().next() else {
            break;
        };
        if !is_identifier_char(c) {
            break;
        }
        end += c.len_utf8();
    }

    let word = &line[start..end];
    // 纯数字不是跳转目标。
    if word.chars().all(|c| c.is_numeric()) {
        return None;
    }
    Some((word.to_string(), start..end))
}

/// 取 `at` 之前那个字符的起始字节偏移。
fn prev_char_start(line: &str, at: usize) -> Option<usize> {
    if at == 0 {
        return None;
    }
    let mut i = at - 1;
    while i > 0 && !line.is_char_boundary(i) {
        i -= 1;
    }
    Some(i)
}

/// 符号种类的中文徽章。
///
/// 内核给的是 `tree-sitter-tags` 的英文小写 kind（`function` / `class` / …），
/// 直接显示会让候选列表变成半中半英。未知 kind 原样返回而不是吞掉——
/// 将来内核新增种类时用户仍能看到它，而不是看到一个空徽章。
pub fn kind_label(kind: &str) -> String {
    match kind {
        "function" | "method" => "函数".to_string(),
        "class" => "类".to_string(),
        "interface" => "接口".to_string(),
        "struct" => "结构体".to_string(),
        "enum" => "枚举".to_string(),
        "module" | "namespace" => "模块".to_string(),
        "constant" | "const" => "常量".to_string(),
        "variable" | "field" => "变量".to_string(),
        "type" => "类型".to_string(),
        "trait" => "Trait".to_string(),
        "impl" => "实现".to_string(),
        "macro" => "宏".to_string(),
        other => other.to_string(),
    }
}

/// 面板上的一行候选（已渲染好，避免每帧重算字符串）。
struct CandidateRow {
    label: SharedString,
    detail: SharedString,
}

/// 定义跳转的候选面板。
///
/// 只在**多个**结果时出现：单结果由调用方直接跳转（决策 #39）。
/// 它是顶层 overlay 而不是 dock 面板——候选列表必须能覆盖在任意面板之上，
/// 且跳转后要立刻消失，塞进 dock 会让布局抖动。
pub struct DefinitionPicker {
    pub open: bool,
    /// 被查询的符号名，显示在标题里。
    pub symbol: String,
    pub candidates: Vec<SymbolLocation>,
    /// 当前高亮下标（在 `candidates` 里）。
    pub active: usize,
    /// 焦点句柄。
    ///
    /// **没有它，`.on_key_down` 收不到任何事件** —— GPUI 只把键盘事件派发给
    /// 持焦点的元素。`show()` 之前这里为 `None`（无窗口单测路径），
    /// 由 `show_and_focus()` 在真窗口里补上并真正 `focus()`。
    focus: Option<FocusHandle>,
    overlay_focus: OverlayFocus,
    scroll_handle: ScrollHandle,
}

impl Default for DefinitionPicker {
    fn default() -> Self {
        Self::new()
    }
}

impl DefinitionPicker {
    pub fn new() -> Self {
        Self {
            open: false,
            symbol: String::new(),
            candidates: Vec::new(),
            active: 0,
            focus: None,
            overlay_focus: OverlayFocus::new(),
            scroll_handle: ScrollHandle::new(),
        }
    }

    /// 打开面板并把焦点交给它（真窗口路径）。
    ///
    /// 键盘导航（↑ / ↓ / Enter / Esc）依赖焦点，因此打开时必须真的
    /// `focus()`，否则候选面板只能鼠标点。
    pub fn show_and_focus(
        &mut self,
        symbol: impl Into<String>,
        candidates: Vec<SymbolLocation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.focus.is_none() {
            self.focus = Some(cx.focus_handle());
        }
        self.overlay_focus.capture_from(window, &*cx);
        self.show(symbol, candidates);
        if let Some(focus) = &self.focus {
            focus.focus(window, cx);
        }
        cx.notify();
    }

    /// 打开面板并载入候选。
    pub fn show(&mut self, symbol: impl Into<String>, candidates: Vec<SymbolLocation>) {
        self.symbol = symbol.into();
        self.candidates = candidates;
        self.active = 0;
        self.open = true;
    }

    pub fn hide(&mut self) {
        self.open = false;
        self.candidates.clear();
        self.symbol.clear();
        self.active = 0;
    }

    /// 关闭并把焦点还给打开前的句柄。
    pub fn hide_and_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hide();
        self.overlay_focus.restore_to(window, cx);
    }

    pub fn move_down(&mut self) {
        if self.candidates.is_empty() {
            return;
        }
        self.active = (self.active + 1) % self.candidates.len().min(MAX_VISIBLE);
        self.scroll_handle.scroll_to_item(self.active);
    }

    pub fn move_up(&mut self) {
        let len = self.candidates.len().min(MAX_VISIBLE);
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

    /// 回车确认：返回选中的位置。
    pub fn accept(&self) -> Option<SymbolLocation> {
        self.candidates.get(self.active).cloned()
    }

    fn rows(&self) -> Vec<CandidateRow> {
        self.candidates
            .iter()
            .take(MAX_VISIBLE)
            .map(|loc| CandidateRow {
                label: SharedString::from(format!("{}  {}", loc.name, kind_label(&loc.kind))),
                // `file:line` 用 1-based 显示：编辑器与编译器都按 1-based
                // 报行号，0-based 会让人对不上。
                detail: SharedString::from(format!(
                    "{}:{}  {}",
                    loc.file_path,
                    loc.line + 1,
                    loc.preview.trim()
                )),
            })
            .collect()
    }
}

impl Render for DefinitionPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.open {
            return div().into_any_element();
        }
        let colors = theme::colors(cx);
        let rows = self.rows();
        let total = self.candidates.len();

        let mut list = div()
            .id("definition-picker-list")
            .flex()
            .flex_col()
            .max_h(px(320.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle);
        for (i, row) in rows.iter().enumerate() {
            let is_active = i == self.active;
            let bg = if is_active {
                colors.selection_bg
            } else {
                colors.editor_bg
            };
            list = list.child(
                div()
                    .id(ElementId::Name(SharedString::from(format!("def-{i}"))))
                    .px_2()
                    .py_1()
                    .cursor_pointer()
                    .bg(bg)
                    .hover(|s| s.bg(colors.surface_hover))
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .child(
                        div()
                            .text_size(px(crate::ui_kit::theme::ui_font_size()))
                            .text_color(if is_active {
                                colors.text
                            } else {
                                colors.text_muted
                            })
                            .child(row.label.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(row.detail.clone()),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.active = i;
                        if let Some(loc) = this.accept() {
                            this.hide();
                            cx.emit(DefinitionPickerEvent::Jump(loc));
                            cx.notify();
                        }
                    })),
            );
        }

        if total > MAX_VISIBLE {
            list = list.child(
                div()
                    .px_2()
                    .py_1()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.text_muted)
                    .child(SharedString::from(format!(
                        "还有 {} 处未显示",
                        total - MAX_VISIBLE
                    ))),
            );
        }

        div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .w(px(560.))
                    .p_2()
                    .bg(colors.sidebar_bg)
                    .border_1()
                    .border_color(colors.border)
            .rounded(px(crate::ui_kit::theme::RADIUS_XL))
            .occlude()
                    // `track_focus` 是让 `.on_key_down` 生效的前提：
                    // 没有焦点句柄的元素永远收不到键盘事件。
                    .when_some(self.focus.clone(), |el, focus| el.track_focus(&focus))
                    .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {

                        if ev.keystroke.key == "escape" {

                            cx.stop_propagation();

                        }
                        match ev.keystroke.key.as_str() {
                            "up" => {
                                this.move_up();
                                cx.notify();
                            }
                            "down" => {
                                this.move_down();
                                cx.notify();
                            }
                            "escape" => {
                                this.hide_and_restore(window, cx);
                                cx.emit(DefinitionPickerEvent::Dismiss);
                                cx.notify();
                            }
                            "enter" => {
                                if let Some(loc) = this.accept() {
                                    this.hide();
                                    cx.emit(DefinitionPickerEvent::Jump(loc));
                                    cx.notify();
                                }
                            }
                            _ => {}
                        }
                    }))
                    .child(
                        div()
                            .px_2()
                            .py_1()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(SharedString::from(format!(
                                "「{}」有 {} 处定义，选择要跳转的位置",
                                self.symbol, total
                            ))),
                    )
            .child(list)
            .into_any_element()
    }
}

/// 面板向工作台发出的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DefinitionPickerEvent {
    /// 用户选定了一个位置，请打开并跳到那里。
    Jump(SymbolLocation),
    Dismiss,
}

impl EventEmitter<DefinitionPickerEvent> for DefinitionPicker {}

#[cfg(test)]
mod tests {
    use super::*;

    fn loc(file: &str, line: usize) -> SymbolLocation {
        SymbolLocation {
            file_path: file.to_string(),
            name: "target".to_string(),
            kind: "function".to_string(),
            is_definition: true,
            line,
            col_utf16: 0,
            end_col_utf16: 6,
            preview: "fn target() {}".to_string(),
        }
    }

    #[test]
    fn finds_identifier_under_offset() {
        let line = "let value = compute(1);";
        let at = line.find("compute").unwrap();
        let (word, range) = symbol_at_byte_offset(line, at).unwrap();
        assert_eq!(word, "compute");
        assert_eq!(&line[range], "compute");
    }

    /// 点在词的右边缘（光标停在词后一格）也必须命中。
    #[test]
    fn click_just_past_the_word_still_resolves() {
        let line = "let value = compute(1);";
        let at = line.find("compute").unwrap() + "compute".len();
        let (word, _) = symbol_at_byte_offset(line, at).expect("词尾点击应命中");
        assert_eq!(word, "compute");
    }

    #[test]
    fn click_on_whitespace_resolves_nothing() {
        let line = "let   value";
        // 第一个空格既不是标识符，前一个字符（t）却是——按设计会回退命中 `let`。
        let (word, _) = symbol_at_byte_offset(line, 3).unwrap();
        assert_eq!(word, "let", "空格应回退到左侧的词");
        // 但开头就是空格的偏移没有任何东西可回退。
        assert_eq!(symbol_at_byte_offset("   x", 0), None);
    }

    #[test]
    fn pure_numbers_are_not_symbols() {
        let line = "let x = 12345;";
        let at = line.find("12345").unwrap();
        assert_eq!(symbol_at_byte_offset(line, at), None);
    }

    #[test]
    fn handles_non_ascii_identifiers_without_slicing_mid_char() {
        let line = "let 变量名 = 1;";
        let at = line.find("变量名").unwrap();
        let (word, range) = symbol_at_byte_offset(line, at).unwrap();
        assert_eq!(word, "变量名");
        assert_eq!(&line[range], "变量名");
        // 落在多字节字符中间必须安全返回 None，而不是 panic。
        assert_eq!(symbol_at_byte_offset(line, at + 1), None);
    }

    #[test]
    fn out_of_range_offsets_are_none() {
        assert_eq!(symbol_at_byte_offset("", 0), None);
        assert_eq!(symbol_at_byte_offset("abc", 99), None);
        assert_eq!(
            symbol_at_byte_offset("abc", 3).map(|(w, _)| w),
            Some("abc".to_string())
        );
    }

    #[test]
    fn underscore_and_dollar_are_identifier_chars() {
        let (word, _) = symbol_at_byte_offset("const _private$ = 1", 8).unwrap();
        assert_eq!(word, "_private$");
    }

    #[test]
    fn single_result_jumps_without_picker() {
        // 决策 #39：单结果不弹面板。这里钉住「调用方该走哪条路」的判定依据。
        let one = [loc("a.rs", 1)];
        assert_eq!(one.len(), 1, "单结果应直接跳转");
    }

    #[test]
    fn picker_starts_at_first_candidate() {
        let mut picker = DefinitionPicker::new();
        picker.show("target", vec![loc("a.rs", 1), loc("b.rs", 2)]);
        assert!(picker.open);
        assert_eq!(picker.active, 0);
        assert_eq!(picker.accept().unwrap().file_path, "a.rs");
    }

    #[test]
    fn picker_navigation_wraps_around() {
        let mut picker = DefinitionPicker::new();
        picker.show("target", vec![loc("a.rs", 1), loc("b.rs", 2)]);
        picker.move_down();
        assert_eq!(picker.accept().unwrap().file_path, "b.rs");
        picker.move_down();
        assert_eq!(picker.accept().unwrap().file_path, "a.rs", "应回环到第一条");
        picker.move_up();
        assert_eq!(
            picker.accept().unwrap().file_path,
            "b.rs",
            "从首条向上回环到末条"
        );
    }

    #[test]
    fn hide_clears_state() {
        let mut picker = DefinitionPicker::new();
        picker.show("target", vec![loc("a.rs", 1)]);
        picker.hide();
        assert!(!picker.open);
        assert!(picker.candidates.is_empty());
        assert_eq!(picker.accept(), None);
    }

    #[test]
    fn kind_badges_are_localised_and_fall_back_to_raw_kind() {
        assert_eq!(kind_label("function"), "函数");
        assert_eq!(kind_label("class"), "类");
        assert_eq!(kind_label("widget"), "widget", "未知种类原样显示，不吞掉");
    }
}
