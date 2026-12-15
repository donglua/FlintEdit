//! Markdown 预览解析：把源码解析成块级 AST，供 UI 层渲染。
//!
//! 选型决策：不引入第三方 Markdown crate（pulldown-cmark / comrak 等）。
//! 理由是体积与依赖面：本模块是零依赖的纯文本解析，覆盖预览实际用到的
//! 常用语法子集（标题、段落、列表、任务列表、代码块、引用、表格、
//! 分隔线、链接、图片占位、粗体/斜体/删除线/行内代码），二进制增量
//! 只有本模块自身的代码，不拉新依赖树，包体积门禁不受影响。
//!
//! 明确不做的（预览降级为纯文本，不报错）：
//! - 完整 CommonMark 兼容（链接引用定义、复杂嵌套、HTML 块语义）；
//!   HTML 标签会被剥离、只保留文本，`<img>` 降级为图片占位。
//! - 脚注、数学公式、Mermaid 等扩展语法。
//! - 图片字节加载：AST 只带 alt 与 URL，加载范围由 UI 层决定。
//!
//! 解析永不失败：无法识别的构造按普通段落文本保留，编辑中途的半成品
//! 语法（如未闭合的 `**` 或代码围栏）也不会让预览空白。

/// 块级节点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdBlock {
    Heading {
        /// 1..=6。
        level: u8,
        spans: Vec<MdSpan>,
    },
    Paragraph {
        spans: Vec<MdSpan>,
    },
    List {
        ordered: bool,
        /// 有序列表的起始序号（无序时为 1）。
        start: u64,
        items: Vec<MdListItem>,
    },
    CodeBlock {
        /// 围栏后的语言标记（无标记时为 `None`）。
        lang: Option<String>,
        /// 代码原文（不含围栏行，保留行内换行）。
        text: String,
    },
    Quote {
        blocks: Vec<MdBlock>,
    },
    Table {
        head: Vec<Vec<MdSpan>>,
        aligns: Vec<MdAlign>,
        rows: Vec<Vec<Vec<MdSpan>>>,
    },
    Rule,
}

/// 表格列对齐（来自 `|---|---|` 分隔行）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MdAlign {
    Left,
    Center,
    Right,
}

/// 列表项。`checked` 为 `Some` 时是任务列表项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdListItem {
    pub spans: Vec<MdSpan>,
    pub checked: Option<bool>,
    /// 嵌套子块（子列表、续行段落）。
    pub children: Vec<MdBlock>,
}

/// 行内节点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MdSpan {
    Text(String),
    Bold(Vec<MdSpan>),
    Italic(Vec<MdSpan>),
    Strikethrough(Vec<MdSpan>),
    Code(String),
    Link {
        text: Vec<MdSpan>,
        url: String,
    },
    Image {
        alt: String,
        url: String,
    },
    /// 硬换行（行尾两个空格或行尾反斜杠）。
    Break,
}

/// 路径是否为 Markdown 文件（`.md` / `.markdown`，大小写不敏感）。
pub fn is_markdown_path(path: &str) -> bool {
    let lower = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".markdown")
}

/// 解析整篇 Markdown 为块级 AST。
pub fn parse_markdown(source: &str) -> Vec<MdBlock> {
    let lines: Vec<&str> = source.lines().collect();
    parse_blocks(&lines, true)
}

