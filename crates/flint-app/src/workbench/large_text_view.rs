//! 超大文本只读分块视图（>32 MiB）。
//!
//! 与图片 / 二进制 / 归档 Tab 同理不建编辑器实体：打开时只读
//! 文件头探测编码，行索引在后台流式构建，渲染用
//! `uniform_list` 虚拟化，只把可视行区间从磁盘分块读出来。
//! 300 MiB 文件的常驻内存只剩稀疏索引与一小块行缓存。
//! 只读是刻意的：编辑器 rope 承载不了这个量级，假装可编辑
//! 只会重演「打不开 / 卡死」；横幅明示只读与原因。

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use crate::i18n::tr;
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme;
use flint_core::text::large_file::{read_lines, LargeTextIndex};

use super::image_view::format_byte_size;
use super::tabs::TabHost;

/// 行缓存：最近读出的一段行（区间 + 内容）。
/// `uniform_list` 的 processor 在布局期回调，同一区间会被
/// 反复请求，缓存避免每帧 seek 读盘。
#[derive(Default)]
struct LineCache {
    start: usize,
    lines: Vec<String>,
}

/// 一个超大文本 Tab 的视图状态（按路径存在 TabHost 里）。
pub struct LargeTextTabState {
    /// 唯一代次：后台索引回来时核对，防止关掉又重开后
    /// 旧任务把索引写进新视图。
    pub id: u64,
    pub abs_path: PathBuf,
    pub byte_len: u64,
    /// 后台索引完成前为 `None`，横幅显示索引中。
    pub index: Option<Arc<LargeTextIndex>>,
    pub error: Option<String>,
    pub scroll: UniformListScrollHandle,
    /// 点击选中的行（高亮用）。
    pub selected_line: Option<usize>,
    /// 索引未就绪时记下的跳转目标行（全局搜索 / 定义跳转）。
    pub pending_line: Option<usize>,
    cache: RefCell<LineCache>,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

impl LargeTextTabState {
    pub fn new(abs_path: PathBuf, byte_len: u64) -> Self {
        Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            abs_path,
            byte_len,
            index: None,
            error: None,
            scroll: UniformListScrollHandle::new(),
            selected_line: None,
            pending_line: None,
            cache: RefCell::new(LineCache::default()),
        }
    }

    pub fn line_count(&self) -> usize {
        self.index.as_ref().map(|i| i.line_count).unwrap_or(0)
    }

    /// 取 `range` 内的行文本；命中缓存直接克隆可视行，
    /// 未命中则分块读一段（区间前后各扩 128 行摊薄 seek）。
    pub fn lines_for_range(&self, range: std::ops::Range<usize>) -> Vec<String> {
        let Some(index) = &self.index else {
            return Vec::new();
        };
        {
            let cache = self.cache.borrow();
            let cache_end = cache.start + cache.lines.len();
            if range.start >= cache.start && range.end <= cache_end {
                return cache.lines[range.start - cache.start..range.end - cache.start].to_vec();
            }
        }
        let load_start = range.start.saturating_sub(128);
        let load_end = (range.end + 128).min(index.line_count);
        let lines = read_lines(&self.abs_path, index, load_start..load_end).unwrap_or_default();
        let out = if range.start >= load_start && range.start - load_start < lines.len() {
            let from = range.start - load_start;
            let to = (range.end - load_start).min(lines.len());
            lines[from..to].to_vec()
        } else {
            Vec::new()
        };
        *self.cache.borrow_mut() = LineCache {
            start: load_start,
            lines,
        };
        out
    }

    pub fn invalidate_cache(&self) {
        *self.cache.borrow_mut() = LineCache::default();
    }

    fn banner_label(&self) -> String {
        let size = format_byte_size(self.byte_len);
        match (&self.index, &self.error) {
            (_, Some(error)) => format!(
                "{} · {size} · {error}",
                tr("Read-only large file", "大文件只读")
            ),
            (Some(index), None) => format!(
                "{} · {size} · {} {} · {}",
                tr("Read-only large file", "大文件只读"),
                index.line_count,
                tr("lines", "行"),
                tr("chunked view, editing disabled", "分块加载，已禁用编辑")
            ),
            (None, None) => format!(
                "{} · {size} · {}",
                tr("Read-only large file", "大文件只读"),
                tr("indexing…", "正在建索引…")
            ),
        }
    }
}

/// 渲染超大文本 Tab 主体：只读横幅 + 虚拟化行列表。
pub fn render_large_text(
    path: &str,
    state: &LargeTextTabState,
    colors: &theme::FlintEditColors,
    window: &mut Window,
    cx: &mut Context<TabHost>,
) -> AnyElement {
    let banner = div()
        .flex()
        .flex_row()
        .items_center()
        .w_full()
        .px_3()
        .py_1()
        .bg(colors.chrome_bg)
        .border_b_1()
        .border_color(colors.border)
        .text_size(px(theme::ui_font_size_xs()))
        .text_color(colors.text_muted)
        .child(state.banner_label());

    let line_count = state.line_count();
    let body: AnyElement = if line_count == 0 {
        if state.error.is_some() {
            super::preview_fallback::render_preview_fallback(
                "large-text-preview-fallback",
                state.abs_path.clone(),
                super::preview_fallback::PreviewFailureReason::IndexFailed,
                None,
                colors,
                window,
                cx,
            )
        } else {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .p_4()
                .text_size(px(theme::ui_font_size()))
                .text_color(colors.text_muted)
                .child(tr("Indexing large file…", "正在为大文件建索引…").to_string())
                .into_any_element()
        }
    } else {
        let gutter_digits = line_count.to_string().len().max(4);
        let gutter_width = gutter_digits as f32 * 8.0 + 16.0;
        let path_owned = path.to_string();
        uniform_list(
            "large-text-lines",
            line_count,
            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                let colors = theme::colors(cx);
                let mono = theme::mono_font_family(cx);
                let (lines, selected) = match this.large_text_state(&path_owned) {
                    Some(state) => (state.lines_for_range(range.clone()), state.selected_line),
                    None => (Vec::new(), None),
                };
                let mut out = Vec::with_capacity(range.len());
                for (offset, idx) in range.enumerate() {
                    let text = lines.get(offset).cloned().unwrap_or_default();
                    let is_selected = selected == Some(idx);
                    let click_path = path_owned.clone();
                    out.push(
                        div()
                            .id(ElementId::Name(SharedString::from(format!(
                                "large-line-{idx}"
                            ))))
                            .flex()
                            .flex_row()
                            .items_center()
                            .w_full()
                            .h(px(theme::editor_line_height()))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .when(is_selected, |d| d.bg(colors.selection_bg))
                            .hover(|style| style.bg(colors.surface_hover))
                            .font_family(mono)
                            .text_size(px(theme::editor_font_size_sm()))
                            .child(
                                div()
                                    .w(px(gutter_width))
                                    .flex_shrink_0()
                                    .pr_2()
                                    .text_right()
                                    .text_color(colors.text_muted)
                                    .child(format!("{}", idx + 1)),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_color(colors.text)
                                    .child(text),
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.select_large_text_line(&click_path, idx, cx);
                            })),
                    );
                }
                out
            }),
        )
        .track_scroll(&state.scroll)
        .flex_1()
        .min_h_0()
        .w_full()
        .into_any_element()
    };

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(banner)
        .child(body)
        .into_any_element()
}
