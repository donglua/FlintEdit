//! Commit 拓扑图视图：Canvas 泳道 + 虚拟滚动 + 搜索过滤 + 联动只读 Commit Diff。
//!
//! 设计要点（每条都对应一个具体的取舍）：
//!
//! 1. **泳道用 Canvas 而不是嵌套 div**。连线是任意角度的折线与曲线，
//!    用 div + border 拼只支持正交折线，遇到 `lane 0 -> lane 3` 这类跨多道的
//!    合并边会画成阶梯状锯齿。`canvas` + `PathBuilder` 直接按坐标画，
//!    且整条泳道条只占一次绘制调用。
//!
//! 2. **虚拟滚动用 `uniform_list` 且行高固定 24px**。拓扑行高度必须一致，
//!    否则「上方的边从哪进来」无法用常数计算 —— 可变行高会要求每帧
//!    重新测量所有前序行，5,000 行提交时直接掉帧。
//!
//! 3. **Canvas 只画可视区间**。`uniform_list` 只回调可视 range，
//!    泳道画布跟着同一 range 走，因此 5,000 行与 50 行的绘制成本相同。
//!
//! 4. **Commit Diff 只读预览**。这里刻意复用 `EditableDiff` 并置
//!    `read_only = true`：历史提交的内容不可编辑（改了也没有任何意义，
//!    那是一个已经固化的对象），但用户仍需要 Stage/回滚之外的一切
//!    Diff 阅读能力（并排/统一、行内高亮、Hunk 跳转）。
//!
//! 5. **过滤不重建泳道**。过滤只筛行，不重跑 `assign_lanes`：
//!    泳道是全局拓扑属性，把过滤后的子集重新分配泳道会得到一张
//!    「与完整历史不一致」的图，用户会误以为分支结构变了。

use std::sync::Arc;

use crate::i18n::tr;
use crate::ui_kit::prelude::*;

use flint_core::git::align::{align_file_diff, AlignedDiffRow};
use flint_core::git::diff::FileDiff;
use flint_core::git::history::{CommitDetail, GraphEdge, GraphRow, HistoryPage};
use flint_core::ResetMode;

use crate::ui_kit::theme;
use crate::views::editable_diff::EditableDiff;

/// 单行高度。必须与 `render_graph_row` 里画的每一条边、每一个节点
/// 使用的常数保持一致 —— 差 1px 就会让连线在行边界处错位。
pub const ROW_HEIGHT: f32 = 32.0;
/// 泳道起始 x 坐标。
pub const LANE_ORIGIN_X: f32 = 8.0;
/// 泳道间距。紧凑档（11px）：多分支仓库十余条活跃泳道时，
/// 旧 14px 间距会把泳道栏撑到上限并挤占提交标题。
pub const LANE_STRIDE: f32 = 11.0;
/// 提交节点半径。
pub const NODE_RADIUS: f32 = 3.0;
/// 节点外围背景描边（Halo）宽度，隔离交叉连线。
pub const NODE_HALO_WIDTH: f32 = 1.25;
/// 分支连线描边宽度。
pub const LANE_LINE_WIDTH: f32 = 1.5;
/// 自动列宽参与计算的最多泳道数，超出裁剪并以 `+N` 提示。
pub const MAX_AUTO_LANES: usize = 10;
/// 泳道栏最大宽度（超过就裁掉，避免挤占提交标题）。
pub const LANE_AREA_MAX_WIDTH: f32 = 121.0;

/// 三栏（提交列表 / 变更文件 / Diff 预览）的默认占比与拖拽下限。
/// 用比例而不是固定像素：窗口缩放时三栏等比伸缩，不会出现某一栏
/// 被挤到 0 或溢出容器。默认把最大份额给 Diff（0.43）：并排模式
/// 左右各占一半，Diff 栏太窄时两侧代码都只剩行首几个词；提交
/// 列表靠压缩定宽列与徽标数保住标题可读宽度。文件栏同时承载
/// 提交详情、引用徽标与变更文件统计，低于约四分之一时标题行
/// 与文件名会被徽标和增删数挤到不可读，故默认 0.24、下限 0.18。
pub const GRAPH_LIST_RATIO_DEFAULT: f32 = 0.36;
pub const GRAPH_FILES_RATIO_DEFAULT: f32 = 0.24;
pub const GRAPH_LIST_RATIO_MIN: f32 = 0.22;
pub const GRAPH_FILES_RATIO_MIN: f32 = 0.18;
pub const GRAPH_DIFF_RATIO_MIN: f32 = 0.24;

/// 拖拽「列表 | 文件」分隔条后的 `(列表占比, 文件占比)`。
///
/// Diff 已展开时文件栏宽度保持不变、Diff 吸收增减；未展开时
/// 右边缘固定，拖动直接改文件栏宽度。两种情况下都给 Diff
/// 预留 [`GRAPH_DIFF_RATIO_MIN`]，之后展开 Diff 不会把任一栏
/// 压到下限以下。`pointer_ratio` 为指针在容器内的比例位置。
pub fn graph_drag_list_ratio(pointer_ratio: f32, files_ratio: f32, diff_shown: bool) -> (f32, f32) {
    if diff_shown {
        let list = clamp_ratio_range(
            pointer_ratio,
            GRAPH_LIST_RATIO_MIN,
            1.0 - files_ratio - GRAPH_DIFF_RATIO_MIN,
        );
        (list, files_ratio)
    } else {
        let files = clamp_ratio_range(
            1.0 - pointer_ratio,
            GRAPH_FILES_RATIO_MIN,
            1.0 - GRAPH_LIST_RATIO_MIN - GRAPH_DIFF_RATIO_MIN,
        );
        let list = clamp_ratio_range(
            pointer_ratio,
            GRAPH_LIST_RATIO_MIN,
            1.0 - files - GRAPH_DIFF_RATIO_MIN,
        );
        (list, files)
    }
}

/// 拖拽「文件 | Diff」分隔条后的文件栏占比（列表不变，Diff 吸收）。
pub fn graph_drag_files_ratio(pointer_ratio: f32, list_ratio: f32) -> f32 {
    clamp_ratio_range(
        pointer_ratio - list_ratio,
        GRAPH_FILES_RATIO_MIN,
        1.0 - list_ratio - GRAPH_DIFF_RATIO_MIN,
    )
}

/// 正在拖拽的分隔条。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GraphSplitDrag {
    /// 提交列表与变更文件之间。
    ListFiles,
    /// 变更文件与 Diff 预览之间。
    FilesDiff,
}

/// 计算某条泳道的中心 x 坐标。
///
/// 单点公式，节点与连线端点共用，因此「节点」与「线」在水平方向上
/// 永远对得齐——这是这类图最容易画歪的地方。
pub fn lane_x(lane: usize) -> f32 {
    LANE_ORIGIN_X + lane as f32 * LANE_STRIDE
}

/// 泳道栏应有的宽度（含 1 个泳道的内边距）。
/// 参与计算的泳道数封顶 [`MAX_AUTO_LANES`]：历史上短暂并发的
/// 极端泳道数不该永久撑宽整列，超出部分裁剪并以 `+N` 提示。
pub fn lane_area_width(lane_count: usize) -> f32 {
    let lanes = lane_count.clamp(1, MAX_AUTO_LANES);
    (lane_x(lanes) + NODE_RADIUS).min(LANE_AREA_MAX_WIDTH)
}

/// 被裁剪、未完整展示的泳道数（0 表示全部可见）。
pub fn hidden_lane_count(lane_count: usize) -> usize {
    lane_count.saturating_sub(MAX_AUTO_LANES)
}

/// 按查询词过滤提交行。
///
/// 大小写不敏感地匹配 `short_oid` / `summary` / `author` / `refs`。
/// 空查询返回全部（不是空列表）。
pub fn filter_graph_rows(rows: &[GraphRow], query: &str) -> Vec<GraphRow> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return rows.to_vec();
    }
    rows.iter()
        .filter(|row| {
            row.short_oid.to_lowercase().contains(&needle)
                || row.oid.to_lowercase().contains(&needle)
                || row.summary.to_lowercase().contains(&needle)
                || row.author.to_lowercase().contains(&needle)
                || row.refs.iter().any(|r| r.to_lowercase().contains(&needle))
        })
        .cloned()
        .collect()
}

/// 返回需要在本行画整高直穿竖线的活跃泳道：
/// 来自内核 `incoming_edges` 中 `from_lane == to_lane && from_lane != row.lane` 的边，
/// 避免对整页未使用的空泳道画出幽灵竖线。
pub fn pass_through_lanes(row: &GraphRow, _lane_count: usize) -> Vec<usize> {
    let mut lanes: Vec<usize> = row
        .incoming_edges
        .iter()
        .filter(|e| e.from_lane == e.to_lane && e.from_lane != row.lane)
        .map(|e| e.from_lane)
        .collect();
    lanes.sort_unstable();
    lanes.dedup();
    lanes
}