fn parse_blocks(lines: &[&str], top_level: bool) -> Vec<MdBlock> {
    let mut blocks = Vec::new();
    let mut i = 0usize;

    // YAML front matter：仅文档开头、--- 包裹，预览里不显示。
    if top_level && lines.first().map(|l| l.trim()) == Some("---") {
        if let Some(end) = lines[1..].iter().position(|l| l.trim() == "---") {
            i = end + 2;
        }
    }

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // 围栏代码块 ``` / ~~~（未闭合时吃到文末，编辑中途不空白）。
        if let Some((marker, lang)) = fence_start(trimmed) {
            let mut text = String::new();
            i += 1;
            while i < lines.len() {
                let t = lines[i].trim();
                if t.starts_with(marker) && t.chars().all(|c| c == marker.chars().next().unwrap()) {
                    i += 1;
                    break;
                }
                text.push_str(lines[i]);
                text.push('\n');
                i += 1;
            }
            blocks.push(MdBlock::CodeBlock {
                lang,
                text: text.trim_end_matches('\n').to_string(),
            });
            continue;
        }

        // ATX 标题。
        if let Some((level, text)) = atx_heading(trimmed) {
            blocks.push(MdBlock::Heading {
                level,
                spans: parse_inline(text),
            });
            i += 1;
            continue;
        }

        // 分隔线（--- / *** / ___，至少 3 个同字符）。
        if is_rule(trimmed) {
            blocks.push(MdBlock::Rule);
            i += 1;
            continue;
        }

        // 引用：连续 > 行剥掉前缀后递归解析。
        if trimmed.starts_with('>') {
            let mut inner: Vec<String> = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim_start();
                if let Some(rest) = t.strip_prefix('>') {
                    inner.push(rest.strip_prefix(' ').unwrap_or(rest).to_string());
                    i += 1;
                } else {
                    break;
                }
            }
            let refs: Vec<&str> = inner.iter().map(String::as_str).collect();
            blocks.push(MdBlock::Quote {
                blocks: parse_blocks(&refs, false),
            });
            continue;
        }

        // 表格：当前行含 | 且下一行是分隔行。
        if trimmed.contains('|') && i + 1 < lines.len() {
            if let Some(aligns) = table_delimiter(lines[i + 1]) {
                let head = split_table_row(trimmed)
                    .into_iter()
                    .map(|c| parse_inline(c.trim()))
                    .collect::<Vec<_>>();
                if head.len() == aligns.len() {
                    let mut rows = Vec::new();
                    i += 2;
                    while i < lines.len() && lines[i].contains('|') && !lines[i].trim().is_empty() {
                        let mut cells: Vec<Vec<MdSpan>> = split_table_row(lines[i].trim())
                            .into_iter()
                            .map(|c| parse_inline(c.trim()))
                            .collect();
                        cells.resize_with(aligns.len(), Vec::new);
                        cells.truncate(aligns.len());
                        rows.push(cells);
                        i += 1;
                    }
                    blocks.push(MdBlock::Table { head, aligns, rows });
                    continue;
                }
            }
        }

        // 列表（含嵌套与任务项）。
        if list_item(line).is_some() {
            let (block, consumed) = parse_list(&lines[i..]);
            blocks.push(block);
            i += consumed;
            continue;
        }

        // 缩进代码块（4 空格 / Tab）：仅在块边界出现时。
        if line.starts_with("    ") || line.starts_with('\t') {
            let mut text = String::new();
            while i < lines.len()
                && (lines[i].starts_with("    ")
                    || lines[i].starts_with('\t')
                    || lines[i].trim().is_empty())
            {
                let stripped = lines[i]
                    .strip_prefix("    ")
                    .or_else(|| lines[i].strip_prefix('\t'))
                    .unwrap_or("");
                text.push_str(stripped);
                text.push('\n');
                i += 1;
            }
            blocks.push(MdBlock::CodeBlock {
                lang: None,
                text: text.trim_end().to_string(),
            });
            continue;
        }

        // 段落：连续普通行合并，行尾双空格为硬换行；
        // Setext 标题（下一行 === / ---）在此识别。
        let mut spans: Vec<MdSpan> = Vec::new();
        let mut setext: Option<u8> = None;
        while i < lines.len() {
            let cur = lines[i];
            let t = cur.trim();
            if t.is_empty() {
                break;
            }
            if !spans.is_empty() {
                if t.chars().all(|c| c == '=') && !t.is_empty() {
                    setext = Some(1);
                    i += 1;
                    break;
                }
                if is_rule(t) && t.starts_with('-') {
                    setext = Some(2);
                    i += 1;
                    break;
                }
                if atx_heading(t).is_some()
                    || fence_start(t).is_some()
                    || t.starts_with('>')
                    || list_item(cur).is_some()
                    || is_rule(t)
                {
                    break;
                }
                // 表格起始（当前行 + 分隔行）打断段落。
                if t.contains('|') && i + 1 < lines.len() && table_delimiter(lines[i + 1]).is_some()
                {
                    break;
                }
            }
            let hard_break = cur.ends_with("  ") || t.ends_with('\\');
            let text = t.strip_suffix('\\').unwrap_or(t);
            if !spans.is_empty() {
                // 软换行渲染为空格；上一行硬换行已插入 Break。
                if !matches!(spans.last(), Some(MdSpan::Break)) {
                    spans.push(MdSpan::Text(" ".to_string()));
                }
            }
            spans.extend(parse_inline(text));
            if hard_break {
                spans.push(MdSpan::Break);
            }
            i += 1;
        }
        if let Some(level) = setext {
            blocks.push(MdBlock::Heading { level, spans });
        } else if !spans.is_empty() {
            blocks.push(MdBlock::Paragraph { spans });
        }
    }
    blocks
}

