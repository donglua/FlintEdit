//! Markdown 预览渲染：把 `flint_core::markdown` 的 AST 画成 GPUI 元素。
//!
//! 样式全部取主题 token（`FlintEditColors`），深浅主题共用同一套
//! 渲染代码，只换色值。内联富文本走 `StyledText::with_highlights`：
//! 先把嵌套 span 展平成带组合样式的叶子段，再生成高亮区间，这样
//! 段落换行由文本系统负责，不会出现 flex 子项溢出。
//!
//! 范围说明：本地图片按 Markdown 文件所在目录解析相对路径并真加载；
//! 远程图片（http/https/data）不发起网络请求，只画占位，避免预览
//! 渲染触发外联。链接可点击：本地文档在新 Tab 打开（相对路径按
//! 当前文档目录解析，锚点定位到对应标题行），http/https/mailto
//! 交系统默认程序打开，其余 scheme 不执行、只提示。

use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use crate::i18n::tr;
use crate::ui_kit::prelude::*;
use flint_core::markdown::{MdAlign, MdBlock, MdSpan};

/// Markdown Tab 的显示模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MdMode {
    /// 只显示源码编辑器。
    Source,
    /// 左源码、右预览分栏，编辑实时刷新预览。
    Split,
    /// 只显示预览（打开 Markdown 文件的默认模式）。
    #[default]
    Preview,
}

impl MdMode {
    pub const ALL: [MdMode; 3] = [MdMode::Source, MdMode::Split, MdMode::Preview];

    pub const fn label(self) -> &'static str {
        match self {
            MdMode::Source => "Source",
            MdMode::Split => "Split",
            MdMode::Preview => "Preview",
        }
    }

    /// 快捷键循环切换：Source → Split → Preview → Source。
    pub const fn cycle(self) -> MdMode {
        match self {
            MdMode::Source => MdMode::Split,
            MdMode::Split => MdMode::Preview,
            MdMode::Preview => MdMode::Source,
        }
    }
}

/// 预览解析的文本上限：超限只解析前段并在末尾提示，避免大文件
/// 每次按键全量解析 + 建元素拖慢编辑。1 MiB 对文档类 Markdown
/// 足够宽裕，超限本身就是异常输入。
pub const MAX_PREVIEW_BYTES: usize = 1024 * 1024;

/// 预览链接点击回调：参数为链接原始地址，解析与打开由宿主负责。
pub type LinkHandler = Rc<dyn Fn(String, &mut Window, &mut App)>;

/// Markdown 链接地址的解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdLinkTarget {
    /// 本地文件（已按当前文档目录解析为绝对或基准拼接路径），
    /// `anchor` 为 `#` 后的片段（已百分号解码）。
    Local {
        path: PathBuf,
        anchor: Option<String>,
    },
    /// http/https/mailto：交系统默认程序打开。
    External(String),
    /// 其它 scheme：不执行，避免预览点击触发任意协议处理程序。
    Unsupported(String),
}

/// 解析 Markdown 链接地址。
///
/// - 相对路径以当前文档所在目录 `base_dir` 为基准，`./`、`../`
///   按词法归一化（不访问文件系统，目标不存在时由宿主提示）；
/// - 纯锚点（`#heading`）指向当前文档 `current_file` 本身；
/// - 绝对路径与 `file://` 直接使用，百分号编码解码，查询串去掉；
/// - http/https/mailto 为外部链接，其余 scheme 一律不支持。
pub fn resolve_md_link(
    url: &str,
    base_dir: Option<&Path>,
    current_file: Option<&Path>,
) -> Option<MdLinkTarget> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:")
    {
        return Some(MdLinkTarget::External(url.to_string()));
    }
    let path_part = if let Some(rest) = url.strip_prefix("file://") {
        rest
    } else if has_scheme(url) {
        return Some(MdLinkTarget::Unsupported(url.to_string()));
    } else {
        url
    };
    let (path_part, anchor) = match path_part.split_once('#') {
        Some((path, anchor)) => (path, Some(percent_decode(anchor))),
        None => (path_part, None),
    };
    let path_part = path_part.split('?').next().unwrap_or(path_part);
    let decoded = percent_decode(path_part);
    if decoded.is_empty() {
        // 纯锚点：当前文档内跳转；无当前文档时无从定位。
        return current_file.map(|file| MdLinkTarget::Local {
            path: file.to_path_buf(),
            anchor,
        });
    }
    let path = PathBuf::from(&decoded);
    let joined = if path.is_absolute() {
        path
    } else {
        match base_dir {
            Some(base) => base.join(path),
            None => return None,
        }
    };
    Some(MdLinkTarget::Local {
        path: normalize_lexical(&joined),
        anchor,
    })
}