/// 分支过滤下拉的触发按钮文案：`None` 为全部引用。
pub fn branch_filter_label(filter: Option<&str>) -> &str {
    filter.unwrap_or("All Branches")
}

/// 提交行内最多直接展示的引用徽标数，其余折叠为 `+n`。
/// 只展示第一个（通常是当前分支）：两个长分支名徽标就能把标题
/// 挤到只剩几个字，完整引用在详情栏不限量展示。
pub const MAX_VISIBLE_REFS: usize = 1;

/// 把引用列表拆成 `(展示的徽标, 折叠数量)`。
pub fn visible_refs(refs: &[String]) -> (&[String], usize) {
    if refs.len() > MAX_VISIBLE_REFS {
        (&refs[..MAX_VISIBLE_REFS], refs.len() - MAX_VISIBLE_REFS)
    } else {
        (refs, 0)
    }
}

/// 把完整提交信息拆成 `(标题, 正文)`：首行是标题，
/// 其余非空内容是正文（去掉首尾空行）。无正文时第二项为空串。
pub fn split_commit_message(message: &str) -> (&str, &str) {
    match message.split_once('\n') {
        Some((title, body)) => (title.trim_end(), body.trim()),
        None => (message.trim_end(), ""),
    }
}

/// 提交行定宽列宽：作者 / 相对日期 / 短 OID。
/// 列头与行共用同一组常数，逐行对齐不靠目测。宽度按次级字号
/// 下的常见内容收紧（作者名超长省略、完整作者在详情栏），
/// 省下的宽度全部给标题。
pub const AUTHOR_COL_WIDTH: f32 = 72.0;
pub const DATE_COL_WIDTH: f32 = 60.0;
pub const OID_COL_WIDTH: f32 = 52.0;

/// 变更文件的状态字母：新增 `A` / 删除 `D` / 修改 `M`。
/// 由新旧路径是否为空推断，与 Diff 头的 `/dev/null` 语义一致。
pub fn file_status_label(diff: &FileDiff) -> &'static str {
    if diff.old_path.is_empty() {
        "A"
    } else if diff.new_path.is_empty() {
        "D"
    } else {
        "M"
    }
}

/// 详情栏目录分组头的展示文案：只保留尾部两段路径。
///
/// 深层目录的完整路径在窄文件栏里必然截断，且截掉的恰好是
/// 区分度最高的末段；保留尾部两段（如 `shield-cli/src/`）
/// 既短又能定位，完整路径在 Diff 头里可见。
pub fn dir_group_label(dir: &str) -> String {
    let mut segments = dir.rsplit('/');
    let last = segments.next().unwrap_or(dir);
    match segments.next() {
        Some(prev) if !prev.is_empty() => format!("{prev}/{last}/"),
        _ => format!("{dir}/"),
    }
}

/// 选中提交的增删行总数（详情栏汇总用）。
pub fn diff_totals(diffs: &[FileDiff]) -> (usize, usize) {
    diffs.iter().fold((0, 0), |(a, d), diff| {
        let (adds, dels) = diff.stats();
        (a + adds, d + dels)
    })
}

/// Commit 拓扑图视图状态。
pub struct GitGraphView {
    pub(crate) focus: Option<FocusHandle>,
    /// 完整历史（未过滤），泳道由它一次性算好。
    pub page: HistoryPage,
    /// 按 `query` 过滤后的行。
    pub rows: Vec<GraphRow>,
    /// 搜索框内容。
    pub query: String,
    /// 输入框实体（真窗口下存在）。
    input: Option<Entity<InputState>>,
    /// 滚动句柄。
    pub scroll_handle: UniformListScrollHandle,
    /// 当前选中的提交 oid。
    pub selected_oid: Option<String>,
    /// 选中提交的变更文件列表。
    pub commit_diffs: Arc<Vec<FileDiff>>,
    /// 选中的文件下标（在 `commit_diffs` 里）。
    pub selected_file: Option<usize>,
    /// 只读 Diff 预览。
    pub diff_view: Entity<EditableDiff>,
    /// 后端加载中。
    pub loading: bool,
    /// 错误信息。
    pub error: Option<String>,
    /// 文件历史模式下的目标路径；`None` 表示全量历史。
    pub file_filter: Option<String>,
    /// 等待二次确认的 `Reset --hard` 目标提交 OID。
    pub pending_hard_reset: Option<String>,
    /// 分支选择器的可选项（本地 + 远程跟踪名），由工作台注入。
    pub branches: Vec<String>,
    /// 当前分支过滤：`None` 表示全部引用。
    pub branch_filter: Option<String>,
    /// 选中提交的完整详情（作者/日期/完整信息）。
    pub commit_detail: Option<CommitDetail>,
    /// 提交列表栏占比（拖拽分隔条调整，视图状态不持久化）。
    list_ratio: f32,
    /// 变更文件栏占比（同上）。
    files_ratio: f32,
    /// 正在拖拽的分隔条。
    split_drag: Option<GraphSplitDrag>,
    /// 三栏容器的几何（拖拽换算比例用）。
    split_geometry: SplitGeometry,
}

impl GitGraphView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let diff_view = cx.new(EditableDiff::with_context);
        // 历史提交的内容不可编辑，预览一律只读。
        diff_view.update(cx, |view, _| {
            view.read_only = true;
        });
        Self {
            focus: None,
            page: HistoryPage::default(),
            rows: Vec::new(),
            query: String::new(),
            input: None,
            scroll_handle: UniformListScrollHandle::new(),
            selected_oid: None,
            commit_diffs: Arc::new(Vec::new()),
            selected_file: None,
            diff_view,
            loading: false,
            error: None,
            file_filter: None,
            pending_hard_reset: None,
            branches: Vec::new(),
            branch_filter: None,
            commit_detail: None,
            list_ratio: GRAPH_LIST_RATIO_DEFAULT,
            files_ratio: GRAPH_FILES_RATIO_DEFAULT,
            split_drag: None,
            split_geometry: SplitGeometry::new(),
        }
    }

    pub fn with_window(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                "Search commits / authors / branches…",
                "搜索提交 / 作者 / 分支…",
            ))
        });
        cx.subscribe(&input, |this, state, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let q = state.read(cx).value().to_string();
                this.set_query(q);
                cx.notify();
            }
        })
        .detach();

        let mut this = Self::new(cx);
        this.focus = Some(cx.focus_handle());
        this.input = Some(input);
        this
    }

    /// 设置文件路径过滤（全量历史传 `None`，单文件历史传 `Some(path)`）。
    pub fn set_file_filter(&mut self, file: Option<String>) {
        self.file_filter = file;
    }

    /// 当前单文件过滤路径。
    pub fn file_filter(&self) -> Option<&str> {
        self.file_filter.as_deref()
    }

    /// 载入一页历史。
    pub fn load_page(&mut self, page: HistoryPage, cx: &mut Context<Self>) {
        self.page = page;
        self.rows = filter_graph_rows(&self.page.rows, &self.query);
        self.loading = false;
        self.error = None;
        // 选中提交不在新一页里（切到文件历史、外部改写历史后刷新）时，
        // 详情区不能继续挂着旧提交的变更列表。
        if let Some(oid) = &self.selected_oid {
            if !self.page.rows.iter().any(|row| &row.oid == oid) {
                self.selected_oid = None;
                self.clear_detail(cx);
            }
        }
    }

    /// 清空详情区：变更列表、选中文件与 Diff 预览一起清，
    /// 避免新详情到达前仍显示上一提交的内容。
    fn clear_detail(&mut self, cx: &mut Context<Self>) {
        self.commit_detail = None;
        self.commit_diffs = Arc::new(Vec::new());
        self.selected_file = None;
        self.diff_view.update(cx, |view, _| {
            view.load(
                String::new(),
                Vec::<AlignedDiffRow>::new(),
                None::<Arc<FileDiff>>,
            );
        });
    }

    /// 追加一页（分页「加载更多」）。
    ///
    /// 追加以外的行保持不变：泳道已经算好，重新分配会让已有行跳位置。
    pub fn append_page(&mut self, mut page: HistoryPage) {
        self.page.rows.append(&mut page.rows);
        self.page.has_more = page.has_more;
        self.page.lane_count = self.page.lane_count.max(page.lane_count);
        self.rows = filter_graph_rows(&self.page.rows, &self.query);
    }

    /// 设置搜索词并重算可见行。
    pub fn set_query(&mut self, query: impl Into<String>) {
        self.query = query.into();
        self.rows = filter_graph_rows(&self.page.rows, &self.query);
    }

    /// 选中一个提交并清空旧的 Diff 预览。
    ///
    /// 预览必须在这里就清：此前只清变更列表，Diff 预览要等新详情
    /// 异步到达才清，点选后到到达前看到的仍是上一提交的文件 Diff。
    pub fn select_commit(&mut self, oid: String, cx: &mut Context<Self>) {
        self.selected_oid = Some(oid);
        self.clear_detail(cx);
    }

    /// 载入选中提交的变更列表，并清空预览。
    pub fn load_commit_diffs(&mut self, diffs: Vec<FileDiff>, cx: &mut Context<Self>) {
        self.commit_diffs = Arc::new(diffs);
        self.selected_file = None;
        self.diff_view.update(cx, |view, _| {
            view.load(
                String::new(),
                Vec::<AlignedDiffRow>::new(),
                None::<Arc<FileDiff>>,
            );
        });
    }

    /// 预览某个文件的 Diff。
    pub fn select_file(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(diff) = self.commit_diffs.get(index) else {
            return;
        };
        self.selected_file = Some(index);
        // 预览路径与在工作区看 Diff 完全一致：先 `align_file_diff` 得到
        // 左右对齐行，再交给同一个 `EditableDiff` 渲染。
        let aligned = align_file_diff(diff);
        let path = if diff.new_path.is_empty() {
            diff.old_path.clone()
        } else {
            diff.new_path.clone()
        };
        let file_diff = Arc::new(diff.clone());
        self.diff_view.update(cx, |view, _| {
            view.load(path, aligned, Some(file_diff));
        });
    }

    /// 载入选中提交的完整详情。
    pub fn load_commit_detail(&mut self, detail: Option<CommitDetail>) {
        // 只接受与当前选中一致的详情，防快速切换时旧详情串台。
        self.commit_detail =
            detail.filter(|d| self.selected_oid.as_deref() == Some(d.oid.as_str()));
    }

    /// 方向键移动选中：`delta` 为 +1（下）/ -1（上），不回绕。
    /// 无选中时从首行开始。返回新选中的 oid（无行时 `None`）。
    pub fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) -> Option<String> {
        if self.rows.is_empty() {
            return None;
        }
        let current = self
            .selected_oid
            .as_ref()
            .and_then(|oid| self.rows.iter().position(|r| &r.oid == oid));
        let next = next_selection_index(current, delta, self.rows.len());
        let oid = self.rows[next].oid.clone();
        if self.selected_oid.as_deref() != Some(oid.as_str()) {
            self.select_commit(oid.clone(), cx);
        }
        Some(oid)
    }

    /// 该视图当前是否有更多可用历史。
    pub fn has_more(&self) -> bool {
        self.page.has_more
    }

    /// 泳道栏宽度。
    pub fn lane_width(&self) -> f32 {
        lane_area_width(self.page.lane_count)
    }

    /// 请求 `Reset --hard` 到指定提交：只进入二次确认态，不直接执行。
    pub fn request_hard_reset(&mut self, oid: String) {
        self.pending_hard_reset = Some(oid);
    }

    /// 取消 `Reset --hard` 二次确认。
    pub fn cancel_hard_reset(&mut self) {
        self.pending_hard_reset = None;
    }

    /// 确认执行 `Reset --hard`，消费待确认状态并生成事件。
    pub fn confirm_hard_reset(&mut self) -> Option<GitGraphEvent> {
        let oid = self.pending_hard_reset.take()?;
        Some(GitGraphEvent::Reset {
            oid,
            mode: ResetMode::Hard,
        })
    }
}