fn fence_start(trimmed: &str) -> Option<(&'static str, Option<String>)> {
    for marker in ["```", "~~~"] {
        if let Some(rest) = trimmed.strip_prefix(marker) {
            // ``` 后不能再跟反引号（那是行内代码跨行写法）。
            if marker == "```" && rest.contains('`') {
                return None;
            }
            let lang = rest.split_whitespace().next().map(str::to_string);
            return Some((marker, lang));
        }
    }
    None
}

fn atx_heading(trimmed: &str) -> Option<(u8, &str)> {
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.is_empty() && !rest.starts_with(' ') {
        return None;
    }
    // 去掉闭合的 ### 尾巴。
    let text = rest.trim().trim_end_matches('#').trim_end();
    Some((hashes as u8, text))
}

fn is_rule(trimmed: &str) -> bool {
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    compact.len() >= 3
        && (compact.chars().all(|c| c == '-')
            || compact.chars().all(|c| c == '*')
            || compact.chars().all(|c| c == '_'))
}

/// 一行列表项的解析结果：(缩进列数, 是否有序, 起始序号, 内容)。
fn list_item(line: &str) -> Option<(usize, bool, u64, &str)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 8 {
        return None;
    }
    let rest = &line[indent..];
    for marker in ["- ", "* ", "+ "] {
        if let Some(content) = rest.strip_prefix(marker) {
            return Some((indent, false, 1, content));
        }
    }
    if rest == "-" || rest == "*" || rest == "+" {
        return Some((indent, false, 1, ""));
    }
    // 有序：数字 + (. 或 )) + 空格。
    let digits: usize = rest.chars().take_while(|c| c.is_ascii_digit()).count();
    if (1..=9).contains(&digits) {
        let after = &rest[digits..];
        if let Some(content) = after
            .strip_prefix(". ")
            .or_else(|| after.strip_prefix(") "))
        {
            let start: u64 = rest[..digits].parse().unwrap_or(1);
            return Some((indent, true, start, content));
        }
    }
    None
}