/// 词法归一化路径：消解 `.` 与可消解的 `..`，不访问文件系统。
/// 根目录之上的 `..` 直接丢弃（与操作系统解析一致）。
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// GitHub 风格标题锚点：小写、去标点、空格转连字符。
/// 保留字母数字（含 CJK）、连字符与下划线。
pub fn heading_slug(heading: &str) -> String {
    let mut slug = String::new();
    for ch in heading.trim().chars() {
        if ch.is_whitespace() {
            slug.push('-');
        } else if ch.is_alphanumeric() || ch == '-' || ch == '_' {
            slug.extend(ch.to_lowercase());
        }
    }
    slug
}

/// 在 Markdown 源码中按锚点找标题行（1-based）。
///
/// 只认 ATX 标题（`#` 到 `######`），代码围栏内的 `#` 不算；
/// 重名标题按 GitHub 规则带 `-1`、`-2` 后缀逐个匹配。
pub fn find_heading_line(source: &str, anchor: &str) -> Option<usize> {
    let anchor = anchor.trim().trim_start_matches('#');
    if anchor.is_empty() {
        return None;
    }
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut in_fence = false;
    for (idx, line) in source.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let hashes = trimmed.chars().take_while(|c| *c == '#').count();
        if hashes == 0 || hashes > 6 {
            continue;
        }
        let rest = &trimmed[hashes..];
        if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
            continue;
        }
        // 去掉行尾可选的闭合 # 与内联标记，取纯文本标题。
        let title = rest.trim().trim_end_matches('#').trim();
        let title: String = title
            .chars()
            .filter(|c| !matches!(c, '*' | '`' | '~'))
            .collect();
        let slug = heading_slug(&title);
        let count = seen.entry(slug.clone()).or_insert(0);
        let candidate = if *count == 0 {
            slug
        } else {
            format!("{slug}-{count}")
        };
        *count += 1;
        if candidate == anchor {
            return Some(idx + 1);
        }
    }
    None
}

/// 渲染整篇预览（可滚动列）。`scroll` 由 TabHost 持有，切换模式
/// 不丢滚动位置。`base_dir` 是 Markdown 文件所在目录，
/// 本地图片的相对路径以它为基准解析。
pub fn render_preview(
    source: &str,
    colors: &FlintEditColors,
    mono_family: &str,
    scroll: &ScrollHandle,
    base_dir: Option<&Path>,
    on_link: Option<&LinkHandler>,
) -> AnyElement {
    let (text, truncated) = if source.len() > MAX_PREVIEW_BYTES {
        let mut end = MAX_PREVIEW_BYTES;
        while !source.is_char_boundary(end) {
            end -= 1;
        }
        (&source[..end], true)
    } else {
        (source, false)
    };
    let blocks = flint_core::markdown::parse_markdown(text);
    let mut column = div()
        .flex()
        .flex_col()
        .gap_3()
        .w_full()
        .max_w(px(860.))
        .px_6()
        .py_5();
    if blocks.is_empty() {
        column = column.child(
            div()
                .text_size(px(crate::ui_kit::theme::ui_font_size()))
                .text_color(colors.text_muted)
                .child(tr("(empty document)", "（空文档）")),
        );
    }
    let mut block_id = 0usize;
    for block in &blocks {
        column = column.child(render_block(
            block,
            colors,
            mono_family,
            base_dir,
            on_link,
            &mut block_id,
        ));
    }
    if truncated {
        column = column.child(
            div()
                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                .text_color(colors.warning)
                .child(tr(
                    "Document exceeds 1 MiB; preview renders only the beginning.",
                    "文档超过 1 MiB，预览只渲染前段。",
                )),
        );
    }
    div()
        .id("markdown-preview")
        .flex_1()
        .min_w_0()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .bg(colors.editor_bg)
        .child(column)
        .into_any_element()
}