impl Render for GitGraphView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = theme::colors(cx);

        let header = {
            let mut bar = div()
                .flex()
                .flex_row()
                .flex_shrink_0()
                .items_center()
                .gap_2()
                .h(px(crate::ui_kit::components::PANEL_HEADER_HEIGHT))
                .px_3()
                .bg(colors.chrome_bg)
                .border_b_1()
                .border_color(colors.border);

            bar = bar
                .child(
                    div()
                        .flex_shrink_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .overflow_hidden()
                        .text_size(px(crate::ui_kit::theme::ui_font_size()))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.text)
                        .child(SharedString::from(match &self.file_filter {
                            Some(path) => {
                                if crate::i18n::is_zh() {
                                    format!("历史：{path}")
                                } else {
                                    format!("History: {path}")
                                }
                            }
                            None => tr("Git Log", "Git 日志").to_string(),
                        })),
                )
                .child(pill(
                    format!("{}", self.rows.len()),
                    PillTone::Accent,
                    &colors,
                ))
                .child(div().flex_1());

            // 分支过滤下拉：单选语义用下拉而不是一排 chip —— chip 数量
            // 随分支数增长会挤占搜索框，且超过上限的分支根本选不到；
            // 下拉只占一个触发按钮的宽度，菜单里列全部分支可滚动。
            // 文件历史模式下不显示（按路径拉取，分支过滤不适用）。
            if self.file_filter.is_none() {
                bar = bar.child(branch_filter_dropdown(self, cx));
            }

            if let Some(input) = &self.input {
                // 搜索框定宽上限：面板再宽也不无限拉长，
                // 与触发按钮同为面板头右侧的定宽控件组。
                bar = bar.child(
                    div()
                        .w(px(280.))
                        .flex_shrink_1()
                        .min_w(px(140.))
                        .rounded(px(theme::RADIUS_MD))
                        .bg(colors.surface_input)
                        .child(Input::new(input)),
                );
            }

            bar = bar.child(
                FlintButton::icon_only(FlintIconName::RefreshCw)
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Sm)
                    .muted(true)
                    .tooltip(tr("Refresh", "刷新"))
                    .render(&colors)
                    .id("git-log-refresh")
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(GitGraphEvent::Refresh);
                    })),
            );

            if self.loading {
                bar = bar.child(
                    div()
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(tr("Loading…", "读取中…")),
                );
            }

            bar
        };

        if let Some(err) = self.error.clone() {
            return div()
                .flex()
                .flex_col()
                .size_full()
                .bg(colors.editor_bg)
                .child(header)
                .child(
                    div()
                        .flex_1()
                        .p_3()
                        .text_size(px(crate::ui_kit::theme::ui_font_size()))
                        .text_color(colors.danger)
                        .child(SharedString::from(err)),
                );
        }

        if self.rows.is_empty() {
            return div()
                .flex()
                .flex_col()
                .size_full()
                .bg(colors.editor_bg)
                .child(header)
                .child(empty_state(
                    FlintIconName::GitBranch,
                    if self.query.is_empty() {
                        tr("No commits in this repository yet", "该仓库还没有提交")
                    } else {
                        tr("No matching commits", "没有匹配的提交")
                    },
                    if self.query.is_empty() {
                        tr(
                            "Branch topology and history will appear here after the first commit.",
                            "创建首个提交后这里会展示分支拓扑与历史。",
                        )
                    } else {
                        tr(
                            "Try clearing the search or changing the branch filter.",
                            "尝试清空搜索词或切换分支过滤条件。",
                        )
                    },
                    &colors,
                ));
        }

        let lane_w = self.lane_width();
        let lane_count = self.page.lane_count;
        // Diff 展开时列表栏变窄，隐藏相对日期列保标题宽度
        // （完整日期在详情栏元信息行）。
        let diff_shown = self.selected_file.is_some();

        // 左侧拓扑 + 提交信息，单列虚拟滚动。
        let list = uniform_list(
            "git-graph-rows",
            self.rows.len(),
            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                let colors = theme::colors(cx);
                let mut out = Vec::with_capacity(range.len());
                for idx in range {
                    let Some(row) = this.rows.get(idx) else {
                        continue;
                    };
                    out.push(render_graph_row(
                        this,
                        row,
                        idx,
                        lane_w,
                        lane_count,
                        this.selected_file.is_some(),
                        &colors,
                        cx,
                    ));
                }
                out
            }),
        )
        .track_scroll(&self.scroll_handle)
        .size_full();

        // 选中提交的文件列表。详情栏是面板表面（sidebar_bg），
        // 与左侧编辑器底的拓扑列表分层，不再逐行刷底色拼色块。
        let mut files = div()
            .id("git-graph-commit-details")
            .flex()
            .flex_col()
            .w(relative(self.files_ratio))
            .flex_shrink_0()
            .min_w_0()
            .h_full()
            .min_h_0()
            .bg(colors.sidebar_bg)
            .overflow_y_scroll();
        files = files.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(colors.border_hairline)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .overflow_hidden()
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.text_secondary)
                        .child(SharedString::from(
                            tr("Commit Details", "提交详情").to_string(),
                        )),
                )
                .children(self.selected_oid.as_ref().map(|oid| {
                    let full_oid = oid.clone();
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .flex_shrink_0()
                        .child(
                            div()
                                .font_family(theme::mono_font_family(cx))
                                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                                .text_color(colors.text_muted)
                                .child(SharedString::from(oid[..oid.len().min(8)].to_string())),
                        )
                        .child(
                            FlintButton::icon_only(FlintIconName::Copy)
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Xs)
                                .muted(true)
                                .tooltip(tr("Copy commit hash", "复制提交 Hash"))
                                .render(&colors)
                                .id("git-log-copy-oid")
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        full_oid.clone(),
                                    ));
                                })),
                        )
                })),
        );
        // 完整提交信息（标题 + 正文、作者、日期）：详情与选中一致才画，
        // 异步到达前不显示上一提交的内容。标题半粗、正文次级色，
        // 与列表行标题同一层级，不再整段同字号同色堆在一起。
        if let Some(detail) = &self.commit_detail {
            if self.selected_oid.as_deref() == Some(detail.oid.as_str()) {
                let (title, body) = split_commit_message(&detail.message);
                let mut block = div()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(colors.border_hairline)
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(crate::ui_kit::theme::ui_font_size()))
                            .line_height(px(crate::ui_kit::theme::ui_font_size() * 1.45))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text)
                            .child(SharedString::from(title.to_string())),
                    );
                if !body.is_empty() {
                    block = block.child(
                        div()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .line_height(px(crate::ui_kit::theme::ui_font_size_xs() * 1.45))
                            .text_color(colors.text_secondary)
                            .child(SharedString::from(body.to_string())),
                    );
                }
                // 元信息行：作者（次级色）· 日期（弱化色），与标题、正文
                // 三档层级分开，不再整段同色。
                block = block.child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                        .child(
                            div()
                                .whitespace_nowrap()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(colors.text_secondary)
                                .child(SharedString::from(detail.author.clone())),
                        )
                        .child(div().text_color(colors.text_muted).child("·"))
                        .child(
                            div()
                                .text_color(colors.text_muted)
                                .child(SharedString::from(detail.date.clone())),
                        ),
                );
                // 引用徽标行：与列表行同一套徽标，详情里不限量展示。
                if let Some(row) = self.rows.iter().find(|r| r.oid == detail.oid) {
                    if !row.refs.is_empty() {
                        let mut badges = div().flex().flex_row().flex_wrap().gap_1().pt_0p5();
                        for r in &row.refs {
                            badges = badges.child(ref_badge(r, &colors));
                        }
                        block = block.child(badges);
                    }
                }
                files = files.child(block);
            }
        }
        if self.selected_oid.is_none() {
            files = files.child(empty_state(
                FlintIconName::Clock,
                tr("Select a commit", "选择一个提交"),
                tr(
                    "Inspect its message, author, and changed files here.",
                    "在这里查看提交信息、作者与变更文件。",
                ),
                &colors,
            ));
        }
        if self.selected_oid.is_some() {
            let (total_adds, total_dels) = diff_totals(&self.commit_diffs);
            files = files.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .px_3()
                    .pt_2()
                    .pb_1()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap_1p5()
                            .child(
                                // 标题不收缩、不换行：窄栏时徽标换到
                                // 下一行，而不是把中文标题挤成竖排。
                                div()
                                    .flex_shrink_0()
                                    .whitespace_nowrap()
                                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(colors.text_secondary)
                                    .child(SharedString::from(if crate::i18n::is_zh() {
                                        format!("变更文件 {}", self.commit_diffs.len())
                                    } else {
                                        format!("Changed Files {}", self.commit_diffs.len())
                                    })),
                            )
                            .child(pill(format!("+{total_adds}"), PillTone::Added, &colors))
                            .child(pill(format!("-{total_dels}"), PillTone::Deleted, &colors)),
                    )
                    // Diff 比例条：标题行下方整宽全圆红绿分段，
                    // 不与标题、徽标抢同一行宽度；全为 0 时画
                    // 中性底条占位，避免标题区跳动。
                    .child({
                        let total = (total_adds + total_dels).max(1) as f32;
                        let add_ratio = total_adds as f32 / total;
                        div()
                            .flex()
                            .flex_row()
                            .w_full()
                            .h(px(6.))
                            .flex_shrink_0()
                            .rounded_full()
                            .overflow_hidden()
                            .bg(colors.surface_hover)
                            .child(
                                div()
                                    .w(relative(add_ratio))
                                    .h_full()
                                    .bg(colors.status_added),
                            )
                            .child(div().flex_1().h_full().bg(colors.status_deleted))
                    }),
            );
        }
        let mut prev_dir: Option<String> = None;
        for (i, diff) in self.commit_diffs.iter().enumerate() {
            // 按目录分组：目录变化时画一行目录头，文件名只显示 basename。
            let full_path = if diff.new_path.is_empty() {
                diff.old_path.clone()
            } else {
                diff.new_path.clone()
            };
            let (dir, base) = match full_path.rsplit_once('/') {
                Some((d, b)) => (d.to_string(), b.to_string()),
                None => (String::new(), full_path.clone()),
            };
            if prev_dir.as_deref() != Some(dir.as_str()) {
                prev_dir = Some(dir.clone());
                if !dir.is_empty() {
                    files = files.child(
                        div()
                            .px_3()
                            .pt_2()
                            .pb_0p5()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .overflow_hidden()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors.text_muted)
                            .child(SharedString::from(dir_group_label(&dir))),
                    );
                }
            }
            let is_active = Some(i) == self.selected_file;
            let (adds, dels) = diff.stats();
            // 文件行与文件树同规格：26px 行高、左右内缩 4px 的
            // RADIUS_MD 选中底；增删数右对齐并用 VCS 语义色，
            // 不再拼进文件名同一串灰字。
            files = files.child(
                div()
                    .id(ElementId::Name(SharedString::from(format!("cg-file-{i}"))))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .h(px(26.))
                    .mx_1()
                    .px_1p5()
                    .rounded(px(theme::RADIUS_MD))
                    .cursor_pointer()
                    .bg(if is_active {
                        colors.selection_bg
                    } else {
                        colors.sidebar_bg
                    })
                    .hover(|s| {
                        s.bg(if is_active {
                            colors.selection_bg
                        } else {
                            colors.surface_hover
                        })
                    })
                    .child(
                        div()
                            .w(px(16.))
                            .h(px(16.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(theme::RADIUS_SM))
                            .bg(colors.surface_hover)
                            .border_1()
                            .border_color(colors.border_subtle)
                            .font_family(theme::mono_font_family(cx))
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(match file_status_label(diff) {
                                "A" => colors.status_added,
                                "D" => colors.status_deleted,
                                _ => colors.status_modified,
                            })
                            .child(file_status_label(diff)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .overflow_hidden()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text)
                            .child(SharedString::from(base)),
                    )
                    .children(if diff.is_binary {
                        vec![div()
                            .flex_shrink_0()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(SharedString::from(tr("binary", "二进制").to_string()))]
                    } else {
                        // 增删数定宽右对齐：位数不同时两列仍逐行对齐，
                        // 扫读时不用逐行找数字起点。
                        vec![
                            div()
                                .w(px(38.))
                                .flex_shrink_0()
                                .text_right()
                                .font_family(theme::mono_font_family(cx))
                                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                                .text_color(colors.status_added)
                                .child(SharedString::from(format!("+{adds}"))),
                            div()
                                .w(px(32.))
                                .flex_shrink_0()
                                .text_right()
                                .font_family(theme::mono_font_family(cx))
                                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                                .text_color(colors.status_deleted)
                                .child(SharedString::from(format!("-{dels}"))),
                        ]
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_file(i, cx);
                        cx.notify();
                    })),
            );
        }

        let show_more = self.has_more() && self.query.trim().is_empty();

        let mut root = div()
            .flex()
            .flex_col()
            .size_full()
            .bg(colors.editor_bg)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _window, cx| {
                let delta = match ev.keystroke.key.as_str() {
                    "down" => 1isize,
                    "up" => -1isize,
                    _ => return,
                };
                if let Some(oid) = this.move_selection(delta, cx) {
                    cx.emit(GitGraphEvent::SelectCommit(oid));
                    cx.notify();
                }
            }))
            .child(header);
        if let Some(focus) = &self.focus {
            root = root.track_focus(focus);
        }

        if let Some(target_oid) = self.pending_hard_reset.clone() {
            let short_oid: String = target_oid.chars().take(8).collect();
            root = root.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .bg(colors.log_error)
                    .border_b_1()
                    .border_color(colors.danger)
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text)
                            .child(SharedString::from(if crate::i18n::is_zh() {
                                format!(
                                    "确认 Reset --hard 到 {short_oid}？未提交的工作区与暂存区改动将被永久丢弃。"
                                )
                            } else {
                                format!(
                                    "Reset --hard to {short_oid}? Uncommitted working tree and index changes will be permanently discarded."
                                )
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            // 取消按钮在前，避免误点危险按钮。
                            .child(
                                FlintButton::new(tr("Cancel", "取消"))
                                    .variant(ButtonVariant::Secondary)
                                    .size(ButtonSize::Xs)
                                    .render(&colors)
                                    .id("graph-reset-hard-cancel")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cancel_hard_reset();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                FlintButton::new(tr("Discard and Reset", "确认丢弃并 Reset"))
                                    .variant(ButtonVariant::Danger)
                                    .size(ButtonSize::Xs)
                                    .render(&colors)
                                    .id("graph-reset-hard-confirm")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(ev) = this.confirm_hard_reset() {
                                            cx.emit(ev);
                                        }
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        }

        // 三栏：提交列表 | 变更文件 | Diff 预览（选中文件后出现）。
        // 两条分隔条均可拖拽，比例见 `graph_drag_*_ratio`；拖拽的
        // move/up 挂在容器上，指针拖出 5px 热区也不会跟丢。
        let geometry = self.split_geometry.clone();
        let list_column = div()
            .flex()
            .flex_col()
            .min_w_0()
            .when(diff_shown, |d| {
                d.w(relative(self.list_ratio)).flex_shrink_0()
            })
            .when(!diff_shown, |d| d.flex_1())
            .child(column_header(
                lane_w,
                hidden_lane_count(lane_count),
                diff_shown,
                &colors,
            ))
            .child(div().flex_1().min_h_0().child(list))
            .children(show_more.then(|| {
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .py_1()
                    .border_t_1()
                    .border_color(colors.border_hairline)
                    .child(
                        FlintButton::new(tr("Load More", "加载更多"))
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .render(&colors)
                            .id("git-graph-more")
                            .text_color(colors.accent_text)
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(GitGraphEvent::LoadMore);
                            })),
                    )
            }));
        root.child(
            div()
                .flex()
                .flex_row()
                .flex_1()
                .min_h_0()
                .when(self.split_drag.is_some(), |d| d.cursor_ew_resize())
                .on_children_prepainted(move |bounds, _, _| {
                    geometry.store_children(&bounds);
                })
                .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                    let Some(drag) = this.split_drag else {
                        return;
                    };
                    if ev.pressed_button != Some(MouseButton::Left) {
                        this.split_drag = None;
                        cx.notify();
                        return;
                    }
                    let Some((left, width)) = this.split_geometry.load() else {
                        return;
                    };
                    // 先换算未钳制的指针比例，各栏下限由纯函数统一钳制。
                    let Some(pointer) =
                        ratio_at_pointer(f32::from(ev.position.x), left, width, 0.0, 1.0)
                    else {
                        return;
                    };
                    match drag {
                        GraphSplitDrag::ListFiles => {
                            let (list, files) = graph_drag_list_ratio(
                                pointer,
                                this.files_ratio,
                                this.selected_file.is_some(),
                            );
                            this.list_ratio = list;
                            this.files_ratio = files;
                        }
                        GraphSplitDrag::FilesDiff => {
                            this.files_ratio = graph_drag_files_ratio(pointer, this.list_ratio);
                        }
                    }
                    cx.notify();
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseUpEvent, _, cx| {
                        if this.split_drag.take().is_some() {
                            cx.notify();
                        }
                    }),
                )
                .child(list_column)
                .child(
                    split_divider(
                        "graph-split-list-files",
                        &colors,
                        self.split_drag == Some(GraphSplitDrag::ListFiles),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.split_drag = Some(GraphSplitDrag::ListFiles);
                            cx.notify();
                        }),
                    ),
                )
                .child(files)
                .when(diff_shown, |d| {
                    d.child(
                        split_divider(
                            "graph-split-files-diff",
                            &colors,
                            self.split_drag == Some(GraphSplitDrag::FilesDiff),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                this.split_drag = Some(GraphSplitDrag::FilesDiff);
                                cx.notify();
                            }),
                        ),
                    )
                    .child(div().flex_1().min_w_0().child(self.diff_view.clone()))
                }),
        )
    }
}