/// 解析一段列表，返回块与消费行数。嵌套按缩进递归：
/// 缩进更深的行（子列表或续行）归入上一个列表项的 children。
fn parse_list(lines: &[&str]) -> (MdBlock, usize) {
    let (base_indent, ordered, start, _) = list_item(lines[0]).unwrap();
    let mut items: Vec<MdListItem> = Vec::new();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        if line.trim().is_empty() {
            // 空行后若还是同级/更深列表则继续，否则列表结束。
            let next = lines[i + 1..].iter().find(|l| !l.trim().is_empty());
            match next.and_then(|l| list_item(l)) {
                Some((ind, ord, _, _))
                    if ind >= base_indent && (ind > base_indent || ord == ordered) =>
                {
                    i += 1;
                    continue;
                }
                _ => break,
            }
        }
        match list_item(line) {
            Some((ind, ord, _, content)) if ind == base_indent && ord == ordered => {
                let (checked, text) = task_marker(content);
                items.push(MdListItem {
                    spans: parse_inline(text.trim()),
                    checked,
                    children: Vec::new(),
                });
                i += 1;
            }
            Some((ind, _, _, _)) if ind > base_indent => {
                // 子列表：整段交给递归，挂到上一个 item。
                let (child, consumed) = parse_list(&lines[i..]);
                if let Some(last) = items.last_mut() {
                    last.children.push(child);
                }
                i += consumed;
            }
            _ => {
                // 续行：缩进过的普通行并入上一个 item 的段落子块。
                let ind = line.len() - line.trim_start_matches(' ').len();
                if ind > base_indent {
                    if let Some(last) = items.last_mut() {
                        last.children.push(MdBlock::Paragraph {
                            spans: parse_inline(line.trim()),
                        });
                    }
                    i += 1;
                } else {
                    break;
                }
            }
        }
    }
    (
        MdBlock::List {
            ordered,
            start,
            items,
        },
        i,
    )
}

fn task_marker(content: &str) -> (Option<bool>, &str) {
    let t = content.trim_start();
    for (marker, checked) in [("[ ] ", false), ("[x] ", true), ("[X] ", true)] {
        if let Some(rest) = t.strip_prefix(marker) {
            return (Some(checked), rest);
        }
    }
    (None, content)
}

fn table_delimiter(line: &str) -> Option<Vec<MdAlign>> {
    let cells = split_table_row(line.trim());
    if cells.is_empty() {
        return None;
    }
    let mut aligns = Vec::new();
    for cell in cells {
        let c = cell.trim();
        if c.is_empty() || !c.chars().all(|ch| ch == '-' || ch == ':') || !c.contains('-') {
            return None;
        }
        aligns.push(match (c.starts_with(':'), c.ends_with(':')) {
            (true, true) => MdAlign::Center,
            (false, true) => MdAlign::Right,
            _ => MdAlign::Left,
        });
    }
    Some(aligns)
}

/// 按未转义的 `|` 切表格行，去掉首尾空段。
fn split_table_row(line: &str) -> Vec<String> {
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                cur.push('|');
                chars.next();
            }
            '|' => {
                cells.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    cells.push(cur);
    if cells.first().is_some_and(|c| c.trim().is_empty()) {
        cells.remove(0);
    }
    if cells.last().is_some_and(|c| c.trim().is_empty()) {
        cells.pop();
    }
    cells
}