fn render_block(
    block: &MdBlock,
    colors: &FlintEditColors,
    mono: &str,
    base_dir: Option<&Path>,
    on_link: Option<&LinkHandler>,
    block_id: &mut usize,
) -> AnyElement {
    *block_id += 1;
    let my_id = *block_id;
    match block {
        MdBlock::Heading { level, spans } => {
            // 标题按编辑器字号等比缩放（基准 14px 时 26/22/18/16/14）。
            let base = crate::ui_kit::theme::editor_font_size();
            let size = match level {
                1 => base + 12.,
                2 => base + 8.,
                3 => base + 4.,
                4 => base + 2.,
                _ => base,
            };
            let mut el = div()
                .w_full()
                .text_size(px(size))
                .font_weight(FontWeight::BOLD)
                .text_color(colors.text)
                .line_height(px(size * 1.35))
                .child(inline_element(spans, colors, mono, on_link, block_id));
            if *level <= 2 {
                el = el.pb_2().border_b_1().border_color(colors.border);
            }
            el.into_any_element()
        }
        MdBlock::Paragraph { spans } => {
            // 段落含图片时按图片切分：文本段照常排版，
            // 本地图片真加载为块级元素，远程图片画占位。
            if spans.iter().any(|s| matches!(s, MdSpan::Image { .. })) {
                return render_paragraph_with_images(
                    spans, colors, mono, base_dir, on_link, block_id,
                );
            }
            div()
                .w_full()
                .text_size(px(crate::ui_kit::theme::editor_font_size()))
                .line_height(px(crate::ui_kit::theme::editor_font_size() * 1.57))
                .text_color(colors.text)
                .child(inline_element(spans, colors, mono, on_link, block_id))
                .into_any_element()
        }
        MdBlock::List {
            ordered,
            start,
            items,
        } => {
            let mut list = div().flex().flex_col().gap_1().w_full();
            for (idx, item) in items.iter().enumerate() {
                let marker = match item.checked {
                    Some(true) => "☑".to_string(),
                    Some(false) => "☐".to_string(),
                    None if *ordered => format!("{}.", start + idx as u64),
                    None => "•".to_string(),
                };
                let mut body = div().flex().flex_col().gap_1().flex_1().min_w_0().child(
                    div()
                        .text_size(px(crate::ui_kit::theme::editor_font_size()))
                        .line_height(px(crate::ui_kit::theme::editor_font_size() * 1.57))
                        .text_color(if item.checked == Some(true) {
                            colors.text_muted
                        } else {
                            colors.text
                        })
                        .child(inline_element(&item.spans, colors, mono, on_link, block_id)),
                );
                for child in &item.children {
                    body = body.child(render_block(
                        child, colors, mono, base_dir, on_link, block_id,
                    ));
                }
                list = list.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap_2()
                        .w_full()
                        .child(
                            div()
                                .w(px(22.))
                                .flex_shrink_0()
                                .text_size(px(crate::ui_kit::theme::editor_font_size()))
                                .line_height(px(crate::ui_kit::theme::editor_font_size() * 1.57))
                                .text_color(colors.text_muted)
                                .child(marker),
                        )
                        .child(body),
                );
            }
            list.into_any_element()
        }
        MdBlock::CodeBlock { lang, text } => {
            let mut code = div().flex().flex_col().w_full();
            if let Some(lang) = lang {
                code = code.child(
                    div()
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .pb_1()
                        .child(lang.clone()),
                );
            }
            for line in text.split('\n') {
                code = code.child(
                    div()
                        .whitespace_nowrap()
                        .font_family(mono.to_string())
                        .text_size(px(crate::ui_kit::theme::editor_font_size_sm()))
                        .line_height(px(crate::ui_kit::theme::editor_line_height()))
                        .text_color(colors.text)
                        .child(if line.is_empty() {
                            " ".to_string()
                        } else {
                            line.to_string()
                        }),
                );
            }
            div()
                .id(ElementId::Name(SharedString::from(format!(
                    "md-code-{my_id}"
                ))))
                .w_full()
                .overflow_x_scroll()
                .rounded(px(crate::ui_kit::theme::RADIUS_LG))
                .border_1()
                .border_color(colors.border)
                .bg(colors.sidebar_bg)
                .px_3()
                .py_2()
                .child(code)
                .into_any_element()
        }
        MdBlock::Quote { blocks } => {
            let mut inner = div().flex().flex_col().gap_2().flex_1().min_w_0();
            for child in blocks {
                inner = inner.child(render_block(
                    child, colors, mono, base_dir, on_link, block_id,
                ));
            }
            div()
                .flex()
                .flex_row()
                .gap_3()
                .w_full()
                .child(
                    div()
                        .w(px(3.))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(colors.accent),
                )
                .child(inner)
                .into_any_element()
        }
        MdBlock::Table { head, aligns, rows } => {
            let mut cell = |spans: &[MdSpan], align: MdAlign, bold: bool| {
                let mut el = div()
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .py_1()
                    .text_size(px(crate::ui_kit::theme::editor_font_size_sm()))
                    .line_height(px(crate::ui_kit::theme::editor_line_height()))
                    .text_color(colors.text)
                    .child(inline_element(spans, colors, mono, on_link, block_id));
                if bold {
                    el = el.font_weight(FontWeight::BOLD).bg(colors.sidebar_bg);
                }
                el = match align {
                    MdAlign::Left => el,
                    MdAlign::Center => el.text_center(),
                    MdAlign::Right => el.text_right(),
                };
                el
            };
            let mut table = div()
                .flex()
                .flex_col()
                .w_full()
                .rounded(px(crate::ui_kit::theme::RADIUS_LG))
                .border_1()
                .border_color(colors.border)
                .overflow_hidden();
            let mut head_row = div().flex().flex_row().w_full();
            for (idx, spans) in head.iter().enumerate() {
                head_row = head_row.child(cell(spans, aligns[idx], true));
            }
            table = table.child(head_row);
            for row in rows {
                let mut row_el = div()
                    .flex()
                    .flex_row()
                    .w_full()
                    .border_t_1()
                    .border_color(colors.border);
                for (idx, spans) in row.iter().enumerate() {
                    row_el = row_el.child(cell(spans, aligns[idx], false));
                }
                table = table.child(row_el);
            }
            table.into_any_element()
        }
        MdBlock::Rule => div()
            .w_full()
            .h(px(2.))
            .rounded_full()
            .bg(colors.border_strong)
            .into_any_element(),
    }
}