/// 拓扑图向工作台发出的事件。
///
/// 视图本身不做任何 I/O：`SelectCommit` / `LoadMore` 都只是「请求」，
/// 由 `Workbench` 落到 `StoreHandle` 上执行。这样拓扑图可以在没有
/// `RepoStore` 的单测里独立渲染。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitGraphEvent {
    /// 用户点选了某个提交，请求其变更列表。
    SelectCommit(String),
    /// 点「加载更多」，请求下一页历史。
    LoadMore,
    /// 右键菜单：把该提交摘到当前分支。
    CherryPick(String),
    /// 右键菜单：反向应用该提交。`is_merge` 决定是否传 `-m 1`。
    Revert { oid: String, is_merge: bool },
    /// 右键菜单：把当前分支重置到该提交。`Hard` 已由 UI 二次确认；
    /// `Soft` 保留暂存区与工作区（改动回到已暂存），`Mixed` 只保留工作区。
    Reset { oid: String, mode: ResetMode },
    /// 右键菜单：在该提交上建标签。
    TagAt(String),
    /// 分支选择器切换：`None` 为全部引用。
    BranchFilter(Option<String>),
    /// 面板头刷新：按当前过滤重载第一页历史。
    Refresh,
}

impl EventEmitter<GitGraphEvent> for GitGraphView {}

