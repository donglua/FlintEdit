// Donglu Huang (donglua)
//! 多 Tab 编辑区宿主。
//!
//! 负责把 `TabStore` 里的 Tab 渲染成 Tab 条 + 编辑器。
//! 每个 Tab 持有一个独立的 `EditorState`——共用一个是常见错误：
//! 切换 Tab 时会把上一个文件的内容冲掉，撤消栈也会混在一起。
//!
//! 大文件降级在这里生效：`Tab::large_file` 为 true 时不设置语言，
//! 于是 `EditorState` 不会挂 Tree-sitter 高亮（见 `ui_kit::editor_host`）。

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use crate::i18n::tr;
use crate::ui_kit::prelude::*;

use flint_core::session::{SessionStore, TabSnapshot};
use flint_core::text::encoding::{DecodedText, EncodingChoice, LineEnding};

use crate::state::{
    write_file_atomic, Debounce, LazyTabMeta, RepoStore, TabStore, TextFingerprint,
};
use crate::ui_kit::motion;
use crate::ui_kit::theme;

/// 单层统一 TabBar 高度（RFC-001 §4.3：40px）。
///
/// 源码/文本 Tab、WorkingDiff、CommitDiff、Merge Tab 共用同一条 TabBar，
/// 高度统一为 40px，不再按视图类型各画各的。
pub const TAB_BAR_HEIGHT_PX: f32 = 40.0;

/// Tab 拖拽排序的载荷：被拖 Tab 的下标。语义对齐 gpui-kit 1.1
/// `TabBar::on_reorder`（拖到目标左半落其下标、右半落其后，
/// 回调拿到的是移除后口径的目标下标）；本 Tab 条是自绘芯片
/// （Diff 芯片、脏点/关闭同位、中键关闭），不换组件，只接同语义。
struct TabDrag {
    from: usize,
}

/// 拖拽中的 Tab 预览：跟随指针的标题小芯片。
struct TabDragPreview {
    label: SharedString,
}

impl Render for TabDragPreview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2p5()
            .py_1()
            .rounded(px(theme::RADIUS_MD))
            .bg(theme::colors(cx).surface_active)
            .text_size(px(theme::ui_font_size()))
            .text_color(theme::colors(cx).text)
            .child(self.label.clone())
    }
}

/// 落点下标（移除后口径）：`after` 为真落目标之后。
fn tab_reorder_to(from: usize, target: usize, after: bool) -> usize {
    let to = target + usize::from(after);
    if to > from {
        to - 1
    } else {
        to
    }
}

/// Markdown 分屏源码列占比的拖拽钳制区间：任一侧不得窄到
/// 无法阅读（源码行与预览段落都需要最小行宽）。
pub const MD_SPLIT_RATIO_MIN: f32 = 0.15;
pub const MD_SPLIT_RATIO_MAX: f32 = 0.85;

/// 同时保留的编辑器实体上限。
///
/// 一个实体持有一份 rope、一套高亮器（编译后的 query 与语法树）
/// 与折叠/撤销状态。会话恢复已惰性化，但逐个点开的 Tab 会把实体
/// 一直留住，打开几十个文件后常驻内存随 Tab 数线性增长。超过上限
/// 时把干净的非激活 Tab 退回惰性占位（光标与滚动保留，内容重读
/// 磁盘；撤销栈与折叠状态随实体释放）。脏 Tab 与草稿永不淘汰。
pub const MAX_MATERIALIZED_EDITORS: usize = 6;

/// 多光标选区上限。组件层选区集合本身不设限；应用层在此收口，
/// 避免连续添加选区到极端数量后拖慢渲染与编辑。达到上限后
/// `Cmd/Ctrl+D` 不再添加，状态栏计数即为上限值。
pub const MAX_SELECTIONS: usize = 100;

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `offset`（UTF-8 字节偏移）处单词的字节范围；光标落在词尾
/// （紧跟单词之后）时取左侧单词，与双击选词的直觉一致。
/// 不在单词上（空白、标点、空文本）返回 `None`。
pub fn word_range_at(text: &str, offset: usize) -> Option<std::ops::Range<usize>> {
    let offset = offset.min(text.len());
    // 偏移可能落在多字节字符内部（调用方一般给光标位置，不会如此）；
    // 向左退到字符边界，保证切片不 panic。
    let mut offset = offset;
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let mut start = offset;
    for (i, c) in text[..offset].char_indices().rev() {
        if is_word_char(c) {
            start = i;
        } else {
            break;
        }
    }
    let mut end = offset;
    for (i, c) in text[offset..].char_indices() {
        if is_word_char(c) {
            end = offset + i + c.len_utf8();
        } else {
            break;
        }
    }
    (start < end).then_some(start..end)
}

/// 在 `text` 中找 `needle` 的下一个出现位置（字节范围）：从
/// `from` 向后找，找不到则回绕到文首。跳过与 `existing` 任一
/// 选区重叠的命中（组件层会把重叠选区合并，静默吞掉光标）。
/// 全部命中都已被选时返回 `None`。
pub fn next_occurrence_range(
    text: &str,
    needle: &str,
    existing: &[std::ops::Range<usize>],
    from: usize,
) -> Option<std::ops::Range<usize>> {
    if needle.is_empty() || needle.len() > text.len() {
        return None;
    }
    let from = from.min(text.len());
    let overlaps = |range: &std::ops::Range<usize>| {
        existing
            .iter()
            .any(|sel| range.start < sel.end && sel.start < range.end)
    };
    let mut search_from = from;
    loop {
        let found = text[search_from..]
            .find(needle)
            .map(|i| search_from + i..search_from + i + needle.len());
        match found {
            Some(range) if !overlaps(&range) => return Some(range),
            Some(range) => {
                // 跳过本次命中继续找；步进一个字符而非整个 needle，
                // 保证重叠出现（如 "aa" 在 "aaa" 中）不被漏掉。
                let next = range.start
                    + text[range.start..]
                        .chars()
                        .next()
                        .map_or(1, |c| c.len_utf8());
                if next >= text.len() {
                    if search_from == 0 {
                        return None;
                    }
                    // 回绕只找 `from` 之前的部分，避免死循环重复扫描。
                    return next_occurrence_before(text, needle, existing, from);
                }
                search_from = next;
            }
            None => {
                if search_from == 0 || from == 0 {
                    return None;
                }
                return next_occurrence_before(text, needle, existing, from);
            }
        }
    }
}

/// 回绕段：在 `[0, before)` 内找第一个不与既有选区重叠的命中。
fn next_occurrence_before(
    text: &str,
    needle: &str,
    existing: &[std::ops::Range<usize>],
    before: usize,
) -> Option<std::ops::Range<usize>> {
    let mut search_from = 0;
    loop {
        let range = text[search_from..]
            .find(needle)
            .map(|i| search_from + i..search_from + i + needle.len())?;
        if range.start >= before {
            return None;
        }
        if !existing
            .iter()
            .any(|sel| range.start < sel.end && sel.start < range.end)
        {
            return Some(range);
        }
        search_from = range.start
            + text[range.start..]
                .chars()
                .next()
                .map_or(1, |c| c.len_utf8());
        if search_from >= before {
            return None;
        }
    }
}

/// 选出应淘汰的 Tab 下标：已建实体、干净、非草稿、非激活，
/// 按与激活 Tab 的距离从远到近，直到实体数降到上限。
pub fn editor_eviction_candidates(
    tabs: &[(bool, bool, bool)],
    active: usize,
    cap: usize,
) -> Vec<usize> {
    let materialized = tabs.iter().filter(|t| t.0).count();
    if materialized <= cap {
        return Vec::new();
    }
    let mut candidates: Vec<usize> = tabs
        .iter()
        .enumerate()
        .filter(|(i, t)| t.0 && !t.1 && !t.2 && *i != active)
        .map(|(i, _)| i)
        .collect();
    candidates.sort_by_key(|i| std::cmp::Reverse(i.abs_diff(active)));
    candidates.truncate(materialized - cap);
    candidates
}

/// TabBar 溢出状态：左右两侧是否还有被滚出可见区的 Tab。
///
/// `offset_x` 为 GPUI 滚动偏移（0 到 `-max_offset_x`），
/// `max_offset_x` 为可滚动总量。容差 1px 吸收亚像素取整，
/// 避免滚到尽头时箭头还闪烁出现。
pub fn tab_overflow_state(offset_x: f32, max_offset_x: f32) -> (bool, bool) {
    let can_scroll_left = offset_x < -1.0;
    let can_scroll_right = max_offset_x > 1.0 && offset_x > -max_offset_x + 1.0;
    (can_scroll_left, can_scroll_right)
}

/// 点击溢出箭头后的目标偏移：按视口宽度的 80% 步进并钳制在
/// `[-max_offset_x, 0]`。`direction` 为 -1（向左看）或 1（向右看）。
pub fn tab_scroll_target(offset_x: f32, max_offset_x: f32, viewport_w: f32, direction: f32) -> f32 {
    let step = (viewport_w * 0.8).max(80.0);
    (offset_x - direction * step).clamp(-max_offset_x.max(0.0), 0.0)
}

/// `Cmd/Ctrl+W` 的关闭目标：显示 Diff 页时关 Diff，
/// 否则关当前文件 Tab，无 Tab 时无操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseActiveTarget {
    Diff,
    File(usize),
    None,
}

pub fn close_active_target(
    showing_diff: bool,
    active: usize,
    tab_count: usize,
) -> CloseActiveTarget {
    if showing_diff {
        CloseActiveTarget::Diff
    } else if active < tab_count {
        CloseActiveTarget::File(active)
    } else {
        CloseActiveTarget::None
    }
}

/// Tab 右键菜单的批量关闭动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabCloseAction {
    /// 只关被右键的 Tab。
    Close,
    /// 关除被右键 Tab 外的全部文件 Tab。
    CloseOthers,
    /// 关被右键 Tab 右侧的全部文件 Tab。
    CloseToRight,
    /// 关全部文件 Tab。
    CloseAll,
}

/// 一次批量关闭要关的下标集合，**从大到小**排列。
///
/// 降序是契约的一部分：逐个 `close(i)` 时先关后面的，
/// 前面的下标不移位，集合里的每个下标在轮到它时仍然有效。
/// 越界的 `index` 返回空集（菜单打开后 Tab 可能已被关掉）。
pub fn tab_close_set(action: TabCloseAction, index: usize, tab_count: usize) -> Vec<usize> {
    if index >= tab_count {
        return Vec::new();
    }
    let mut set: Vec<usize> = match action {
        TabCloseAction::Close => vec![index],
        TabCloseAction::CloseOthers => (0..tab_count).filter(|&i| i != index).collect(),
        TabCloseAction::CloseToRight => (index + 1..tab_count).collect(),
        TabCloseAction::CloseAll => (0..tab_count).collect(),
    };
    set.sort_unstable_by(|a, b| b.cmp(a));
    set
}

/// Blame 行的分组信息：连续同 oid 的行构成一组。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlameRowMeta {
    /// 是否为组内首行（只有首行显示 oid/作者标签）。
    pub is_group_start: bool,
    /// 组序号（从 0 起），用于交替着色。
    pub group_index: usize,
    /// 是否未提交的本地行。
    pub is_local: bool,
}

/// 计算每行 blame 的分组信息。
pub fn blame_row_metas(lines: &[flint_core::git::blame::BlameLine]) -> Vec<BlameRowMeta> {
    let mut out = Vec::with_capacity(lines.len());
    let mut group_index = 0usize;
    for (i, line) in lines.iter().enumerate() {
        let is_group_start = i == 0 || lines[i - 1].oid != line.oid;
        if is_group_start && i > 0 {
            group_index += 1;
        }
        out.push(BlameRowMeta {
            is_group_start,
            group_index,
            is_local: line.is_local(),
        });
    }
    out
}

/// 相对时间标签（Git Log 等列表用）：`3 days ago` / `3 天前`。
///
/// 只做粗粒度分档（分钟/小时/天/周/月/年），不引日期库：
/// 列表要的是「大概多久以前」，精确日期在提交详情里。
/// 未来时间（时钟偏差、伪造提交时间）按「刚刚」处理，不显示负数。
pub fn relative_time_label(timestamp: i64, now: i64) -> String {
    let delta = now.saturating_sub(timestamp);
    let zh = crate::i18n::is_zh();
    let (value, en_unit, zh_unit) = if delta < 60 {
        return if zh {
            "刚刚".to_string()
        } else {
            "just now".to_string()
        };
    } else if delta < 3_600 {
        (delta / 60, "minute", "分钟")
    } else if delta < 86_400 {
        (delta / 3_600, "hour", "小时")
    } else if delta < 7 * 86_400 {
        (delta / 86_400, "day", "天")
    } else if delta < 30 * 86_400 {
        (delta / (7 * 86_400), "week", "周")
    } else if delta < 365 * 86_400 {
        (delta / (30 * 86_400), "month", "个月")
    } else {
        (delta / (365 * 86_400), "year", "年")
    };
    if zh {
        format!("{value} {zh_unit}前")
    } else if value == 1 {
        format!("1 {en_unit} ago")
    } else {
        format!("{value} {en_unit}s ago")
    }
}

/// Blame 标注栏（Android Studio Annotate 形态）组首行文案：
/// `作者 · 相对时间`；同提交的后续行留空，靠底色连成一块。
/// 未提交组显示 Local 标记。提交摘要与短 oid 进 Tooltip，
/// 不占标注栏宽度。
pub fn blame_gutter_label(
    line: &flint_core::git::blame::BlameLine,
    meta: BlameRowMeta,
    now: i64,
) -> String {
    if !meta.is_group_start {
        return String::new();
    }
    if meta.is_local {
        return tr("Local · uncommitted", "Local · 未提交").to_string();
    }
    format!(
        "{} · {}",
        line.author,
        relative_time_label(line.timestamp, now)
    )
}

/// Blame 标注栏宽度：按最长组首行标签估算自适应收紧，
/// 不再固定 190px 留大片空白。等宽字体下 ASCII 约
/// 0.60em、CJK 约 0.92em；两侧各 6px 内边距。长作者名
/// 钳到上限截断（Tooltip 有全文），短标签钳到下限
/// 保证 Local 标记放得下。
pub fn blame_gutter_width(
    lines: &[flint_core::git::blame::BlameLine],
    now: i64,
    font_size: f32,
) -> f32 {
    let metas = blame_row_metas(lines);
    let widest = lines
        .iter()
        .zip(metas.iter())
        .map(|(line, meta)| {
            blame_gutter_label(line, *meta, now)
                .chars()
                .map(|c| {
                    if c.is_ascii() || c == '\u{00b7}' {
                        font_size * 0.60
                    } else {
                        font_size * 0.92
                    }
                })
                .sum::<f32>()
        })
        .fold(0.0_f32, f32::max);
    (widest + 12.0).clamp(96.0, 164.0)
}

/// Blame 标注底色强度（选中色 alpha）：越新的提交越浓，
/// 与 Android Studio Annotate 按年龄着色一致；未提交行最浓。
pub fn blame_age_alpha(timestamp: i64, now: i64, is_local: bool) -> f32 {
    if is_local {
        return 0.85;
    }
    let age = now.saturating_sub(timestamp);
    if age < 7 * 86_400 {
        0.55
    } else if age < 30 * 86_400 {
        0.42
    } else if age < 90 * 86_400 {
        0.30
    } else if age < 365 * 86_400 {
        0.20
    } else {
        0.10
    }
}

/// Blame 标注行 Tooltip：提交摘要 + 短 oid / 作者 / 相对时间。
pub fn blame_tooltip(line: &flint_core::git::blame::BlameLine, now: i64) -> String {
    if line.is_local() {
        return tr("Uncommitted changes", "未提交的改动").to_string();
    }
    format!(
        "{}\n{} · {} · {}",
        line.summary,
        line.short_oid,
        line.author,
        relative_time_label(line.timestamp, now)
    )
}

/// TabHost 向工作台发出的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabHostEvent {
    ActiveTabChanged {
        path: Option<String>,
        encoding: Option<String>,
        line_ending: Option<&'static str>,
        large_file: bool,
    },
    /// 切换标签页且 Blame 栏展开时，请求为新激活文件拉取 blame。
    BlameNeeded(String),
    /// 按住主修饰键点击了编辑器：请求跳转到光标处符号的定义。
    ///
    /// 编辑器内部的点击处理**先于**外层的 `on_mouse_down` 执行（编辑器自己
    /// 消费左键以设置光标），因此外层的处理器读到的光标位置已经是点击后的
    /// 位置 —— 这正是 `Cmd+Click` 需要的位置。
    GotoDefinitionAtCursor,
    /// Cmd/Ctrl+hover 已命中的符号被点击（或编辑器右键菜单的
    /// Go to Definition）：按符号名跳转。编辑器内部点击命中
    /// hover 定义时不移动光标，宿主无法从光标反推符号，
    /// 因此符号与所在文件由 hover 查询直接带过来。
    GotoDefinitionSymbol {
        symbol: String,
        path: String,
    },
    /// 活动编辑器光标变化（1-based 行/列 + 选区数量），供状态栏
    /// 显示 Ln/Col 与多光标计数。
    CursorChanged(Option<(usize, usize, usize)>),
    /// 点击 Blame 行：请求在 Git Log 中定位该提交。
    BlameCommit(String),
    Toast(String, super::status_bar::ToastKind),
    /// 欢迎页启动面板的主操作（打开目录 / 快速打开等）。
    /// 这些入口的执行方都在 `Workbench`（目录选择器、顶层弹窗），
    /// `TabHost` 只表达意图，与其它事件同一分工。
    Welcome(WelcomeAction),
}

/// 欢迎页启动面板可触发的动作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WelcomeAction {
    /// 打开项目目录（目录选择器）。
    OpenFolder,
    /// 快速打开文件弹窗。
    QuickOpen,
    /// 在文件中查找面板。
    FindInFiles,
    /// 最近文件弹窗。
    RecentFiles,
    /// 打开最近项目（完整路径）。
    OpenRecentProject(PathBuf),
}

/// 欢迎页「最近项目」列表：去掉当前项目、去重、截断到 `limit`。
///
/// 当前项目已在窗口里打开，再列出来点开只是激活本窗口，
/// 对启动面板没有信息量；去重是因为 `windows.json` 由多个
/// 窗口进程合并写入，同一路径可能出现多次。
pub fn welcome_recent_projects(
    recent: &[String],
    current: Option<&str>,
    limit: usize,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for path in recent {
        if path.is_empty() || Some(path.as_str()) == current || out.contains(path) {
            continue;
        }
        out.push(path.clone());
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// 欢迎页「最近文件」列表：过滤空路径与草稿缓冲，截断到 `limit`。
pub fn welcome_recent_files(recent: &[String], limit: usize) -> Vec<String> {
    recent
        .iter()
        .filter(|path| !path.is_empty() && !path.starts_with("scratch:"))
        .take(limit)
        .cloned()
        .collect()
}

/// 欢迎页 Logo：直接嵌入仓库内的正式应用图标（128px PNG，
/// 与打包图标同一文件），不另行绘制近似标记，避免两处形象漂移。
/// 显示尺寸 64px 时 128px 源图在 2x 屏上仍为逐像素对应。
const WELCOME_LOGO_PNG: &[u8] = include_bytes!("../../../../assets/icons/128x128.png");

/// 欢迎页 Logo 图片：进程内只构造一次，固定 ID 让 GPUI 资产
/// 缓存跨渲染命中已解码结果。
fn welcome_logo() -> Arc<Image> {
    static LOGO: std::sync::OnceLock<Arc<Image>> = std::sync::OnceLock::new();
    LOGO.get_or_init(|| {
        Arc::new(Image {
            format: ImageFormat::Png,
            bytes: WELCOME_LOGO_PNG.to_vec(),
            // 与其它图片的字节派生 ID 区分的固定值即可：
            // 本图字节恒定，不存在换图后 ID 不变的问题。
            id: 0x464c_494e_544c_4f47,
        })
    })
    .clone()
}

/// 键帽标签序列：主修饰键 + 其余按键逐个成帽（如 `Ctrl` `Shift` `F`）。
pub fn kbd_labels(modifier: &str, keys: &[&str]) -> Vec<String> {
    let mut labels = vec![modifier.to_string()];
    labels.extend(keys.iter().map(|key| key.to_string()));
    labels
}

/// 渲染一枚键帽（kbd）：浅底、描边、底部加粗一档模拟键体厚度。
fn kbd_chip(label: &str, colors: &theme::FlintEditColors) -> Div {
    div()
        .min_w(px(22.))
        .h(px(20.))
        .px_1p5()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(theme::RADIUS_SM))
        .bg(colors.surface_hover)
        .border_1()
        .border_color(colors.border_strong)
        .border_b_2()
        .text_size(px(theme::ui_font_size_xs()))
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors.text_secondary)
        .child(SharedString::from(label.to_string()))
}

/// 渲染一组键帽（主修饰键 + 按键）。
fn kbd_row(keys: &[&str], colors: &theme::FlintEditColors) -> Div {
    let mut row = div()
        .flex()
        .flex_row()
        .items_center()
        .gap_1()
        .flex_shrink_0();
    for label in kbd_labels(crate::platform::shortcut_hint_name(), keys) {
        row = row.child(kbd_chip(&label, colors));
    }
    row
}

impl EventEmitter<TabHostEvent> for TabHost {}

impl TabHostEvent {
    fn toast_success(msg: impl Into<String>) -> Self {
        Self::Toast(msg.into(), super::status_bar::ToastKind::Success)
    }
    fn toast_warning(msg: impl Into<String>) -> Self {
        Self::Toast(msg.into(), super::status_bar::ToastKind::Warning)
    }
    fn toast_error(msg: impl Into<String>) -> Self {
        Self::Toast(msg.into(), super::status_bar::ToastKind::Error)
    }
}

/// 退出刷盘时采集的 Tab 快照与脏草稿数据。
///
/// `tabs` 存的是**完整 [`TabSnapshot`]** 而不是 `(path, is_dirty)`：
/// 惰性 Tab 从未建过编辑器，它的光标行、列与滚动位置只存在于会话恢复时
/// 拿到的那份快照里。若退出时按「从编辑器现读」的方式重算，这些字段会退化成
/// `1,1,0.0`——即启动惰性化必须验证的「未激活 Tab 位置丢失」风险。
pub struct TabExitData {
    pub tabs: Vec<TabSnapshot>,
    pub active: Option<usize>,
    pub drafts: Vec<(String, String)>,
}

/// hover 定义查询的上下文（由工作台在绑定仓库时注入）。
///
/// 索引句柄与工作台的 `SymbolsHost` 共享同一 `Arc`：hover 查询、
/// F12 跳转与文件变更增量更新看的是同一份索引。`on_index_needed`
/// 在索引尚未构建时被 hover 调用，请工作台触发惰性构建。
#[allow(clippy::type_complexity)]
pub struct DefinitionContext {
    pub index: Arc<flint_core::symbols::SymbolIndex>,
    pub root: PathBuf,
    pub on_index_needed: Option<Rc<dyn Fn(&mut Window, &mut App)>>,
}

/// Tab 编辑区。
pub struct TabHost {
    /// 停靠面板必需的焦点句柄；`dock.rs` 里的 `Focusable` 实现要读它。
    pub(crate) focus: FocusHandle,
    pub tabs: TabStore,
    /// 正在异步读取中的路径集合，避免双击/连点重复触发读取。
    pending_opens: HashSet<String>,
    /// 草稿防抖计时器（1 秒无输入后落盘脏缓冲）。
    draft_debounce: Debounce,
    /// 会话目录句柄（供草稿异步落盘）。
    session_store: Option<Arc<SessionStore>>,
    repo_root: Option<PathBuf>,
    /// 内存中的最近文件表（最新在前）。磁盘那份是它的持久化副本。
    recent_files: Vec<String>,
    /// 最近打开的项目路径（最新在前），`bind_session` 时从
    /// `windows.json` 载入，供欢迎页启动面板展示；渲染期不碰磁盘。
    recent_projects: Vec<String>,
    /// 最近文件落盘任务的串行链。
    recent_write: Task<()>,
    /// 是否显示行侧 Blame 注释栏（菜单/快捷键切换，不持久化）。
    pub blame_visible: bool,
    /// Blame 数据（按行）。空表示未加载或不支持（未跟踪文件）。
    pub blame_lines: Arc<Vec<flint_core::git::blame::BlameLine>>,
    /// 当前 `blame_lines` 对应的文件相对路径。
    blame_path: Option<String>,
    /// Blame 虚拟列表滚动句柄（消除 400 行静态上限）。
    blame_scroll: UniformListScrollHandle,
    /// Diff 视图（`EditableDiff`），由 `Workbench` 在构造后注入。
    ///
    /// Phase 4：Diff 不再是中心 Dock 组里的独立面板，改做 TabHost 里
    /// 的一个 Tab——中心组只剩 TabHost 一个面板，gpui-kit 不再画分组条，
    /// 40px TabBar 是唯一 Tab 条（RFC §4.3 原意）。
    diff_view: Option<Entity<crate::views::EditableDiff>>,
    /// 当前是否正在显示 Diff Tab（而不是编辑器 Tab）。
    showing_diff: bool,
    /// Diff Tab 是否已打开（芯片是否出现在 TabBar）。
    ///
    /// 与 `showing_diff` 分开：Diff 只在用户从变更列表 / Stash
    /// 预览显式打开时才出现，无变更或未打开时 TabBar 不占位；
    /// 打开后切到文件 Tab 芯片仍保留，可点回；关闭后芯片消失，
    /// 下次打开重新出现。
    diff_open: bool,
    /// 待 materialize 的惰性 Tab 下标。
    ///
    /// `activate()` 在 Dock 的点选回调里被调用，那条路径拿不到 `&mut Window`，
    /// 而建 `EditorState` 必须要。于是把意图记在这里，由 `render` 在下一个
    /// 有窗口的帧里补做。用 `Option` 而不是队列：连续点两个 Tab 时，
    /// 只有最后一个需要建实体，前面的中间态本来就会被丢弃。
    pending_materialize: Option<usize>,
    /// Markdown Tab 的显示模式（按路径记，默认 Source）。
    ///
    /// 不进 `Tab` 结构与会话快照：模式是视图状态不是文档状态，
    /// 重启后回到 Source 与其它编辑器一致；按路径记则切换 Tab
    /// 再回来仍保持各自的模式。
    md_modes: HashMap<String, super::markdown_preview::MdMode>,
    /// Markdown 分屏源码列占比（拖拽分隔条调整；视图状态，
    /// 与 `md_modes` 同理不进会话快照，重启回 0.5）。
    md_split_ratio: f32,
    /// Markdown 分屏分隔条是否正在拖拽。
    md_split_dragging: bool,
    /// Markdown 分屏容器的几何（拖拽换算比例用，见 `SplitGeometry`）。
    md_split_geometry: SplitGeometry,
    /// Markdown 预览列的滚动句柄（切换模式不丢位置）。
    md_scroll: ScrollHandle,
    /// Markdown 预览文本选区（拖拽选中、Cmd/Ctrl+C 复制）。
    md_selection: super::markdown_preview::MdSelection,
    /// TabBar 横向滚动句柄：Tab 多到溢出时横向滚动而不是硬截断。
    tab_scroll: ScrollHandle,
    /// 拖拽排序当前落点在目标 Tab 的右半（落其后）还是左半。
    tab_drop_after: Rc<Cell<bool>>,
    /// 上一帧激活 Tab 的标识（是否 Diff 页 + 文件路径），用于只在
    /// 激活项变化时把激活 Tab 滚进可见区，不与手动滚动打架。
    last_active_key: Option<(bool, String)>,
    /// 上一帧 TabBar 是否溢出。箭头出现会收窄滚动视口，
    /// 溢出状态变化时需重新把激活 Tab 滚入可见区。
    last_tab_overflow: bool,
    /// 图片 Tab 的视图状态（按路径记）。图片 Tab 不建编辑器实体，
    /// `Tab::editor` 与 `Tab::lazy` 均为 `None`；保存路径对无编辑器
    /// Tab 本就是空操作，脏标记恒为假。
    image_views: HashMap<String, super::image_view::ImageTabState>,
    /// 二进制 Tab 的信息卡（按路径记）。与图片 Tab 同理不建编辑器。
    binary_views: HashMap<String, flint_core::binary::BinaryCard>,
    /// macOS QuickLook 预览状态（按路径记）。仅二进制 Tab 在 macOS
    /// 上懒创建原生视图；非 macOS 恒为空操作，见 `quicklook_view`。
    quicklook_views: HashMap<String, super::quicklook_view::QuickLookTabState>,
    /// 归档（jar/apk/zip）Tab 的视图状态（按路径记）。
    /// 与图片/二进制 Tab 同理不建编辑器。
    archive_views: HashMap<String, super::archive_view::ArchiveTabState>,
    /// 超大文本（>32 MiB）只读分块视图状态（按路径记）。
    /// 不建编辑器实体，行索引后台流式构建，见 `large_text_view`。
    large_views: HashMap<String, super::large_text_view::LargeTextTabState>,
    /// hover 定义查询上下文；未绑定仓库时为 `None`，编辑器不挂
    /// 定义提供者（无下划线，Cmd/Ctrl+Click 走光标路径）。
    definition_context: Option<DefinitionContext>,
    /// 最近一次 hover 命中的符号（见 `HoverDefinitionTarget`）。
    hover_stash: super::definition_picker::HoverDefinitionStash,
    /// 本次 hover 的点击是否已由 `show_document` 路由（防重复跳）。
    hover_routed: Rc<Cell<bool>>,
}