/// 把 Markdown 图片地址解析成本地路径。
///
/// 远程地址（http/https/data 等带 scheme 的）一律返回 `None`：
/// 预览渲染不发起网络请求。本地相对路径以 Markdown 文件所在
/// 目录为基准；`file://` 前缀剥离；百分号编码解码；
/// 查询串与片段对本地文件无意义，一并去掉。
pub fn resolve_local_image(url: &str, base_dir: Option<&Path>) -> Option<PathBuf> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    let path_part = if let Some(rest) = url.strip_prefix("file://") {
        rest
    } else if has_scheme(url) {
        return None;
    } else {
        url
    };
    let path_part = path_part.split(['?', '#']).next().unwrap_or(path_part);
    let decoded = percent_decode(path_part);
    if decoded.is_empty() {
        return None;
    }
    let path = PathBuf::from(&decoded);
    if path.is_absolute() {
        Some(path)
    } else {
        base_dir.map(|base| base.join(path))
    }
}

/// 是否带 URI scheme（`http:`、`data:` 等）。
/// Windows 盘符式单字母不算 scheme。
fn has_scheme(url: &str) -> bool {
    match url.split_once(':') {
        Some((scheme, _)) => {
            scheme.len() > 1
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
                && scheme
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic())
        }
        None => false,
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && (bytes[i + 1] as char).is_ascii_hexdigit()
            && (bytes[i + 2] as char).is_ascii_hexdigit()
        {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("0");
            out.push(u8::from_str_radix(hex, 16).unwrap_or(b'%'));
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 含图片的段落：文本段与图片块纵向堆叠。
fn render_paragraph_with_images(
    spans: &[MdSpan],
    colors: &FlintEditColors,
    mono: &str,
    base_dir: Option<&Path>,
    on_link: Option<&LinkHandler>,
    block_id: &mut usize,
) -> AnyElement {
    let mut column = div().flex().flex_col().gap_2().w_full();
    let mut text_run: Vec<MdSpan> = Vec::new();
    let flush_text = |column: Div, run: &mut Vec<MdSpan>, block_id: &mut usize| -> Div {
        if run.is_empty() {
            return column;
        }
        let el = div()
            .w_full()
            .text_size(px(crate::ui_kit::theme::editor_font_size()))
            .line_height(px(crate::ui_kit::theme::editor_font_size() * 1.57))
            .text_color(colors.text)
            .child(inline_element(run, colors, mono, on_link, block_id));
        run.clear();
        column.child(el)
    };
    for span in spans {
        match span {
            MdSpan::Image { alt, url } => {
                column = flush_text(column, &mut text_run, block_id);
                column = column.child(render_md_image(alt, url, colors, base_dir));
            }
            other => text_run.push(other.clone()),
        }
    }
    column = flush_text(column, &mut text_run, block_id);
    column.into_any_element()
}

/// 单张 Markdown 图片：本地真加载（限宽限高、保持比例），
/// 远程或解码失败画占位并注明 alt/地址。
fn render_md_image(
    alt: &str,
    url: &str,
    colors: &FlintEditColors,
    base_dir: Option<&Path>,
) -> AnyElement {
    let placeholder = |colors: &FlintEditColors, note: String| {
        div()
            .w_full()
            .rounded(px(crate::ui_kit::theme::RADIUS_LG))
            .border_1()
            .border_color(colors.border)
            .bg(colors.sidebar_bg)
            .px_3()
            .py_2()
            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
            .text_color(colors.text_muted)
            .child(note)
            .into_any_element()
    };
    let Some(path) = resolve_local_image(url, base_dir) else {
        let label = if crate::i18n::is_zh() {
            if alt.is_empty() {
                format!("[图片 {url}]（远程图片不加载）")
            } else {
                format!("[图片 {alt}]（远程图片不加载）")
            }
        } else if alt.is_empty() {
            format!("[image {url}] (remote images are not loaded)")
        } else {
            format!("[image {alt}] (remote images are not loaded)")
        };
        return placeholder(colors, label);
    };
    let muted = colors.text_muted;
    let border = colors.border;
    let sidebar = colors.sidebar_bg;
    let fallback_note = if crate::i18n::is_zh() {
        if alt.is_empty() {
            format!("[图片 {url}]（无法加载）")
        } else {
            format!("[图片 {alt}]（无法加载）")
        }
    } else if alt.is_empty() {
        format!("[image {url}] (failed to load)")
    } else {
        format!("[image {alt}] (failed to load)")
    };
    let image = img(path)
        .max_w_full()
        .max_h(px(480.))
        .with_fallback(move || {
            div()
                .w_full()
                .rounded(px(crate::ui_kit::theme::RADIUS_LG))
                .border_1()
                .border_color(border)
                .bg(sidebar)
                .px_3()
                .py_2()
                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                .text_color(muted)
                .child(fallback_note.clone())
                .into_any_element()
        });
    let mut column = div().flex().flex_col().gap_1().w_full().child(image);
    if !alt.is_empty() {
        column = column.child(
            div()
                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                .text_color(colors.text_muted)
                .child(alt.to_string()),
        );
    }
    column.into_any_element()
}

/// 叶子段的组合样式（展平嵌套 span 后每段一份）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct LeafStyle {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    link: bool,
    image: bool,
}

/// 把 span 树展平成 (文本, 高亮区间, 等宽字体区间, 链接区间)。
/// 区间按字节偏移、升序、不重叠，满足 `StyledText` 的契约；
/// 链接区间供点击命中测试（字节偏移 → 链接地址）。
fn flatten_spans(
    spans: &[MdSpan],
    colors: &FlintEditColors,
) -> (
    String,
    Vec<(Range<usize>, HighlightStyle)>,
    Vec<Range<usize>>,
    Vec<(Range<usize>, String)>,
) {
    fn walk(
        spans: &[MdSpan],
        style: LeafStyle,
        text: &mut String,
        leaves: &mut Vec<(Range<usize>, LeafStyle)>,
        links: &mut Vec<(Range<usize>, String)>,
    ) {
        for span in spans {
            match span {
                MdSpan::Text(t) => push_leaf(text, leaves, t, style),
                MdSpan::Code(t) => push_leaf(
                    text,
                    leaves,
                    t,
                    LeafStyle {
                        code: true,
                        ..style
                    },
                ),
                MdSpan::Bold(inner) => walk(
                    inner,
                    LeafStyle {
                        bold: true,
                        ..style
                    },
                    text,
                    leaves,
                    links,
                ),
                MdSpan::Italic(inner) => walk(
                    inner,
                    LeafStyle {
                        italic: true,
                        ..style
                    },
                    text,
                    leaves,
                    links,
                ),
                MdSpan::Strikethrough(inner) => walk(
                    inner,
                    LeafStyle {
                        strike: true,
                        ..style
                    },
                    text,
                    leaves,
                    links,
                ),
                MdSpan::Link { text: inner, url } => {
                    let start = text.len();
                    walk(
                        inner,
                        LeafStyle {
                            link: true,
                            ..style
                        },
                        text,
                        leaves,
                        links,
                    );
                    if text.len() > start {
                        links.push((start..text.len(), url.clone()));
                    }
                }
                MdSpan::Image { alt, url } => {
                    // 图片占位：只显示 alt（无 alt 时显示 URL），不加载字节。
                    let label = if crate::i18n::is_zh() {
                        if alt.is_empty() {
                            format!("[图片 {url}]")
                        } else {
                            format!("[图片 {alt}]")
                        }
                    } else if alt.is_empty() {
                        format!("[image {url}]")
                    } else {
                        format!("[image {alt}]")
                    };
                    push_leaf(
                        text,
                        leaves,
                        &label,
                        LeafStyle {
                            image: true,
                            ..style
                        },
                    );
                }
                MdSpan::Break => push_leaf(text, leaves, "\n", style),
            }
        }
    }
    fn push_leaf(
        text: &mut String,
        leaves: &mut Vec<(Range<usize>, LeafStyle)>,
        piece: &str,
        style: LeafStyle,
    ) {
        if piece.is_empty() {
            return;
        }
        let start = text.len();
        text.push_str(piece);
        leaves.push((start..text.len(), style));
    }

    let mut text = String::new();
    let mut leaves = Vec::new();
    let mut links = Vec::new();
    walk(
        spans,
        LeafStyle::default(),
        &mut text,
        &mut leaves,
        &mut links,
    );

    let mut highlights = Vec::new();
    let mut mono_ranges = Vec::new();
    for (range, style) in leaves {
        if style.code {
            mono_ranges.push(range.clone());
        }
        if style == LeafStyle::default() {
            continue;
        }
        highlights.push((
            range,
            HighlightStyle {
                color: if style.link {
                    Some(colors.accent_text)
                } else if style.image {
                    Some(colors.text_muted)
                } else {
                    None
                },
                font_weight: style.bold.then_some(FontWeight::BOLD),
                font_style: style.italic.then_some(FontStyle::Italic),
                background_color: style.code.then_some(colors.diff_hunk_bg),
                underline: style.link.then_some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(colors.accent_text),
                    wavy: false,
                }),
                strikethrough: style.strike.then_some(StrikethroughStyle {
                    thickness: px(1.),
                    color: None,
                }),
                fade_out: None,
            },
        ));
    }
    (text, highlights, mono_ranges, links)
}