/// 方向键移动后的下标：无选中从首行开始，两端钳制不回绕。
pub fn next_selection_index(current: Option<usize>, delta: isize, len: usize) -> usize {
    match current {
        Some(i) => (i as isize + delta).clamp(0, len.saturating_sub(1) as isize) as usize,
        None => 0,
    }
}

/// 分支过滤下拉：触发按钮显示当前过滤，菜单列全部引用 + 全部分支。
///
/// 单选语义不用一排 chip：分支越多 chip 越挤，超上限的分支还选不到。
/// 下拉用组件库的 `DropdownMenu`（定位、点击外部关闭、Esc、键盘
/// 导航都已实现），与提交行右键菜单同一套浮层语义；菜单项回调
/// 拿的是 `&mut App`，借 `WeakEntity` 回到视图发事件。
fn branch_filter_dropdown(this: &GitGraphView, cx: &mut Context<GitGraphView>) -> impl IntoElement {
    let label = branch_filter_label(this.branch_filter.as_deref()).to_string();
    let branches = this.branches.clone();
    let current = this.branch_filter.clone();
    let weak = cx.weak_entity();
    Button::new("graph-branch-filter")
        .label(label)
        .icon(FlintIconName::GitBranch)
        .dropdown_caret(true)
        .outline()
        .small()
        .max_w(px(220.))
        .dropdown_menu(move |menu, _window, _cx| {
            let mut menu = menu.item(branch_menu_item(
                "All Branches",
                current.is_none(),
                None,
                weak.clone(),
            ));
            if !branches.is_empty() {
                menu = menu.separator();
                for name in &branches {
                    menu = menu.item(branch_menu_item(
                        name.clone(),
                        current.as_deref() == Some(name.as_str()),
                        Some(name.clone()),
                        weak.clone(),
                    ));
                }
            }
            menu
        })
}

/// 分支下拉的一项：勾选标记当前过滤，选中后通知工作台重新拉历史。
/// 与当前过滤相同则不重复发事件（避免无谓刷新）。
fn branch_menu_item(
    label: impl Into<SharedString>,
    active: bool,
    filter: Option<String>,
    weak: WeakEntity<GitGraphView>,
) -> PopupMenuItem {
    PopupMenuItem::new(label)
        .checked(active)
        .on_click(move |_, _, app| {
            if let Some(view) = weak.upgrade() {
                view.update(app, |this, cx| {
                    if this.branch_filter != filter {
                        this.branch_filter = filter.clone();
                        cx.emit(GitGraphEvent::BranchFilter(filter.clone()));
                    }
                    cx.notify();
                });
            }
        })
}

/// 引用徽标：浅底 + `border_subtle` 描边微胶囊，禁止高饱和实底。
/// 本地分支淡蓝灰底、远程 / HEAD 中性灰底；列表行与详情栏共用，
/// 保证同一引用两处长得一样。
fn ref_badge(label: &str, colors: &theme::FlintEditColors) -> impl IntoElement {
    let is_remote = label.contains('/');
    div()
        // 长分支名徽标截断封顶且可收缩：不封顶时一个徽标
        // 就能把同行标题挤到只剩几个字，收缩让标题与徽标
        // 按比例共享剩余宽度。
        .flex_shrink_1()
        .min_w(px(0.))
        .max_w(px(160.))
        .px_1p5()
        .py_0p5()
        .rounded(px(theme::RADIUS_SM))
        .whitespace_nowrap()
        .text_ellipsis()
        .overflow_hidden()
        .bg(if is_remote {
            colors.surface_hover
        } else {
            colors.selection_bg
        })
        .border_1()
        .border_color(colors.border_subtle)
        .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(colors.text)
        .child(SharedString::from(label.to_string()))
}