/// 焦点恢复目标：激活内容可编辑时回编辑器，否则回 TabHost 本体。
///
/// Markdown Preview / 图片 / 二进制 / 归档 / Diff / 空状态都没有可编辑
/// 元素，焦点必须落在 TabHost 本体上，全局快捷键的 Action 才能沿
/// 焦点路径冒泡到工作台根节点；落在已卸载的旧编辑器上则路径为空，
/// `Cmd/Ctrl+W` 等全部失效（须再点一次页面才恢复）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusTarget {
    Editor,
    Host,
}

pub fn focus_target(showing_diff: bool, has_editor: bool, markdown_preview: bool) -> FocusTarget {
    if !showing_diff && has_editor && !markdown_preview {
        FocusTarget::Editor
    } else {
        FocusTarget::Host
    }
}

/// 把一行文本里的 **UTF-8 字节偏移** 换算成 **UTF-16 码元偏移**。
///
/// 两个口径的差别只在非 ASCII 上体现，但差得很明显：
/// - 中文 `中` 占 3 字节 / 1 个 UTF-16 码元；
/// - emoji `😀` 占 4 字节 / 2 个 UTF-16 码元。
///
/// 内核搜索（`flint_core::search`）给的是字节偏移，GPUI 编辑器的
/// `Position.character` 要的是 UTF-16 码元偏移。混用的表现是「含中文的行
/// 光标固定在词的后方若干格」。
///
/// 越界或落在字符中间时，退回最近的字符边界而不是 panic。
pub fn byte_col_to_utf16(line: &str, byte_col: usize) -> usize {
    let clamped = byte_col.min(line.len());
    // 落到字符中间时向下取整到前一个边界，保证 `&line[..end]` 合法。
    let end = (0..=clamped)
        .rev()
        .find(|i| line.is_char_boundary(*i))
        .unwrap_or(0);
    line[..end].encode_utf16().count()
}

/// 把 **UTF-16 码元偏移** 换算回 UTF-8 字节偏移。
///
/// `word_at` 按 `chars()` 下标切分，因此需要先得到字符下标；这里直接给出
/// 字节偏移，调用方再按需转字符。与 [`byte_col_to_utf16`] 互为逆运算。
pub fn utf16_col_to_byte(line: &str, utf16_col: usize) -> usize {
    let mut units = 0usize;
    for (byte_idx, ch) in line.char_indices() {
        if units >= utf16_col {
            return byte_idx;
        }
        units += ch.len_utf16();
    }
    line.len()
}

/// 跳转列号的单位：全仓搜索给 UTF-8 字节偏移，Tree-sitter 符号定义给 UTF-16 码元偏移。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnUnit {
    Utf8Byte(usize),
    Utf16(usize),
}

/// 把 UTF-16 列钳到行内，并吸附到代理对边界：落在 emoji 等
/// 代理对中间时退回该字符起点，避免把非法列交给编辑器。
pub fn snap_utf16_column(line: &str, utf16_col: usize) -> usize {
    let mut units = 0usize;
    for ch in line.chars() {
        let width = ch.len_utf16();
        if utf16_col < units + width {
            return units;
        }
        units += width;
    }
    units
}

/// 把不同来源的列偏移统一转换为 GPUI `Position.character` 所需的 UTF-16 码元偏移。
/// 行号越界时按末行计算，列越界或落在代理对中间时钳制吸附，绝不原样透传。
pub fn resolve_utf16_column(text: &str, line_zero_based: usize, col: ColumnUnit) -> u32 {
    let line = clamp_cursor_position(text, line_zero_based as u32, 0).line as usize;
    let line_text = text.split('\n').nth(line).unwrap_or("");
    let line_text = line_text.strip_suffix('\r').unwrap_or(line_text);
    match col {
        ColumnUnit::Utf8Byte(byte_col) => byte_col_to_utf16(line_text, byte_col) as u32,
        ColumnUnit::Utf16(u16_col) => snap_utf16_column(line_text, u16_col) as u32,
    }
}

/// 把光标位置钳到文本范围内：行钳到末行，UTF-16 列钳到行尾并
/// 吸附代理对边界。快照恢复、外部跳转、重载恢复三处共用，
/// 避免陈旧行列在 `panic = "abort"` 下直接带崩进程。
pub fn clamp_cursor_position(text: &str, line: u32, character: u32) -> Position {
    let last_line = text.matches('\n').count() as u32;
    let line = line.min(last_line);
    let line_text = text.split('\n').nth(line as usize).unwrap_or("");
    let line_text = line_text.strip_suffix('\r').unwrap_or(line_text);
    Position {
        line,
        character: snap_utf16_column(line_text, character as usize) as u32,
    }
}

/// 判断是否允许执行文本编码转换，避免覆盖图片、二进制或草稿缓冲。
pub(crate) fn can_convert_encoding(
    showing_diff: bool,
    is_scratch: bool,
    is_image: bool,
    is_binary: bool,
    is_archive: bool,
    is_large_text: bool,
) -> Result<(), &'static str> {
    if showing_diff {
        return Err("当前处于 Diff 视图，无法转换文件编码");
    }
    if is_scratch {
        return Err("草稿缓冲区没有磁盘文件，无法转码");
    }
    if is_image || is_binary || is_archive {
        return Err("二进制、图片或归档文件不支持编码转换");
    }
    if is_large_text {
        return Err("大文件只读视图不支持编码转换");
    }
    Ok(())
}

/// 一次「光标处是什么」的快照。
///
/// 抽成独立结构而不是在处理器里就地取，是为了让**符号提取**能脱离 GPUI
/// 单测：`word_at` 只需要文本与列号，不需要 `EditorState`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorContext {
    /// 仓库相对路径。
    pub path: String,
    /// 0-based 行号。
    pub line: usize,
    /// 0-based UTF-16 列。
    pub character: usize,
    /// 光标所在行的完整文本。
    pub line_text: String,
    /// 整个缓冲区文本（多行符号判定需要）。
    pub buffer: String,
}