fn inline_element(
    spans: &[MdSpan],
    colors: &FlintEditColors,
    mono: &str,
    on_link: Option<&LinkHandler>,
    block_id: &mut usize,
) -> AnyElement {
    let (text, highlights, mono_ranges, links) = flatten_spans(spans, colors);
    let styled = StyledText::new(text)
        .with_highlights(highlights)
        .with_font_family_overrides(
            mono_ranges
                .into_iter()
                .map(|range| (range, SharedString::from(mono.to_string()))),
        );
    let Some(handler) = on_link.filter(|_| !links.is_empty()) else {
        return styled.into_any_element();
    };
    // 含链接时外包一层点击区：用文本布局把点击位置换算成字节
    // 偏移，落在链接区间内才触发回调，点普通文本无副作用。
    *block_id += 1;
    let layout = styled.layout().clone();
    let handler = handler.clone();
    div()
        .id(ElementId::Name(SharedString::from(format!(
            "md-inline-{block_id}"
        ))))
        .cursor_pointer()
        .child(styled)
        .on_click(move |ev: &ClickEvent, window, cx| {
            let index = match layout.index_for_position(ev.position()) {
                Ok(index) | Err(index) => index,
            };
            if let Some((_, url)) = links
                .iter()
                .find(|(range, _)| range.start <= index && index < range.end)
            {
                handler(url.clone(), window, cx);
            }
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use flint_core::markdown::parse_inline;

    #[test]
    fn mode_cycle_and_labels() {
        assert_eq!(MdMode::default(), MdMode::Preview);
        assert_eq!(MdMode::Source.cycle(), MdMode::Split);
        assert_eq!(MdMode::Split.cycle(), MdMode::Preview);
        assert_eq!(MdMode::Preview.cycle(), MdMode::Source);
        assert_eq!(
            MdMode::ALL.map(MdMode::label),
            ["Source", "Split", "Preview"]
        );
    }

    #[test]
    fn local_image_resolution() {
        let base = Path::new("/repo/docs");
        assert_eq!(
            resolve_local_image("img/a.png", Some(base)),
            Some(PathBuf::from("/repo/docs/img/a.png"))
        );
        assert_eq!(
            resolve_local_image("../assets/a%20b.png", Some(base)),
            Some(PathBuf::from("/repo/docs/../assets/a b.png"))
        );
        assert_eq!(
            resolve_local_image("/abs/a.png", Some(base)),
            Some(PathBuf::from("/abs/a.png"))
        );
        assert_eq!(
            resolve_local_image("file:///abs/a.png", Some(base)),
            Some(PathBuf::from("/abs/a.png"))
        );
        // 远程地址不加载：预览渲染不发起网络请求。
        assert_eq!(
            resolve_local_image("https://example.com/a.png", Some(base)),
            None
        );
        assert_eq!(
            resolve_local_image("http://example.com/a.png", Some(base)),
            None
        );
        assert_eq!(
            resolve_local_image("data:image/png;base64,AAAA", Some(base)),
            None
        );
        assert_eq!(resolve_local_image("", Some(base)), None);
        assert_eq!(resolve_local_image("img/a.png", None), None);
    }

    #[test]
    fn flatten_nested_styles_ranges() {
        // 颜色取任意固定值：这里只验证区间与样式组合，不验证色值。
        let colors = crate::ui_kit::theme::ThemeVariant::Dark.palette();
        let spans = parse_inline("普通 **粗 *粗斜*** `code` [链](https://example.com)");
        let (text, highlights, mono, links) = flatten_spans(&spans, &colors);
        assert_eq!(links.len(), 1);
        assert_eq!(&text[links[0].0.clone()], "链");
        assert_eq!(links[0].1, "https://example.com");
        assert_eq!(text, "普通 粗 粗斜 code 链");
        // 高亮区间升序不重叠且落在字符边界。
        let mut prev_end = 0;
        for (range, _) in &highlights {
            assert!(range.start >= prev_end);
            assert!(text.is_char_boundary(range.start) && text.is_char_boundary(range.end));
            prev_end = range.end;
        }
        assert_eq!(mono.len(), 1);
        assert_eq!(&text[mono[0].clone()], "code");
        assert!(highlights
            .iter()
            .any(|(_, s)| s.font_weight == Some(FontWeight::BOLD)
                && s.font_style == Some(FontStyle::Italic)));
        assert!(highlights.iter().any(|(_, s)| s.underline.is_some()));
    }

    #[test]
    fn md_link_resolution() {
        let base = Path::new("/repo/docs");
        let current = Path::new("/repo/docs/guide.md");
        assert_eq!(
            resolve_md_link("./other.md", Some(base), Some(current)),
            Some(MdLinkTarget::Local {
                path: PathBuf::from("/repo/docs/other.md"),
                anchor: None,
            })
        );
        assert_eq!(
            resolve_md_link("../README.md#快速-开始", Some(base), Some(current)),
            Some(MdLinkTarget::Local {
                path: PathBuf::from("/repo/README.md"),
                anchor: Some("快速-开始".to_string()),
            })
        );
        // 纯锚点指向当前文档；百分号编码解码；查询串去掉。
        assert_eq!(
            resolve_md_link("#section-1", Some(base), Some(current)),
            Some(MdLinkTarget::Local {
                path: PathBuf::from("/repo/docs/guide.md"),
                anchor: Some("section-1".to_string()),
            })
        );
        assert_eq!(
            resolve_md_link("a%20b.md?x=1#frag", Some(base), Some(current)),
            Some(MdLinkTarget::Local {
                path: PathBuf::from("/repo/docs/a b.md"),
                anchor: Some("frag".to_string()),
            })
        );
        assert_eq!(
            resolve_md_link("/abs/x.md", Some(base), Some(current)),
            Some(MdLinkTarget::Local {
                path: PathBuf::from("/abs/x.md"),
                anchor: None,
            })
        );
        assert_eq!(
            resolve_md_link("file:///abs/x.md", Some(base), Some(current)),
            Some(MdLinkTarget::Local {
                path: PathBuf::from("/abs/x.md"),
                anchor: None,
            })
        );
        assert_eq!(
            resolve_md_link("https://example.com/a", Some(base), Some(current)),
            Some(MdLinkTarget::External("https://example.com/a".to_string()))
        );
        assert_eq!(
            resolve_md_link("mailto:a@example.com", Some(base), Some(current)),
            Some(MdLinkTarget::External("mailto:a@example.com".to_string()))
        );
        // 未知 scheme 不执行。
        assert_eq!(
            resolve_md_link("vscode://file/x", Some(base), Some(current)),
            Some(MdLinkTarget::Unsupported("vscode://file/x".to_string()))
        );
        assert_eq!(resolve_md_link("", Some(base), Some(current)), None);
        assert_eq!(resolve_md_link("other.md", None, None), None);
    }

    #[test]
    fn heading_anchor_lookup() {
        let source = "# 标题 One\n\n```\n# 代码里的假标题\n```\n\n## 快速 开始!\n\n## 快速 开始\n\n### C++ 笔记\n";
        assert_eq!(heading_slug("快速 开始!"), "快速-开始");
        assert_eq!(find_heading_line(source, "标题-one"), Some(1));
        assert_eq!(find_heading_line(source, "快速-开始"), Some(7));
        // 重名标题带 -1 后缀。
        assert_eq!(find_heading_line(source, "快速-开始-1"), Some(9));
        assert_eq!(find_heading_line(source, "c-笔记"), Some(11));
        assert_eq!(find_heading_line(source, "代码里的假标题"), None);
        assert_eq!(find_heading_line(source, "不存在"), None);
        assert_eq!(find_heading_line(source, ""), None);
    }
}