/// 行内解析：粗体/斜体/删除线/行内代码/链接/图片/自动链接/转义。
/// 未闭合的标记按字面文本保留。
pub fn parse_inline(text: &str) -> Vec<MdSpan> {
    let mut spans = Vec::new();
    let mut buf = String::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let flush = |buf: &mut String, spans: &mut Vec<MdSpan>| {
        if !buf.is_empty() {
            spans.push(MdSpan::Text(std::mem::take(buf)));
        }
    };
    while i < bytes.len() {
        let rest = &text[i..];
        // 转义：\ + 标点。
        if rest.starts_with('\\')
            && rest.len() > 1
            && rest[1..].starts_with(|c: char| c.is_ascii_punctuation())
        {
            buf.push(rest[1..].chars().next().unwrap());
            i += 1 + rest[1..].chars().next().unwrap().len_utf8();
            continue;
        }
        // 行内代码：`code` 或 ``code``。
        if rest.starts_with('`') {
            let ticks = rest.chars().take_while(|c| *c == '`').count();
            let close = "`".repeat(ticks);
            if let Some(end) = rest[ticks..].find(&close) {
                flush(&mut buf, &mut spans);
                let code = &rest[ticks..ticks + end];
                spans.push(MdSpan::Code(code.trim().to_string()));
                i += ticks + end + ticks;
                continue;
            }
        }
        // 图片 ![alt](url) 与链接 [text](url "title")。
        let is_image = rest.starts_with("![");
        if is_image || rest.starts_with('[') {
            let open = if is_image { 2 } else { 1 };
            if let Some((label, url, consumed)) = parse_link_target(&rest[open..]) {
                flush(&mut buf, &mut spans);
                if is_image {
                    spans.push(MdSpan::Image { alt: label, url });
                } else {
                    spans.push(MdSpan::Link {
                        text: parse_inline(&label),
                        url,
                    });
                }
                i += open + consumed;
                continue;
            }
        }
        // 自动链接 <https://…> 与 HTML 标签剥离（<img> 降级为图片占位）。
        if rest.starts_with('<') {
            if let Some(end) = rest.find('>') {
                let inner = &rest[1..end];
                if inner.starts_with("http://") || inner.starts_with("https://") {
                    flush(&mut buf, &mut spans);
                    spans.push(MdSpan::Link {
                        text: vec![MdSpan::Text(inner.to_string())],
                        url: inner.to_string(),
                    });
                    i += end + 1;
                    continue;
                }
                if inner.starts_with(|c: char| c.is_ascii_alphabetic() || c == '/') {
                    if let Some(img) = html_img(inner) {
                        flush(&mut buf, &mut spans);
                        spans.push(img);
                    }
                    // 其余标签直接剥离，文本内容在标签外照常解析。
                    i += end + 1;
                    continue;
                }
            }
        }
        // 粗体 **…** / __…__，删除线 ~~…~~。
        let mut consumed_pair = false;
        for (marker, kind) in [("**", 0u8), ("__", 0), ("~~", 1)] {
            if rest.starts_with(marker) {
                if let Some(end) = find_closing_pair(&rest[2..], marker) {
                    if end > 0 {
                        flush(&mut buf, &mut spans);
                        let inner = parse_inline(&rest[2..2 + end]);
                        spans.push(if kind == 0 {
                            MdSpan::Bold(inner)
                        } else {
                            MdSpan::Strikethrough(inner)
                        });
                        i += 2 + end + 2;
                        consumed_pair = true;
                    }
                }
                break;
            }
        }
        if consumed_pair {
            continue;
        }
        // 斜体 *…* / _…_（单字符标记，且内容非空、不以空格开头结尾）。
        if rest.starts_with('*') || rest.starts_with('_') {
            let marker = &rest[..1];
            // 词内下划线（snake_case）不算斜体。
            let word_inner = marker == "_"
                && i > 0
                && text[..i]
                    .chars()
                    .last()
                    .is_some_and(|c| c.is_alphanumeric());
            if !word_inner {
                if let Some(end) = rest[1..].find(marker) {
                    let inner = &rest[1..1 + end];
                    if end > 0 && !inner.starts_with(' ') && !inner.ends_with(' ') {
                        flush(&mut buf, &mut spans);
                        spans.push(MdSpan::Italic(parse_inline(inner)));
                        i += 1 + end + 1;
                        continue;
                    }
                }
            }
        }
        // 普通字符（按 char 推进，保 UTF-8 边界）。
        let ch = rest.chars().next().unwrap();
        buf.push(ch);
        i += ch.len_utf8();
    }
    flush(&mut buf, &mut spans);
    spans
}

/// 找双字符标记的闭合位置。`***` 三连时优先靠后的 `**`：
/// `**粗 *粗斜***` 的闭合是最后两个星号，取第一个会把斜体
/// 的闭合星号吞进粗体内容。
fn find_closing_pair(haystack: &str, marker: &str) -> Option<usize> {
    let mut search_from = 0;
    loop {
        let rel = haystack[search_from..].find(marker)?;
        let pos = search_from + rel;
        let after = &haystack[pos + marker.len()..];
        if after.starts_with(marker.chars().next().unwrap()) && marker != "~~" {
            search_from = pos + 1;
            continue;
        }
        return Some(pos);
    }
}