impl TabHost {
    /// `repo_store` 仅用于初始化时的完整性检查；打开文件所需的仓库根路径
    /// 由调用方显式传入（见 [`Self::open_path_async`]）。
    pub fn new(
        _repo_store: Entity<RepoStore>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            focus: cx.focus_handle(),
            tabs: TabStore::new(),
            pending_opens: HashSet::new(),
            draft_debounce: Debounce::default(),
            session_store: None,
            repo_root: None,
            recent_files: Vec::new(),
            recent_projects: Vec::new(),
            recent_write: Task::ready(()),
            blame_visible: false,
            blame_lines: Arc::new(Vec::new()),
            blame_path: None,
            blame_scroll: UniformListScrollHandle::new(),
            pending_materialize: None,
            diff_view: None,
            showing_diff: false,
            diff_open: false,
            md_modes: HashMap::new(),
            md_split_ratio: 0.5,
            md_split_dragging: false,
            md_split_geometry: SplitGeometry::new(),
            md_scroll: ScrollHandle::new(),
            md_selection: super::markdown_preview::MdSelection::new(cx.focus_handle()),
            tab_scroll: ScrollHandle::new(),
            tab_drop_after: Rc::new(Cell::new(false)),
            last_active_key: None,
            last_tab_overflow: false,
            image_views: HashMap::new(),
            binary_views: HashMap::new(),
            quicklook_views: HashMap::new(),
            archive_views: HashMap::new(),
            large_views: HashMap::new(),
            definition_context: None,
            hover_stash: Rc::new(RefCell::new(None)),
            hover_routed: Rc::new(Cell::new(false)),
        }
    }

    /// 注入 Diff 视图（`Workbench::new` 在 `diff_view` 建好后调用一次）。
    pub fn set_diff_view(&mut self, diff: Entity<crate::views::EditableDiff>) {
        self.diff_view = Some(diff);
    }

    /// 注入（或清除）hover 定义查询上下文，并给已打开的编辑器
    /// 补挂定义提供者。切仓库时工作台以新索引重新注入；
    /// 旧 provider 随之被替换，不会查到上一仓库的符号。
    pub fn set_definition_context(
        &mut self,
        context: Option<DefinitionContext>,
        cx: &mut Context<Self>,
    ) {
        self.definition_context = context;
        *self.hover_stash.borrow_mut() = None;
        let editors: Vec<(String, Entity<EditorState>)> = self
            .tabs
            .tabs
            .iter()
            .filter_map(|tab| tab.editor.clone().map(|e| (tab.path.clone(), e)))
            .collect();
        for (path, editor) in editors {
            self.install_definition_provider(&editor, &path, cx);
        }
    }

    /// 给一个编辑器挂定义提供者 + `show_document` 路由钩子。
    ///
    /// provider 只负责 hover 呈现（下划线 + 手型光标）；点击命中后
    /// 编辑器调用 `show_document`，钩子把 hover 命中的符号以事件
    /// 发回宿主，由工作台走单结果直跳 / 多结果 Picker 的既有路径，
    /// 并返回 `true` 阻止编辑器按 `locations.first()` 自行跳转
    /// （那会绕过 Picker，且跨文件时只会在当前文档内移动光标）。
    fn install_definition_provider(
        &self,
        editor: &Entity<EditorState>,
        path: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(context) = &self.definition_context else {
            return;
        };
        let provider = Rc::new(super::definition_picker::IndexDefinitionProvider::new(
            context.index.clone(),
            context.root.clone(),
            path.to_string(),
            self.hover_stash.clone(),
            self.hover_routed.clone(),
            context.on_index_needed.clone(),
        ));
        let stash = self.hover_stash.clone();
        let routed = self.hover_routed.clone();
        let weak = cx.weak_entity();
        #[allow(clippy::type_complexity)]
        let show_document: Rc<
            dyn Fn(&lsp_types::ShowDocumentParams, &mut Window, &mut App) -> bool,
        > = Rc::new(move |_params, _window, app| {
            let Some(target) = stash.borrow().clone() else {
                return false;
            };
            let Some(host) = weak.upgrade() else {
                return false;
            };
            routed.set(true);
            host.update(app, |_, cx| {
                cx.emit(TabHostEvent::GotoDefinitionSymbol {
                    symbol: target.symbol,
                    path: target.path,
                });
            });
            true
        });
        editor.update(cx, |state, _| {
            state.lsp_mut().definition_provider = Some(provider);
            state.lsp_mut().show_document = Some(show_document);
        });
    }

    /// 关闭 Diff 范围下拉（Esc / 点击外部）；返回是否原本打开。
    pub fn close_diff_scope_menu(&mut self, cx: &mut Context<Self>) -> bool {
        match self.diff_view.clone() {
            Some(diff) => diff.update(cx, |d, cx| {
                let was_open = d.close_scope_menu();
                if was_open {
                    cx.notify();
                }
                was_open
            }),
            None => false,
        }
    }

    /// 切到 Diff Tab（Changes 面板「打开 Diff」/ Stash 预览共用）。
    ///
    /// 未注入 Diff 视图时是空操作：`set_diff_view` 之前没有任何入口
    /// 能走到这里（Diff 芯片只在 `diff_view.is_some()` 时才画）。
    pub fn show_diff(&mut self, cx: &mut Context<Self>) {
        if self.diff_view.is_some() {
            self.diff_open = true;
            self.showing_diff = true;
            self.emit_active_tab(cx);
            cx.notify();
        }
    }

    /// 关闭 Diff Tab：芯片从 TabBar 消失，回到当前文件 Tab
    /// （无文件 Tab 时回空状态）。Diff 内容本身保留在视图里，
    /// 下次打开时由调用方重新加载，不依赖这里清理。
    pub fn close_diff(&mut self, cx: &mut Context<Self>) {
        if !self.diff_open && !self.showing_diff {
            return;
        }
        self.diff_open = false;
        self.showing_diff = false;
        self.emit_active_tab(cx);
        self.sync_blame_for_active(cx);
        cx.notify();
    }

    /// Diff Tab 是否已打开（芯片是否应出现在 TabBar）。
    pub fn is_diff_open(&self) -> bool {
        self.diff_open && self.diff_view.is_some()
    }

    /// 回到编辑器 Tab。
    pub fn show_editor(&mut self, cx: &mut Context<Self>) {
        if self.showing_diff {
            self.showing_diff = false;
            cx.notify();
        }
    }

    /// 当前是否正在显示 Diff Tab。
    pub fn is_showing_diff(&self) -> bool {
        self.showing_diff
    }

    /// 把焦点恢复到当前激活内容：可编辑时回编辑器，其余回 TabHost 本体。
    ///
    /// 关闭 / 切换 Tab 后旧内容的焦点元素随之卸载，GPUI 的焦点路径变空，
    /// 挂在工作台根节点的全局 Action（关闭 Tab、快速打开等）全部收不到。
    /// 因此每次激活项变化后都必须显式恢复；工作台另有 focus-lost 兜底
    /// 覆盖其余卸载路径。
    pub fn focus_active_content(&self, window: &mut Window, cx: &mut Context<Self>) {
        let markdown_preview = self.active_is_markdown()
            && self.markdown_mode() == super::markdown_preview::MdMode::Preview;
        let editor = self.tabs.active_tab().and_then(|tab| tab.editor.clone());
        match focus_target(self.showing_diff, editor.is_some(), markdown_preview) {
            FocusTarget::Editor => {
                if let Some(editor) = editor {
                    editor.focus_handle(cx).focus(window, cx);
                }
            }
            FocusTarget::Host => self.focus.focus(window, cx),
        }
    }

    /// 活动 Tab 是否为 Markdown 文件（决定模式切换入口是否出现）。
    pub fn active_is_markdown(&self) -> bool {
        if self.showing_diff {
            return false;
        }
        let Some(tab) = self.tabs.active_tab() else {
            return false;
        };
        // 超大 Markdown 走只读分块视图，不进预览/分栏。
        flint_core::markdown::is_markdown_path(&tab.path)
            && !self.large_views.contains_key(&tab.path)
    }

    /// 活动 Tab 是否为超大文本只读视图。
    pub fn active_is_large_text(&self) -> bool {
        !self.showing_diff
            && self
                .tabs
                .active_tab()
                .is_some_and(|tab| self.large_views.contains_key(&tab.path))
    }

    pub(crate) fn large_text_state(
        &self,
        path: &str,
    ) -> Option<&super::large_text_view::LargeTextTabState> {
        self.large_views.get(path)
    }

    pub(crate) fn select_large_text_line(
        &mut self,
        path: &str,
        line: usize,
        cx: &mut Context<Self>,
    ) {
        if let Some(state) = self.large_views.get_mut(path) {
            state.selected_line = Some(line);
            cx.notify();
        }
    }

    /// 超大文本只读视图键盘导航：上下行、翻页、Home/End 到首尾，
    /// Cmd/Ctrl+C 复制选中行。314 万行靠滚轮到不了尾，必须有键盘路。
    fn handle_large_text_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        if !self.active_is_large_text() {
            return;
        }
        let Some(path) = self.active_path() else {
            return;
        };
        let modifiers = ev.keystroke.modifiers;
        let primary = modifiers.platform || modifiers.control;
        if primary && ev.keystroke.key == "c" {
            if let Some(state) = self.large_views.get(&path) {
                if let Some(line) = state.selected_line {
                    let text = state.lines_for_range(line..line + 1);
                    if let Some(text) = text.first() {
                        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                        cx.stop_propagation();
                    }
                }
            }
            return;
        }
        if modifiers.alt {
            return;
        }
        let Some(state) = self.large_views.get_mut(&path) else {
            return;
        };
        let count = state.line_count();
        if count == 0 {
            return;
        }
        let current = state.selected_line.unwrap_or(0);
        let (target, strategy) = match ev.keystroke.key.as_str() {
            "up" if primary => (0, ScrollStrategy::Top),
            "down" if primary => (count - 1, ScrollStrategy::Nearest),
            "up" => (current.saturating_sub(1), ScrollStrategy::Nearest),
            "down" => ((current + 1).min(count - 1), ScrollStrategy::Nearest),
            "pageup" => (current.saturating_sub(40), ScrollStrategy::Top),
            "pagedown" => ((current + 40).min(count - 1), ScrollStrategy::Top),
            "home" => (0, ScrollStrategy::Top),
            "end" => (count - 1, ScrollStrategy::Nearest),
            _ => return,
        };
        state.selected_line = Some(target);
        state.scroll.scroll_to_item(target, strategy);
        cx.stop_propagation();
        cx.notify();
    }

    /// 活动 Markdown Tab 的当前模式（未切换过时为默认 Preview）。
    pub fn markdown_mode(&self) -> super::markdown_preview::MdMode {
        self.tabs
            .active_tab()
            .and_then(|tab| self.md_modes.get(&tab.path).copied())
            .unwrap_or_default()
    }

    /// 设置活动 Markdown Tab 的模式（TabBar 分段控件入口）。
    pub fn set_markdown_mode(
        &mut self,
        mode: super::markdown_preview::MdMode,
        cx: &mut Context<Self>,
    ) {
        if let Some(tab) = self.tabs.active_tab() {
            if flint_core::markdown::is_markdown_path(&tab.path) {
                self.md_modes.insert(tab.path.clone(), mode);
                cx.notify();
            }
        }
    }

    /// 循环切换活动 Markdown Tab 的模式（快捷键 / 菜单入口）。
    /// 非 Markdown Tab 时是空操作。
    pub fn cycle_markdown_mode(&mut self, cx: &mut Context<Self>) {
        if self.active_is_markdown() {
            let next = self.markdown_mode().cycle();
            self.set_markdown_mode(next, cx);
        }
    }

    /// 活动 Tab 是否为图片文件。
    pub fn active_is_image(&self) -> bool {
        !self.showing_diff
            && self
                .tabs
                .active_tab()
                .is_some_and(|tab| flint_core::image::is_image_path(&tab.path))
    }

    /// 打开失败提示：用户主动打开（activate_tab）时发 Toast 说明原因，
    /// 不静默无反应；会话恢复预热（activate_tab=false）不打扰。
    fn toast_open_failed(&self, path: &str, reason: &str, cx: &mut Context<Self>) {
        cx.emit(TabHostEvent::toast_error(format!(
            "{} {path}: {reason}",
            tr("Cannot open", "无法打开")
        )));
    }

    /// 打开（或激活）图片 Tab：不读全文、不建编辑器，
    /// 只探测文件头拿格式与尺寸，像素由图片元素异步解码。
    /// 文件不存在或不可读时 Toast 提示（恢复预热除外）。
    pub fn open_image_tab(
        &mut self,
        path: &str,
        root: &Path,
        activate_tab: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(existing) = self.tabs.find(path) {
            self.record_recent_file(path, cx);
            if activate_tab {
                self.activate(existing, None, cx);
            }
            return;
        }
        let abs_path = root.join(path);
        let Some(state) = super::image_view::ImageTabState::load(abs_path) else {
            if activate_tab {
                self.toast_open_failed(
                    path,
                    tr("file is missing or unreadable", "文件不存在或不可读"),
                    cx,
                );
            }
            return;
        };
        self.image_views.insert(path.to_string(), state);
        self.maybe_start_heif_decode(path, cx);
        self.record_recent_file(path, cx);
        let display = path.rsplit('/').next().unwrap_or(path).to_string();
        self.tabs.tabs.push(crate::state::Tab {
            path: path.to_string(),
            display,
            editor: None,
            saved_fingerprint: TextFingerprint::empty(),
            dirty: false,
            large_file: false,
            encoding: String::new(),
            line_ending: "LF",
            encoding_choice: EncodingChoice::Utf8,
            line_ending_kind: LineEnding::Lf,
            has_bom: false,
            guard: flint_core::text::encoding::LargeFileGuard {
                large_file_mode: false,
                has_overlong_line: false,
                byte_len: 0,
                longest_line_bytes: 0,
            },
            lazy: None,
        });
        if activate_tab || self.tabs.tabs.len() == 1 {
            self.tabs.active = self.tabs.tabs.len() - 1;
            self.showing_diff = false;
        }
        self.showing_diff = false;
        self.emit_active_tab(cx);
        self.sync_blame_for_active(cx);
        cx.notify();
    }

    /// 活动 Tab 是否为归档预览。
    pub fn active_is_archive(&self) -> bool {
        !self.showing_diff
            && self
                .tabs
                .active_tab()
                .is_some_and(|tab| flint_core::archive::is_archive_path(&tab.path))
    }

    /// 打开（或激活）归档 Tab：只读中央目录与摘要，不建编辑器。
    /// 文件不存在时 Toast 提示（恢复预热除外）；结构损坏时建 Tab 并在视图内报错。
    pub fn open_archive_tab(
        &mut self,
        path: &str,
        root: &Path,
        activate_tab: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(existing) = self.tabs.find(path) {
            self.record_recent_file(path, cx);
            if activate_tab {
                self.activate(existing, None, cx);
            }
            return;
        }
        let Some(kind) = flint_core::archive::archive_kind_for_path(path) else {
            return;
        };
        let Some(state) = super::archive_view::ArchiveTabState::load(root.join(path), kind) else {
            if activate_tab {
                self.toast_open_failed(
                    path,
                    tr("file is missing or unreadable", "文件不存在或不可读"),
                    cx,
                );
            }
            return;
        };
        self.archive_views.insert(path.to_string(), state);
        self.record_recent_file(path, cx);
        let display = path.rsplit('/').next().unwrap_or(path).to_string();
        self.tabs.tabs.push(crate::state::Tab {
            path: path.to_string(),
            display,
            editor: None,
            saved_fingerprint: TextFingerprint::empty(),
            dirty: false,
            large_file: false,
            encoding: String::new(),
            line_ending: "LF",
            encoding_choice: EncodingChoice::Utf8,
            line_ending_kind: LineEnding::Lf,
            has_bom: false,
            guard: flint_core::text::encoding::LargeFileGuard {
                large_file_mode: false,
                has_overlong_line: false,
                byte_len: 0,
                longest_line_bytes: 0,
            },
            lazy: None,
        });
        if activate_tab || self.tabs.tabs.len() == 1 {
            self.tabs.active = self.tabs.tabs.len() - 1;
        }
        self.showing_diff = false;
        self.emit_active_tab(cx);
        self.sync_blame_for_active(cx);
        cx.notify();
    }

    /// 归档条目点击：切换活动归档 Tab 的预览条目。
    pub fn select_archive_entry(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.active_tab() {
            if let Some(state) = self.archive_views.get_mut(&tab.path) {
                state.select_entry(index);
                cx.notify();
            }
        }
    }

    /// 活动 Tab 是否为二进制信息卡。
    pub fn active_is_binary(&self) -> bool {
        !self.showing_diff
            && self
                .tabs
                .active_tab()
                .is_some_and(|tab| self.binary_views.contains_key(&tab.path))
    }

    /// 若文件内容为二进制则打开信息卡 Tab 并返回真。
    /// 只读文件头 8 KiB 判定与预览，不读全文。
    pub fn open_binary_tab_if_binary(
        &mut self,
        path: &str,
        root: &Path,
        activate_tab: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        use std::io::Read;
        if let Some(existing) = self.tabs.find(path) {
            if self.binary_views.contains_key(path) {
                self.record_recent_file(path, cx);
                if activate_tab {
                    self.activate(existing, None, cx);
                }
                return true;
            }
            return false;
        }
        let abs_path = root.join(path);
        let Ok(meta) = std::fs::metadata(&abs_path) else {
            return false;
        };
        if !meta.is_file() {
            return false;
        }
        let mut head = Vec::new();
        let Ok(file) = std::fs::File::open(&abs_path) else {
            return false;
        };
        if file.take(8192).read_to_end(&mut head).is_err()
            || !flint_core::binary::is_binary_bytes(&head)
        {
            return false;
        }
        self.binary_views.insert(
            path.to_string(),
            flint_core::binary::BinaryCard::from_bytes(&head, meta.len()),
        );
        self.record_recent_file(path, cx);
        let display = path.rsplit('/').next().unwrap_or(path).to_string();
        self.tabs.tabs.push(crate::state::Tab {
            path: path.to_string(),
            display,
            editor: None,
            saved_fingerprint: TextFingerprint::empty(),
            dirty: false,
            large_file: false,
            encoding: String::new(),
            line_ending: "LF",
            encoding_choice: EncodingChoice::Utf8,
            line_ending_kind: LineEnding::Lf,
            has_bom: false,
            guard: flint_core::text::encoding::LargeFileGuard {
                large_file_mode: false,
                has_overlong_line: false,
                byte_len: 0,
                longest_line_bytes: 0,
            },
            lazy: None,
        });
        if activate_tab || self.tabs.tabs.len() == 1 {
            self.tabs.active = self.tabs.tabs.len() - 1;
            self.showing_diff = false;
        }
        self.showing_diff = false;
        self.emit_active_tab(cx);
        self.sync_blame_for_active(cx);
        cx.notify();
        true
    }

    /// 为 `path` 挂超大文本只读视图（若体积超阈值）并后台建索引。
    /// 已有视图直接返回真。返回是否已挂视图。
    fn ensure_large_text_view(&mut self, path: &str, root: &Path, cx: &mut Context<Self>) -> bool {
        if self.large_views.contains_key(path) {
            return true;
        }
        let abs_path = root.join(path);
        let Ok(meta) = std::fs::metadata(&abs_path) else {
            return false;
        };
        if !meta.is_file() || !flint_core::text::large_file::is_huge_file(meta.len()) {
            return false;
        }
        // 只读文件头探测编码填状态栏；索引建完后以索引为准修正。
        let (encoding, has_bom, _bom_len) = flint_core::text::large_file::probe_encoding(&abs_path)
            .unwrap_or((EncodingChoice::Utf8, false, 0));
        let state = super::large_text_view::LargeTextTabState::new(abs_path.clone(), meta.len());
        let id = state.id;
        self.large_views.insert(path.to_string(), state);
        if let Some(idx) = self.tabs.find(path) {
            let tab = &mut self.tabs.tabs[idx];
            tab.large_file = true;
            tab.encoding = encoding.label();
            tab.encoding_choice = encoding;
            tab.has_bom = has_bom;
            tab.guard = flint_core::text::encoding::LargeFileGuard {
                large_file_mode: true,
                has_overlong_line: false,
                byte_len: meta.len() as usize,
                longest_line_bytes: 0,
            };
        }
        self.spawn_large_index(path.to_string(), id, abs_path, cx);
        true
    }

    /// 后台流式建行索引；回来时核对视图代次，关掉/重开后
    /// 旧任务的结果直接丢弃，不写进新视图。
    fn spawn_large_index(&self, path: String, id: u64, abs_path: PathBuf, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { flint_core::text::large_file::build_index(&abs_path) })
                .await;
            this.update(cx, |host, cx| {
                let Some(state) = host.large_views.get_mut(&path) else {
                    return;
                };
                if state.id != id {
                    return;
                }
                match result {
                    Ok(index) => {
                        let pending = state.pending_line.take();
                        let line_count = index.line_count;
                        if let Some(idx) = host.tabs.find(&path) {
                            let tab = &mut host.tabs.tabs[idx];
                            tab.encoding = index.encoding.label();
                            tab.encoding_choice = index.encoding.clone();
                            tab.line_ending = index.line_ending.label();
                            tab.line_ending_kind = index.line_ending;
                            tab.has_bom = index.has_bom;
                            tab.guard = index.guard();
                        }
                        state.index = Some(Arc::new(index));
                        state.error = None;
                        state.invalidate_cache();
                        if let Some(line) = pending {
                            let line = line.min(line_count.saturating_sub(1));
                            state.selected_line = Some(line);
                            state.scroll.scroll_to_item(line, ScrollStrategy::Top);
                        }
                        host.emit_active_tab(cx);
                    }
                    Err(e) => {
                        state.error = Some(format!("{e}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 若文件超大则打开只读分块 Tab 并返回真。
    /// 打开即建 Tab（只读文件头），索引在后台建，不阻塞首帧。
    pub fn open_large_text_tab_if_huge(
        &mut self,
        path: &str,
        root: &Path,
        activate_tab: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(existing) = self.tabs.find(path) {
            if self.large_views.contains_key(path) {
                self.record_recent_file(path, cx);
                if activate_tab {
                    self.activate(existing, None, cx);
                }
                return true;
            }
            return false;
        }
        if !self.ensure_large_text_view(path, root, cx) {
            return false;
        }
        self.record_recent_file(path, cx);
        let display = path.rsplit('/').next().unwrap_or(path).to_string();
        let (encoding, encoding_choice, has_bom, byte_len) = {
            let abs_path = root.join(path);
            let (encoding, has_bom, _) = flint_core::text::large_file::probe_encoding(&abs_path)
                .unwrap_or((EncodingChoice::Utf8, false, 0));
            let byte_len = std::fs::metadata(&abs_path).map(|m| m.len()).unwrap_or(0);
            (encoding.label(), encoding, has_bom, byte_len)
        };
        self.tabs.tabs.push(crate::state::Tab {
            path: path.to_string(),
            display,
            editor: None,
            saved_fingerprint: TextFingerprint::empty(),
            dirty: false,
            large_file: true,
            encoding,
            line_ending: "LF",
            encoding_choice,
            line_ending_kind: LineEnding::Lf,
            has_bom,
            guard: flint_core::text::encoding::LargeFileGuard {
                large_file_mode: true,
                has_overlong_line: false,
                byte_len: byte_len as usize,
                longest_line_bytes: 0,
            },
            lazy: None,
        });
        if activate_tab || self.tabs.tabs.len() == 1 {
            self.tabs.active = self.tabs.tabs.len() - 1;
            self.showing_diff = false;
        }
        self.showing_diff = false;
        self.emit_active_tab(cx);
        self.sync_blame_for_active(cx);
        cx.notify();
        true
    }

    /// 对 HEIC/HEIF 图片启动后台解码（macOS）。非 macOS 或非 HEIF 为空操作。
    fn maybe_start_heif_decode(&mut self, path: &str, cx: &mut Context<Self>) {
        #[cfg(target_os = "macos")]
        {
            let Some(state) = self.image_views.get_mut(path) else {
                return;
            };
            if !state.is_heif() || !matches!(state.heif, super::image_view::HeifDecodeState::Idle) {
                return;
            }
            state.decode_generation = state.decode_generation.wrapping_add(1);
            let expected_gen = state.decode_generation;
            let abs_path = state.abs_path.clone();
            state.heif = super::image_view::HeifDecodeState::Loading;
            let target_path = path.to_string();
            cx.spawn(async move |this, cx| {
                let decoded = cx
                    .background_executor()
                    .spawn(async move { super::image_view::decode_heif_macos(&abs_path) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(state) = this.image_views.get_mut(&target_path) {
                        if state.decode_generation == expected_gen {
                            state.heif = match decoded {
                                Some(img) => super::image_view::HeifDecodeState::Ready(img),
                                None => super::image_view::HeifDecodeState::Failed,
                            };
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (path, cx);
        }
    }

    /// 设置活动图片 Tab 的缩放模式（图片工具栏入口）。
    pub fn set_image_zoom(&mut self, zoom: super::image_view::ZoomMode, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.active_tab() {
            if let Some(state) = self.image_views.get_mut(&tab.path) {
                state.zoom = zoom;
                cx.notify();
            }
        }
    }

    pub fn bind_session(&mut self, root: PathBuf, store: Arc<SessionStore>) {
        // 先把盘上那份读进内存，否则 Cmd+E 在本次会话里会看不到历史记录。
        self.recent_files = store
            .load_snapshot(&root.to_string_lossy())
            .map(|s| s.recent_files)
            .unwrap_or_default();
        self.recent_projects = store.load_windows().recent_repos;
        self.repo_root = Some(root);
        self.session_store = Some(store);
    }

    /// 当前最近文件表（供 Cmd+E 直接读取，不必再碰磁盘）。
    pub fn recent_files(&self) -> &[String] {
        &self.recent_files
    }

    /// 会话存储句柄（供 `Workbench` 恢复草稿 Tab 时读取 drafts）。
    pub fn session_store_handle(&self) -> Option<Arc<SessionStore>> {
        self.session_store.clone()
    }

    /// 取当前激活 Tab 的光标位置与所在行文本。
    ///
    /// 返回 `None` 的三种情况：没有激活 Tab、Tab 还没 materialize（惰性）、
    /// 该 Tab 没有编辑器实体。定义跳转需要三者齐全才能继续。
    pub fn active_cursor_context(&self, cx: &App) -> Option<CursorContext> {
        let tab = self.tabs.tabs.get(self.tabs.active)?;
        let editor = tab.editor.as_ref()?;
        let state = editor.read(cx);
        let pos = state.cursor_position();
        let text = state.value().to_string();
        let line_text = text.lines().nth(pos.line as usize)?.to_string();
        Some(CursorContext {
            path: tab.path.clone(),
            line: pos.line as usize,
            character: pos.character as usize,
            line_text,
            buffer: text,
        })
    }

    /// 面板标题（停靠 Tab 上显示）。
    pub fn panel_title(&self) -> &'static str {
        tr("Editor", "编辑器")
    }

    /// 从会话快照恢复全部 Tab，但**只为激活的那一个建编辑器**。
    ///
    /// 这是「Tab 会话恢复惰性化」的实现点：
    ///
    /// - 非激活 Tab 只落一个 [`LazyTabMeta`] 占位，不读盘、不建 `EditorState`、
    ///   不加载 Tree-sitter 语法。恢复 10 个 Tab 的成本从「10 份 rope + 10 套
    ///   高亮器」降到「1 份」。
    /// - 激活 Tab 立刻 materialize，因此用户看到的第一屏与老行为一致。
    /// - 其余 Tab 在原位保留完整 `TabSnapshot`，退出时若仍未被点开，
    ///   原样写回（见 [`Self::collect_exit_data`]），光标与滚动位置不丢。
    ///
    /// `snapshot.active_index` 是 `tabs` 的下标；`restore_session` 已保证它
    /// 不越界，但这里仍按「找不到就退到 0」处理，避免快照被外部改坏时 panic。
    pub fn restore_session_tabs(
        &mut self,
        snapshot: &flint_core::session::SessionSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active_idx = snapshot
            .active_index
            .filter(|i| *i < snapshot.tabs.len())
            .unwrap_or(0);

        for (i, snap) in snapshot.tabs.iter().enumerate() {
            let path = snap.path.clone();
            if self.tabs.find(&path).is_some() {
                continue;
            }
            let display = if is_scratch_path(&path) {
                path.strip_prefix("scratch:").unwrap_or(&path).to_string()
            } else {
                path.rsplit('/').next().unwrap_or(&path).to_string()
            };
            // 编码/EOL 元信息在 materialize 前未知，先给安全默认值占位。
            // 用户切入时会用真实解码结果覆盖，因此不会显示错误的编码。
            self.tabs.tabs.push(crate::state::Tab {
                path,
                display,
                editor: None,
                saved_fingerprint: TextFingerprint::empty(),
                dirty: false,
                large_file: false,
                encoding: String::new(),
                line_ending: "LF",
                encoding_choice: EncodingChoice::Utf8,
                line_ending_kind: LineEnding::Lf,
                has_bom: false,
                guard: flint_core::text::encoding::LargeFileGuard {
                    large_file_mode: false,
                    has_overlong_line: false,
                    byte_len: 0,
                    longest_line_bytes: 0,
                },
                lazy: Some(LazyTabMeta {
                    snapshot: snap.clone(),
                    scratch: is_scratch_path(&snap.path),
                }),
            });
            if i == active_idx {
                let idx = self.tabs.tabs.len() - 1;
                self.tabs.active = idx;
                // 激活的这个立刻建实体：首屏必须是可交互的真实内容。
                self.materialize_lazy(idx, window, cx);
            }
        }
        self.emit_active_tab(cx);
        self.sync_blame_for_active(cx);
        cx.notify();
    }

    /// 已 materialize（真正持有 `EditorState`）的 Tab 数量。
    ///
    /// 启动埋点用它证明「惰性化真的生效了」——数字比断言更直观：
    /// 期望值是 `1/N`（N 为恢复的 Tab 总数）。
    pub fn materialized_tab_count(&self) -> usize {
        self.tabs.tabs.iter().filter(|t| t.editor.is_some()).count()
    }

    /// 把超出上限的干净非激活编辑器退回惰性占位，释放 rope 与高亮器。
    fn evict_excess_editors(&mut self, cx: &mut Context<Self>) {
        let flags: Vec<(bool, bool, bool)> = self
            .tabs
            .tabs
            .iter()
            .map(|t| (t.editor.is_some(), t.dirty, is_scratch_path(&t.path)))
            .collect();
        let victims =
            editor_eviction_candidates(&flags, self.tabs.active, MAX_MATERIALIZED_EDITORS);
        for idx in victims {
            let tab = &mut self.tabs.tabs[idx];
            let Some(editor) = tab.editor.take() else {
                continue;
            };
            let (cursor_line, cursor_col, scroll_top) = {
                let state = editor.read(cx);
                let pos = state.cursor_position();
                (
                    pos.line as usize + 1,
                    pos.character as usize + 1,
                    state.scroll_y_f64() as f32,
                )
            };
            tab.lazy = Some(LazyTabMeta {
                snapshot: TabSnapshot {
                    path: tab.path.clone(),
                    cursor_line,
                    cursor_col,
                    scroll_top,
                    is_dirty: false,
                },
                scratch: false,
            });
        }
    }

    /// 惰性 Tab 数量（占位、尚未建编辑器）。
    pub fn lazy_tab_count(&self) -> usize {
        self.tabs.tabs.iter().filter(|t| t.editor.is_none()).count()
    }

    /// 异步打开文件（携带 WindowHandle，确保回调里可安全创建 `EditorState`）。
    pub fn open_path_in_window(
        &mut self,
        path: String,
        root: PathBuf,
        activate_tab: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if std::fs::metadata(root.join(&path)).is_ok_and(|m| !m.is_file()) {
            if activate_tab {
                self.toast_open_failed(
                    &path,
                    tr("not a regular file", "不是普通文件，不支持打开"),
                    cx,
                );
            }
            return;
        }
        if flint_core::image::is_image_path(&path) {
            self.open_image_tab(&path, &root, activate_tab, cx);
            return;
        }
        if flint_core::archive::is_archive_path(&path) {
            self.open_archive_tab(&path, &root, activate_tab, cx);
            return;
        }
        if self.open_binary_tab_if_binary(&path, &root, activate_tab, cx) {
            return;
        }
        if self.open_large_text_tab_if_huge(&path, &root, activate_tab, cx) {
            return;
        }
        if let Some(existing) = self.tabs.find(&path) {
            // 惰性恢复留下的占位 Tab 也要能被「打开同一文件」命中：
            // 需要激活时走 `activate`；仅预热但不切换焦点时，只记
            // `pending_materialize` 而不改写 `tabs.active`。
            self.record_recent_file(&path, cx);
            if activate_tab {
                self.activate(existing, None, cx);
            } else if self.tabs.tabs[existing].editor.is_none() {
                self.pending_materialize = Some(existing);
                cx.notify();
            }
            return;
        }
        if !self.pending_opens.insert(path.clone()) {
            return;
        }

        let session_store = self.session_store.clone();
        let root_str = root.to_string_lossy().into_owned();
        let path_bg = path.clone();
        let win_handle = window.window_handle();

        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    let full = root.join(&path_bg);
                    let bytes = match std::fs::read(&full) {
                        Ok(bytes) => bytes,
                        Err(e) => return Err(e.to_string()),
                    };
                    let decoded = flint_core::text::encoding::detect_encoding(&bytes, None);
                    let draft = session_store
                        .as_ref()
                        .and_then(|s| s.load_draft(&root_str, &path_bg));
                    Ok((decoded, draft))
                })
                .await;

            let _ = win_handle.update(cx, |_, window, cx| {
                this.update(cx, |host, cx| {
                    host.pending_opens.remove(&path);
                    let (decoded, draft) = match loaded {
                        Ok(pair) => pair,
                        Err(reason) => {
                            if activate_tab {
                                host.toast_open_failed(&path, &reason, cx);
                            }
                            return;
                        }
                    };
                    host.finish_open_decoded(&path, decoded, draft, activate_tab, window, cx);
                })
                .ok();
            });
        })
        .detach();
    }

    /// 同步路径（保留给需要立即建 Tab 的测试/直调方）。
    /// 把 `path` 记进「最近打开的文件」并落盘。
    ///
    /// 只在会话存储已绑定时做事：未绑定时（无窗口单测、启动早期）静默跳过，
    /// 而不是让打开文件失败 —— recent_files 是便利功能，不该成为打开路径的
    /// 前置条件。
    ///
    /// 写盘策略是「读整份快照 → 改一个字段 → 写回」：`recent_files` 与
    /// Tab/草稿共享同一个 `state.json`，单独写会互相覆盖。
    ///
    /// **整个读改写都放在后台线程**：`load_snapshot` + `save_snapshot`
    /// 包含三次同步文件操作（读、写、`sync_all`），在机械盘或网络盘上
    /// 可达数毫秒到数十毫秒，放 UI 线程会直接表现为「打开文件卡一下」。
    /// 内存里的那份最近列表同步更新，因此 UI 立刻可见，不必等落盘。
    fn record_recent_file(&mut self, path: &str, cx: &mut Context<Self>) {
        // 内存表先更新：Cmd+E 立刻能看到新顺序。
        self.recent_files.retain(|p| p != path);
        self.recent_files.insert(0, path.to_string());
        self.recent_files.truncate(flint_core::MAX_RECENT_FILES);

        let Some(store) = self.session_store.clone() else {
            return;
        };
        // `repo_root` 由 `bind_session` 一起设置，是会话目录的键。
        let Some(root) = self.repo_root.clone() else {
            return;
        };
        let root_key = root.to_string_lossy().into_owned();
        let snapshot_recent = self.recent_files.clone();

        // 后台落盘。用内存表覆盖磁盘上的 recent_files：内存表是唯一权威
        // 来源，否则并发的两次写回可能把刚加进去的项又抹掉。
        //
        // 不做「链式串行」：`Task` 没有 chain 语义，而这里最坏情况只是两次
        // 写回交错——两者内容都来自同一个不断前进的内存表，最终落盘的
        // 必是其中较新或较旧的一份完整列表，不会出现半写坏文件
        //（`save_snapshot` 内部是 tmp + rename 的原子写）。
        self.recent_write = cx.background_executor().spawn(async move {
            let mut snapshot = store.load_snapshot(&root_key).unwrap_or_default();
            snapshot.recent_files = snapshot_recent;
            let _ = store.save_snapshot(&root_key, &snapshot);
        });
    }

    pub fn open_path(
        &mut self,
        path: &str,
        root: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if std::fs::metadata(root.join(path)).is_ok_and(|m| !m.is_file()) {
            self.toast_open_failed(
                path,
                tr("not a regular file", "不是普通文件，不支持打开"),
                cx,
            );
            return;
        }
        if flint_core::image::is_image_path(path) {
            self.open_image_tab(path, root, true, cx);
            return;
        }
        if flint_core::archive::is_archive_path(path) {
            self.open_archive_tab(path, root, true, cx);
            return;
        }
        if self.open_binary_tab_if_binary(path, root, true, cx) {
            return;
        }
        if self.open_large_text_tab_if_huge(path, root, true, cx) {
            return;
        }
        if let Some(existing) = self.tabs.find(path) {
            // 切回已打开的文件也算「最近使用」：用户重新聚焦它，说明此刻
            // 最重要。不记录的话 Cmd+E 的顺序会与实际使用习惯脱节。
            self.record_recent_file(path, cx);
            self.activate(existing, Some(window), cx);
            return;
        }
        let full = root.join(path);
        let bytes = match std::fs::read(&full) {
            Ok(bytes) => bytes,
            Err(e) => {
                self.toast_open_failed(path, &e.to_string(), cx);
                return;
            }
        };
        let decoded = flint_core::text::encoding::detect_encoding(&bytes, None);
        let root_str = root.to_string_lossy().into_owned();
        let draft = self
            .session_store
            .as_ref()
            .and_then(|s| s.load_draft(&root_str, path));
        self.finish_open_decoded(path, decoded, draft, true, window, cx);
    }

    fn finish_open_decoded(
        &mut self,
        path: &str,
        decoded: DecodedText,
        draft: Option<String>,
        activate_tab: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(existing) = self.tabs.find(path) {
            if activate_tab {
                self.activate(existing, Some(window), cx);
            } else {
                self.materialize_lazy(existing, window, cx);
            }
            return;
        }

        let policy = crate::ui_kit::editor_host::policy_for(path, &decoded);
        let saved_fingerprint = TextFingerprint::of(&decoded.text);
        let initial_text = draft.unwrap_or_else(|| decoded.text.clone());
        let initial_dirty = !saved_fingerprint.matches(&initial_text);

        let editor = cx.new(|cx| {
            let mut state = EditorState::new(window, cx);
            if let Some(lang) = policy.language {
                state = state.language(lang);
            }
            state = state.folding(policy.folding);
            state
        });

        editor.update(cx, |state, cx| {
            state.set_value(initial_text, window, cx);
            state.set_selected_range(0..0, cx);
        });
        self.install_definition_provider(&editor, path, cx);

        cx.subscribe(&editor, |host, editor, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                // 脏标记只在变更时按指纹重算，渲染路径不再比较全文。
                let current = editor.read(cx).value();
                if let Some(tab) = host.tabs.tabs.iter_mut().find(|t| {
                    t.editor
                        .as_ref()
                        .is_some_and(|e| e.entity_id() == editor.entity_id())
                }) {
                    tab.refresh_dirty(&current);
                }
                host.draft_debounce.touch();
                cx.notify();
            }
        })
        .detach();

        // `InputEvent` 没有光标移动事件；观察编辑器实体本身，活动 Tab 的
        // 光标变化转发给状态栏。非活动 Tab 的通知直接忽略。
        cx.observe(&editor, |host, editor, cx| {
            let is_active = host
                .tabs
                .active_tab()
                .and_then(|tab| tab.editor.as_ref())
                .is_some_and(|active| active.entity_id() == editor.entity_id());
            if is_active {
                cx.emit(TabHostEvent::CursorChanged(host.active_cursor_position(cx)));
                // Blame 标注栏与编辑器滚动同步：编辑器滚动 / 光标
                // 变化都要重渲染宿主，render 里把标注栏偏移对齐
                // 编辑器 scroll_y。标注栏未开时不付这个代价。
                if host.blame_visible {
                    cx.notify();
                }
            }
        })
        .detach();

        // 决策 #42：`open_path` 成功后**统一**在这里记录 recent_files。
        // 单一写入点覆盖 QuickOpen / FindInFiles / FileTree / 定义跳转四条
        // 路径；分散写会在「新增一条打开路径但忘了记录」时静默漏掉。
        self.record_recent_file(path, cx);

        let display = path.rsplit('/').next().unwrap_or(path).to_string();
        self.tabs.tabs.push(crate::state::Tab {
            path: path.to_string(),
            display,
            editor: Some(editor),
            saved_fingerprint,
            dirty: initial_dirty,
            large_file: policy.large_file,
            encoding: decoded.encoding.label(),
            line_ending: decoded.line_ending.label(),
            encoding_choice: decoded.encoding,
            line_ending_kind: decoded.line_ending,
            has_bom: decoded.has_bom,
            guard: decoded.guard,
            lazy: None,
        });
        if activate_tab || self.tabs.tabs.len() == 1 {
            self.tabs.active = self.tabs.tabs.len() - 1;
            self.showing_diff = false;
        }
        self.evict_excess_editors(cx);
        self.emit_active_tab(cx);
        self.sync_blame_for_active(cx);
        cx.notify();
    }

    /// 激活某个 Tab 并同步状态栏元信息。
    ///
    /// 若目标 Tab 仍是惰性占位（`editor == None`），先把它materialize：
    /// 读盘 + 建 `EditorState` + 恢复光标与滚动。这是「用户点进来才付代价」
    /// 的唯一入口，也是 Tab 惰性恢复的 materialize 触发点。
    ///
    /// 注意本函数**拿不到 `&mut Window`**（它是 Dock 面板的 `set_active` /
    /// 点击回调路径）。因此 materialize 走「先异步读盘，回到主线程时用
    /// `WindowHandle` 换出窗口」的分支，与 [`Self::open_path_in_window`] 同构。
    pub fn activate(
        &mut self,
        index: usize,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if index >= self.tabs.tabs.len() {
            return;
        }
        // 激活文件 Tab 即离开 Diff Tab：Diff 只是 TabHost 里的一页，
        // 不是与编辑器并列的面板。
        self.showing_diff = false;
        self.tabs.active = index;
        // 图片 Tab 没有编辑器也不需要 materialize。
        if self.tabs.tabs[index].editor.is_none()
            && !flint_core::image::is_image_path(&self.tabs.tabs[index].path)
            && !flint_core::archive::is_archive_path(&self.tabs.tabs[index].path)
            && !self.binary_views.contains_key(&self.tabs.tabs[index].path)
            && !self.large_views.contains_key(&self.tabs.tabs[index].path)
        {
            match window.as_deref_mut() {
                Some(window) => self.materialize_lazy(index, window, cx),
                None => {
                    // 没有窗口上下文：把这次激活记下来，等 `render` 里
                    // 有了窗口再补。见 [`Self::pending_materialize`]。
                    self.pending_materialize = Some(index);
                }
            }
        }
        self.evict_excess_editors(cx);
        self.emit_active_tab(cx);
        self.sync_blame_for_active(cx);
        // 激活即恢复焦点：切到 Markdown Preview / 图片等无编辑器内容时，
        // 旧编辑器卸载后焦点路径为空，全局快捷键会失效。
        if let Some(window) = window {
            self.focus_active_content(window, cx);
        }
        cx.notify();
    }

    /// 打开（或激活）`path` 并把光标移到指定位置。
    ///
    /// **列的单位必须在这里转换。** 内核搜索返回的 `column` 是 **0-based
    /// UTF-8 字节偏移**，而 GPUI 的 `Position.character` 是 **UTF-16 码元
    /// 偏移**。两者对纯 ASCII 行相同，但含中文（3 字节 / 1 个 UTF-16 码元）
    /// 或 emoji（4 字节 / 2 个 UTF-16 码元）的行会明显跳偏——直接当
    /// `character` 用，光标会落到词的后方。
    ///
    /// `line_number` 是 1-based，编辑器从 0 起算，因此只给行号做 `-1`。
    ///
    /// 若文件已在某个 Tab 里，直接切过去并移动光标，不新开 Tab ——
    /// 全局搜索点十条结果不该变成十个同名 Tab。
    pub fn open_path_at(
        &mut self,
        path: &str,
        line_number: usize,
        column: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_path_at_unit(path, line_number, ColumnUnit::Utf8Byte(column), window, cx);
    }

    /// 与 [`Self::open_path_at`] 相同，但列偏移已是 **UTF-16 码元偏移**（如符号定义跳转），
    /// 不再做二次 UTF-8 → UTF-16 换算。
    pub fn open_path_at_utf16(
        &mut self,
        path: &str,
        line_number: usize,
        col_utf16: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_path_at_unit(path, line_number, ColumnUnit::Utf16(col_utf16), window, cx);
    }

    fn open_path_at_unit(
        &mut self,
        path: &str,
        line_number: usize,
        col: ColumnUnit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 用绑定的仓库根，而不是空 Path：空路径会让 `root.join(path)` 变成
        // 相对路径，读盘必然失败，表现为「点了搜索结果什么也没发生」。
        let Some(root) = self.repo_root.clone() else {
            return;
        };
        self.open_path(path, &root, window, cx);
        let Some(index) = self.tabs.find(path) else {
            return;
        };
        self.activate(index, Some(window), cx);
        // 超大文本只读视图：按行滚动定位（索引未就绪先记 pending）。
        if self.large_views.contains_key(path) {
            let line = line_number.saturating_sub(1);
            if let Some(state) = self.large_views.get_mut(path) {
                state.selected_line = Some(line);
                if state.index.is_some() {
                    let line = line.min(state.line_count().saturating_sub(1));
                    state.selected_line = Some(line);
                    state.scroll.scroll_to_item(line, ScrollStrategy::Top);
                } else {
                    state.pending_line = Some(line);
                }
            }
            cx.notify();
            return;
        }
        let Some(editor) = self.tabs.tabs[index].editor.clone() else {
            return;
        };
        let line = line_number.saturating_sub(1) as u32;
        let text = editor.read(cx).value();
        let character = resolve_utf16_column(&text, line as usize, col);
        let position = clamp_cursor_position(&text, line, character);
        editor.update(cx, |state, cx| {
            state.set_cursor_position(position, window, cx);
        });
        cx.notify();
    }

    /// Markdown 预览链接点击：本地文档新开 Tab（已打开则激活），
    /// 锚点定位到目标标题行；外部链接交系统默认程序；
    /// 目标不存在或 scheme 不支持时 Toast 提示，不崩溃。
    pub fn open_markdown_link(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        use super::markdown_preview::{find_heading_line, resolve_md_link, MdLinkTarget};
        let Some(root) = self.repo_root.clone() else {
            return;
        };
        let current_file = self.tabs.active_tab().map(|tab| root.join(&tab.path));
        let base_dir = current_file
            .as_deref()
            .and_then(|file| file.parent().map(|p| p.to_path_buf()));
        match resolve_md_link(
            url,
            base_dir.as_deref(),
            current_file.as_deref(),
            Some(root.as_path()),
        ) {
            Some(MdLinkTarget::External(external)) => {
                if !crate::platform::open_external_url(&external) {
                    cx.emit(TabHostEvent::toast_error(format!(
                        "无法打开外部链接：{external}"
                    )));
                }
            }
            Some(MdLinkTarget::Unsupported(raw)) => {
                cx.emit(TabHostEvent::toast_warning(format!(
                    "不支持的链接类型，未打开：{raw}"
                )));
            }
            Some(MdLinkTarget::OutsideWorkspace(path)) => {
                cx.emit(TabHostEvent::toast_warning(format!(
                    "链接目标在工作区外，未打开：{}",
                    path.display()
                )));
            }
            Some(MdLinkTarget::Local { path, anchor }) => {
                // 符号链接等 canonical 逃逸的最后一道校验。
                if !super::markdown_preview::is_within_workspace(&path, &root) {
                    cx.emit(TabHostEvent::toast_warning(format!(
                        "链接目标在工作区外，未打开：{}",
                        path.display()
                    )));
                    return;
                }
                if !path.is_file() {
                    cx.emit(TabHostEvent::toast_warning(format!(
                        "链接目标不存在：{}",
                        path.display()
                    )));
                    return;
                }
                // 仓库内用相对路径作 Tab 标识（与文件树打开一致，
                // 同一文件不重复开 Tab）。界外目标已在上方拒绝。
                let tab_path = match path.strip_prefix(&root) {
                    Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
                    Err(_) => path.to_string_lossy().into_owned(),
                };
                let is_current = current_file.as_deref() == Some(path.as_path());
                let heading_line = anchor.as_deref().and_then(|anchor| {
                    if !flint_core::markdown::is_markdown_path(&tab_path) {
                        return None;
                    }
                    // 已打开的目标以编辑器当前内容为准（含未保存修改），
                    // 否则读盘。读失败只丢锚点定位，不阻止打开。
                    let source = self
                        .tabs
                        .find(&tab_path)
                        .and_then(|idx| self.tabs.tabs[idx].editor.clone())
                        .map(|editor| editor.read(cx).value().to_string())
                        .or_else(|| {
                            // 超大目标不整读找锚点：丢锚点定位，
                            // 打开本身走只读分块视图。
                            let huge = std::fs::metadata(&path)
                                .map(|m| flint_core::text::large_file::is_huge_file(m.len()))
                                .unwrap_or(false);
                            if huge {
                                None
                            } else {
                                std::fs::read_to_string(&path).ok()
                            }
                        })?;
                    find_heading_line(&source, anchor)
                });
                match heading_line {
                    Some(line) => {
                        self.open_path_at(&tab_path, line, 0, window, cx);
                        if is_current
                            && self.markdown_mode() == super::markdown_preview::MdMode::Preview
                        {
                            // 同文档锚点在纯预览下看不到光标位置，
                            // 切到分栏让定位可见。
                            self.set_markdown_mode(super::markdown_preview::MdMode::Split, cx);
                        }
                    }
                    None => {
                        self.open_path(&tab_path, &root, window, cx);
                        if anchor.is_some() && flint_core::markdown::is_markdown_path(&tab_path) {
                            cx.emit(TabHostEvent::toast_warning(
                                "未找到链接锚点对应的标题，已打开文档".to_string(),
                            ));
                        }
                    }
                }
            }
            None => {
                cx.emit(TabHostEvent::toast_error(format!("无法解析链接：{url}")));
            }
        }
    }

    /// 把惰性 Tab 变成真正的编辑器。
    ///
    /// 三条不变量：
    /// 1. **幂等**：已 materialize 的 Tab 直接返回，不重建（重建会丢撤消栈）。
    /// 2. **不重复订阅**：`cx.subscribe` 只在这一次注册，其它路径不得再挂。
    /// 3. **光标与滚动从 `TabSnapshot` 恢复**，1-based → 0-based 转换只在这里做。
    pub fn materialize_lazy(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        // 先消费待办标记：即使后续读盘失败也不能把它留在 `Some(index)`，
        // 否则 `render` 会在每一帧上重复同步 `fs::read`。
        if self.pending_materialize == Some(index) {
            self.pending_materialize = None;
        }
        let Some(tab) = self.tabs.tabs.get(index) else {
            return;
        };
        if tab.editor.is_some() {
            return;
        }
        let path = tab.path.clone();
        // 会话恢复的图片 Tab 保持图片形态，不按文本解码。
        if flint_core::image::is_image_path(&path) {
            return;
        }
        // 会话恢复的归档 Tab 保持归档形态：补建视图状态，
        // 清惰性占位，不按二进制/文本解码。
        if let Some(kind) = flint_core::archive::archive_kind_for_path(&path) {
            if !self.archive_views.contains_key(&path) {
                if let Some(root) = self.repo_root.clone() {
                    if let Some(state) =
                        super::archive_view::ArchiveTabState::load(root.join(&path), kind)
                    {
                        self.archive_views.insert(path.clone(), state);
                    }
                }
            }
            if let Some(tab) = self.tabs.tabs.get_mut(index) {
                tab.lazy = None;
            }
            self.emit_active_tab(cx);
            cx.notify();
            return;
        }
        let Some(meta) = tab.lazy.clone() else {
            return;
        };
        let Some(root) = self.repo_root.clone() else {
            return;
        };
        // 会话恢复的超大文本：挂只读分块视图，不读全文建编辑器。
        // 快照光标行转成跳转目标，索引就绪后滚动定位。
        if self.ensure_large_text_view(&path, &root, cx) {
            if meta.snapshot.cursor_line > 1 {
                if let Some(state) = self.large_views.get_mut(&path) {
                    state.pending_line = Some(meta.snapshot.cursor_line - 1);
                }
            }
            if let Some(tab) = self.tabs.tabs.get_mut(index) {
                tab.lazy = None;
                tab.dirty = false;
            }
            self.emit_active_tab(cx);
            cx.notify();
            return;
        }

        // scratch 缓冲没有磁盘文件：内容来自 SessionStore 的 drafts。
        let (decoded, draft) = if meta.scratch {
            let content = self
                .session_store
                .as_ref()
                .and_then(|s| s.load_draft(&root.to_string_lossy(), &path))
                .unwrap_or_default();
            (
                DecodedText {
                    text: String::new(),
                    encoding: EncodingChoice::Utf8,
                    line_ending: LineEnding::Lf,
                    has_bom: false,
                    guard: flint_core::text::encoding::LargeFileGuard {
                        large_file_mode: false,
                        has_overlong_line: false,
                        byte_len: content.len(),
                        longest_line_bytes: content.lines().map(str::len).max().unwrap_or(0),
                    },
                    had_errors: false,
                },
                Some(content),
            )
        } else {
            let full = root.join(&path);
            let bytes = match std::fs::read(&full) {
                Ok(b) => b,
                Err(e) => {
                    cx.emit(TabHostEvent::toast_error(format!("读取 {path} 失败：{e}")));
                    cx.notify();
                    return;
                }
            };
            if flint_core::binary::is_binary_bytes(&bytes) {
                self.binary_views.insert(
                    path.clone(),
                    flint_core::binary::BinaryCard::from_bytes(&bytes, bytes.len() as u64),
                );
                if let Some(tab) = self.tabs.tabs.get_mut(index) {
                    tab.lazy = None;
                }
                self.emit_active_tab(cx);
                cx.notify();
                return;
            }
            let decoded = flint_core::text::encoding::detect_encoding(&bytes, None);
            let draft = self
                .session_store
                .as_ref()
                .and_then(|s| s.load_draft(&root.to_string_lossy(), &path));
            (decoded, draft)
        };

        let policy = crate::ui_kit::editor_host::policy_for(&path, &decoded);
        let saved_fingerprint = TextFingerprint::of(&decoded.text);
        let initial_text = draft.unwrap_or_else(|| decoded.text.clone());
        let initial_dirty = !saved_fingerprint.matches(&initial_text);

        let editor = cx.new(|cx| {
            let mut state = EditorState::new(window, cx);
            if let Some(lang) = policy.language {
                state = state.language(lang);
            }
            state = state.folding(policy.folding);
            state
        });
        let text_for_cursor = initial_text.clone();
        editor.update(cx, |state, cx| {
            state.set_value(initial_text, window, cx);
            state.set_selected_range(0..0, cx);
            // 恢复光标（快照是 1-based；`Position` 是 0-based）。
            // 快照可能来自更长旧版本：行列先钳制再交给编辑器。
            let line = meta.snapshot.cursor_line.saturating_sub(1) as u32;
            let character = meta.snapshot.cursor_col.saturating_sub(1) as u32;
            state.set_cursor_position(
                clamp_cursor_position(&text_for_cursor, line, character),
                window,
                cx,
            );
            if meta.snapshot.scroll_top > 0.0 {
                state.set_scroll_y_f64(f64::from(meta.snapshot.scroll_top), cx);
            }
        });
        self.install_definition_provider(&editor, &path, cx);

        cx.subscribe(&editor, |host, editor, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                // 脏标记只在变更时按指纹重算，渲染路径不再比较全文。
                let current = editor.read(cx).value();
                if let Some(tab) = host.tabs.tabs.iter_mut().find(|t| {
                    t.editor
                        .as_ref()
                        .is_some_and(|e| e.entity_id() == editor.entity_id())
                }) {
                    tab.refresh_dirty(&current);
                }
                host.draft_debounce.touch();
                cx.notify();
            }
        })
        .detach();

        // `InputEvent` 没有光标移动事件；观察编辑器实体本身，活动 Tab 的
        // 光标变化转发给状态栏。非活动 Tab 的通知直接忽略。
        cx.observe(&editor, |host, editor, cx| {
            let is_active = host
                .tabs
                .active_tab()
                .and_then(|tab| tab.editor.as_ref())
                .is_some_and(|active| active.entity_id() == editor.entity_id());
            if is_active {
                cx.emit(TabHostEvent::CursorChanged(host.active_cursor_position(cx)));
                // Blame 标注栏与编辑器滚动同步：编辑器滚动 / 光标
                // 变化都要重渲染宿主，render 里把标注栏偏移对齐
                // 编辑器 scroll_y。标注栏未开时不付这个代价。
                if host.blame_visible {
                    cx.notify();
                }
            }
        })
        .detach();

        let tab = &mut self.tabs.tabs[index];
        tab.editor = Some(editor);
        tab.saved_fingerprint = saved_fingerprint;
        tab.dirty = initial_dirty;
        tab.large_file = policy.large_file;
        tab.encoding = decoded.encoding.label();
        tab.line_ending = decoded.line_ending.label();
        tab.encoding_choice = decoded.encoding;
        tab.line_ending_kind = decoded.line_ending;
        tab.has_bom = decoded.has_bom;
        tab.guard = decoded.guard;
        // 占位数据用完即弃：之后这个 Tab 的一切都以编辑器为准。
        tab.lazy = None;
        if self.pending_materialize == Some(index) {
            self.pending_materialize = None;
        }
        cx.notify();
    }

    /// 同步把指定 Tab 的脏草稿写入 SessionStore（关闭路径专用，
    /// 不走 1 秒防抖）。无草稿存储或非脏时无操作。
    fn flush_draft_sync(&self, index: usize, cx: &App) {
        let (Some(store), Some(root)) = (&self.session_store, &self.repo_root) else {
            return;
        };
        let Some(tab) = self.tabs.tabs.get(index) else {
            return;
        };
        if !tab.is_dirty(cx) {
            return;
        }
        if let Some(editor) = &tab.editor {
            let content = editor.read(cx).value().to_string();
            let _ = store.save_draft(&root.to_string_lossy(), &tab.path, &content);
        }
    }

    /// 关闭 Tab。脏 Tab 先同步落盘草稿再关：防抖窗口内关闭
    /// 不能丢缓冲，重新打开时草稿恢复。
    pub fn close(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.tabs.len() {
            return;
        }
        self.flush_draft_sync(index, cx);
        let closed_path = self.tabs.tabs[index].path.clone();
        self.tabs.close(index);
        // 图片/二进制/Markdown 状态随 Tab 关闭释放。
        self.image_views.remove(&closed_path);
        self.binary_views.remove(&closed_path);
        self.quicklook_views.remove(&closed_path);
        self.archive_views.remove(&closed_path);
        self.large_views.remove(&closed_path);
        self.md_modes.remove(&closed_path);
        let active_is_lazy = self.tabs.active_tab().is_some_and(|t| {
            t.editor.is_none()
                && !flint_core::image::is_image_path(&t.path)
                && !flint_core::archive::is_archive_path(&t.path)
                && !self.binary_views.contains_key(&t.path)
                && !self.large_views.contains_key(&t.path)
        });
        self.pending_materialize = reconcile_pending_after_close(
            self.pending_materialize,
            index,
            self.tabs.active,
            active_is_lazy,
        );
        self.emit_active_tab(cx);
        self.sync_blame_for_active(cx);
        cx.notify();
    }

    /// 窗口关闭 / 应用退出前，同步拆除本窗口的全部 QuickLook 状态。
    ///
    /// GPUI 平台层 `Attachment` 的 Drop 只以 `Weak` 守 Rust 侧窗口
    /// 状态，对 NSWindow 与 GPUI view 用裸指针并直接假设其存活；
    /// 附件若拖到 NSWindow 已被 AppKit 释放之后才 drop，会向已
    /// 释放指针发消息（release 版 use-after-free）。关窗回调
    /// （`on_window_should_close`）与退出刷盘（`AppRuntime::flush_all`）
    /// 都发生在窗口仍存活时，在那里先清空，附件的摘除必在活窗口
    /// 上完成。挂点见 main.rs 两处关窗 handler 与 `flush_all`。
    pub fn teardown_quicklook_views(&mut self) {
        self.quicklook_views.clear();
    }

    /// 当前是否存在可关闭的 Tab 或 Diff 页。
    pub fn has_closable_tab(&self) -> bool {
        close_active_target(self.showing_diff, self.tabs.active, self.tabs.tabs.len())
            != CloseActiveTarget::None
    }

    /// 关闭当前激活 Tab。正在显示 Diff 页时关 Diff 本身，
    /// 不误关其后的文件 Tab；图片 / 二进制 / Markdown 都是
    /// 普通文件 Tab，走同一条关闭路径。
    pub fn close_active(&mut self, cx: &mut Context<Self>) {
        match close_active_target(self.showing_diff, self.tabs.active, self.tabs.tabs.len()) {
            CloseActiveTarget::Diff => self.close_diff(cx),
            CloseActiveTarget::File(index) => self.close(index, cx),
            CloseActiveTarget::None => {}
        }
    }

    /// 执行 Tab 右键菜单的批量关闭（集合与顺序见 [`tab_close_set`]）。
    ///
    /// 逐个走 [`Self::close`]：图片 / 二进制 / Markdown 状态清理、
    /// 激活下标修正与状态栏同步都只有一份实现。脏 Tab 与单关
    /// 同语义（关闭前同步落盘草稿，不丢内容）。
    pub fn close_tabs(&mut self, action: TabCloseAction, index: usize, cx: &mut Context<Self>) {
        for i in tab_close_set(action, index, self.tabs.tabs.len()) {
            self.close(i, cx);
        }
    }

    /// 按方向（`+1` 下一个 / `-1` 上一个）在 Diff 与已打开文件 Tab 间循环切换。
    pub fn step_tab(&mut self, delta: isize, window: Option<&mut Window>, cx: &mut Context<Self>) {
        match next_tab_target(
            self.is_diff_open(),
            self.showing_diff,
            self.tabs.active,
            self.tabs.tabs.len(),
            delta,
        ) {
            Some(TabStepTarget::Diff) => {
                self.show_diff(cx);
                if let Some(window) = window {
                    self.focus_active_content(window, cx);
                }
            }
            Some(TabStepTarget::File(index)) => self.activate(index, window, cx),
            None => {}
        }
    }

    /// 文件 / 目录重命名后，让已打开 Tab 的路径跟随新位置。
    ///
    /// 目录重命名影响其下全部 Tab（按段边界前缀映射，见
    /// `file_tree::remap_prefix`）。不跟随的后果：Tab 还指着旧路径，
    /// 一保存就把文件在旧位置写回来，等于重命名被悄悄撤销。
    /// 惰性 Tab 的会话快照路径、blame 归属一并更新；
    /// 编辑器缓冲与脏状态原样保留（内容没变，只是换了门牌）。
    pub fn rename_tabs(&mut self, from: &str, to: &str, cx: &mut Context<Self>) {
        let mut changed = false;
        let mut renamed_editors: Vec<(String, Entity<EditorState>)> = Vec::new();
        for tab in &mut self.tabs.tabs {
            if let Some(new_path) = crate::workbench::file_tree::remap_prefix(&tab.path, from, to) {
                tab.display = new_path.rsplit('/').next().unwrap_or(&new_path).to_string();
                if let Some(lazy) = &mut tab.lazy {
                    lazy.snapshot.path = new_path.clone();
                }
                tab.path = new_path.clone();
                if let Some(editor) = &tab.editor {
                    renamed_editors.push((new_path, editor.clone()));
                }
                changed = true;
            }
        }
        // 定义提供者里记着旧路径（排序权重与跳转来源），重命名后
        // 必须按新路径重挂，否则 hover 仍按旧文件排序。
        for (path, editor) in renamed_editors {
            self.install_definition_provider(&editor, &path, cx);
        }
        if let Some(blame_path) = &self.blame_path {
            if let Some(new_path) = crate::workbench::file_tree::remap_prefix(blame_path, from, to)
            {
                self.blame_path = Some(new_path);
            }
        }
        // 图片视图状态的键与绝对路径跟随重命名。
        let image_keys: Vec<String> = self.image_views.keys().cloned().collect();
        let mut heif_restart: Vec<String> = Vec::new();
        for key in image_keys {
            if let Some(new_path) = crate::workbench::file_tree::remap_prefix(&key, from, to) {
                if let Some(mut state) = self.image_views.remove(&key) {
                    if let Some(root) = &self.repo_root {
                        state.abs_path = root.join(&new_path);
                    }
                    // 在途解码完成时会写回旧键而丢失：作废代次并按新路径重启，
                    // 否则状态永久停在 Loading。
                    if matches!(state.heif, super::image_view::HeifDecodeState::Loading) {
                        state.heif = super::image_view::HeifDecodeState::Idle;
                        state.decode_generation = state.decode_generation.wrapping_add(1);
                        heif_restart.push(new_path.clone());
                    }
                    self.image_views.insert(new_path, state);
                }
            }
        }
        for path in heif_restart {
            self.maybe_start_heif_decode(&path, cx);
        }
        let binary_keys: Vec<String> = self.binary_views.keys().cloned().collect();
        for key in binary_keys {
            if let Some(new_path) = crate::workbench::file_tree::remap_prefix(&key, from, to) {
                if let Some(card) = self.binary_views.remove(&key) {
                    self.binary_views.insert(new_path, card);
                }
            }
        }
        let quicklook_keys: Vec<String> = self.quicklook_views.keys().cloned().collect();
        for key in quicklook_keys {
            if crate::workbench::file_tree::remap_prefix(&key, from, to).is_some() {
                // 状态内持有旧绝对路径，重命名后丢弃，下次渲染按新路径重建。
                self.quicklook_views.remove(&key);
            }
        }
        let archive_keys: Vec<String> = self.archive_views.keys().cloned().collect();
        for key in archive_keys {
            if let Some(new_path) = crate::workbench::file_tree::remap_prefix(&key, from, to) {
                if let Some(mut state) = self.archive_views.remove(&key) {
                    if let Some(root) = &self.repo_root {
                        state.abs_path = root.join(&new_path);
                    }
                    // 重命名可能改变扩展名（jar 改名 zip 等），
                    // 类型随新路径重定，摘要口径保持一致。
                    if let Some(kind) = flint_core::archive::archive_kind_for_path(&new_path) {
                        state.kind = kind;
                    }
                    self.archive_views.insert(new_path, state);
                }
            }
        }
        let large_keys: Vec<String> = self.large_views.keys().cloned().collect();
        for key in large_keys {
            if let Some(new_path) = crate::workbench::file_tree::remap_prefix(&key, from, to) {
                if let Some(mut state) = self.large_views.remove(&key) {
                    if let Some(root) = &self.repo_root {
                        state.abs_path = root.join(&new_path);
                    }
                    state.invalidate_cache();
                    self.large_views.insert(new_path, state);
                }
            }
        }
        let md_keys: Vec<String> = self.md_modes.keys().cloned().collect();
        for key in md_keys {
            if let Some(new_path) = crate::workbench::file_tree::remap_prefix(&key, from, to) {
                if let Some(mode) = self.md_modes.remove(&key) {
                    self.md_modes.insert(new_path, mode);
                }
            }
        }
        if changed {
            self.emit_active_tab(cx);
            cx.notify();
        }
    }

    /// `path`（文件本身或目录之下）已打开且有未保存改动的 Tab 数。
    /// 删除确认文案用：让用户在点「删除」前就知道会丢改动。
    pub fn count_dirty_under(&self, path: &str, cx: &App) -> usize {
        self.tabs
            .tabs
            .iter()
            .filter(|t| crate::workbench::file_tree::is_at_or_under(&t.path, path))
            .filter(|t| t.is_dirty(cx))
            .count()
    }

    /// 文件 / 目录删除后，关闭其下全部已打开 Tab。
    ///
    /// 不关的后果：Tab 还指着已删路径，一按保存就把文件写回来，
    /// 删除等于白删（且用户以为删干净了）。未保存改动随 Tab
    /// 一并丢弃——确认弹窗已提前警告（见 `count_dirty_under`）。
    pub fn close_tabs_under(&mut self, path: &str, cx: &mut Context<Self>) {
        let indices: Vec<usize> = self
            .tabs
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| crate::workbench::file_tree::is_at_or_under(&t.path, path))
            .map(|(i, _)| i)
            .collect();
        // 从后往前关，下标才不会被前面的移除挪位。
        for index in indices.into_iter().rev() {
            self.close(index, cx);
        }
    }

    /// 回滚落地后重载已打开文件：磁盘内容已回退，旧 buffer
    /// （含未保存改动与会话草稿）必须丢弃，否则一按保存就把
    /// 回滚结果覆盖回去。惰性 Tab 只清草稿与脏标记，激活时
    /// 自然读到新内容；图片 / 二进制 / 归档视图原地刷新。
    pub fn reload_paths(&mut self, paths: &[String], window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.repo_root.clone() else {
            return;
        };
        let root_str = root.to_string_lossy().into_owned();
        let mut changed = false;
        for path in paths {
            if let Some(store) = &self.session_store {
                let _ = store.remove_draft(&root_str, path);
            }
            let Some(idx) = self.tabs.find(path) else {
                continue;
            };
            if self.image_views.contains_key(path) {
                let prev_gen = self
                    .image_views
                    .get(path)
                    .map(|s| s.decode_generation)
                    .unwrap_or(0);
                if let Some(mut state) = super::image_view::ImageTabState::load(root.join(path)) {
                    state.decode_generation = prev_gen;
                    self.image_views.insert(path.clone(), state);
                    self.maybe_start_heif_decode(path, cx);
                    changed = true;
                }
                continue;
            }
            if self.archive_views.contains_key(path) {
                if let Some(kind) = flint_core::archive::archive_kind_for_path(path) {
                    if let Some(state) =
                        super::archive_view::ArchiveTabState::load(root.join(path), kind)
                    {
                        self.archive_views.insert(path.clone(), state);
                        changed = true;
                    }
                }
                continue;
            }
            if self.binary_views.contains_key(path) {
                // 只读文件头刷新二进制卡片（格式/大小/hex），不把整文件读进内存。
                use std::io::Read;
                let abs = root.join(path);
                if let (Ok(meta), Ok(file)) = (std::fs::metadata(&abs), std::fs::File::open(&abs)) {
                    let mut head = Vec::new();
                    if file.take(8192).read_to_end(&mut head).is_ok() {
                        self.binary_views.insert(
                            path.clone(),
                            flint_core::binary::BinaryCard::from_bytes(&head, meta.len()),
                        );
                        if let Some(state) = self.quicklook_views.get_mut(path) {
                            state.refresh();
                        }
                        changed = true;
                    }
                }
                continue;
            }
            // 超大文本（或回滚后长成超大）：丢弃旧视图/编辑器，
            // 重新挂只读分块视图并后台重建索引，绝不整读。
            let abs = root.join(path);
            let is_huge = std::fs::metadata(&abs)
                .map(|m| flint_core::text::large_file::is_huge_file(m.len()))
                .unwrap_or(false);
            if is_huge {
                self.large_views.remove(path);
                {
                    let tab = &mut self.tabs.tabs[idx];
                    tab.editor = None;
                    tab.lazy = None;
                    tab.dirty = false;
                }
                if self.ensure_large_text_view(path, &root, cx) {
                    changed = true;
                }
                continue;
            }
            if self.large_views.contains_key(path) {
                // 文件已缩小到阈值以下：撤掉只读视图，退回惰性占位，
                // 激活时按普通文本重新打开。
                self.large_views.remove(path);
                let tab = &mut self.tabs.tabs[idx];
                tab.editor = None;
                tab.dirty = false;
                tab.lazy = Some(LazyTabMeta {
                    snapshot: TabSnapshot {
                        path: path.clone(),
                        cursor_line: 1,
                        cursor_col: 1,
                        scroll_top: 0.0,
                        is_dirty: false,
                    },
                    scratch: false,
                });
                changed = true;
                continue;
            }
            let editor = self.tabs.tabs[idx].editor.clone();
            match editor {
                Some(editor) => {
                    let Ok(bytes) = std::fs::read(root.join(path)) else {
                        continue;
                    };
                    if flint_core::binary::is_binary_bytes(&bytes) {
                        self.binary_views.insert(
                            path.clone(),
                            flint_core::binary::BinaryCard::from_bytes(&bytes, bytes.len() as u64),
                        );
                        let tab = &mut self.tabs.tabs[idx];
                        tab.editor = None;
                        tab.lazy = None;
                        tab.dirty = false;
                        changed = true;
                        continue;
                    }
                    let decoded = flint_core::text::encoding::detect_encoding(&bytes, None);
                    let text = decoded.text.clone();
                    let cursor = editor.read(cx).cursor_position();
                    editor.update(cx, |state, cx| {
                        state.set_value(text.clone(), window, cx);
                        state.set_selected_range(0..0, cx);
                        // 光标尽量留在原处，行列都钳到新文本范围。
                        state.set_cursor_position(
                            clamp_cursor_position(&text, cursor.line, cursor.character),
                            window,
                            cx,
                        );
                    });
                    let tab = &mut self.tabs.tabs[idx];
                    tab.mark_saved(&text);
                    tab.encoding = decoded.encoding.label();
                    tab.encoding_choice = decoded.encoding;
                    tab.line_ending = decoded.line_ending.label();
                    tab.line_ending_kind = decoded.line_ending;
                    tab.has_bom = decoded.has_bom;
                    tab.guard = decoded.guard;
                    changed = true;
                }
                None => {
                    // 惰性 Tab：草稿已清，脏标记同步清掉，激活
                    // materialize 时读到的就是回滚后的磁盘内容。
                    if let Some(meta) = &mut self.tabs.tabs[idx].lazy {
                        meta.snapshot.is_dirty = false;
                    }
                    self.tabs.tabs[idx].dirty = false;
                    changed = true;
                }
            }
        }
        if changed {
            self.emit_active_tab(cx);
            self.sync_blame_for_active(cx);
            cx.notify();
        }
    }

    /// 回滚删掉的文件：关闭其 Tab 并清会话草稿。与普通关 Tab
    /// 不同，这里不落盘草稿——文件已按用户确认删除，草稿留着
    /// 会在同名文件重建时把已丢弃内容复活。
    pub fn discard_tabs(&mut self, paths: &[String], cx: &mut Context<Self>) {
        let Some(root) = self.repo_root.clone() else {
            return;
        };
        let root_str = root.to_string_lossy().into_owned();
        for path in paths {
            if let Some(store) = &self.session_store {
                let _ = store.remove_draft(&root_str, path);
            }
            if let Some(idx) = self.tabs.find(path) {
                let tab = &mut self.tabs.tabs[idx];
                tab.dirty = false;
                if let Some(meta) = &mut tab.lazy {
                    meta.snapshot.is_dirty = false;
                }
            }
        }
        let indices: Vec<usize> = self
            .tabs
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| paths.iter().any(|p| p == &t.path))
            .map(|(i, _)| i)
            .collect();
        for index in indices.into_iter().rev() {
            self.close(index, cx);
        }
    }

    /// 保存当前激活 Tab（按原始编码、BOM 与 EOL 无损写回）。
    pub fn save_active(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.repo_root.clone() else {
            return;
        };
        let Some(tab) = self.tabs.active_tab() else {
            return;
        };
        let path = tab.path.clone();
        if path.starts_with("scratch:") {
            return;
        }
        // 惰性 Tab 从未加载过内容，磁盘上的文件就是它的全部内容：
        // 没有可保存的东西，直接返回而不是先 materialize。
        // （用户按 Cmd+S 时期望的是「保住当前改动」，而这里根本不存在改动。）
        let Some(editor) = tab.editor.clone() else {
            return;
        };
        let text = editor.read(cx).value().to_string();
        let decoded = DecodedText {
            text: text.clone(),
            encoding: tab.encoding_choice.clone(),
            line_ending: tab.line_ending_kind,
            has_bom: tab.has_bom,
            guard: tab.guard,
            had_errors: false,
        };
        let bytes = decoded.encode();
        let session_store = self.session_store.clone();
        let root_str = root.to_string_lossy().into_owned();
        let path_for_bg = path.clone();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let full = root.join(&path_for_bg);
                    write_file_atomic(&full, &bytes)?;
                    if let Some(store) = session_store {
                        let _ = store.remove_draft(&root_str, &path_for_bg);
                    }
                    Ok::<_, std::io::Error>(())
                })
                .await;

            this.update(cx, |host, cx| {
                match res {
                    Ok(()) => {
                        if let Some(idx) = host.tabs.find(&path) {
                            let tab = &mut host.tabs.tabs[idx];
                            tab.mark_saved(&text);
                            // 保存期间又有编辑时，当前文本与刚保存的基线
                            // 不一致，脏标记必须保留。
                            if let Some(editor) = tab.editor.clone() {
                                let current = editor.read(cx).value();
                                tab.refresh_dirty(&current);
                            }
                        }
                        // 保存后磁盘内容变了，blame 归属随之变化
                        //（未提交行集合更新）：Blame 栏开着时重新拉取。
                        if host.blame_visible
                            && host.active_path().as_deref() == Some(path.as_str())
                        {
                            cx.emit(TabHostEvent::BlameNeeded(path.clone()));
                        }
                        cx.emit(TabHostEvent::toast_success(format!("已保存 {path}")));
                    }
                    Err(e) => {
                        cx.emit(TabHostEvent::toast_error(format!("保存 {path} 失败：{e}")));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 在不中断主线程的情况下，触发 1 秒防抖后的脏草稿异步写盘。
    fn maybe_flush_debounced_drafts(&mut self, cx: &mut Context<Self>) {
        if !self.draft_debounce.take_due() {
            return;
        }
        let (Some(store), Some(root)) = (self.session_store.clone(), self.repo_root.clone()) else {
            return;
        };
        let root_str = root.to_string_lossy().into_owned();
        let drafts: Vec<(String, String)> = self
            .tabs
            .tabs
            .iter()
            .filter(|t| t.is_dirty(cx))
            // 惰性 Tab 没有内存缓冲：它的草稿仍完整躺在 SessionStore 里
            //（上次退出时写的），这里不需要也不应该覆盖它。
            .filter_map(|t| {
                t.editor
                    .as_ref()
                    .map(|e| (t.path.clone(), e.read(cx).value().to_string()))
            })
            .collect();
        if drafts.is_empty() {
            return;
        }
        cx.background_executor()
            .spawn(async move {
                for (id, content) in drafts {
                    let _ = store.save_draft(&root_str, &id, &content);
                }
            })
            .detach();
    }

    /// 同步采集当前所有 Tab 状态与脏草稿，供退出前 `ExitFlush` 落盘。
    ///
    /// **惰性 Tab 原样写回**：从未被激活的 Tab 直接把恢复时拿到的那份
    /// `TabSnapshot` 交回去，光标与滚动位置逐字节不变。这是
    /// 这是惰性恢复的位置保真落点——惰性化不得以丢位置为代价。
    ///
    /// 已 materialize 的 Tab 从编辑器现读光标与滚动：那才是用户最后一次
    /// 操作留下的真实位置，比恢复时的快照新。
    /// 拖拽排序落点：移动 Tab 并立即把新顺序写入会话快照
    /// （不等退出落盘，崩溃/强杀也不丢顺序）。快照其它字段
    /// （commit 草稿、展开目录、左栏）保留盘上原值，退出时
    /// `flush_session` 会以内存权威值覆盖。
    pub fn reorder_tab(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if !self.tabs.reorder(from, to) {
            return;
        }
        cx.notify();
        let (Some(store), Some(root)) = (self.session_store.clone(), self.repo_root.clone()) else {
            return;
        };
        let root_key = root.to_string_lossy().into_owned();
        let data = self.collect_exit_data(cx);
        let recent_files = self.recent_files.clone();
        self.recent_write = cx.background_executor().spawn(async move {
            let mut snapshot = store.load_snapshot(&root_key).unwrap_or_default();
            snapshot.tabs = data.tabs;
            snapshot.active_index = data.active;
            snapshot.recent_files = recent_files;
            let _ = store.save_snapshot(&root_key, &snapshot);
        });
    }

    pub fn collect_exit_data(&self, cx: &App) -> TabExitData {
        let tabs: Vec<TabSnapshot> = self
            .tabs
            .tabs
            .iter()
            .map(|t| match &t.lazy {
                // 惰性：原样写回。
                Some(meta) => meta.snapshot.clone(),
                // 已建实体：现读。
                None => {
                    let (cursor_line, cursor_col, scroll_top) = match &t.editor {
                        Some(editor) => {
                            let state = editor.read(cx);
                            let pos = state.cursor_position();
                            (
                                pos.line as usize + 1,
                                pos.character as usize + 1,
                                state.scroll_y_f64() as f32,
                            )
                        }
                        // 既无 lazy 又无 editor：图片/二进制/归档/
                        // 超大文本只读视图。超大文本记选中行，
                        // 恢复时滚回该行；其余退化为安全值。
                        None => {
                            let line = self
                                .large_views
                                .get(&t.path)
                                .and_then(|s| s.selected_line.or(s.pending_line))
                                .map(|l| l + 1)
                                .unwrap_or(1);
                            (line, 1, 0.0)
                        }
                    };
                    TabSnapshot {
                        path: t.path.clone(),
                        cursor_line,
                        cursor_col,
                        scroll_top,
                        is_dirty: t.is_dirty(cx),
                    }
                }
            })
            .collect();
        let active = (!self.tabs.tabs.is_empty()).then_some(self.tabs.active);
        let drafts: Vec<(String, String)> = self
            .tabs
            .tabs
            .iter()
            .filter(|t| t.is_dirty(cx))
            .filter_map(|t| {
                t.editor
                    .as_ref()
                    .map(|e| (t.path.clone(), e.read(cx).value().to_string()))
            })
            .collect();
        TabExitData {
            tabs,
            active,
            drafts,
        }
    }

    /// 切换当前 Tab 的换行符（供状态栏点击切换 LF / CRLF）。
    pub fn toggle_active_eol(&mut self, cx: &mut Context<Self>) {
        // 超大文本只读：换行符切换会暗示可保存，直接忽略。
        if self.active_is_large_text() {
            return;
        }
        let Some(tab) = self.tabs.tabs.get_mut(self.tabs.active) else {
            return;
        };
        let next = match tab.line_ending_kind {
            LineEnding::Lf => LineEnding::CrLf,
            _ => LineEnding::Lf,
        };
        tab.line_ending_kind = next;
        tab.line_ending = next.label();
        self.emit_active_tab(cx);
        cx.notify();
    }

    /// 使用指定编码重新从磁盘解码当前 Tab（Reopen，不改磁盘）。
    pub fn reopen_active_encoding(
        &mut self,
        encoding: EncodingChoice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_is_large_text() {
            cx.emit(TabHostEvent::toast_warning(
                "大文件只读视图不支持切换编码".to_string(),
            ));
            return;
        }
        // Reopen 的前提是「有一个正在显示的编辑器」。惰性 Tab 先 materialize，
        // 否则下面 `editor.update` 无处可施，换编码会静默失效。
        let idx = self.tabs.active;
        if self.tabs.tabs.get(idx).is_some_and(|t| t.editor.is_none()) {
            self.materialize_lazy(idx, window, cx);
        }
        let Some(root) = self.repo_root.clone() else {
            return;
        };
        let Some(tab) = self.tabs.tabs.get_mut(idx) else {
            return;
        };
        let Some(editor) = tab.editor.clone() else {
            return;
        };
        let full = root.join(&tab.path);
        let Ok(bytes) = std::fs::read(&full) else {
            return;
        };
        let decoded =
            flint_core::text::encoding::detect_encoding(&bytes, Some(encoding.encoding_name()));
        let text = decoded.text.clone();
        editor.update(cx, |state, cx| {
            state.set_value(text.clone(), window, cx);
            state.set_selected_range(0..0, cx);
        });
        tab.mark_saved(&text);
        tab.encoding = decoded.encoding.label();
        tab.encoding_choice = decoded.encoding;
        tab.line_ending = decoded.line_ending.label();
        tab.line_ending_kind = decoded.line_ending;
        tab.has_bom = decoded.has_bom;
        self.emit_active_tab(cx);
        cx.notify();
    }

    /// 把当前内容按指定编码写出磁盘（Convert，转码覆盖写盘）。
    ///
    /// 与 [`Self::reopen_active_encoding`] 的区别是本方法**改盘**：
    ///
    /// - Reopen：只换解码方式重读，磁盘字节不变，随时可撤销（重开即可）。
    /// - Convert：按新编码重新编码后覆盖原文件，**不可逆**。
    ///
    /// 因此 UI 侧（状态栏）必须为 Convert 提供二次确认。本方法自身不做确认，
    /// 只负责执行——它是「已经确认过」之后才被调用的路径。
    pub fn convert_active_encoding(&mut self, encoding: EncodingChoice, cx: &mut Context<Self>) {
        let Some(root) = self.repo_root.clone() else {
            return;
        };
        let Some(tab) = self.tabs.tabs.get(self.tabs.active) else {
            return;
        };
        let is_image =
            self.image_views.contains_key(&tab.path) || flint_core::image::is_image_path(&tab.path);
        let is_binary = self.binary_views.contains_key(&tab.path);
        let is_archive = self.archive_views.contains_key(&tab.path)
            || flint_core::archive::is_archive_path(&tab.path);
        let is_large_text = self.large_views.contains_key(&tab.path);
        if let Err(msg) = can_convert_encoding(
            self.showing_diff,
            is_scratch_path(&tab.path),
            is_image,
            is_binary,
            is_archive,
            is_large_text,
        ) {
            cx.emit(TabHostEvent::toast_warning(msg.to_string()));
            return;
        }

        let path = tab.path.clone();
        // 转码要把「当前文本」按新编码写出。惰性 Tab 手里没有文本，
        // 但磁盘内容就等于它的全部内容——直接读盘等价、且不必建编辑器。
        let text = match &tab.editor {
            Some(editor) => editor.read(cx).value().to_string(),
            None => {
                let full = root.join(&path);
                match std::fs::read(&full) {
                    Ok(bytes) => {
                        if flint_core::binary::is_binary_bytes(&bytes) {
                            cx.emit(TabHostEvent::toast_warning(
                                "二进制文件不支持编码转换".to_string(),
                            ));
                            return;
                        }
                        flint_core::text::encoding::detect_encoding(&bytes, None).text
                    }
                    Err(e) => {
                        cx.emit(TabHostEvent::toast_error(format!("读取 {path} 失败：{e}")));
                        return;
                    }
                }
            }
        };
        let line_ending = tab.line_ending_kind;
        // BOM 跟随目标编码：UTF-8 系沿用当前设置，其它编码按惯例写 BOM
        //（尤其 UTF-16，没有 BOM 几乎无法被外部工具识别）。
        let has_bom = match &encoding {
            EncodingChoice::Utf8 => false,
            EncodingChoice::Utf8Bom => true,
            _ => true,
        };
        let bytes = encode_with_choice(&text, &encoding, line_ending, has_bom);

        let label = encoding.label();
        let encoding_for_bg = encoding.clone();
        let text_for_bg = text.clone();
        let path_for_bg = path.clone();
        let session_store = self.session_store.clone();
        let root_str = root.to_string_lossy().into_owned();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let full = root.join(&path_for_bg);
                    write_file_atomic(&full, &bytes)?;
                    if let Some(store) = session_store {
                        let _ = store.remove_draft(&root_str, &path_for_bg);
                    }
                    Ok::<_, std::io::Error>(())
                })
                .await;

            this.update(cx, |host, cx| {
                match res {
                    Ok(()) => {
                        if let Some(idx) = host.tabs.find(&path) {
                            let tab = &mut host.tabs.tabs[idx];
                            tab.mark_saved(&text_for_bg);
                            if let Some(editor) = tab.editor.clone() {
                                let current = editor.read(cx).value();
                                tab.refresh_dirty(&current);
                            }
                            tab.encoding = encoding_for_bg.label();
                            tab.encoding_choice = encoding_for_bg;
                            tab.has_bom = has_bom;
                            // 刚写回并删除草稿：若仍是惰性占位，同步清掉脏标记。
                            if let Some(meta) = &mut tab.lazy {
                                meta.snapshot.is_dirty = false;
                            }
                        }
                        cx.emit(TabHostEvent::toast_success(format!(
                            "已按 {label} 转码写回 {path}"
                        )));
                        host.emit_active_tab(cx);
                    }
                    Err(e) => {
                        cx.emit(TabHostEvent::toast_error(format!("转码 {path} 失败：{e}")));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// 用给定内容打开一个 `scratch:` 草稿 Tab（供会话恢复）。
    ///
    /// 草稿 Tab 不绑定任何磁盘文件：`save_active` 对它直接短路，
    /// 退出时依靠 `SessionStore::save_draft` 保留内容。
    pub fn open_scratch_with_content(
        &mut self,
        path: String,
        content: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(existing) = self.tabs.find(&path) {
            self.activate(existing, Some(window), cx);
            return;
        }

        let editor = cx.new(|cx| EditorState::new(window, cx));
        editor.update(cx, |state, cx| {
            state.set_value(content.clone(), window, cx);
            state.set_selected_range(0..0, cx);
        });
        self.install_definition_provider(&editor, &path, cx);

        cx.subscribe(&editor, |host, editor, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                // 脏标记只在变更时按指纹重算，渲染路径不再比较全文。
                let current = editor.read(cx).value();
                if let Some(tab) = host.tabs.tabs.iter_mut().find(|t| {
                    t.editor
                        .as_ref()
                        .is_some_and(|e| e.entity_id() == editor.entity_id())
                }) {
                    tab.refresh_dirty(&current);
                }
                host.draft_debounce.touch();
                cx.notify();
            }
        })
        .detach();

        // `InputEvent` 没有光标移动事件；观察编辑器实体本身，活动 Tab 的
        // 光标变化转发给状态栏。非活动 Tab 的通知直接忽略。
        cx.observe(&editor, |host, editor, cx| {
            let is_active = host
                .tabs
                .active_tab()
                .and_then(|tab| tab.editor.as_ref())
                .is_some_and(|active| active.entity_id() == editor.entity_id());
            if is_active {
                cx.emit(TabHostEvent::CursorChanged(host.active_cursor_position(cx)));
                // Blame 标注栏与编辑器滚动同步：编辑器滚动 / 光标
                // 变化都要重渲染宿主，render 里把标注栏偏移对齐
                // 编辑器 scroll_y。标注栏未开时不付这个代价。
                if host.blame_visible {
                    cx.notify();
                }
            }
        })
        .detach();

        let display = path.strip_prefix("scratch:").unwrap_or(&path).to_string();
        self.tabs.tabs.push(crate::state::Tab {
            path,
            display,
            editor: Some(editor),
            saved_fingerprint: TextFingerprint::empty(),
            // 草稿无落盘基线：内容非空即脏，与旧「value != 空串」一致。
            dirty: !content.is_empty(),
            large_file: false,
            encoding: "UTF-8".to_string(),
            line_ending: "LF",
            encoding_choice: EncodingChoice::Utf8,
            line_ending_kind: LineEnding::Lf,
            has_bom: false,
            guard: flint_core::text::encoding::LargeFileGuard {
                large_file_mode: false,
                has_overlong_line: false,
                byte_len: content.len(),
                longest_line_bytes: content.lines().map(str::len).max().unwrap_or(0),
            },
            lazy: None,
        });
        self.tabs.active = self.tabs.tabs.len() - 1;
        self.showing_diff = false;
        self.emit_active_tab(cx);
        self.sync_blame_for_active(cx);
        cx.notify();
    }

    /// 切换 Blame 栏可见性。
    ///
    /// 返回「需要加载哪一个文件的 blame」：`Some(path)` 表示首次打开且
    /// 数据为空，调用方应去后台取。返回 `None` 表示只是收起、或已有数据。
    pub fn toggle_blame(&mut self, cx: &mut Context<Self>) -> Option<String> {
        self.blame_visible = !self.blame_visible;
        cx.notify();
        if !self.blame_visible {
            return None;
        }
        let path = self.tabs.active_tab()?.path.clone();
        if is_scratch_path(&path) {
            // 草稿缓冲区没有提交历史可 blame。
            self.blame_lines = Arc::new(Vec::new());
            self.blame_path = None;
            return None;
        }
        if self.blame_path.as_deref() != Some(path.as_str()) || self.blame_lines.is_empty() {
            self.blame_lines = Arc::new(Vec::new());
            self.blame_path = None;
            Some(path)
        } else {
            None
        }
    }

    /// 载入 blame 结果。
    pub fn set_blame_lines(
        &mut self,
        lines: Vec<flint_core::git::blame::BlameLine>,
        cx: &mut Context<Self>,
    ) {
        self.blame_path = self.active_path();
        self.blame_lines = Arc::new(lines);
        cx.notify();
    }

    fn sync_blame_for_active(&mut self, cx: &mut Context<Self>) {
        let current = self.active_path();
        if current == self.blame_path {
            return;
        }
        self.blame_lines = Arc::new(Vec::new());
        self.blame_path = None;
        if self.blame_visible {
            if let Some(path) = current {
                if !is_scratch_path(&path)
                    && !flint_core::image::is_image_path(&path)
                    && !flint_core::archive::is_archive_path(&path)
                    && !self.binary_views.contains_key(&path)
                    && !self.large_views.contains_key(&path)
                {
                    cx.emit(TabHostEvent::BlameNeeded(path));
                }
            }
        }
    }

    /// 当前激活 Tab 的路径（供 `OpenFileHistory` 等动作取目标文件）。
    pub fn active_path(&self) -> Option<String> {
        self.tabs.active_tab().map(|t| t.path.clone())
    }

    /// 活动编辑器的单行选区文本（全局搜索预填用）。
    /// 多行选区或无选区返回 `None`。
    pub fn selected_text(&self, cx: &App) -> Option<String> {
        if self.showing_diff {
            return None;
        }
        let editor = self.tabs.active_tab()?.editor.as_ref()?;
        let state = editor.read(cx);
        let range = state.selected_range();
        if range.is_empty() {
            return None;
        }
        let text = state.value().to_string();
        let selected = text.get(range)?.trim().to_string();
        if selected.is_empty() || selected.contains('\n') {
            None
        } else {
            Some(selected)
        }
    }

    /// 活动编辑器的光标位置（1-based 行/列 + 选区数量）；
    /// 无活动编辑器时为 `None`。
    pub fn active_cursor_position(&self, cx: &App) -> Option<(usize, usize, usize)> {
        let editor = self.tabs.active_tab()?.editor.as_ref()?;
        let state = editor.read(cx);
        let pos = state.cursor_position();
        Some((
            pos.line as usize + 1,
            pos.character as usize + 1,
            state.selections().len(),
        ))
    }

    /// 多光标入口（`Cmd/Ctrl+D`）：活动选区为空时选中光标处单词；
    /// 非空时把下一个相同文本出现位置添加为新选区（回绕查找，
    /// 跳过已选位置）。`Alt+Click` 加光标、`Alt+Shift+拖拽` 列选、
    /// `Esc` 收起为单光标、多光标输入/删除/粘贴与撤销分组均由
    /// 编辑器组件层处理，这里只补应用层的选词推进与选区上限。
    pub fn select_next_occurrence(&mut self, cx: &mut Context<Self>) {
        if self.showing_diff {
            return;
        }
        let Some(editor) = self.tabs.active_tab().and_then(|tab| tab.editor.clone()) else {
            return;
        };
        editor.update(cx, |state, cx| {
            let selections = state.selections();
            if selections.len() >= MAX_SELECTIONS {
                return;
            }
            let text = state.value().to_string();
            let active = state.selected_range();
            if active.is_empty() {
                let Some(word) = word_range_at(&text, active.start) else {
                    return;
                };
                if selections.len() > 1 {
                    // 已有多个光标时不塌缩既有选区，只把当前词并入。
                    state.add_selection(word, cx);
                } else {
                    state.set_selected_range(word, cx);
                }
                return;
            }
            let Some(needle) = text.get(active.clone()) else {
                return;
            };
            let existing: Vec<std::ops::Range<usize>> =
                selections.into_iter().map(|(range, _)| range).collect();
            if let Some(next) = next_occurrence_range(&text, needle, &existing, active.end) {
                state.add_selection(next, cx);
            }
        });
        cx.notify();
    }

    fn emit_active_tab(&self, cx: &mut Context<Self>) {
        if self.showing_diff {
            cx.emit(TabHostEvent::CursorChanged(None));
            cx.emit(TabHostEvent::ActiveTabChanged {
                path: None,
                encoding: None,
                line_ending: None,
                large_file: false,
            });
            return;
        }
        cx.emit(TabHostEvent::CursorChanged(self.active_cursor_position(cx)));
        if let Some(tab) = self.tabs.active_tab() {
            // 惰性 Tab 的编码/EOL 还没解码过（`encoding` 为空串）。
            // 此时发 `None` 而不是空串：状态栏对 `None` 会隐藏该区块，
            // 对空串则画一个空白的编码标签，看着像坏了。
            let encoding = (!tab.encoding.is_empty()).then(|| tab.encoding.clone());
            let line_ending = (!tab.encoding.is_empty()).then_some(tab.line_ending);
            cx.emit(TabHostEvent::ActiveTabChanged {
                path: Some(tab.path.clone()),
                encoding,
                line_ending,
                large_file: tab.large_file,
            });
        } else {
            cx.emit(TabHostEvent::ActiveTabChanged {
                path: None,
                encoding: None,
                line_ending: None,
                large_file: false,
            });
        }
    }

    /// 是否还有未保存的修改（退出刷盘时需要知道）。
    pub fn dirty_paths(&self, cx: &App) -> Vec<String> {
        self.tabs
            .tabs
            .iter()
            .filter(|t| t.is_dirty(cx))
            .map(|t| t.path.clone())
            .collect()
    }
}

/// 关闭指定下标 Tab 后，修正 `pending_materialize` 下标；
/// 若新激活的 Tab 仍是惰性占位，则安排下一帧 materialize。
fn reconcile_pending_after_close(
    pending: Option<usize>,
    closed_index: usize,
    active_index: usize,
    active_is_lazy: bool,
) -> Option<usize> {
    let adjusted = match pending {
        Some(p) if p == closed_index => None,
        Some(p) if p > closed_index => Some(p - 1),
        other => other,
    };
    if active_is_lazy {
        Some(active_index)
    } else {
        adjusted
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabStepTarget {
    Diff,
    File(usize),
}

pub fn next_tab_target(
    has_diff: bool,
    showing_diff: bool,
    active: usize,
    tab_count: usize,
    delta: isize,
) -> Option<TabStepTarget> {
    let total = tab_count + usize::from(has_diff);
    if total == 0 || delta == 0 {
        return None;
    }
    let current = if has_diff {
        if showing_diff {
            0
        } else {
            active.min(tab_count.saturating_sub(1)) + 1
        }
    } else {
        active.min(tab_count.saturating_sub(1))
    };
    let next = (current as isize + delta).rem_euclid(total as isize) as usize;
    if has_diff {
        if next == 0 {
            Some(TabStepTarget::Diff)
        } else {
            Some(TabStepTarget::File(next - 1))
        }
    } else {
        Some(TabStepTarget::File(next))
    }
}

/// `scratch:` 前缀判定。
///
/// 与 `save_active` 的短路条件、`restore_tabs` 的恢复分支共用同一个判据，
/// 三处若各自硬编码字符串前缀，迟早会出现「一个改了另一个没改」的漂移。
pub fn is_scratch_path(path: &str) -> bool {
    path.strip_prefix("scratch:").is_some()
}

/// 按指定编码、换行符与 BOM 设置把文本编码成字节。
///
/// 单拎成自由函数（而不是内联在 `convert_active_encoding` 里）是为了能
/// 直接单测编码往返——这是本功能里最容易出错、又最难靠肉眼验证的部分。
///
/// 实现委托给 [`DecodedText::encode`]：Reopen / Convert / 普通保存三条
/// 路径必须共用同一套编码规则，否则会出现「保存与转码写出的字节不同」
/// 这种极难排查的漂移。
pub fn encode_with_choice(
    text: &str,
    encoding: &EncodingChoice,
    line_ending: LineEnding,
    has_bom: bool,
) -> Vec<u8> {
    DecodedText {
        text: text.to_string(),
        encoding: encoding.clone(),
        line_ending,
        has_bom,
        guard: flint_core::text::encoding::LargeFileGuard {
            large_file_mode: false,
            has_overlong_line: false,
            byte_len: text.len(),
            longest_line_bytes: text.lines().map(str::len).max().unwrap_or(0),
        },
        had_errors: false,
    }
    .encode()
}

/// Tab 文件类型徽标：16×16 色块 + 缩写白字（docs/DESIGN.md §7）。
fn file_badge_element(label: &str, fg: Hsla) -> Div {
    let mut bg = fg;
    bg.a = 0.16;
    div()
        .w(px(16.))
        .h(px(16.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(theme::RADIUS_SM))
        .bg(bg)
        .text_size(px(8.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(fg)
        .child(SharedString::from(label.to_string()))
}

impl TabHost {
    /// 欢迎页启动面板（无文件 Tab 时的空状态）。
    ///
    /// 结构：Logo 与标题、主操作卡（打开目录 / 快速打开 /
    /// 在文件中查找 / 最近文件，每行右侧是对应快捷键的键帽）、
    /// 最近项目、最近文件。主操作只发 [`WelcomeAction`] 事件，
    /// 执行方是 `Workbench`；最近文件点击直接走 `open_path`，
    /// 与文件树打开同一条路径（最近表记录、图片/归档分流都在那里）。
    fn render_welcome(&self, colors: &theme::FlintEditColors, cx: &mut Context<Self>) -> Div {
        let current = self
            .repo_root
            .as_ref()
            .map(|root| root.to_string_lossy().into_owned());
        let projects = welcome_recent_projects(&self.recent_projects, current.as_deref(), 3);
        let files = welcome_recent_files(&self.recent_files, 4);

        // 主操作行：图标 + 标签/说明 + 键帽。首行（打开目录）是
        // 主操作，实底强调色；其余行悬停才现底色。
        let action_row = |id: &'static str,
                          icon_name: FlintIconName,
                          label: &'static str,
                          desc: &'static str,
                          keys: &'static [&'static str],
                          action: WelcomeAction,
                          primary: bool,
                          cx: &mut Context<Self>| {
            let fg = if primary {
                colors.accent_fg
            } else {
                colors.text
            };
            let desc_fg = if primary {
                colors.accent_fg
            } else {
                colors.text_muted
            };
            div()
                .id(id)
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .px_3()
                .py_2p5()
                .rounded(px(theme::RADIUS_LG))
                .cursor_pointer()
                .when(primary, |d| {
                    d.bg(colors.accent).hover(|s| s.bg(colors.accent_hover))
                })
                .when(!primary, |d| d.hover(|s| s.bg(colors.surface_hover)))
                .child({
                    let mut primary_icon_bg = colors.accent_fg;
                    primary_icon_bg.a = 0.16;
                    div()
                        .w(px(28.))
                        .h(px(28.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(theme::RADIUS_MD))
                        .when(primary, |d| {
                            d.bg(primary_icon_bg).text_color(colors.accent_fg)
                        })
                        .when(!primary, |d| {
                            d.bg(colors.surface_card)
                                .border_1()
                                .border_color(colors.border_subtle)
                                .text_color(colors.text_secondary)
                        })
                        .child(icon(icon_name))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(px(crate::ui_kit::theme::ui_font_size()))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(fg)
                                .child(label),
                        )
                        .child(
                            div()
                                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                                .text_color(desc_fg)
                                .child(desc),
                        ),
                )
                .child(kbd_row(keys, colors))
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(TabHostEvent::Welcome(action.clone()));
                }))
        };

        let section_title = |label: &'static str| {
            div()
                .px_1()
                .text_size(px(theme::ui_font_size_xs()))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.text_muted)
                .child(label)
        };

        // Logo：正式应用图标本身（深色圆角底自带对比，
        // 深浅主题下同一形象）。图标四周留有透明边距，
        // 显示盒取 64px 使可见图形与标题行高相称。
        let logo = img(welcome_logo()).w(px(64.)).h(px(64.)).flex_shrink_0();

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_4()
            .child(logo)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(24.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(colors.text)
                            .child("FlintEdit"),
                    )
                    .child(
                        div()
                            .text_size(px(crate::ui_kit::theme::ui_font_size()))
                            .text_color(colors.text_muted)
                            .child(tr(
                                "Open a project, or pick up where you left off.",
                                "打开一个项目，或从上次停下的地方继续。",
                            )),
                    ),
            );

        let actions = div()
            .flex()
            .flex_col()
            .gap_1()
            .p_2()
            .rounded(px(theme::RADIUS_XL))
            .border_1()
            .border_color(colors.border_subtle)
            .bg(colors.surface_card)
            .child(action_row(
                "welcome-open-folder",
                FlintIconName::FolderOpen,
                tr("Open Folder…", "打开目录…"),
                tr(
                    "Choose a project directory to work in",
                    "选择要工作的项目目录",
                ),
                &["O"],
                WelcomeAction::OpenFolder,
                true,
                cx,
            ))
            .child(action_row(
                "welcome-quick-open",
                FlintIconName::Search,
                tr("Quick Open…", "快速打开…"),
                tr(
                    "Find a file by name in this project",
                    "按文件名在本项目中查找",
                ),
                &["P"],
                WelcomeAction::QuickOpen,
                false,
                cx,
            ))
            .child(action_row(
                "welcome-find-in-files",
                FlintIconName::FileText,
                tr("Find in Files…", "在文件中查找…"),
                tr(
                    "Search file contents across the project",
                    "在整个项目中搜索文件内容",
                ),
                &["Shift", "F"],
                WelcomeAction::FindInFiles,
                false,
                cx,
            ))
            .child(action_row(
                "welcome-recent-files",
                FlintIconName::Clock,
                tr("Recent Files…", "最近打开的文件…"),
                tr(
                    "Jump back to a file you edited recently",
                    "回到最近编辑过的文件",
                ),
                &["E"],
                WelcomeAction::RecentFiles,
                false,
                cx,
            ));

        let mut panel = div()
            .w(px(600.))
            .max_w_full()
            .flex()
            .flex_col()
            .gap_5()
            .child(header)
            .child(actions);

        // 最近项目：名称 + 完整路径，点击在对应窗口打开。
        let mut project_list = div().flex().flex_col().gap_1();
        if projects.is_empty() {
            project_list = project_list.child(
                div()
                    .px_3()
                    .py_2()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.text_muted)
                    .child(tr(
                        "Projects you open will appear here.",
                        "打开过的项目会出现在这里。",
                    )),
            );
        }
        for (i, project) in projects.iter().enumerate() {
            let name = project
                .rsplit(['/', '\\'])
                .next()
                .filter(|name| !name.is_empty())
                .unwrap_or(project.as_str())
                .to_string();
            let path = project.clone();
            project_list = project_list.child(
                div()
                    .id(ElementId::Name(SharedString::from(format!(
                        "welcome-project-{i}"
                    ))))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .rounded(px(theme::RADIUS_MD))
                    .cursor_pointer()
                    .hover(|s| s.bg(colors.surface_hover))
                    .child(
                        div()
                            .text_color(colors.text_secondary)
                            .child(icon(FlintIconName::FolderGit2)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(px(crate::ui_kit::theme::ui_font_size()))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.text)
                                    .child(SharedString::from(name)),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                                    .text_color(colors.text_muted)
                                    .child(SharedString::from(project.clone())),
                            ),
                    )
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(TabHostEvent::Welcome(WelcomeAction::OpenRecentProject(
                            PathBuf::from(path.clone()),
                        )));
                    })),
            );
        }
        panel = panel.child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(section_title(tr("RECENT PROJECTS", "最近项目")))
                .child(project_list),
        );

        // 最近文件：文件名 + 所在目录，点击直接打开。
        let mut file_list = div().flex().flex_col().gap_1();
        if files.is_empty() {
            file_list = file_list.child(
                div()
                    .px_3()
                    .py_2()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.text_muted)
                    .child(tr(
                        "Files you open in this project will appear here.",
                        "在本项目打开过的文件会出现在这里。",
                    )),
            );
        }
        for (i, file) in files.iter().enumerate() {
            let (dir, name) = match file.rsplit_once('/') {
                Some((dir, name)) => (dir.to_string(), name.to_string()),
                None => (String::new(), file.clone()),
            };
            let path = file.clone();
            file_list = file_list.child(
                div()
                    .id(ElementId::Name(SharedString::from(format!(
                        "welcome-file-{i}"
                    ))))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .rounded(px(theme::RADIUS_MD))
                    .cursor_pointer()
                    .hover(|s| s.bg(colors.surface_hover))
                    .child(
                        div()
                            .text_color(colors.text_secondary)
                            .child(icon(FlintIconName::File)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(px(crate::ui_kit::theme::ui_font_size()))
                                    .text_color(colors.text)
                                    .child(SharedString::from(name)),
                            )
                            .when(!dir.is_empty(), |d| {
                                d.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                                        .text_color(colors.text_muted)
                                        .child(SharedString::from(dir)),
                                )
                            }),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(root) = this.repo_root.clone() {
                            this.open_path(&path, &root, window, cx);
                        }
                    })),
            );
        }
        panel = panel.child(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(section_title(tr("RECENT FILES", "最近文件")))
                .child(file_list),
        );

        panel = panel.child(
            div()
                .text_center()
                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                .text_color(colors.text_muted)
                .child(tr("Drop files here to open them", "把文件拖到这里打开")),
        );

        // 外层 Div 与 Render 的其余分支同型；滚动区需要 id
        // 保存滚动状态，单独一层 Stateful 放在里面。
        div().size_full().bg(colors.editor_bg).child(
            div()
                .id("welcome-panel")
                .flex()
                .flex_col()
                .items_center()
                .size_full()
                .overflow_y_scroll()
                .px_6()
                .child(div().flex_1().min_h(px(24.)))
                .child(panel)
                .child(div().flex_1().min_h(px(24.))),
        )
    }
}