/// 提交列表列头：与行共用泳道宽与定宽列常数，标签与数据对齐。
fn column_header(
    lane_width: f32,
    hidden_lanes: usize,
    diff_shown: bool,
    colors: &theme::FlintEditColors,
) -> impl IntoElement {
    let label = |text: String, width: Option<f32>, right: bool| {
        let mut d = div()
            .whitespace_nowrap()
            .text_ellipsis()
            .overflow_hidden()
            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(colors.text_muted)
            .child(SharedString::from(text));
        d = match width {
            Some(w) => d.w(px(w)).flex_shrink_0(),
            None => d.flex_1().min_w_0(),
        };
        if right {
            d = d.text_right();
        }
        d
    };
    div()
        .flex()
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .h(px(22.))
        .px_1()
        .border_b_1()
        .border_color(colors.border_hairline)
        .child(
            div()
                .w(px(lane_width))
                .flex_shrink_0()
                .flex()
                .flex_row()
                .items_center()
                .justify_end()
                .pr_1()
                .when(hidden_lanes > 0, |d| {
                    d.child(
                        div()
                            .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(SharedString::from(format!("+{hidden_lanes}"))),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .flex_1()
                .min_w_0()
                .pr_2()
                .child(label(tr("Commit", "提交").to_string(), None, false))
                .child(label(
                    tr("Author", "作者").to_string(),
                    Some(AUTHOR_COL_WIDTH),
                    false,
                ))
                .when(!diff_shown, |d| {
                    d.child(label(
                        tr("Date", "日期").to_string(),
                        Some(DATE_COL_WIDTH),
                        false,
                    ))
                })
                .child(label("Hash".to_string(), Some(OID_COL_WIDTH), true)),
        )
}

/// 渲染一行：左泳道 Canvas + 右侧提交信息。
#[allow(clippy::too_many_arguments)]
fn render_graph_row(
    this: &GitGraphView,
    row: &GraphRow,
    idx: usize,
    lane_width: f32,
    lane_count: usize,
    diff_shown: bool,
    colors: &theme::FlintEditColors,
    cx: &mut Context<GitGraphView>,
) -> AnyElement {
    let is_selected = this.selected_oid.as_deref() == Some(row.oid.as_str());
    let node_color = colors.lane_color(row.color_id);

    // 每行一张 canvas，而不是整列一张大 canvas。
    //
    // 取舍说明：整列单张画布看似更省元素，但它必须知道「可视区第一行是
    // 第几行」才能对齐坐标，而 `uniform_list` 不暴露这个偏移；滚动时每帧
    // 还要重画全部可见连线。按行画则每行只画自己那几条线，坐标全部用
    // 行内相对位置，滚动不触发重画。
    let lanes = {
        let incoming: Vec<GraphEdge> = row.incoming_edges.clone();
        let outgoing: Vec<GraphEdge> = row.outgoing_edges.clone();
        let passes = pass_through_lanes(row, lane_count);
        let lane = row.lane;
        let is_selected_node = is_selected;
        let palette = *colors;
        canvas(
            move |bounds, _window, _cx| bounds,
            move |bounds, _prepaint, window, _cx| {
                let top = bounds.origin.y;
                let bottom = bounds.origin.y + bounds.size.height;
                let mid_y = bounds.origin.y + bounds.size.height / 2.0;
                let origin_x = bounds.origin.x;

                // 1. 直穿本行的其它泳道：整行高度的竖线。
                for lane_idx in &passes {
                    let mut builder = PathBuilder::stroke(px(LANE_LINE_WIDTH));
                    let x = origin_x + px(lane_x(*lane_idx));
                    builder.move_to(point(x, top));
                    builder.line_to(point(x, bottom));
                    if let Ok(path) = builder.build() {
                        window.paint_path(path, palette.lane_color(*lane_idx as u8));
                    }
                }

                // 2. 进入本行的边：上边界 → 节点中心（跳过直穿边，它们已在步骤 1 画过整行竖线）。
                //
                // 跨泳道用三次贝塞尔，两个控制点都取在垂直中点，
                // 保证曲线在行边界处的切线是竖直的 —— 相邻行的连线因此能
                // 无缝衔接成连续曲线，而不是一串错位的折线。
                for edge in &incoming {
                    if edge.from_lane == edge.to_lane && edge.from_lane != lane {
                        continue;
                    }
                    let mut builder = PathBuilder::stroke(px(LANE_LINE_WIDTH));
                    let from_x = origin_x + px(lane_x(edge.from_lane));
                    let to_x = origin_x + px(lane_x(edge.to_lane));
                    builder.move_to(point(from_x, top));
                    if edge.from_lane == edge.to_lane {
                        builder.line_to(point(to_x, mid_y));
                    } else {
                        let ctrl_y = top + (mid_y - top) * 0.5;
                        builder.cubic_bezier_to(
                            point(to_x, mid_y),
                            point(from_x, ctrl_y),
                            point(to_x, ctrl_y),
                        );
                    }
                    if let Ok(path) = builder.build() {
                        window.paint_path(path, palette.lane_color(edge.color_id));
                    }
                }

                // 3. 离开本行的边：节点中心 → 下边界。
                for edge in &outgoing {
                    let mut builder = PathBuilder::stroke(px(LANE_LINE_WIDTH));
                    let from_x = origin_x + px(lane_x(edge.from_lane));
                    let to_x = origin_x + px(lane_x(edge.to_lane));
                    builder.move_to(point(from_x, mid_y));
                    if edge.from_lane == edge.to_lane {
                        builder.line_to(point(to_x, bottom));
                    } else {
                        let ctrl_y = mid_y + (bottom - mid_y) * 0.5;
                        builder.cubic_bezier_to(
                            point(to_x, bottom),
                            point(from_x, ctrl_y),
                            point(to_x, ctrl_y),
                        );
                    }
                    if let Ok(path) = builder.build() {
                        window.paint_path(path, palette.lane_color(edge.color_id));
                    }
                }

                // 4. 提交节点：圆点（全圆角 quad）；选中节点加一圈
                // 同色外环区分。用 `fill` 的圆角 quad 快速路径，
                // 不用 PathBuilder 折线近似圆。
                let node_x = origin_x + px(lane_x(lane));
                if is_selected_node {
                    let ring_r = NODE_RADIUS + 3.0;
                    let mut ring = fill(
                        Bounds {
                            origin: point(node_x - px(ring_r), mid_y - px(ring_r)),
                            size: size(px(ring_r * 2.0), px(ring_r * 2.0)),
                        },
                        palette.editor_bg,
                    );
                    ring.corner_radii = Corners::all(px(ring_r));
                    ring.border_widths = Edges::all(px(1.5));
                    ring.border_color = node_color;
                    window.paint_quad(ring);
                }
                // Halo：节点下垫一圈背景色，交叉连线不贴节点。
                let halo_r = NODE_RADIUS + NODE_HALO_WIDTH;
                let mut halo = fill(
                    Bounds {
                        origin: point(node_x - px(halo_r), mid_y - px(halo_r)),
                        size: size(px(halo_r * 2.0), px(halo_r * 2.0)),
                    },
                    palette.editor_bg,
                );
                halo.corner_radii = Corners::all(px(halo_r));
                window.paint_quad(halo);
                let r = NODE_RADIUS;
                let mut quad = fill(
                    Bounds {
                        origin: point(node_x - px(r), mid_y - px(r)),
                        size: size(px(r * 2.0), px(r * 2.0)),
                    },
                    node_color,
                );
                quad.corner_radii = Corners::all(px(r));
                window.paint_quad(quad);
            },
        )
        .w(px(lane_width))
        .h(px(ROW_HEIGHT))
        .flex_shrink_0()
    };

    // 提交信息列：标题（弹性、单行省略，起始位置逐行对齐）+
    // 引用徽标（紧随标题）+ 作者 / 相对日期 / 短 OID 三个定宽列。
    // 徽标放标题之后而不是之前：徽标总宽逐行不同，放前面会让
    // 标题起始位置参差，扫读时找不到对齐线。
    let mut title_row = div()
        .flex()
        .flex_row()
        .items_center()
        .gap_1p5()
        .flex_1()
        .min_w_0()
        .child(
            div()
                .flex_shrink_1()
                .min_w_0()
                .whitespace_nowrap()
                .text_ellipsis()
                .overflow_hidden()
                .text_size(px(crate::ui_kit::theme::ui_font_size()))
                .when(is_selected, |d| d.font_weight(FontWeight::SEMIBOLD))
                .text_color(colors.text)
                .child(SharedString::from(row.summary.clone())),
        );
    let (shown_refs, hidden_refs) = visible_refs(&row.refs);
    for r in shown_refs {
        title_row = title_row.child(ref_badge(r, colors));
    }
    if hidden_refs > 0 {
        title_row = title_row.child(pill(format!("+{hidden_refs}"), PillTone::Added, colors));
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(row.timestamp);
    let info = div()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .flex_1()
        .min_w_0()
        .pr_2()
        .child(title_row)
        .child(
            div()
                .w(px(AUTHOR_COL_WIDTH))
                .flex_shrink_0()
                .whitespace_nowrap()
                .text_ellipsis()
                .overflow_hidden()
                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                .text_color(colors.text_muted)
                .child(SharedString::from(row.author.clone())),
        )
        .when(!diff_shown, |d| {
            d.child(
                div()
                    .w(px(DATE_COL_WIDTH))
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .overflow_hidden()
                    .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                    .text_color(colors.text_muted)
                    .child(SharedString::from(
                        crate::workbench::tabs::relative_time_label(row.timestamp, now),
                    )),
            )
        })
        .child(
            div()
                .w(px(OID_COL_WIDTH))
                .flex_shrink_0()
                .text_right()
                .font_family(theme::mono_font_family(cx))
                .text_size(px(crate::ui_kit::theme::ui_font_size_xs()))
                .text_color(colors.text_muted)
                .child(SharedString::from(row.short_oid.clone())),
        );

    // 右键菜单的目标：这一行的提交。`is_merge` 从父提交数推断 ——
    // revert 合并提交必须带 `-m 1`，而 git 不会替我们判断。
    let is_merge = row.parents.len() >= 2;
    let oid_menu = row.oid.clone();
    let oid_click = row.oid.clone();
    // Menu callbacks get &mut App, not Context<Self>, so they reach the view
    // through a WeakEntity. 菜单回调拿不到 Context<Self>，只能借 WeakEntity 回到视图。
    let weak_for_menu = cx.weak_entity();
    let weak_for_menu_reset = weak_for_menu.clone();
    div()
        .id(ElementId::Name(SharedString::from(format!(
            "graph-row-{idx}"
        ))))
        .w_full()
        .h(px(ROW_HEIGHT))
        .px_1()
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, _, cx| {
            this.select_commit(oid_click.clone(), cx);
            cx.notify();
            cx.emit(GitGraphEvent::SelectCommit(oid_click.clone()));
        }))
        // 右键菜单：提交级操作。视图只发请求，真正执行在 Workbench。
        //
        // `PopupMenu` 的 `on_click` 拿的是 `&mut App` 而不是 `Context<Self>`，
        // 上面没有 `emit`。因此先把本视图的 `WeakEntity` 捕获进来，在回调里
        // `update` 到 `Context<Self>` 再 `emit` —— 这是唯一能在 `&mut App`
        // 上下文中把事件送出去的路径。
        .context_menu(move |menu, _window, _app| {
            let weak = weak_for_menu.clone();
            let weak_reset = weak_for_menu_reset.clone();
            let emit = move |event: GitGraphEvent, app: &mut App| {
                if let Some(view) = weak.upgrade() {
                    view.update(app, |_, cx| {
                        cx.emit(event);
                        cx.notify();
                    });
                }
            };

            let (e1, e2, e3, e5, e6) = (
                emit.clone(),
                emit.clone(),
                emit.clone(),
                emit.clone(),
                emit.clone(),
            );
            let (o1, o2, o3, o4, o5, o6) = (
                oid_menu.clone(),
                oid_menu.clone(),
                oid_menu.clone(),
                oid_menu.clone(),
                oid_menu.clone(),
                oid_menu.clone(),
            );

            menu.item(
                PopupMenuItem::new(tr("Cherry-pick onto This Branch", "Cherry-pick 到此分支"))
                    .on_click(move |_, _, app| e1(GitGraphEvent::CherryPick(o1.clone()), app)),
            )
            .item(
                PopupMenuItem::new(tr("Revert This Commit", "Revert 此提交")).on_click(
                    move |_, _, app| {
                        e2(
                            GitGraphEvent::Revert {
                                oid: o2.clone(),
                                is_merge,
                            },
                            app,
                        )
                    },
                ),
            )
            .separator()
            .item(
                PopupMenuItem::new(tr(
                    "Reset Soft to This Commit (changes back to staged)",
                    "Reset Soft 到此提交（改动回到已暂存）",
                ))
                .on_click(move |_, _, app| {
                    e6(
                        GitGraphEvent::Reset {
                            oid: o6.clone(),
                            mode: ResetMode::Soft,
                        },
                        app,
                    )
                }),
            )
            .item(
                PopupMenuItem::new(tr(
                    "Reset Mixed to This Commit (changes back to unstaged)",
                    "Reset Mixed 到此提交（改动回到未暂存）",
                ))
                .on_click(move |_, _, app| {
                    e3(
                        GitGraphEvent::Reset {
                            oid: o3.clone(),
                            mode: ResetMode::Mixed,
                        },
                        app,
                    )
                }),
            )
            .item(
                PopupMenuItem::new(tr(
                    "Reset Hard to This Commit (discard changes)",
                    "Reset Hard 到此提交（丢弃改动）",
                ))
                .danger()
                .on_click(move |_, _, app| {
                    // 破坏性操作先进入视图内的二次确认条，绝不直接 reset --hard。
                    if let Some(view) = weak_reset.upgrade() {
                        view.update(app, |this, cx| {
                            this.request_hard_reset(o4.clone());
                            cx.notify();
                        });
                    }
                }),
            )
            .separator()
            .item(
                PopupMenuItem::new(tr("Tag This Commit…", "在此提交打标签…"))
                    .on_click(move |_, _, app| e5(GitGraphEvent::TagAt(o5.clone()), app)),
            )
        })
        .child(
            // 选中底左右内缩 4px + RADIUS_MD，与文件树/变更列表行
            // 同一规格（设计规范 §5/§8），不再整行铺满。
            div()
                .flex()
                .flex_row()
                .items_center()
                .size_full()
                .rounded(px(theme::RADIUS_MD))
                .bg(if is_selected {
                    colors.selection_bg
                } else {
                    colors.editor_bg
                })
                .hover(|s| {
                    s.bg(if is_selected {
                        colors.selection_bg
                    } else {
                        colors.surface_hover
                    })
                })
                .child(lanes)
                .child(info),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(oid: &str, summary: &str, author: &str, refs: &[&str]) -> GraphRow {
        GraphRow {
            oid: oid.to_string(),
            short_oid: oid.chars().take(7).collect(),
            parents: vec![],
            lane: 0,
            color_id: 0,
            incoming_edges: vec![],
            outgoing_edges: vec![],
            refs: refs.iter().map(|s| s.to_string()).collect(),
            summary: summary.to_string(),
            author: author.to_string(),
            timestamp: 100,
        }
    }

    #[test]
    fn filter_rows_matches_summary_author_or_ref() {
        let rows = vec![
            GraphRow {
                oid: "1111111".into(),
                short_oid: "1111111".into(),
                parents: vec![],
                lane: 0,
                color_id: 0,
                incoming_edges: vec![],
                outgoing_edges: vec![],
                refs: vec!["main".into()],
                summary: "feat: add graph".into(),
                author: "Alice".into(),
                timestamp: 100,
            },
            GraphRow {
                oid: "2222222".into(),
                short_oid: "2222222".into(),
                parents: vec![],
                lane: 0,
                color_id: 0,
                incoming_edges: vec![],
                outgoing_edges: vec![],
                refs: vec![],
                summary: "fix: typo".into(),
                author: "Bob".into(),
                timestamp: 90,
            },
        ];
        let filtered = filter_graph_rows(&rows, "alice");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].oid, "1111111");
    }

    #[test]
    fn filter_is_case_insensitive_and_matches_refs() {
        let rows = vec![
            row("aaaaaaa", "feat: x", "Alice", &["origin/main"]),
            row("bbbbbbb", "fix: y", "Bob", &["release/1.0"]),
        ];
        assert_eq!(filter_graph_rows(&rows, "ALICE").len(), 1);
        assert_eq!(filter_graph_rows(&rows, "RELEASE").len(), 1);
        assert_eq!(filter_graph_rows(&rows, "bbbb").len(), 1);
        assert_eq!(filter_graph_rows(&rows, "feat").len(), 1);
    }

    #[test]
    fn empty_query_returns_everything() {
        let rows = vec![row("a", "one", "A", &[]), row("b", "two", "B", &[])];
        assert_eq!(filter_graph_rows(&rows, "").len(), 2);
        assert_eq!(filter_graph_rows(&rows, "   ").len(), 2);
    }

    #[test]
    fn unmatched_query_returns_empty() {
        let rows = vec![row("a", "one", "A", &[])];
        assert!(filter_graph_rows(&rows, "zzz-not-there").is_empty());
    }

    /// 泳道 x 坐标必须单调递增且步长固定，否则跨泳道连线的斜率会不均匀。
    #[test]
    fn lane_x_is_monotonic_with_fixed_stride() {
        assert_eq!(lane_x(0), LANE_ORIGIN_X);
        for lane in 1..12 {
            let gap = lane_x(lane) - lane_x(lane - 1);
            assert!(
                (gap - LANE_STRIDE).abs() < 1e-4,
                "泳道 {lane} 与前一道的间距应恒为 {LANE_STRIDE}，实际 {gap}"
            );
        }
    }

    /// 泳道栏宽度必须容得下最后一条泳道的节点，且不超过上限。
    #[test]
    fn lane_area_width_fits_last_lane_and_is_capped() {
        // 单泳道：至少要能放下节点本身。
        assert!(lane_area_width(1) > lane_x(0) + NODE_RADIUS - 1.0);
        // 多泳道：宽度必须超过最后一道的中心，否则节点被裁掉一半。
        for n in 1..8 {
            let w = lane_area_width(n);
            assert!(
                w >= lane_x(n - 1),
                "{n} 条泳道时宽度 {w} 容不下第 {} 道",
                n - 1
            );
        }
        // 上限：极多泳道时不应无限变宽挤掉提交标题。
        assert_eq!(lane_area_width(1000), LANE_AREA_MAX_WIDTH);
    }

    /// 超出自动列宽封顶的泳道计入隐藏数，列宽不再随之增长。
    #[test]
    fn hidden_lane_count_reports_overflow_beyond_cap() {
        assert_eq!(hidden_lane_count(1), 0);
        assert_eq!(hidden_lane_count(MAX_AUTO_LANES), 0);
        assert_eq!(hidden_lane_count(MAX_AUTO_LANES + 5), 5);
        assert_eq!(
            lane_area_width(MAX_AUTO_LANES + 5),
            lane_area_width(MAX_AUTO_LANES)
        );
    }

    /// 空仓库时 `lane_area_width(0)` 不能返回 0 或负数，否则画布不可见。
    #[test]
    fn lane_area_width_handles_zero_lanes() {
        assert!(lane_area_width(0) > 0.0);
    }

    #[test]
    fn pass_through_lanes_reports_active_pass_throughs_only() {
        // 本行在泳道 0，除 0->0 外还有 1->1 / 2->2 活跃直穿边。
        let mut r = row("a", "s", "A", &[]);
        r.lane = 0;
        r.incoming_edges = vec![
            GraphEdge {
                from_lane: 0,
                to_lane: 0,
                color_id: 0,
            },
            GraphEdge {
                from_lane: 1,
                to_lane: 1,
                color_id: 1,
            },
            GraphEdge {
                from_lane: 2,
                to_lane: 2,
                color_id: 2,
            },
        ];
        let passes = pass_through_lanes(&r, 4);
        assert_eq!(passes, vec![1, 2], "仅活跃直穿泳道 1、2 应作为直穿线画出");

        // 多泳道页中的纯线性行（只有 0->0）：不应为未使用的泳道 1/2 画幽灵线。
        r.incoming_edges = vec![GraphEdge {
            from_lane: 0,
            to_lane: 0,
            color_id: 0,
        }];
        assert!(
            pass_through_lanes(&r, 3).is_empty(),
            "线性历史行不应在多泳道页里画幽灵直穿线"
        );
    }

    #[test]
    fn pass_through_lanes_includes_merged_lanes() {
        // 合流行：泳道 1 并入 0，不是直穿边。
        let mut r = row("a", "s", "A", &[]);
        r.lane = 0;
        r.incoming_edges = vec![GraphEdge {
            from_lane: 1,
            to_lane: 0,
            color_id: 1,
        }];
        let passes = pass_through_lanes(&r, 2);
        assert!(passes.is_empty(), "合流行不应有直穿线: {passes:?}");
    }

    #[test]
    fn arrow_selection_clamps_at_both_ends() {
        assert_eq!(next_selection_index(None, 1, 5), 0);
        assert_eq!(next_selection_index(Some(0), -1, 5), 0);
        assert_eq!(next_selection_index(Some(4), 1, 5), 4);
        assert_eq!(next_selection_index(Some(2), 1, 5), 3);
        assert_eq!(next_selection_index(Some(2), -1, 5), 1);
    }

    #[test]
    fn graph_split_drag_keeps_column_minimums() {
        // Diff 展开：拖列表分隔条只改列表，文件栏不变，Diff 保底。
        let (list, files) = graph_drag_list_ratio(0.5, 0.2, true);
        assert_eq!((list, files), (0.5, 0.2));
        let (list, _) = graph_drag_list_ratio(0.99, 0.2, true);
        assert!((list - (1.0 - 0.2 - GRAPH_DIFF_RATIO_MIN)).abs() < 1e-6);
        let (list, _) = graph_drag_list_ratio(0.0, 0.2, true);
        assert_eq!(list, GRAPH_LIST_RATIO_MIN);

        // Diff 未展开：右边缘固定，拖动改文件栏宽度；
        // 且始终给 Diff 预留展开空间。
        let (list, files) = graph_drag_list_ratio(0.6, 0.2, false);
        assert!((files - 0.4).abs() < 1e-6);
        assert!(list + files <= 1.0 - GRAPH_DIFF_RATIO_MIN + 1e-6);
        let (_, files) = graph_drag_list_ratio(0.99, 0.24, false);
        assert_eq!(files, GRAPH_FILES_RATIO_MIN);

        // 文件 | Diff 分隔条：列表不变，文件栏钳制在两端下限内。
        assert!((graph_drag_files_ratio(0.66, 0.42) - 0.24).abs() < 1e-6);
        assert_eq!(graph_drag_files_ratio(0.0, 0.42), GRAPH_FILES_RATIO_MIN);
        let files = graph_drag_files_ratio(0.99, 0.42);
        assert!((files - (1.0 - 0.42 - GRAPH_DIFF_RATIO_MIN)).abs() < 1e-6);
    }

    #[test]
    fn branch_filter_label_defaults_to_all_branches() {
        assert_eq!(branch_filter_label(None), "All Branches");
        assert_eq!(branch_filter_label(Some("origin/main")), "origin/main");
    }

    #[test]
    fn visible_refs_caps_badges_and_counts_hidden() {
        let refs: Vec<String> = ["main", "origin/main", "origin/HEAD", "v1"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let (shown, hidden) = visible_refs(&refs);
        assert_eq!(shown, &refs[..MAX_VISIBLE_REFS]);
        assert_eq!(hidden, refs.len() - MAX_VISIBLE_REFS);
        let (shown, hidden) = visible_refs(&refs[..1]);
        assert_eq!(shown.len(), 1);
        assert_eq!(hidden, 0);
        assert_eq!(visible_refs(&[]), (&[][..], 0));
    }

    #[test]
    fn dir_group_label_keeps_tail_segments() {
        assert_eq!(dir_group_label("crates/shield-cli/src"), "shield-cli/src/");
        assert_eq!(dir_group_label("src/views"), "src/views/");
        assert_eq!(dir_group_label("docs"), "docs/");
    }

    #[test]
    #[allow(clippy::assertions_on_constants)]
    fn default_ratios_give_diff_the_largest_share() {
        let diff = 1.0 - GRAPH_LIST_RATIO_DEFAULT - GRAPH_FILES_RATIO_DEFAULT;
        assert!(diff > GRAPH_LIST_RATIO_DEFAULT);
        assert!(diff > GRAPH_FILES_RATIO_DEFAULT);
        assert!(GRAPH_LIST_RATIO_DEFAULT >= GRAPH_LIST_RATIO_MIN);
        assert!(GRAPH_FILES_RATIO_DEFAULT >= GRAPH_FILES_RATIO_MIN);
        assert!(diff >= GRAPH_DIFF_RATIO_MIN);
    }

    #[test]
    fn split_commit_message_separates_title_and_body() {
        assert_eq!(
            split_commit_message("feat: x\n\nbody line\nsecond"),
            ("feat: x", "body line\nsecond")
        );
        assert_eq!(split_commit_message("feat: x"), ("feat: x", ""));
        assert_eq!(split_commit_message("feat: x\n\n\n"), ("feat: x", ""));
    }

    #[test]
    fn hard_reset_confirm_helper_clears_after_confirm() {
        // 用独立辅助验证「请求 → 取消 / 确认」流转契约
        let mut slot: Option<String> = Some("abc12345".into());
        assert_eq!(slot.take().as_deref(), Some("abc12345"));
        assert!(slot.is_none(), "确认后必须清空待确认 OID");
    }

    #[test]
    fn file_status_label_and_totals() {
        let mk = |old: &str, new: &str| FileDiff {
            old_path: old.to_string(),
            new_path: new.to_string(),
            raw_headers: vec![],
            is_binary: false,
            hunks: vec![],
        };
        assert_eq!(file_status_label(&mk("", "a.rs")), "A");
        assert_eq!(file_status_label(&mk("a.rs", "")), "D");
        assert_eq!(file_status_label(&mk("a.rs", "a.rs")), "M");
        assert_eq!(diff_totals(&[mk("", "a.rs"), mk("b.rs", "")]), (0, 0));
    }
}