/// 解析 `[label](url)` 中 `](url)` 部分的后续：入参是 `[` 之后的内容，
/// 返回 (label, url, 消费字节数含 `](url)`)。
fn parse_link_target(after_open: &str) -> Option<(String, String, usize)> {
    // label 允许一层嵌套 []（如 [![alt](img)](url) 的外层 label）。
    let mut depth = 0i32;
    let mut label_end = None;
    for (idx, c) in after_open.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => {
                if depth == 0 {
                    label_end = Some(idx);
                    break;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    let label_end = label_end?;
    let after_label = &after_open[label_end + 1..];
    let inner = after_label.strip_prefix('(')?;
    let close = inner.find(')')?;
    let target = inner[..close].trim();
    // url 可带 "title"：取第一个空白前的部分，去掉 <> 包裹。
    let url = target
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_start_matches('<')
        .trim_end_matches('>')
        .to_string();
    let label = after_open[..label_end].to_string();
    Some((label, url, label_end + 1 + 1 + close + 1))
}

fn html_img(inner: &str) -> Option<MdSpan> {
    let lower = inner.to_ascii_lowercase();
    if !lower.starts_with("img") {
        return None;
    }
    let attr = |name: &str| -> String {
        for quote in ['"', '\''] {
            let pat = format!("{name}={quote}");
            if let Some(pos) = lower.find(&pat) {
                let start = pos + pat.len();
                if let Some(end) = inner[start..].find(quote) {
                    return inner[start..start + end].to_string();
                }
            }
        }
        String::new()
    };
    Some(MdSpan::Image {
        alt: attr("alt"),
        url: attr("src"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(spans: &[MdSpan]) -> String {
        let mut out = String::new();
        for span in spans {
            match span {
                MdSpan::Text(t) | MdSpan::Code(t) => out.push_str(t),
                MdSpan::Bold(s) | MdSpan::Italic(s) | MdSpan::Strikethrough(s) => {
                    out.push_str(&text_of(s))
                }
                MdSpan::Link { text, .. } => out.push_str(&text_of(text)),
                MdSpan::Image { alt, .. } => out.push_str(alt),
                MdSpan::Break => out.push('\n'),
            }
        }
        out
    }

    #[test]
    fn headings_atx_and_setext() {
        let blocks = parse_markdown("# 一级\n\n### 三级 ###\n\nSetext\n===\n\n副标题\n---\n");
        assert_eq!(blocks.len(), 4);
        assert!(matches!(&blocks[0], MdBlock::Heading { level: 1, .. }));
        assert!(
            matches!(&blocks[1], MdBlock::Heading { level: 3, spans } if text_of(spans) == "三级")
        );
        assert!(matches!(&blocks[2], MdBlock::Heading { level: 1, .. }));
        assert!(matches!(&blocks[3], MdBlock::Heading { level: 2, .. }));
    }

    #[test]
    fn paragraph_soft_and_hard_break() {
        let blocks = parse_markdown("第一行\n第二行  \n第三行\n");
        let MdBlock::Paragraph { spans } = &blocks[0] else {
            panic!("{blocks:?}")
        };
        assert_eq!(text_of(spans), "第一行 第二行\n第三行");
    }

    #[test]
    fn inline_styles_link_image_code() {
        let spans = parse_inline("**粗** *斜* ~~删~~ `code` [链接](https://example.com \"t\") ![图](a.png) <https://x.dev>");
        assert!(matches!(&spans[0], MdSpan::Bold(_)));
        assert!(spans.iter().any(|s| matches!(s, MdSpan::Italic(_))));
        assert!(spans.iter().any(|s| matches!(s, MdSpan::Strikethrough(_))));
        assert!(spans
            .iter()
            .any(|s| matches!(s, MdSpan::Code(c) if c == "code")));
        assert!(spans
            .iter()
            .any(|s| matches!(s, MdSpan::Link { url, .. } if url == "https://example.com")));
        assert!(spans
            .iter()
            .any(|s| matches!(s, MdSpan::Image { alt, url } if alt == "图" && url == "a.png")));
        assert!(spans
            .iter()
            .any(|s| matches!(s, MdSpan::Link { url, .. } if url == "https://x.dev")));
    }

    #[test]
    fn unclosed_markers_stay_literal_and_snake_case_safe() {
        let spans = parse_inline("未闭合 **粗体 与 snake_case_name");
        assert_eq!(text_of(&spans), "未闭合 **粗体 与 snake_case_name");
    }

    #[test]
    fn nested_bold_italic_triple_star() {
        let spans = parse_inline("**粗 *粗斜*** 尾");
        assert_eq!(text_of(&spans), "粗 粗斜 尾");
        let MdSpan::Bold(inner) = &spans[0] else {
            panic!("{spans:?}")
        };
        assert!(inner.iter().any(|s| matches!(s, MdSpan::Italic(_))));
    }

    #[test]
    fn fenced_code_with_lang_and_unclosed() {
        let blocks = parse_markdown("```rust\nfn main() {}\n```\n\n~~~\n未闭合");
        assert!(
            matches!(&blocks[0], MdBlock::CodeBlock { lang: Some(l), text } if l == "rust" && text == "fn main() {}")
        );
        assert!(matches!(&blocks[1], MdBlock::CodeBlock { text, .. } if text == "未闭合"));
    }

    #[test]
    fn lists_nested_task_and_ordered_start() {
        let blocks = parse_markdown("- 甲\n- [x] 已完成\n  - 子项\n- [ ] 待办\n\n3. 三\n4. 四\n");
        let MdBlock::List {
            ordered: false,
            items,
            ..
        } = &blocks[0]
        else {
            panic!("{blocks:?}")
        };
        assert_eq!(items.len(), 3);
        assert_eq!(items[1].checked, Some(true));
        assert_eq!(items[2].checked, Some(false));
        assert!(matches!(&items[1].children[0], MdBlock::List { items, .. } if items.len() == 1));
        let MdBlock::List {
            ordered: true,
            start: 3,
            items,
        } = &blocks[1]
        else {
            panic!("{blocks:?}")
        };
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn quote_and_rule() {
        let blocks = parse_markdown("> 引用 **粗**\n> 第二行\n\n---\n");
        let MdBlock::Quote { blocks: inner } = &blocks[0] else {
            panic!("{blocks:?}")
        };
        assert_eq!(inner.len(), 1);
        assert_eq!(blocks[1], MdBlock::Rule);
    }

    #[test]
    fn table_aligns_and_escaped_pipe() {
        let blocks =
            parse_markdown("| 名 | 值 | 备注 |\n|:---|:---:|---:|\n| a\\|b | 1 | x |\n| c | 2 |\n");
        let MdBlock::Table { head, aligns, rows } = &blocks[0] else {
            panic!("{blocks:?}")
        };
        assert_eq!(head.len(), 3);
        assert_eq!(aligns, &[MdAlign::Left, MdAlign::Center, MdAlign::Right]);
        assert_eq!(rows.len(), 2);
        let MdSpan::Text(first) = &rows[0][0][0] else {
            panic!("{:?}", rows[0][0])
        };
        assert_eq!(first, "a|b");
        assert_eq!(rows[1].len(), 3, "缺列补齐");
    }

    #[test]
    fn front_matter_skipped_and_html_stripped() {
        let blocks = parse_markdown("---\ntitle: x\n---\n\n<p align=\"center\"><img src=\"logo.png\" alt=\"Logo\"></p>\n\n正文 <b>粗</b> 尾\n");
        assert_eq!(blocks.len(), 2);
        let MdBlock::Paragraph { spans } = &blocks[0] else {
            panic!("{blocks:?}")
        };
        assert!(spans.iter().any(
            |s| matches!(s, MdSpan::Image { alt, url } if alt == "Logo" && url == "logo.png")
        ));
        let MdBlock::Paragraph { spans } = &blocks[1] else {
            panic!("{blocks:?}")
        };
        assert_eq!(text_of(spans), "正文 粗 尾");
    }

    #[test]
    fn is_markdown_path_cases() {
        assert!(is_markdown_path("README.md"));
        assert!(is_markdown_path("docs/NOTES.MARKDOWN"));
        assert!(!is_markdown_path("src/main.rs"));
        assert!(!is_markdown_path("archive.md.bak"));
    }
}