/// Blame 标注栏右键菜单：关闭标注（Android Studio Annotate
/// 在标注栏右键关闭的同款入口；菜单 / 命令面板 / 快捷键亦可）。
fn blame_gutter_context_menu(
    weak: WeakEntity<TabHost>,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu {
    move |menu, _window, _app| {
        let weak = weak.clone();
        menu.item(
            PopupMenuItem::new(tr("Close Annotations", "关闭 Blame 标注")).on_click(
                move |_, window, app| {
                    if let Some(host) = weak.upgrade() {
                        host.update(app, |host, cx| {
                            if host.blame_visible {
                                host.toggle_blame(cx);
                            }
                            host.focus_active_content(window, cx);
                        });
                    }
                },
            ),
        )
    }
}

/// 构造文件 Tab 的右键菜单：关闭 / 关闭其他 / 关闭右侧 / 关闭全部。
///
/// `PopupMenuItem::on_click` 拿到的是 `&mut App` 与窗口，没有
/// `Context<TabHost>`；与文件树右键菜单同一解法：捕获宿主的
/// `WeakEntity`，回调里 `update` 回宿主执行并恢复焦点——被关
/// Tab 的编辑器卸载后焦点路径为空，不恢复则全局快捷键失效。
/// 下标是渲染时快照：菜单打开期间 Tab 集合若已变化，
/// `tab_close_set` 的越界守卫保证不误关。
fn tab_context_menu(
    weak: WeakEntity<TabHost>,
    index: usize,
    tab_count: usize,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu {
    move |menu, _window, _app| {
        let item = |label: &'static str, action: TabCloseAction, disabled: bool| {
            let weak = weak.clone();
            PopupMenuItem::new(label)
                .disabled(disabled)
                .on_click(move |_, window, app| {
                    if let Some(host) = weak.upgrade() {
                        host.update(app, |host, cx| {
                            host.close_tabs(action, index, cx);
                            host.focus_active_content(window, cx);
                        });
                    }
                })
        };
        menu.item(item(tr("Close", "关闭"), TabCloseAction::Close, false))
            .separator()
            .item(item(
                tr("Close Others", "关闭其他"),
                TabCloseAction::CloseOthers,
                tab_count <= 1,
            ))
            .item(item(
                tr("Close Tabs to the Right", "关闭右侧标签页"),
                TabCloseAction::CloseToRight,
                index + 1 >= tab_count,
            ))
            .item(item(
                tr("Close All", "关闭全部"),
                TabCloseAction::CloseAll,
                false,
            ))
    }
}

/// Diff 芯片的右键菜单：只有「关闭」——批量关闭只作用于文件 Tab，
/// Diff 内容由变更列表驱动，不随文件 Tab 一起关。
fn diff_tab_context_menu(
    weak: WeakEntity<TabHost>,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu {
    move |menu, _window, _app| {
        let weak = weak.clone();
        menu.item(
            PopupMenuItem::new(tr("Close", "关闭")).on_click(move |_, window, app| {
                if let Some(host) = weak.upgrade() {
                    host.update(app, |host, cx| {
                        host.close_diff(cx);
                        host.focus_active_content(window, cx);
                    });
                }
            }),
        )
    }
}

impl Render for TabHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 惰性 Tab 的 materialize 在这里补做。
        //
        // 为什么不在点击回调里直接建：`activate()` 也被 Dock 的
        // `set_active` 与事件订阅路径调用，那里拿不到 `&mut Window`，
        // 而 `EditorState::new` 必须要。把所有「建实体」的动作收敛到
        // render（唯一稳定持有 `&mut Window` 的地方），比给每条调用链
        // 各配一套窗口传递要可靠——后者漏一处就是「点了没反应」。
        if let Some(idx) = self.pending_materialize {
            self.materialize_lazy(idx, window, cx);
        }
        self.maybe_flush_debounced_drafts(cx);
        let colors = theme::colors(cx);
        // 失焦态弱化（Phase 4）：窗口不被操作系统聚焦时，激活 Tab 的
        // 文字退为次要文字色——GPUI 会在焦点变化时重绘窗口（窗口激活态
        // 用 `Window::is_window_active`，`is_focused` 并不存在，Linux
        // 编译失败后纠正，见 RFC 附录 E）。
        let window_focused = window.is_window_active();

        // 没有文件 Tab 且不在 Diff 页时显示欢迎页启动面板：
        // Logo、主操作（带键帽标注）、最近项目与最近文件。
        // Diff 页本身就是内容，不需要文件 Tab 才能进。
        if self.tabs.tabs.is_empty() && !self.showing_diff {
            return self.render_welcome(&colors, cx);
        }

        // 激活项变化时把激活 Tab 滚进可见区（打开新 Tab、键盘切换、
        // 快速打开跳转都走这里）。只在标识变化时触发，手动滚轮
        // 浏览其它 Tab 不会被拉回。子元素下标：Diff 芯片占首位
        // （存在时），文件 Tab 依次其后。`scroll_to_item` 做最小
        // 滚动：已可见时不动。
        let active_key = (
            self.showing_diff,
            self.tabs
                .tabs
                .get(self.tabs.active)
                .map(|t| t.path.clone())
                .unwrap_or_default(),
        );
        let tab_overflow = f32::from(self.tab_scroll.max_offset().x) > 1.0;
        if self.last_active_key.as_ref() != Some(&active_key)
            || tab_overflow != self.last_tab_overflow
        {
            self.last_active_key = Some(active_key);
            self.last_tab_overflow = tab_overflow;
            let child_ix = if self.showing_diff {
                0
            } else {
                self.tabs.active + usize::from(self.is_diff_open())
            };
            self.tab_scroll.scroll_to_item(child_ix);
        }

        // Tab 条（单层统一 40px，见 `TAB_BAR_HEIGHT_PX`）：首位是 Diff
        // Tab（Phase 4），其后是文件 Tab。中心 Dock 组里只有 TabHost
        // 一个面板，gpui-kit 的分组条不会出现。
        // Tab 多到溢出时横向滚动（滚轮/触控板，GPUI 把纵向滚轮
        // 映射到横向），边缘箭头提示并可点击步进，不再硬截断。
        let (can_scroll_left, can_scroll_right) = tab_overflow_state(
            f32::from(self.tab_scroll.offset().x),
            f32::from(self.tab_scroll.max_offset().x),
        );
        let mut bar = div()
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .h(px(TAB_BAR_HEIGHT_PX))
            .bg(colors.chrome_bg)
            .overflow_hidden()
            // 底线画在最底层：非激活 Tab 与右侧控制区下方可见 1px 分隔线，
            // 激活 Tab（editor_bg + h_full）直接覆盖此线，实现与编辑区无缝连通。
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .h(px(1.))
                    .bg(colors.border),
            );
        let mut scroll_area = div()
            .id("tab-bar-scroll")
            .flex()
            .flex_row()
            .items_center()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_x_scroll()
            .track_scroll(&self.tab_scroll);

        // Diff 芯片与文件 Tab 共用圆角卡片式样式（docs/DESIGN.md §8）：
        // 激活为 editor_bg 底 + 顶部 2px accent 线 + 顶部圆角、底部与
        // 编辑区连通；非激活透明底、次要文字，悬停 surface_hover。
        // Tab 间不画竖分隔线，靠底色与间距区分。
        if self.is_diff_open() {
            let is_active = self.showing_diff;
            let fg = if is_active && window_focused {
                colors.text
            } else {
                colors.text_secondary
            };
            // 关闭按钮与文件 Tab 同规则：激活常显、悬停显形。
            let close_fg = if is_active {
                colors.text_muted
            } else {
                transparent_black()
            };
            let mut chip = div()
                .id("tab-diff")
                .group("tab-group-diff")
                .flex()
                .flex_row()
                .items_center()
                .gap_1p5()
                .px_2p5()
                .ml_1()
                .h_full()
                .flex_shrink_0()
                .cursor_pointer()
                .rounded_tl(px(theme::RADIUS_LG))
                .rounded_tr(px(theme::RADIUS_LG))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.show_diff(cx);
                    this.focus_active_content(window, cx);
                }))
                // 中键关闭与右键菜单，与文件 Tab 同规则。
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.close_diff(cx);
                        this.focus_active_content(window, cx);
                    }),
                )
                .child(file_badge_element("±", theme::diff_badge_bg()))
                .child(
                    div()
                        .text_size(px(theme::ui_font_size()))
                        .text_color(fg)
                        .when(is_active, |d| d.font_weight(FontWeight::BOLD))
                        .child("Diff"),
                )
                .child(
                    div()
                        .id("tab-close-diff")
                        .w(px(16.))
                        .h(px(16.))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(theme::RADIUS_SM))
                        .cursor_pointer()
                        .text_size(px(theme::ui_font_size()))
                        .text_color(close_fg)
                        .group_hover("tab-group-diff", |s| s.text_color(colors.text_muted))
                        .hover(|s| s.bg(colors.surface_active).text_color(colors.text))
                        .child("×")
                        .on_click(cx.listener(|this, _, window, cx| {
                            cx.stop_propagation();
                            this.close_diff(cx);
                            this.focus_active_content(window, cx);
                        })),
                );
            chip = if is_active {
                chip.bg(colors.editor_bg)
                    .border_t_2()
                    .border_color(colors.accent)
            } else {
                chip.hover(|s| s.bg(colors.surface_hover))
            };
            // context_menu 返回包装元素，样式链必须在它之前完成。
            let chip = chip.context_menu(diff_tab_context_menu(cx.weak_entity()));
            scroll_area = scroll_area.child(motion::fade_in("tab-diff-in", motion::TAB_IN, chip));
        }

        for (i, tab) in self.tabs.tabs.iter().enumerate() {
            let is_active = i == self.tabs.active && !self.showing_diff;
            let fg = if is_active && window_focused {
                colors.text
            } else {
                colors.text_secondary
            };
            let dirty = tab.is_dirty(cx);
            let group_name = format!("tab-group-{i}");
            // 脏标记与关闭按钮同位：静止显示 8px accent 圆点（脏时）或
            // 隐藏的 ×，悬停 Tab 时 × 显形、圆点隐去；非脏激活 Tab 的 ×
            // 常显，脏激活 Tab 同样静止先显圆点、悬停换 ×，避免二者重叠。
            let close_fg = if is_active && !dirty {
                colors.text_muted
            } else {
                transparent_black()
            };
            let trailing = div()
                .relative()
                .w(px(16.))
                .h(px(16.))
                .flex_shrink_0()
                .when(dirty, |d| {
                    d.child(
                        div()
                            .absolute()
                            .top(px(4.))
                            .left(px(4.))
                            .w(px(8.))
                            .h(px(8.))
                            .rounded_full()
                            .bg(colors.accent)
                            .group_hover(group_name.clone(), |s| s.opacity(0.)),
                    )
                })
                .child(
                    div()
                        .id(ElementId::Name(SharedString::from(format!(
                            "tab-close-{i}"
                        ))))
                        .absolute()
                        .top_0()
                        .left_0()
                        .w(px(16.))
                        .h(px(16.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(theme::RADIUS_SM))
                        .cursor_pointer()
                        .text_size(px(theme::ui_font_size()))
                        .text_color(close_fg)
                        .group_hover(group_name.clone(), |s| s.text_color(colors.text_muted))
                        .hover(|s| s.bg(colors.surface_active).text_color(colors.text))
                        .child("×")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close(i, cx);
                            this.focus_active_content(window, cx);
                        })),
                );
            let extension = Path::new(&tab.path)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("");
            let (badge_label, badge_bg) = theme::file_badge(extension);
            let badge_label = if badge_label.is_empty() {
                extension.chars().take(2).collect::<String>()
            } else {
                badge_label.to_string()
            };
            let mut tab_el = div()
                .id(ElementId::Name(SharedString::from(format!("tab-{i}"))))
                .group(group_name)
                .group(SharedString::from(format!("tab-drop-{i}")))
                .relative()
                .overflow_hidden()
                .flex()
                .flex_row()
                .items_center()
                .gap_1p5()
                .px_2p5()
                .ml_1()
                .h_full()
                .max_w(px(200.))
                .flex_shrink_0()
                .cursor_pointer()
                .rounded_tl(px(theme::RADIUS_LG))
                .rounded_tr(px(theme::RADIUS_LG))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.activate(i, Some(window), cx);
                }))
                // 中键直接关闭（不先激活）：与关闭按钮同语义，
                // 脏 Tab 的草稿已落盘。右键菜单见 `tab_context_menu`。
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.close(i, cx);
                        this.focus_active_content(window, cx);
                    }),
                )
                .on_drag(TabDrag { from: i }, {
                    let label = tab.title();
                    move |_, _, _, cx| {
                        let label = label.clone();
                        cx.new(|_| TabDragPreview { label })
                    }
                })
                .on_drag_move::<TabDrag>(cx.listener({
                    let drop_after = self.tab_drop_after.clone();
                    move |_, event: &DragMoveEvent<TabDrag>, _, cx| {
                        if event.bounds.contains(&event.event.position) {
                            let after = event.event.position.x > event.bounds.center().x;
                            if drop_after.get() != after {
                                drop_after.set(after);
                                cx.notify();
                            }
                        }
                    }
                }))
                .on_drop::<TabDrag>(cx.listener({
                    let drop_after = self.tab_drop_after.clone();
                    move |this, drag: &TabDrag, _, cx| {
                        let to = tab_reorder_to(drag.from, i, drop_after.get());
                        this.reorder_tab(drag.from, to, cx);
                    }
                }))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .w(px(2.))
                        .when(self.tab_drop_after.get(), |d| d.right_0())
                        .when(!self.tab_drop_after.get(), |d| d.left_0())
                        .group_drag_over::<TabDrag>(
                            SharedString::from(format!("tab-drop-{i}")),
                            |d| d.bg(colors.accent),
                        ),
                )
                .child(file_badge_element(&badge_label, badge_bg))
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(theme::ui_font_size()))
                        .text_color(fg)
                        .when(is_active, |d| d.font_weight(FontWeight::BOLD))
                        .child(tab.title()),
                )
                .child(trailing);
            tab_el = if is_active {
                // 顶部强调线内缩到圆角弧内并收圆头，避免直角边框
                // 在 RADIUS_LG 圆角处探出。
                tab_el.bg(colors.editor_bg).child(
                    div()
                        .absolute()
                        .top_0()
                        .left(px(theme::RADIUS_LG))
                        .right(px(theme::RADIUS_LG))
                        .h(px(2.))
                        .rounded_full()
                        .bg(colors.accent),
                )
            } else {
                tab_el.hover(|s| s.bg(colors.surface_hover))
            };
            // context_menu 返回包装元素，样式链必须在它之前完成。
            let tab_el =
                tab_el.context_menu(tab_context_menu(cx.weak_entity(), i, self.tabs.tabs.len()));
            scroll_area = scroll_area.child(motion::fade_in(
                ElementId::Name(SharedString::from(format!("tab-in-{}", tab.path))),
                motion::TAB_IN,
                tab_el,
            ));
        }

        // 溢出箭头：仅在对应方向还有滚出可见区的 Tab 时出现，
        // 既是提示也是步进按钮（按视口 80% 滚动）。样式遵循
        // DESIGN.md：chrome 底、次要文字、悬停 surface_hover。
        let overflow_arrow = |id: &'static str,
                              icon_name: FlintIconName,
                              direction: f32,
                              enabled: bool,
                              cx: &mut Context<Self>| {
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .w(px(24.))
                .h_full()
                .flex_shrink_0()
                .when(enabled, |d| d.cursor_pointer())
                .text_color(colors.text_muted)
                .when(!enabled, |d| d.opacity(0.35))
                .when(enabled, |d| {
                    d.hover(|s| s.bg(colors.surface_hover).text_color(colors.text))
                })
                .child(icon(icon_name))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let offset = this.tab_scroll.offset();
                    let target = tab_scroll_target(
                        f32::from(offset.x),
                        f32::from(this.tab_scroll.max_offset().x),
                        f32::from(this.tab_scroll.bounds().size.width),
                        direction,
                    );
                    this.tab_scroll.set_offset(Point::new(px(target), offset.y));
                    cx.notify();
                }))
        };
        // 溢出时双侧箭头常驻（不可用方向弱化），避免箭头
        // 出现/消失反复改变滚动视口宽度。
        if tab_overflow {
            bar = bar.child(overflow_arrow(
                "tab-scroll-left",
                FlintIconName::ChevronLeft,
                -1.0,
                can_scroll_left,
                cx,
            ));
        }
        bar = bar.child(scroll_area);
        if tab_overflow {
            bar = bar.child(overflow_arrow(
                "tab-scroll-right",
                FlintIconName::ChevronRight,
                1.0,
                can_scroll_right,
                cx,
            ));
        }

        // Markdown 模式分段控件：活动 Tab 是 .md 时出现在 TabBar 右侧，
        // 与 40px TabBar 同高、主题 token 着色。快捷键 Cmd/Ctrl+Shift+V
        // 循环切换，菜单「视图」里有同一入口。
        if self.active_is_markdown() {
            let mode = self.markdown_mode();
            let mut segmented = div()
                .flex()
                .flex_row()
                .items_center()
                .gap_1()
                .mx_2()
                .p_1()
                .rounded(px(theme::RADIUS_MD))
                .bg(colors.sidebar_bg)
                .border_1()
                .border_color(colors.border)
                .flex_shrink_0();
            for candidate in super::markdown_preview::MdMode::ALL {
                let selected = candidate == mode;
                segmented = segmented.child(
                    FlintButton::new(candidate.label())
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .active(selected)
                        .render(&colors)
                        .id(ElementId::Name(SharedString::from(format!(
                            "md-mode-{}",
                            candidate.label()
                        ))))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.set_markdown_mode(candidate, cx);
                            this.focus_active_content(window, cx);
                        })),
                );
            }
            bar = bar.child(segmented);
        }

        // 面包屑栏：26px，位于编辑区底部（紧邻底部面板上沿），
        // editor_bg 融入编辑区底边 + 上沿发丝线，路径只在此显示，
        // 状态栏不再重复完整路径。
        // 无活动文件时只显示项目名；两者皆无时不画（返回空元素
        // 占位会留一条空栏，故用 Option 控制各分支是否挂载）。
        let breadcrumb = {
            let project = self
                .repo_root
                .as_ref()
                .and_then(|r| r.file_name().map(|n| n.to_string_lossy().into_owned()));
            let label = super::status_bar::breadcrumb_label(
                project.as_deref(),
                self.active_path().as_deref(),
            );
            if label.is_empty() {
                None
            } else {
                Some(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .flex_shrink_0()
                        .h(px(26.))
                        .px_3()
                        .bg(colors.editor_bg)
                        .border_t_1()
                        .border_color(colors.border_hairline)
                        .text_size(px(theme::ui_font_size_xs()))
                        .text_color(colors.text_secondary)
                        .child(
                            div()
                                .min_w_0()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .overflow_hidden()
                                .child(SharedString::from(label)),
                        ),
                )
            }
        };

        // Diff 页：直接画注入的 Diff 视图，不走下面的编辑器体。
        // `showing_diff` 为真时 `diff_view` 一定存在（芯片只在注入后
        // 才画，`show_diff` 也守了同一条件），`None` 分支只是兜底。
        if self.showing_diff {
            if let Some(diff) = self.diff_view.clone() {
                let body = div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(diff)
                    .into_any_element();
                return div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .bg(colors.editor_bg)
                    .child(bar)
                    .child(body)
                    .when_some(breadcrumb, |d, b| d.child(b));
            }
        }

        // 超大文本 Tab：只读横幅 + 虚拟化分块行列表。
        // 会话恢复时视图可能还没挂（惰性占位先渲染），在这里补挂。
        if self.active_is_large_text()
            || self.tabs.active_tab().is_some_and(|t| {
                t.editor.is_none()
                    && t.lazy.is_some()
                    && self.repo_root.as_ref().is_some_and(|root| {
                        std::fs::metadata(root.join(&t.path))
                            .map(|m| flint_core::text::large_file::is_huge_file(m.len()))
                            .unwrap_or(false)
                    })
            })
        {
            let path = self.tabs.active_tab().map(|t| t.path.clone());
            if let Some(path) = path {
                if !self.large_views.contains_key(&path) {
                    if let Some(root) = self.repo_root.clone() {
                        self.ensure_large_text_view(&path, &root, cx);
                    }
                }
                if let Some(state) = self.large_views.get(&path) {
                    let body = super::large_text_view::render_large_text(
                        &path, state, &colors, window, cx,
                    );
                    return div()
                        .track_focus(&self.focus)
                        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _window, cx| {
                            this.handle_large_text_key(ev, cx);
                        }))
                        .flex()
                        .flex_col()
                        .size_full()
                        .bg(colors.editor_bg)
                        .child(bar)
                        .child(body)
                        .when_some(breadcrumb, |d, b| d.child(b));
                }
            }
        }

        // 图片 Tab：工具栏（信息 + 缩放）+ 棋盘格透明底 + 图片元素。
        // 会话恢复的图片 Tab 没有视图状态，在这里按仓库根补建。
        if self.active_is_image() {
            let path = self.tabs.active_tab().map(|t| t.path.clone());
            if let Some(path) = path {
                if !self.image_views.contains_key(&path) {
                    if let Some(root) = self.repo_root.clone() {
                        if let Some(state) =
                            super::image_view::ImageTabState::load(root.join(&path))
                        {
                            self.image_views.insert(path.clone(), state);
                            self.maybe_start_heif_decode(&path, cx);
                        }
                    }
                }
                if let Some(state) = self.image_views.get(&path) {
                    let heif_fallback = if state.is_heif() {
                        #[cfg(target_os = "macos")]
                        {
                            matches!(state.heif, super::image_view::HeifDecodeState::Failed).then(
                                || {
                                    (
                                        state.abs_path.clone(),
                                        super::preview_fallback::classify_heif_failure(
                                            state.byte_len,
                                            super::image_view::MAX_HEIF_FILE_BYTES,
                                            true,
                                        ),
                                        Some(state.info_label()),
                                    )
                                },
                            )
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            Some((
                                state.abs_path.clone(),
                                super::preview_fallback::classify_heif_failure(
                                    state.byte_len,
                                    super::image_view::MAX_HEIF_FILE_BYTES,
                                    false,
                                ),
                                Some(state.info_label()),
                            ))
                        }
                    } else {
                        None
                    };
                    if let Some((abs_path, reason, detail)) = heif_fallback {
                        let body = super::preview_fallback::render_preview_fallback(
                            "image-heif-fallback",
                            abs_path,
                            reason,
                            detail,
                            &colors,
                            window,
                            cx,
                        );
                        return div()
                            .flex()
                            .flex_col()
                            .size_full()
                            .bg(colors.editor_bg)
                            .child(bar)
                            .child(body)
                            .when_some(breadcrumb, |d, b| d.child(b));
                    }
                    use super::image_view::ZoomMode;
                    let zoom = state.zoom;
                    let zoom_button =
                        |id: &'static str,
                         label: String,
                         selected: bool,
                         action: ZoomMode,
                         cx: &mut Context<Self>| {
                            div()
                                .id(id)
                                .px_2()
                                .py_1()
                                .rounded(px(crate::ui_kit::theme::RADIUS_SM))
                                .cursor_pointer()
                                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                                .bg(if selected {
                                    colors.surface_active
                                } else {
                                    colors.sidebar_bg
                                })
                                .text_color(if selected {
                                    colors.text
                                } else {
                                    colors.text_muted
                                })
                                .hover(|style| {
                                    style.bg(colors.surface_hover).text_color(colors.text)
                                })
                                .child(label)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_image_zoom(action, cx);
                                }))
                        };
                    let toolbar = div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .w_full()
                        .px_3()
                        .py_1()
                        .bg(colors.chrome_bg)
                        .border_b_1()
                        .border_color(colors.border)
                        .child(
                            div()
                                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                                .text_color(colors.text_muted)
                                .child(state.info_label()),
                        )
                        .child(div().flex_1())
                        .child(zoom_button(
                            "img-zoom-fit",
                            tr("Fit", "适配").to_string(),
                            zoom == ZoomMode::Fit,
                            ZoomMode::Fit,
                            cx,
                        ))
                        .child(zoom_button(
                            "img-zoom-actual",
                            "100%".to_string(),
                            zoom == ZoomMode::Actual,
                            ZoomMode::Actual,
                            cx,
                        ))
                        .child(zoom_button(
                            "img-zoom-out",
                            "−".to_string(),
                            false,
                            zoom.zoom_out(),
                            cx,
                        ))
                        .child(
                            div()
                                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                                .text_color(colors.text_muted)
                                .child(zoom.label()),
                        )
                        .child(zoom_button(
                            "img-zoom-in",
                            "+".to_string(),
                            false,
                            zoom.zoom_in(),
                            cx,
                        ));
                    let viewport = match zoom {
                        ZoomMode::Fit => div()
                            .id("image-viewport")
                            .relative()
                            .flex()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .items_center()
                            .justify_center()
                            .overflow_hidden()
                            .child(super::image_view::checkerboard(&colors))
                            .child(super::image_view::image_element(
                                state,
                                &colors,
                                Some(cx.weak_entity()),
                            ))
                            .into_any_element(),
                        _ => div()
                            .id("image-viewport")
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .overflow_scroll()
                            .restrict_scroll_to_axis()
                            .track_scroll(&state.scroll)
                            .child(super::image_view::checkerboard(&colors))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .min_w_full()
                                    .min_h_full()
                                    .p_4()
                                    .child(super::image_view::image_element(
                                        state,
                                        &colors,
                                        Some(cx.weak_entity()),
                                    )),
                            )
                            .into_any_element(),
                    };
                    return div()
                        .flex()
                        .flex_col()
                        .size_full()
                        .bg(colors.editor_bg)
                        .child(bar)
                        .child(toolbar)
                        .child(viewport)
                        .when_some(breadcrumb, |d, b| d.child(b));
                }
            }
        }

        // 归档 Tab：摘要卡 + 条目列表 + 文本预览。
        // 会话恢复的归档 Tab 没有视图状态，在这里按仓库根补建。
        if self.active_is_archive() {
            let path = self.tabs.active_tab().map(|t| t.path.clone());
            if let Some(path) = path {
                if !self.archive_views.contains_key(&path) {
                    if let (Some(root), Some(kind)) = (
                        self.repo_root.clone(),
                        flint_core::archive::archive_kind_for_path(&path),
                    ) {
                        if let Some(state) =
                            super::archive_view::ArchiveTabState::load(root.join(&path), kind)
                        {
                            self.archive_views.insert(path.clone(), state);
                        }
                    }
                }
                if let Some(state) = self.archive_views.get(&path) {
                    let body = super::archive_view::render_archive(state, &colors, window, cx);
                    return div()
                        .flex()
                        .flex_col()
                        .size_full()
                        .bg(colors.editor_bg)
                        .child(bar)
                        .child(body)
                        .when_some(breadcrumb, |d, b| d.child(b));
                }
            }
        }

        // 二进制 Tab：macOS 优先用 QuickLook 原生预览（QLPreviewView
        // 经 NativeView 嵌入）接管内置预览处理不了的格式；不可用时
        // 回落到统一「无法预览」兜底空状态（格式与大小 + 系统打开
        // 动作）。两种形态下方都保留原有十六进制预览，不因统一兜底
        // 丢掉可看内容。非 macOS 恒走兜底页，行为不变。
        if self.active_is_binary() {
            if let Some(path) = self.tabs.active_tab().map(|t| t.path.clone()) {
                // 先把卡片数据拷出，避免与 QuickLook 状态的可变借用冲突。
                let card_data = self.binary_views.get(&path).map(|card| {
                    (
                        card.format.label(),
                        card.byte_len,
                        card.hex_lines.clone(),
                        card.truncated,
                    )
                });
                if let Some((format_label, byte_len, hex_lines, truncated)) = card_data {
                    let abs_path = self
                        .repo_root
                        .as_ref()
                        .map(|root| root.join(&path))
                        .unwrap_or_else(|| PathBuf::from(&path));
                    let detail = format!(
                        "{} · {}",
                        format_label,
                        super::image_view::format_byte_size(byte_len)
                    );
                    let mono = theme::mono_font_family(cx);
                    let mut hex = div()
                        .id("binary-hex-preview")
                        .flex()
                        .flex_col()
                        .max_h(px(220.))
                        .overflow_y_scroll()
                        .border_t_1()
                        .border_color(colors.border_subtle)
                        .p_4()
                        .font_family(mono)
                        .text_size(px(theme::editor_font_size_sm()))
                        .text_color(colors.text_muted);
                    for line in &hex_lines {
                        hex = hex.child(div().child(line.clone()));
                    }
                    if truncated {
                        hex =
                            hex.child(div().child(tr("… (preview truncated)", "…（预览已截断）")));
                    }
                    let quicklook = super::quicklook_view::tab_element(
                        &mut self.quicklook_views,
                        &path,
                        &abs_path,
                        colors.editor_bg,
                        window,
                        cx,
                    );
                    let body = match quicklook {
                        Some(preview) => div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .child(preview)
                            .child(hex),
                        None => {
                            let fallback = super::preview_fallback::render_preview_fallback(
                                "binary-preview-fallback",
                                abs_path,
                                super::preview_fallback::PreviewFailureReason::Binary,
                                Some(detail),
                                &colors,
                                window,
                                cx,
                            );
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_h_0()
                                .child(fallback)
                                .child(hex)
                        }
                    };
                    return div()
                        .flex()
                        .flex_col()
                        .size_full()
                        .bg(colors.editor_bg)
                        .child(bar)
                        .child(body)
                        .when_some(breadcrumb, |d, b| d.child(b));
                }
            }
        }

        // 当前 Tab 的编辑器。惰性 Tab 在 `pending_materialize` 被消费前
        // 还没有实体，此时画一个轻量的「正在加载」占位而不是空白——
        // 空白会让用户以为文件是空的。
        let active_editor = self.tabs.active_tab().and_then(|t| t.editor.clone());

        let body = match active_editor {
            Some(editor) => {
                // `Cmd+Click`（其它平台 `Ctrl+Click`）跳转到定义。
                //
                // 外层包一个 `on_mouse_down`：编辑器自己先消费左键并把光标
                // 移到点击处，然后事件冒泡到这一层；此时读 `cursor_position`
                // 拿到的就是「点中的那个字符」，不必自己做坐标→字符的反解，
                // 也就不用依赖 `Editor` 内部的布局细节（决策 §10 假设 4）。
                let editor_el = div()
                    .relative()
                    .overflow_hidden()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                            // 主修饰键：macOS 是 Cmd（`platform` 位），
                            // 其它平台是 Ctrl。只认主修饰键，不带 Shift/Alt，
                            // 避免与「Shift+点击扩选」等既有交互抢事件。
                            let primary = if cfg!(target_os = "macos") {
                                ev.modifiers.platform
                            } else {
                                ev.modifiers.control
                            };
                            if primary && !ev.modifiers.shift && !ev.modifiers.alt {
                                // hover 已命中定义且编辑器已走
                                // `show_document` 路由时，按符号跳转
                                // 事件已经发出且光标没有移动；这里再
                                // 跳一次会重复（或按旧光标跳错）。
                                if this.hover_routed.get() {
                                    this.hover_routed.set(false);
                                    *this.hover_stash.borrow_mut() = None;
                                    return;
                                }
                                // hover 查询已命中但编辑器尚未生效
                                // （下划线异步到达前就点击）：编辑器
                                // 没路由，光标已移到点击处，按命中
                                // 符号补跳，与路由路径结果一致。
                                if let Some(target) = this.hover_stash.borrow_mut().take() {
                                    cx.emit(TabHostEvent::GotoDefinitionSymbol {
                                        symbol: target.symbol,
                                        path: target.path,
                                    });
                                    return;
                                }
                                // 未命中（无下划线）：走光标路径，
                                // 「未找到定义」提示也由此产生。
                                cx.emit(TabHostEvent::GotoDefinitionAtCursor);
                            }
                        }),
                    )
                    .child(Editor::new(&editor).size_full());
                // Blame 标注栏（Android Studio Annotate 形态）：编辑器
                // 左侧固定列，`uniform_list` 虚拟化渲染，每行与编辑器
                // 同行高；组首行显示「作者 · 相对时间」，同提交后续行
                // 留空靠年龄着色底连成块，悬停 Tooltip 看提交摘要，
                // 点击跳提交详情，右键可关闭。滚动与编辑器同步：
                // render 时把列表偏移设为编辑器 scroll_y（编辑器滚动
                // 经 observe 通知宿主重渲染），不做行尾浮层注释——
                // 浮层用上一帧几何定位，滑动时必然跟不上。
                let source_el = if self.blame_visible {
                    let colors = theme::colors(cx);
                    // 与编辑器滚动对齐。编辑器顶部内边距 2px 由标注栏
                    // 容器 pt 补齐，首行与编辑器首行同高。
                    // scroll_y_f64 为 <= 0 的偏移，与列表 offset 同号。
                    let scroll_y = editor.read(cx).scroll_y_f64() as f32;
                    self.blame_scroll
                        .0
                        .borrow()
                        .base_handle
                        .set_offset(Point::new(px(0.), px(scroll_y)));
                    let gutter_now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0);
                    let gutter_width = blame_gutter_width(
                        &self.blame_lines,
                        gutter_now,
                        crate::ui_kit::theme::editor_font_size_sm(),
                    );
                    let wheel_editor = editor.clone();
                    let gutter = if self.blame_lines.is_empty() {
                        div()
                            .id("blame-gutter-column")
                            .flex()
                            .flex_col()
                            .w(px(gutter_width))
                            .h_full()
                            .flex_shrink_0()
                            .bg(colors.gutter_bg)
                            .border_r_1()
                            .border_color(colors.border)
                            .p_1()
                            .text_size(px(crate::ui_kit::theme::editor_font_size_sm()))
                            .text_color(colors.text_muted)
                            .child(tr("No blame data for this file", "该文件没有 blame 数据"))
                            .context_menu(blame_gutter_context_menu(cx.weak_entity()))
                    } else {
                        div()
                            .id("blame-gutter-column")
                            .w(px(gutter_width))
                            .h_full()
                            .flex_shrink_0()
                            .bg(colors.gutter_bg)
                            .border_r_1()
                            .border_color(colors.border)
                            .pt(px(2.))
                            // 标注栏上滚轮转发给编辑器（与 AS 一致：
                            // 在标注栏滚动即滚动代码），列表自身偏移
                            // 随后在 render 里被同步值覆盖，不会漂移。
                            .on_scroll(cx.listener(move |_, ev: &ScrollEvent, _, cx| {
                                let delta = ev
                                    .delta
                                    .pixel_delta(px(crate::ui_kit::theme::editor_line_height()))
                                    .y;
                                let current = wheel_editor.read(cx).scroll_y_f64();
                                wheel_editor.update(cx, |state, cx| {
                                    // scroll_y <= 0：向下滚 delta 为负，
                                    // 直接相加并钳到 <= 0。
                                    state.set_scroll_y_f64(
                                        (current + f64::from(delta)).min(0.0),
                                        cx,
                                    );
                                });
                                cx.notify();
                            }))
                            .context_menu(blame_gutter_context_menu(cx.weak_entity()))
                            .child(
                                uniform_list(
                                    "blame-gutter",
                                    self.blame_lines.len(),
                                    cx.processor(
                                        |this, range: std::ops::Range<usize>, _window, cx| {
                                            let colors = theme::colors(cx);
                                            let mono = theme::mono_font_family(cx);
                                            let metas = blame_row_metas(&this.blame_lines);
                                            let now = std::time::SystemTime::now()
                                                .duration_since(std::time::UNIX_EPOCH)
                                                .map(|d| d.as_secs() as i64)
                                                .unwrap_or(0);
                                            let cursor_line = this
                                                .tabs
                                                .active_tab()
                                                .and_then(|tab| tab.editor.as_ref())
                                                .map(|editor| {
                                                    editor.read(cx).cursor_position().line as usize
                                                });
                                            let mut out = Vec::with_capacity(range.len());
                                            for idx in range {
                                                let Some(line) = this.blame_lines.get(idx) else {
                                                    continue;
                                                };
                                                let meta = metas[idx];
                                                let is_cursor = cursor_line == Some(idx);
                                                // 年龄着色：选中色按新旧调 alpha
                                                // 压在 gutter 底上；光标行整行
                                                // 用选中底色标出当前归属。
                                                let mut bg = colors.selection_bg;
                                                bg.a = if is_cursor {
                                                    1.0
                                                } else {
                                                    blame_age_alpha(
                                                        line.timestamp,
                                                        now,
                                                        meta.is_local,
                                                    )
                                                };
                                                let label = blame_gutter_label(line, meta, now);
                                                let tooltip = blame_tooltip(line, now);
                                                let oid = line.oid.clone();
                                                let clickable = !meta.is_local;
                                                let row = div()
                                                    .id(ElementId::Name(SharedString::from(
                                                        format!("blame-row-{idx}"),
                                                    )))
                                                    .w_full()
                                                    .h(px(
                                                        crate::ui_kit::theme::editor_line_height(),
                                                    ))
                                                    .px(px(6.))
                                                    .flex()
                                                    .items_center()
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .bg(bg)
                                                    .border_t_1()
                                                    .border_color(
                                                        if meta.is_group_start && idx > 0 {
                                                            colors.border_subtle
                                                        } else {
                                                            transparent_black()
                                                        },
                                                    )
                                                    .font_family(mono)
                                                    .text_size(px(
                                                        crate::ui_kit::theme::editor_font_size_sm(),
                                                    ))
                                                    .text_color(if is_cursor || meta.is_local {
                                                        colors.text
                                                    } else {
                                                        colors.text_secondary
                                                    })
                                                    .hover(|style| style.bg(colors.surface_hover))
                                                    .when(clickable, |d| d.cursor_pointer())
                                                    .child(SharedString::from(label))
                                                    .on_click(cx.listener(move |_, _, _, cx| {
                                                        if clickable {
                                                            cx.emit(TabHostEvent::BlameCommit(
                                                                oid.clone(),
                                                            ));
                                                        }
                                                    }));
                                                out.push(attach_tooltip(row, tooltip));
                                            }
                                            out
                                        },
                                    ),
                                )
                                .track_scroll(&self.blame_scroll)
                                .size_full(),
                            )
                    };
                    div()
                        .flex()
                        .flex_row()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(gutter)
                        .child(editor_el)
                        .into_any_element()
                } else {
                    div()
                        .flex()
                        .flex_row()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(editor_el)
                        .into_any_element()
                };
                // Markdown 三模式组装。预览文本取编辑器当前值：
                // `InputEvent::Change` 已 `cx.notify()` 本宿主，
                // Split 下编辑即重渲染预览，无需额外订阅。
                // 非 Markdown 文件恒为 Source，路径与改动前一致。
                let mode = if self.active_is_markdown() {
                    self.markdown_mode()
                } else {
                    super::markdown_preview::MdMode::Source
                };
                match mode {
                    super::markdown_preview::MdMode::Source => source_el,
                    super::markdown_preview::MdMode::Preview
                    | super::markdown_preview::MdMode::Split => {
                        let text = editor.read(cx).value().to_string();
                        // 本地图片相对路径以 Markdown 文件所在目录为基准。
                        let base_dir = match (&self.repo_root, self.tabs.active_tab()) {
                            (Some(root), Some(tab)) => {
                                root.join(&tab.path).parent().map(|p| p.to_path_buf())
                            }
                            _ => None,
                        };
                        // 点击回调本身已在窗口更新中并拿到 `&mut Window`，
                        // 直接弱引用更新宿主即可；再走 WindowHandle /
                        // update_in 会因重入窗口更新被拒。
                        let weak = cx.weak_entity();
                        let on_link: super::markdown_preview::LinkHandler =
                            std::rc::Rc::new(move |url, window, cx| {
                                let _ = weak.update(cx, |host, cx| {
                                    host.open_markdown_link(&url, window, cx);
                                });
                            });
                        let notify_weak = cx.weak_entity();
                        let on_notify: super::markdown_preview::NotifyHandler =
                            std::rc::Rc::new(move |_, cx| {
                                let _ = notify_weak.update(cx, |_, cx| cx.notify());
                            });
                        let preview = super::markdown_preview::render_preview(
                            &text,
                            &colors,
                            theme::mono_font_family(cx),
                            &self.md_scroll,
                            base_dir.as_deref(),
                            self.repo_root.as_deref(),
                            Some(&on_link),
                            &self.md_selection,
                            &on_notify,
                        );
                        if mode == super::markdown_preview::MdMode::Preview {
                            div()
                                .flex()
                                .flex_row()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .child(preview)
                                .into_any_element()
                        } else {
                            // 分屏：源码列按 `md_split_ratio` 占宽，预览列
                            // 吃剩余；分隔条可拖拽。拖拽的 move/up 挂在
                            // 容器上而不是 5px 热区上——指针拖出热区后
                            // 热区就收不到 move，分隔条会跟丢。
                            let geometry = self.md_split_geometry.clone();
                            div()
                                .flex()
                                .flex_row()
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .when(self.md_split_dragging, |d| d.cursor_ew_resize())
                                .on_children_prepainted(move |bounds, _, _| {
                                    geometry.store_children(&bounds);
                                })
                                .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                                    if !this.md_split_dragging {
                                        return;
                                    }
                                    // 左键已松开但 up 落在容器外：结束拖拽，
                                    // 否则下一次普通移动会继续改比例。
                                    if ev.pressed_button != Some(MouseButton::Left) {
                                        this.md_split_dragging = false;
                                        cx.notify();
                                        return;
                                    }
                                    let Some((left, width)) = this.md_split_geometry.load() else {
                                        return;
                                    };
                                    if let Some(ratio) = ratio_at_pointer(
                                        f32::from(ev.position.x),
                                        left,
                                        width,
                                        MD_SPLIT_RATIO_MIN,
                                        MD_SPLIT_RATIO_MAX,
                                    ) {
                                        if (ratio - this.md_split_ratio).abs() > f32::EPSILON {
                                            this.md_split_ratio = ratio;
                                            cx.notify();
                                        }
                                    }
                                }))
                                .on_mouse_up(
                                    MouseButton::Left,
                                    cx.listener(|this, _: &MouseUpEvent, _, cx| {
                                        if this.md_split_dragging {
                                            this.md_split_dragging = false;
                                            cx.notify();
                                        }
                                    }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .w(relative(self.md_split_ratio))
                                        .min_w_0()
                                        .min_h_0()
                                        .flex_shrink_0()
                                        .child(source_el),
                                )
                                .child(
                                    split_divider(
                                        "md-split-divider",
                                        &colors,
                                        self.md_split_dragging,
                                    )
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.md_split_dragging = true;
                                            cx.notify();
                                        }),
                                    ),
                                )
                                .child(preview)
                                .into_any_element()
                        }
                    }
                }
            }
            None => {
                let hint = if self.pending_materialize.is_some() {
                    tr("Loading…", "正在加载…")
                } else {
                    tr("Could not load file contents", "无法加载文件内容")
                };
                empty_state(FlintIconName::FileText, hint, "", &colors).into_any_element()
            }
        };

        div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .size_full()
            .bg(colors.editor_bg)
            .child(bar)
            .child(body)
            .when_some(breadcrumb, |d, b| d.child(b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_range_at_finds_word_and_word_tail() {
        let text = "let needle = needle + 1;";
        assert_eq!(word_range_at(text, 5), Some(4..10));
        // 光标在词尾（紧跟单词之后）取左侧单词。
        assert_eq!(word_range_at(text, 10), Some(4..10));
        assert_eq!(word_range_at(text, 0), Some(0..3));
        // 空白、标点与空文本不在单词上。
        assert_eq!(word_range_at(text, 11), None);
        assert_eq!(word_range_at("", 0), None);
        // 下划线与数字是词字符；Unicode 字母同样。
        assert_eq!(word_range_at("a_b2 c", 2), Some(0..4));
        assert_eq!(word_range_at("名字 变量", 3), Some(0..6));
    }

    #[test]
    fn next_occurrence_advances_wraps_and_skips_selected() {
        let text = "foo bar foo baz foo";
        assert_eq!(
            next_occurrence_range(text, "foo", std::slice::from_ref(&(0..3)), 3),
            Some(8..11)
        );
        assert_eq!(
            next_occurrence_range(text, "foo", &[0..3, 8..11], 11),
            Some(16..19)
        );
        // 末尾之后回绕到文首第一个未选位置。
        assert_eq!(
            next_occurrence_range(text, "foo", &[8..11, 16..19], 19),
            Some(0..3)
        );
        // 全部已选则无下一个。
        assert_eq!(
            next_occurrence_range(text, "foo", &[0..3, 8..11, 16..19], 19),
            None
        );
        // 与既有选区部分重叠的命中跳过，避免组件层合并吞光标。
        assert_eq!(
            next_occurrence_range("aaa", "aa", std::slice::from_ref(&(0..2)), 2),
            None
        );
        assert_eq!(next_occurrence_range(text, "", &[], 0), None);
    }

    #[test]
    fn editor_eviction_keeps_active_dirty_and_scratch() {
        // (已建实体, 脏, 草稿)：10 个实体、上限 6，激活下标 5。
        let mut tabs = vec![(true, false, false); 10];
        tabs[0].1 = true; // 脏，保留
        tabs[9].2 = true; // 草稿，保留
        let victims = editor_eviction_candidates(&tabs, 5, 6);
        assert_eq!(victims.len(), 4);
        assert!(!victims.contains(&0) && !victims.contains(&9) && !victims.contains(&5));
        // 距离激活最远的先淘汰。
        assert_eq!(victims[0], 1);
        // 未超上限不淘汰。
        assert!(editor_eviction_candidates(&tabs[..6], 0, 6).is_empty());
    }

    #[test]
    fn tab_overflow_state_reports_hidden_sides() {
        // 未溢出：两侧都无箭头。
        assert_eq!(tab_overflow_state(0.0, 0.0), (false, false));
        // 溢出且在最左：只有右箭头。
        assert_eq!(tab_overflow_state(0.0, 300.0), (false, true));
        // 滚到中间：两侧都有。
        assert_eq!(tab_overflow_state(-150.0, 300.0), (true, true));
        // 滚到尽头：只有左箭头（1px 容差内不闪烁）。
        assert_eq!(tab_overflow_state(-300.0, 300.0), (true, false));
        assert_eq!(tab_overflow_state(-299.5, 300.0), (true, false));
    }

    #[test]
    fn close_active_targets_diff_before_file_tabs() {
        // 显示 Diff 页时 Cmd/Ctrl+W 关 Diff，不误关文件 Tab。
        assert_eq!(close_active_target(true, 2, 3), CloseActiveTarget::Diff);
        assert_eq!(close_active_target(false, 2, 3), CloseActiveTarget::File(2));
        assert_eq!(close_active_target(false, 0, 0), CloseActiveTarget::None);
        // 无文件 Tab 但 Diff 已打开时仍可关 Diff 回空状态。
        assert_eq!(close_active_target(true, 0, 0), CloseActiveTarget::Diff);
    }

    #[test]
    fn tab_close_set_is_descending_and_guarded() {
        // 降序：逐个关闭时下标不移位。
        assert_eq!(tab_close_set(TabCloseAction::Close, 2, 5), vec![2]);
        assert_eq!(
            tab_close_set(TabCloseAction::CloseOthers, 2, 5),
            vec![4, 3, 1, 0]
        );
        assert_eq!(
            tab_close_set(TabCloseAction::CloseToRight, 2, 5),
            vec![4, 3]
        );
        assert_eq!(
            tab_close_set(TabCloseAction::CloseAll, 2, 5),
            vec![4, 3, 2, 1, 0]
        );
        // 最右侧关闭右侧为空集；越界下标（菜单快照过期）不误关。
        assert!(tab_close_set(TabCloseAction::CloseToRight, 4, 5).is_empty());
        assert!(tab_close_set(TabCloseAction::CloseAll, 5, 5).is_empty());
        assert!(tab_close_set(TabCloseAction::Close, 0, 0).is_empty());
    }

    #[test]
    fn focus_target_falls_back_to_host_for_non_editable_content() {
        // 可编辑内容回编辑器。
        assert_eq!(focus_target(false, true, false), FocusTarget::Editor);
        // Markdown Preview 即使有编辑器实体也不渲染它，焦点回本体，
        // 否则关闭 Tab 落到预览页后全局快捷键失效。
        assert_eq!(focus_target(false, true, true), FocusTarget::Host);
        // 图片 / 二进制 / 归档 / 惰性占位无编辑器。
        assert_eq!(focus_target(false, false, false), FocusTarget::Host);
        // Diff 页回本体（其内嵌编辑区由用户点击进入）。
        assert_eq!(focus_target(true, true, false), FocusTarget::Host);
    }

    #[test]
    fn tab_scroll_target_steps_and_clamps() {
        // 向右看：偏移变负，按视口 80% 步进。
        assert_eq!(tab_scroll_target(0.0, 500.0, 400.0, 1.0), -320.0);
        // 步进不越过尽头。
        assert_eq!(tab_scroll_target(-400.0, 500.0, 400.0, 1.0), -500.0);
        // 向左看回到 0 为止。
        assert_eq!(tab_scroll_target(-100.0, 500.0, 400.0, -1.0), 0.0);
        // 窄视口有最小步进。
        assert_eq!(tab_scroll_target(0.0, 500.0, 50.0, 1.0), -80.0);
    }

    fn blame_line(oid: &str, lineno: usize) -> flint_core::git::blame::BlameLine {
        flint_core::git::blame::BlameLine {
            lineno,
            oid: oid.to_string(),
            short_oid: oid.chars().take(7).collect(),
            author: "A".into(),
            timestamp: 0,
            summary: String::new(),
        }
    }

    #[test]
    fn blame_groups_consecutive_same_oid_and_marks_local() {
        let lines = vec![
            blame_line("aaaaaaa1", 1),
            blame_line("aaaaaaa1", 2),
            blame_line("bbbbbbb2", 3),
            blame_line("0000000000000000000000000000000000000000", 4),
            blame_line("0000000000000000000000000000000000000000", 5),
        ];
        let metas = blame_row_metas(&lines);
        assert_eq!(
            metas.iter().map(|m| m.is_group_start).collect::<Vec<_>>(),
            vec![true, false, true, true, false]
        );
        assert_eq!(
            metas.iter().map(|m| m.group_index).collect::<Vec<_>>(),
            vec![0, 0, 1, 2, 2]
        );
        assert!(!metas[0].is_local && metas[3].is_local && metas[4].is_local);
    }

    #[test]
    fn relative_time_label_buckets() {
        // 默认语言 English（并行测试不依赖当前语言的约定见 i18n 测试）。
        let now = 1_800_000_000;
        assert_eq!(relative_time_label(now, now), "just now");
        assert_eq!(relative_time_label(now + 3600, now), "just now");
        assert_eq!(relative_time_label(now - 60, now), "1 minute ago");
        assert_eq!(relative_time_label(now - 5 * 60, now), "5 minutes ago");
        assert_eq!(relative_time_label(now - 3_600, now), "1 hour ago");
        assert_eq!(relative_time_label(now - 3 * 86_400, now), "3 days ago");
        assert_eq!(relative_time_label(now - 14 * 86_400, now), "2 weeks ago");
        assert_eq!(relative_time_label(now - 60 * 86_400, now), "2 months ago");
        assert_eq!(relative_time_label(now - 730 * 86_400, now), "2 years ago");
    }

    #[test]
    fn blame_gutter_label_group_start_only() {
        let now = 1_800_000_000;
        let mut line = blame_line("aaaaaaa1", 1);
        line.author = "Alice".to_string();
        line.timestamp = now - 2 * 86_400;
        let start = BlameRowMeta {
            is_group_start: true,
            group_index: 0,
            is_local: false,
        };
        assert_eq!(
            blame_gutter_label(&line, start, now),
            "Alice \u{00b7} 2 days ago"
        );
        // 同提交后续行留空，靠底色连块。
        let cont = BlameRowMeta {
            is_group_start: false,
            ..start
        };
        assert_eq!(blame_gutter_label(&line, cont, now), "");
        // 未提交组首行显示 Local 标记。
        let local = blame_line("0000000000000000000000000000000000000000", 2);
        let local_meta = BlameRowMeta {
            is_group_start: true,
            group_index: 1,
            is_local: true,
        };
        assert_eq!(
            blame_gutter_label(&local, local_meta, now),
            "Local \u{00b7} uncommitted"
        );
    }

    #[test]
    fn blame_gutter_width_tightens_to_longest_label() {
        let now = 1_800_000_000;
        // 空数据走下限，不留固定宽空白。
        assert_eq!(blame_gutter_width(&[], now, 12.0), 96.0);
        let mut line = blame_line("aaaaaaa1", 1);
        line.author = "Alice".to_string();
        line.timestamp = now - 2 * 86_400;
        // "Alice \u{00b7} 2 days ago" 18 个 ASCII 字符：
        // 18 * 12 * 0.60 + 12 \u{2248} 142，明显窄于旧固定 190。
        let w = blame_gutter_width(&[line.clone()], now, 12.0);
        assert!((140.0..150.0).contains(&w), "width {w}");
        // 长作者名钳到上限截断，不无限撑宽。
        line.author = "A".repeat(60);
        assert_eq!(blame_gutter_width(&[line], now, 12.0), 164.0);
    }

    #[test]
    fn blame_age_alpha_newer_is_stronger() {
        let now = 1_800_000_000;
        assert!(blame_age_alpha(now, now, false) > blame_age_alpha(now - 40 * 86_400, now, false));
        assert!(
            blame_age_alpha(now - 40 * 86_400, now, false)
                > blame_age_alpha(now - 400 * 86_400, now, false)
        );
        // 未提交最浓；未来时间按最新处理不 panic。
        assert_eq!(blame_age_alpha(now, now, true), 0.85);
        assert_eq!(blame_age_alpha(now + 86_400, now, false), 0.55);
    }

    #[test]
    fn blame_tooltip_carries_summary_and_short_oid() {
        let now = 1_800_000_000;
        let mut line = blame_line("aaaaaaa1", 1);
        line.author = "Alice".to_string();
        line.timestamp = now - 2 * 86_400;
        line.summary = "fix parser".to_string();
        assert_eq!(
            blame_tooltip(&line, now),
            "fix parser\naaaaaaa \u{00b7} Alice \u{00b7} 2 days ago"
        );
        let local = blame_line("0000000000000000000000000000000000000000", 2);
        assert_eq!(blame_tooltip(&local, now), "Uncommitted changes");
    }

    // ---- 惰性 Tab（会话恢复惰性化与位置保真）----
    //
    // 这一组测的是「惰性化不掉功能、不掉位置」这条契约。
    // 需要构造 `Tab` 的用例都不碰 `EditorState`（那要 GPUI 窗口上下文），
    // 因此把 `editor` 留成 `None` —— 这恰好就是惰性 Tab 的真实形态。

    /// 造一个惰性 `Tab`，只填判定逻辑需要的字段。
    fn lazy_tab(path: &str, snapshot: TabSnapshot) -> crate::state::Tab {
        crate::state::Tab {
            path: path.to_string(),
            display: path.rsplit('/').next().unwrap_or(path).to_string(),
            editor: None,
            saved_fingerprint: TextFingerprint::empty(),
            dirty: false,
            large_file: false,
            encoding: String::new(),
            line_ending: "LF",
            encoding_choice: EncodingChoice::Utf8,
            line_ending_kind: LineEnding::Lf,
            has_bom: false,
            guard: flint_core::text::encoding::LargeFileGuard {
                large_file_mode: false,
                has_overlong_line: false,
                byte_len: 0,
                longest_line_bytes: 0,
            },
            lazy: Some(LazyTabMeta {
                scratch: is_scratch_path(path),
                snapshot,
            }),
        }
    }

    fn snap(path: &str, line: usize, col: usize, scroll: f32, dirty: bool) -> TabSnapshot {
        TabSnapshot {
            path: path.to_string(),
            cursor_line: line,
            cursor_col: col,
            scroll_top: scroll,
            is_dirty: dirty,
        }
    }

    /// 惰性 Tab 的保存指纹为空文本、`editor` 是 `None`。
    /// `is_dirty` 必须采信快照而不是「空串 != 空串」，否则恢复出来的
    /// 每个 Tab 都会被标成干净的，退出时草稿就不写了。
    #[test]
    fn lazy_tab_dirty_state_comes_from_snapshot() {
        let dirty = lazy_tab("src/a.rs", snap("src/a.rs", 3, 2, 0.0, true));
        let clean = lazy_tab("src/b.rs", snap("src/b.rs", 1, 1, 0.0, false));

        // `is_dirty` 需要 `&App`，这里直接验它依赖的那个字段，
        // 避免为纯逻辑测试构造 GPUI 上下文。
        assert!(dirty.lazy.as_ref().unwrap().snapshot.is_dirty);
        assert!(!clean.lazy.as_ref().unwrap().snapshot.is_dirty);
        assert!(dirty.editor.is_none(), "惰性 Tab 不应持有编辑器");
        assert!(clean.editor.is_none());
    }

    /// 惰性 Tab 不参与脏草稿采样（`maybe_flush_debounced_drafts` 里
    /// 过滤掉了没有 editor 的 Tab），因此它的草稿不会被空内容覆盖。
    /// 这条断言防的是「过滤器被删掉」这类回归。
    #[test]
    fn lazy_tab_has_no_buffer_to_flush() {
        let tab = lazy_tab("src/a.rs", snap("src/a.rs", 1, 1, 0.0, true));
        assert!(
            tab.editor_entity().is_none(),
            "没有编辑器就没有可落盘的内存缓冲"
        );
        // 但它自己的快照必须完整可用——退出时要原样写回。
        let meta = tab.lazy.as_ref().expect("惰性 Tab 必须带占位元数据");
        assert_eq!(meta.snapshot.path, "src/a.rs");
    }

    /// 惰性恢复位置保真的核心断言：未激活 Tab 的光标与滚动位置
    /// 在「恢复 → 从不点开 → 退出」这个往返里必须逐字节不变。
    #[test]
    fn lazy_snapshot_preserves_cursor_and_scroll_verbatim() {
        let original = snap("src/deep/nested.rs", 417, 23, 1337.5, true);
        let tab = lazy_tab("src/deep/nested.rs", original.clone());
        let carried = tab.lazy.as_ref().unwrap().snapshot.clone();

        assert_eq!(carried, original, "占位快照必须与恢复时那份完全一致");
        assert_eq!(carried.cursor_line, 417);
        assert_eq!(carried.cursor_col, 23);
        assert_eq!(carried.scroll_top, 1337.5);
    }

    /// scratch 缓冲没有磁盘文件，惰性占位必须记住这一点，
    /// 否则 materialize 时会去 `fs::read("scratch:1")` 然后静默失败。
    #[test]
    fn lazy_meta_marks_scratch_buffers() {
        let scratch = lazy_tab(
            "scratch:untitled-1",
            snap("scratch:untitled-1", 1, 1, 0.0, true),
        );
        let file = lazy_tab("src/main.rs", snap("src/main.rs", 1, 1, 0.0, false));

        assert!(scratch.lazy.as_ref().unwrap().scratch);
        assert!(!file.lazy.as_ref().unwrap().scratch);
    }

    /// 一个 Host 里混放惰性 Tab 与实体 Tab 时，两个计数器必须互补。
    #[test]
    fn materialized_and_lazy_counts_are_complementary() {
        let mut store = TabStore::new();
        store
            .tabs
            .push(lazy_tab("a.rs", snap("a.rs", 1, 1, 0.0, false)));
        store
            .tabs
            .push(lazy_tab("b.rs", snap("b.rs", 1, 1, 0.0, false)));

        let materialized = store.tabs.iter().filter(|t| t.editor.is_some()).count();
        let lazy = store.tabs.iter().filter(|t| t.editor.is_none()).count();
        assert_eq!(materialized + lazy, store.tabs.len());
        assert_eq!(lazy, 2, "这两个都是占位");
        assert_eq!(materialized, 0);
    }

    /// 关闭一个惰性 Tab 不应 panic（`close` 只动下标，不碰编辑器）。
    #[test]
    fn closing_lazy_tabs_keeps_active_index_sane() {
        let mut store = TabStore::new();
        store
            .tabs
            .push(lazy_tab("a.rs", snap("a.rs", 1, 1, 0.0, false)));
        store
            .tabs
            .push(lazy_tab("b.rs", snap("b.rs", 1, 1, 0.0, false)));
        store.active = 1;
        store.close(1);
        assert_eq!(store.tabs.len(), 1);
        assert_eq!(store.active, 0, "关掉末项后 active 应夹回最后一项");
    }

    #[test]
    fn reconcile_pending_schedules_lazy_active_tab_and_shifts_indices() {
        // 关掉已实体化的 active=0，接替的 Tab 0 是惰性 → 必须触发 materialize(0)。
        assert_eq!(reconcile_pending_after_close(None, 0, 0, true), Some(0));
        // 关掉正在等待 materialize 的下标 → 清除待办；若新 active 非惰性则保持 None。
        assert_eq!(reconcile_pending_after_close(Some(1), 1, 0, false), None);
        // 关掉更靠前的 Tab → 原 pending 下标前移一位。
        assert_eq!(reconcile_pending_after_close(Some(3), 1, 0, false), Some(2));
        // 关掉更靠后的 Tab → 原 pending 下标不变。
        assert_eq!(reconcile_pending_after_close(Some(1), 3, 0, false), Some(1));
    }

    #[test]
    fn new_host_has_no_tabs() {
        let store = TabStore::new();
        assert!(store.tabs.is_empty());
        assert!(store.active_tab().is_none());
    }

    #[test]
    fn find_locates_open_path() {
        // `TabStore::find` 不依赖 `EditorState`，可以直接测。
        let mut store = TabStore::new();
        let paths = store.open_paths();
        assert!(paths.is_empty());
        assert!(store.find("src/main.rs").is_none());

        // 模拟一个已记录的路径（通过 close 的边界验证索引逻辑）。
        store.close(0);
        assert_eq!(store.active, 0, "关闭空 Tab 列表不应 panic");
    }

    #[test]
    fn close_adjusts_active_index() {
        let mut store = TabStore::new();
        // 直接操作下标：close 的语义只依赖 len 与 active。
        store.active = 0;
        store.close(5); // 越界
        assert_eq!(store.active, 0);
    }

    #[test]
    fn convert_bytes_produces_target_encoding_and_preserves_line_ending() {
        let gbk = EncodingChoice::UserForced("gbk".to_string());
        let bytes = encode_with_choice("你好\nworld\n", &gbk, LineEnding::CrLf, false);
        let decoded = flint_core::text::encoding::detect_encoding(&bytes, Some("gbk"));
        assert_eq!(decoded.text, "你好\nworld\n");
        assert_eq!(decoded.line_ending, LineEnding::CrLf);
    }

    /// UTF-8 BOM 必须精确写出三字节前缀，否则 Excel / PowerShell 一类
    /// 依赖 BOM 的工具会把中文认成乱码。
    #[test]
    fn encode_with_utf8_bom_writes_exact_prefix() {
        let bytes = encode_with_choice("hi\n", &EncodingChoice::Utf8Bom, LineEnding::Lf, true);
        assert_eq!(&bytes[..3], &[0xEF, 0xBB, 0xBF], "UTF-8 BOM 前缀不对");
        assert_eq!(&bytes[3..], b"hi\n");
    }

    /// 无 BOM 的 UTF-8 不能凭空多出 BOM。
    #[test]
    fn encode_without_bom_has_no_prefix() {
        let bytes = encode_with_choice("hi\n", &EncodingChoice::Utf8, LineEnding::Lf, false);
        assert_eq!(bytes, b"hi\n");
    }

    /// UTF-16LE 必须走 BOM + 双字节编码，且换行符要还原成 CRLF。
    #[test]
    fn encode_utf16le_roundtrips_newlines() {
        let utf16 = EncodingChoice::UserForced("utf-16le".to_string());
        let bytes = encode_with_choice("a\nb\n", &utf16, LineEnding::CrLf, true);
        // BOM + 5 个 UTF-16 单元（a \r \n b \r \n 中的 \r\n 各占一单元）
        assert_eq!(&bytes[..2], &[0xFF, 0xFE], "UTF-16LE BOM 前缀不对");
        let decoded = flint_core::text::encoding::detect_encoding(&bytes, Some("utf-16le"));
        assert_eq!(decoded.text, "a\nb\n", "解码应还原为 LF 归一化文本");
        assert_eq!(decoded.line_ending, LineEnding::CrLf);
    }

    /// `scratch:` 前缀的判定必须与 `save_active` 里的短路条件一致：
    /// 两边不一致会让草稿 Tab 要么被误写进仓库根，要么保存失效。
    #[test]
    fn scratch_path_recognition_matches_save_guard() {
        assert!(is_scratch_path("scratch:untitled-1"));
        assert!(is_scratch_path("scratch:"));
        assert!(!is_scratch_path("src/main.rs"));
        assert!(!is_scratch_path("scratch"), "无冒号不是 scratch id");
    }

    // ---- 列偏移单位换算（字节 ↔ UTF-16）----

    /// 纯 ASCII 行两种口径相同，换算必须是恒等的。
    #[test]
    fn byte_to_utf16_is_identity_for_ascii() {
        let line = "let needle = 1;";
        for i in 0..=line.len() {
            assert_eq!(byte_col_to_utf16(line, i), i);
        }
    }

    /// 中文占 3 字节但只有 1 个 UTF-16 码元。
    ///
    /// 这条钉的是一个真实 Bug：内核搜索给字节偏移，编辑器要 UTF-16，
    /// 混用时含中文的行光标会固定落到词的后方。
    #[test]
    fn byte_to_utf16_handles_cjk() {
        let line = "中文 HELLO 结尾";
        // "中文 " = 3+3+1 = 7 字节 → 3 个 UTF-16 码元。
        assert_eq!(byte_col_to_utf16(line, 7), 3);
        assert_eq!(byte_col_to_utf16(line, 0), 0);
    }

    /// emoji 占 4 字节、2 个 UTF-16 码元（代理对）。
    #[test]
    fn byte_to_utf16_handles_surrogate_pairs() {
        let line = "😀x";
        assert_eq!(byte_col_to_utf16(line, 0), 0);
        assert_eq!(byte_col_to_utf16(line, 4), 2, "emoji 后应前进 2 个码元");
        assert_eq!(byte_col_to_utf16(line, 5), 3);
    }

    /// 落在字符中间或越界时向下取整到边界，不能 panic 也不能切片越界。
    #[test]
    fn byte_to_utf16_clamps_to_char_boundary() {
        let line = "中文";
        // 1 与 2 都落在 `中` 的中间（3 字节），应回退到 0。
        assert_eq!(byte_col_to_utf16(line, 1), 0);
        assert_eq!(byte_col_to_utf16(line, 2), 0);
        // 越界回退到整行长度。
        assert_eq!(byte_col_to_utf16(line, 999), 2);
    }

    #[test]
    fn utf16_to_byte_is_inverse_of_byte_to_utf16() {
        for line in ["let x = 1;", "中文 HELLO", "😀abc", "mixed 中文 😀 end"] {
            let mut checked = 0;
            for (byte_idx, _) in line.char_indices() {
                let u16_col = byte_col_to_utf16(line, byte_idx);
                assert_eq!(
                    utf16_col_to_byte(line, u16_col),
                    byte_idx,
                    "行 {line:?} 字节 {byte_idx} 往返失败"
                );
                checked += 1;
            }
            assert!(checked > 0);
        }
    }

    #[test]
    fn utf16_to_byte_past_end_returns_len() {
        let line = "abc";
        assert_eq!(utf16_col_to_byte(line, 999), 3);
    }

    #[test]
    fn resolve_utf16_column_does_not_double_convert_symbol_locations() {
        let text = "const 中文变量 = 1;\n";
        // "const " = 6 bytes, "中文" = 6 bytes -> UTF-8 byte col 12 corresponds to UTF-16 col 8.
        assert_eq!(resolve_utf16_column(text, 0, ColumnUnit::Utf8Byte(12)), 8);
        // SymbolLocation::col_utf16 is already 8: must remain 8, NOT be converted again.
        assert_eq!(resolve_utf16_column(text, 0, ColumnUnit::Utf16(8)), 8);
    }

    #[test]
    fn clamp_cursor_position_clamps_line_column_and_surrogate() {
        let text = "ab\n中文😀x";
        // 行越界钳末行，列越界钳行尾（中文 2 + emoji 2 + x 1 = 5）。
        let pos = clamp_cursor_position(text, 99, 99);
        assert_eq!((pos.line, pos.character), (1, 5));
        // 列落在 emoji 代理对中间（中文后第 3 个码元）吸附到字符起点 2。
        let pos = clamp_cursor_position(text, 1, 3);
        assert_eq!((pos.line, pos.character), (1, 2));
        // 空文本与尾随换行不越界。
        let pos = clamp_cursor_position("", 5, 5);
        assert_eq!((pos.line, pos.character), (0, 0));
        let pos = clamp_cursor_position("a\n", 1, 9);
        assert_eq!((pos.line, pos.character), (1, 0));
        // resolve 同样钳制：行越界按末行、代理对中间吸附。
        assert_eq!(resolve_utf16_column(text, 99, ColumnUnit::Utf16(3)), 2);
        assert_eq!(resolve_utf16_column(text, 99, ColumnUnit::Utf16(999)), 5);
    }

    #[test]
    fn convert_encoding_guard_blocks_diff_image_binary_and_scratch() {
        assert!(can_convert_encoding(true, false, false, false, false, false).is_err());
        assert!(can_convert_encoding(false, true, false, false, false, false).is_err());
        assert!(can_convert_encoding(false, false, true, false, false, false).is_err());
        assert!(can_convert_encoding(false, false, false, true, false, false).is_err());
        assert!(can_convert_encoding(false, false, false, false, true, false).is_err());
        assert!(can_convert_encoding(false, false, false, false, false, true).is_err());
        assert!(can_convert_encoding(false, false, false, false, false, false).is_ok());
    }

    #[test]
    fn next_tab_target_cycles_across_diff_and_file_tabs() {
        assert_eq!(next_tab_target(false, false, 0, 0, 1), None);
        assert_eq!(
            next_tab_target(false, false, 0, 3, 1),
            Some(TabStepTarget::File(1))
        );
        assert_eq!(
            next_tab_target(false, false, 0, 3, -1),
            Some(TabStepTarget::File(2))
        );
        assert_eq!(
            next_tab_target(true, true, 0, 2, 1),
            Some(TabStepTarget::File(0))
        );
        assert_eq!(
            next_tab_target(true, false, 1, 2, 1),
            Some(TabStepTarget::Diff)
        );
        assert_eq!(
            next_tab_target(true, true, 0, 2, -1),
            Some(TabStepTarget::File(1))
        );
    }

    #[test]
    fn welcome_recent_projects_excludes_current_dedupes_and_caps() {
        let recent = vec![
            "/work/current".to_string(),
            "/work/alpha".to_string(),
            "/work/alpha".to_string(),
            "".to_string(),
            "/work/beta".to_string(),
            "/work/gamma".to_string(),
        ];
        assert_eq!(
            welcome_recent_projects(&recent, Some("/work/current"), 2),
            vec!["/work/alpha".to_string(), "/work/beta".to_string()]
        );
        assert_eq!(welcome_recent_projects(&recent, None, 10).len(), 4);
    }

    #[test]
    fn welcome_recent_files_filters_scratch_and_caps() {
        let recent = vec![
            "scratch:draft".to_string(),
            "src/main.rs".to_string(),
            "".to_string(),
            "README.md".to_string(),
            "docs/a.md".to_string(),
        ];
        assert_eq!(
            welcome_recent_files(&recent, 2),
            vec!["src/main.rs".to_string(), "README.md".to_string()]
        );
    }

    #[test]
    fn welcome_logo_embeds_formal_app_icon_png() {
        // 嵌入的必须是正式图标 PNG 本体：签名正确且非空，
        // 防止资源路径漂移后静默换成占位图。
        assert!(WELCOME_LOGO_PNG.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert!(WELCOME_LOGO_PNG.len() > 1024);
        let logo = welcome_logo();
        assert_eq!(logo.format, ImageFormat::Png);
        assert_eq!(logo.bytes, WELCOME_LOGO_PNG);
        // 跨调用同一实例，资产缓存 ID 稳定。
        assert!(Arc::ptr_eq(&logo, &welcome_logo()));
    }

    #[test]
    fn kbd_labels_put_modifier_first() {
        assert_eq!(kbd_labels("Ctrl", &["P"]), vec!["Ctrl", "P"]);
        assert_eq!(
            kbd_labels("Cmd", &["Shift", "F"]),
            vec!["Cmd", "Shift", "F"]
        );
    }
}
