//! 只读分支对比弹窗（三点 `merge-base` 语义）。
//!
//! - 复用 `flint_core::GitRepo::compare_branches(base, head)`，**绝不** checkout
//!   或修改工作区 / Index。
//! - 默认对比规则：`head` 为当前分支，`base` 依次优先取 upstream（若不同于
//!   `head`）、`main`、`master`、`origin/main`、`origin/master`、其他首个分支。
//! - 点击文件通过只读 `diff_view`（`read_only = true`）打开该文件的差异。

use crate::i18n::tr;
use crate::ui_kit::prelude::*;
use crate::ui_kit::theme;
use crate::workbench::dialog_shell as shell;

use flint_core::git::compare::{BranchCompareFile, BranchCompareSummary, CompareFileStatus};
use flint_core::git::repo::GitRepo;

/// 弹窗宽度：比通用列表弹窗略宽，便于长分支名与 `old → new` 路径展示。
const COMPARE_DIALOG_WIDTH: f32 = 640.0;

/// 分支对比弹窗发出的事件。
#[derive(Debug, Clone)]
pub enum BranchCompareEvent {
    OpenDiff {
        base: String,
        head: String,
        file: Box<BranchCompareFile>,
    },
    Dismiss,
}

impl EventEmitter<BranchCompareEvent> for BranchCompareDialog {}

/// 正在选择哪一端的分支下拉列表。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerTarget {
    Base,
    Head,
}

/// 异步对比状态。
#[derive(Debug, Clone)]
pub enum CompareState {
    Idle,
    NotARepo,
    Loading,
    Loaded(BranchCompareSummary),
    Error(String),
}

/// 根据当前 HEAD、可用分支列表与 upstream 计算默认 `(base, head)` 分支对。
pub fn default_branch_pair(
    current_head: &str,
    branches: &[String],
    upstream: Option<&str>,
) -> (String, String) {
    let head = if !current_head.is_empty() && current_head != "(detached)" {
        current_head.to_string()
    } else {
        branches.first().cloned().unwrap_or_default()
    };

    if let Some(up) = upstream {
        if !up.is_empty() && up != head && branches.iter().any(|b| b == up) {
            return (up.to_string(), head);
        }
    }

    for candidate in ["main", "master", "origin/main", "origin/master"] {
        if candidate != head && branches.iter().any(|b| b == candidate) {
            return (candidate.to_string(), head);
        }
    }

    let base = branches
        .iter()
        .find(|b| b.as_str() != head)
        .cloned()
        .unwrap_or_else(|| head.clone());
    (base, head)
}

/// 交换 `base` 与 `head`。
pub fn swap_pair(base: &str, head: &str) -> (String, String) {
    (head.to_string(), base.to_string())
}

/// 文件变更状态短徽章与语义文案。
pub fn status_badge(status: CompareFileStatus) -> (&'static str, &'static str) {
    match status {
        CompareFileStatus::Added => ("A", tr("Added", "新增")),
        CompareFileStatus::Modified => ("M", tr("Modified", "修改")),
        CompareFileStatus::Deleted => ("D", tr("Deleted", "删除")),
        CompareFileStatus::Renamed => ("R", tr("Renamed", "重命名")),
    }
}

/// 文件在对比列表中的展示路径。
pub fn compare_file_display_path(file: &BranchCompareFile) -> String {
    match file.status {
        CompareFileStatus::Renamed if !file.old_path.is_empty() && !file.new_path.is_empty() => {
            format!("{} → {}", file.old_path, file.new_path)
        }
        CompareFileStatus::Deleted if !file.old_path.is_empty() => file.old_path.clone(),
        _ if !file.new_path.is_empty() => file.new_path.clone(),
        _ => file.old_path.clone(),
    }
}

/// 汇总栏文案（文件数、增删行数、领先/落后提交数）。
pub fn format_compare_totals(summary: &BranchCompareSummary, is_zh: bool) -> String {
    let files = summary.files.len();
    let adds = summary.total_additions;
    let dels = summary.total_deletions;
    if is_zh {
        format!(
            "{files} 个文件 · +{adds} -{dels} · 领先 {} / 落后 {}",
            summary.ahead, summary.behind
        )
    } else {
        let noun = if files == 1 { "file" } else { "files" };
        format!(
            "{files} {noun} · +{adds} -{dels} · ahead {} / behind {}",
            summary.ahead, summary.behind
        )
    }
}

fn short_oid(oid: &str) -> &str {
    let end = oid.len().min(7);
    &oid[..end]
}

/// 分支对比弹窗状态。
pub struct BranchCompareDialog {
    pub open: bool,
    pub branches: Vec<String>,
    pub base: String,
    pub head: String,
    pub picking: Option<PickerTarget>,
    pub state: CompareState,
    repo: Option<GitRepo>,
    generation: u64,
    overlay_focus: OverlayFocus,
}

impl Default for BranchCompareDialog {
    fn default() -> Self {
        Self::new()
    }
}

impl BranchCompareDialog {
    pub fn new() -> Self {
        Self {
            open: false,
            branches: Vec::new(),
            base: String::new(),
            head: String::new(),
            picking: None,
            state: CompareState::Idle,
            repo: None,
            generation: 0,
            overlay_focus: OverlayFocus::new(),
        }
    }

    pub fn with_window(_window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self::new()
    }

    pub fn show_and_load(
        &mut self,
        repo: Option<GitRepo>,
        current_head: &str,
        upstream: Option<&str>,
        branches: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open = true;
        self.picking = None;
        self.branches = branches;
        self.repo = repo;
        self.overlay_focus.capture_from(window, &*cx);

        if self.repo.is_none() {
            self.base.clear();
            self.head.clear();
            self.state = CompareState::NotARepo;
            cx.notify();
            return;
        }

        let (base, head) = default_branch_pair(current_head, &self.branches, upstream);
        self.base = base;
        self.head = head;
        self.run_compare(window, cx);
    }

    pub fn hide_and_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open = false;
        self.picking = None;
        self.overlay_focus.restore_to(window, cx);
        cx.notify();
    }

    pub fn swap_and_refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (base, head) = swap_pair(&self.base, &self.head);
        self.base = base;
        self.head = head;
        self.picking = None;
        self.run_compare(window, cx);
    }

    pub fn select_branch(
        &mut self,
        target: PickerTarget,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            PickerTarget::Base => self.base = name,
            PickerTarget::Head => self.head = name,
        }
        self.picking = None;
        self.run_compare(window, cx);
    }

    pub fn run_compare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repo) = self.repo.clone() else {
            self.state = CompareState::NotARepo;
            cx.notify();
            return;
        };
        if self.base.trim().is_empty() || self.head.trim().is_empty() {
            self.state = CompareState::Error(
                tr(
                    "Select both base and target branches",
                    "请选择基准分支与目标分支",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }

        self.generation += 1;
        let gen = self.generation;
        let base = self.base.clone();
        let head = self.head.clone();
        self.state = CompareState::Loading;
        cx.notify();

        let (tx, rx) = std::sync::mpsc::channel::<Result<BranchCompareSummary, String>>();
        std::thread::spawn(move || {
            let res = repo
                .compare_branches(&base, &head)
                .map_err(|e| e.to_string());
            let _ = tx.send(res);
        });

        cx.spawn_in(window, async move |this, cx| {
            let result = loop {
                match rx.try_recv() {
                    Ok(res) => break Some(res),
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(24))
                            .await;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => break None,
                }
            };
            let _ = this.update(cx, |dialog, cx| {
                if dialog.generation != gen {
                    return;
                }
                match result {
                    Some(Ok(summary)) => dialog.state = CompareState::Loaded(summary),
                    Some(Err(err)) => dialog.state = CompareState::Error(err),
                    None => {
                        dialog.state = CompareState::Error(
                            tr("Compare task interrupted", "分支对比任务意外中断").to_string(),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn status_color(status: CompareFileStatus, colors: &theme::FlintEditColors) -> Hsla {
        match status {
            CompareFileStatus::Added => colors.status_added,
            CompareFileStatus::Modified => colors.status_modified,
            CompareFileStatus::Deleted => colors.status_deleted,
            CompareFileStatus::Renamed => colors.status_renamed,
        }
    }
}

impl Render for BranchCompareDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.open {
            return div().into_any_element();
        }
        let colors = theme::colors(cx);
        let is_zh = crate::i18n::is_zh();

        let title = tr("Compare Branches", "分支对比");
        let hint = tr(
            "Read-only (merge-base) · Esc to close",
            "只读（merge-base）· Esc 关闭",
        );

        let base_label = if self.base.is_empty() {
            tr("Base", "基准").to_string()
        } else {
            self.base.clone()
        };
        let head_label = if self.head.is_empty() {
            tr("Target", "目标").to_string()
        } else {
            self.head.clone()
        };
        let selector_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                div()
                    .id("compare-base-picker")
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .py_1p5()
                    .rounded(px(theme::RADIUS_MD))
                    .border_1()
                    .border_color(if self.picking == Some(PickerTarget::Base) {
                        colors.accent
                    } else {
                        colors.border
                    })
                    .bg(colors.surface_hover)
                    .cursor_pointer()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.picking = if this.picking == Some(PickerTarget::Base) {
                            None
                        } else {
                            Some(PickerTarget::Base)
                        };
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(tr("base:", "基准:")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme::ui_font_size()))
                            .text_color(colors.text)
                            .child(base_label),
                    ),
            )
            .child(
                FlintButton::new("⇄")
                    .variant(ButtonVariant::Ghost)
                    .size(ButtonSize::Xs)
                    .tooltip(tr("Swap base and target", "交换基准与目标"))
                    .render(&colors)
                    .id("compare-swap-button")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.swap_and_refresh(window, cx);
                    })),
            )
            .child(
                div()
                    .id("compare-head-picker")
                    .flex_1()
                    .min_w_0()
                    .px_2()
                    .py_1p5()
                    .rounded(px(theme::RADIUS_MD))
                    .border_1()
                    .border_color(if self.picking == Some(PickerTarget::Head) {
                        colors.accent
                    } else {
                        colors.border
                    })
                    .bg(colors.surface_hover)
                    .cursor_pointer()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.picking = if this.picking == Some(PickerTarget::Head) {
                            None
                        } else {
                            Some(PickerTarget::Head)
                        };
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(tr("target:", "目标:")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme::ui_font_size()))
                            .text_color(colors.text)
                            .child(head_label),
                    ),
            )
            .child(
                FlintButton::new(tr("Refresh", "刷新"))
                    .variant(ButtonVariant::Secondary)
                    .size(ButtonSize::Xs)
                    .render(&colors)
                    .id("compare-refresh-button")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.run_compare(window, cx);
                    })),
            );

        let picker_list = self.picking.map(|target| {
            let current = match target {
                PickerTarget::Base => self.base.clone(),
                PickerTarget::Head => self.head.clone(),
            };
            let mut list = div()
                .id("compare-branch-list")
                .max_h(px(220.0))
                .overflow_y_scroll()
                .rounded(px(theme::RADIUS_MD))
                .border_1()
                .border_color(colors.border)
                .bg(colors.surface_overlay)
                .p_1()
                .flex()
                .flex_col()
                .gap_0p5();
            for (idx, branch) in self.branches.iter().enumerate() {
                let active = *branch == current;
                let branch_name = branch.clone();
                list = list.child(
                    shell::list_row(format!("compare-branch-opt-{idx}"), active, cx)
                        .flex()
                        .flex_row()
                        .items_center()
                        .min_w_0()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.select_branch(target, branch_name.clone(), window, cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(colors.text)
                                .child(branch.clone()),
                        ),
                );
            }
            list
        });

        let body: AnyElement = match &self.state {
            CompareState::Idle | CompareState::Loading => div()
                .py_6()
                .flex()
                .justify_center()
                .text_size(px(theme::ui_font_size()))
                .text_color(colors.text_muted)
                .child(tr("Comparing branches…", "正在对比分支…"))
                .into_any_element(),
            CompareState::NotARepo => div()
                .py_6()
                .flex()
                .justify_center()
                .text_size(px(theme::ui_font_size()))
                .text_color(colors.text_muted)
                .child(tr(
                    "Open a Git repository to compare branches",
                    "请先打开一个 Git 仓库再进行分支对比",
                ))
                .into_any_element(),
            CompareState::Error(err) => div()
                .p_3()
                .rounded(px(theme::RADIUS_MD))
                .bg(colors.surface_hover)
                .child(shell::error_text(err.clone(), cx))
                .into_any_element(),
            CompareState::Loaded(summary) if summary.is_empty() => div()
                .py_6()
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .text_size(px(theme::ui_font_size()))
                        .text_color(colors.text_secondary)
                        .child(tr(
                            "No differences between these branches",
                            "两个分支之间没有差异",
                        )),
                )
                .child(
                    div()
                        .text_size(px(theme::ui_font_size_xs()))
                        .text_color(colors.text_muted)
                        .child(format!("merge-base {}", short_oid(&summary.merge_base))),
                )
                .into_any_element(),
            CompareState::Loaded(summary) => {
                let totals = format_compare_totals(summary, is_zh);
                let merge_base_text = format!("merge-base {}", short_oid(&summary.merge_base));
                let mut rows = div()
                    .id("compare-file-list")
                    .max_h(px(shell::DIALOG_LIST_MAX_H))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_0p5();
                for (idx, file) in summary.files.iter().enumerate() {
                    let (badge, badge_tip) = status_badge(file.status);
                    let badge_color = Self::status_color(file.status, &colors);
                    let path_text = compare_file_display_path(file);
                    let base = summary.base.clone();
                    let head = summary.head.clone();
                    let file_clone = file.clone();
                    let stats = if file.is_binary {
                        tr("binary", "二进制").to_string()
                    } else {
                        format!("+{} -{}", file.additions, file.deletions)
                    };
                    rows = rows.child(
                        shell::list_row(format!("compare-file-{idx}"), false, cx)
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .flex_shrink_0()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.hide_and_restore(window, cx);
                                cx.emit(BranchCompareEvent::OpenDiff {
                                    base: base.clone(),
                                    head: head.clone(),
                                    file: Box::new(file_clone.clone()),
                                });
                            }))
                            .child(attach_tooltip(
                                div()
                                    .flex_shrink_0()
                                    .w(px(18.0))
                                    .text_center()
                                    .text_size(px(theme::ui_font_size_xs()))
                                    .text_color(badge_color)
                                    .child(SharedString::from(badge)),
                                badge_tip,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(if file.status == CompareFileStatus::Deleted {
                                        colors.text_muted
                                    } else {
                                        colors.text
                                    })
                                    .when(file.status == CompareFileStatus::Deleted, |d| {
                                        d.line_through()
                                    })
                                    .child(path_text),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(theme::ui_font_size_xs()))
                                    .text_color(colors.text_muted)
                                    .child(stats),
                            ),
                    );
                }
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .text_size(px(theme::ui_font_size_xs()))
                            .text_color(colors.text_muted)
                            .child(totals)
                            .child(merge_base_text),
                    )
                    .child(rows)
                    .into_any_element()
            }
        };

        let footer = div().flex().flex_row().justify_end().gap_2().child(
            shell::dialog_button(
                "compare-close-button",
                tr("Close", "关闭"),
                ButtonVariant::Secondary,
                window,
                cx,
            )
            .on_click(cx.listener(|this, _, window, cx| {
                this.hide_and_restore(window, cx);
                cx.emit(BranchCompareEvent::Dismiss);
            })),
        );

        shell::card("branch-compare-card", COMPARE_DIALOG_WIDTH, cx)
            .child(shell::header(title, hint, cx))
            .child(selector_row)
            .children(picker_list)
            .child(body)
            .child(footer)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flint_core::git::diff::FileDiff;

    fn sample_file(status: CompareFileStatus, old: &str, new: &str) -> BranchCompareFile {
        BranchCompareFile {
            status,
            old_path: old.to_string(),
            new_path: new.to_string(),
            additions: 3,
            deletions: 1,
            is_binary: false,
            diff: FileDiff {
                old_path: old.to_string(),
                new_path: new.to_string(),
                is_binary: false,
                raw_headers: Vec::new(),
                hunks: Vec::new(),
            },
        }
    }

    #[test]
    fn default_branch_pair_prefers_upstream_then_main() {
        let branches = vec![
            "main".to_string(),
            "feat/ui".to_string(),
            "origin/feat/ui".to_string(),
        ];
        assert_eq!(
            default_branch_pair("feat/ui", &branches, Some("origin/feat/ui")),
            ("origin/feat/ui".to_string(), "feat/ui".to_string())
        );
        assert_eq!(
            default_branch_pair("feat/ui", &branches, None),
            ("main".to_string(), "feat/ui".to_string())
        );
        assert_eq!(
            default_branch_pair("main", &branches, None),
            ("feat/ui".to_string(), "main".to_string())
        );
    }

    #[test]
    fn swap_pair_reverses_order() {
        assert_eq!(
            swap_pair("main", "feat/ui"),
            ("feat/ui".to_string(), "main".to_string())
        );
    }

    #[test]
    fn display_path_handles_renamed_and_deleted() {
        assert_eq!(
            compare_file_display_path(&sample_file(
                CompareFileStatus::Renamed,
                "src/old.rs",
                "src/new.rs"
            )),
            "src/old.rs → src/new.rs"
        );
        assert_eq!(
            compare_file_display_path(&sample_file(
                CompareFileStatus::Deleted,
                "src/gone.rs",
                "/dev/null"
            )),
            "src/gone.rs"
        );
    }

    #[test]
    fn format_totals_matches_locale() {
        let summary = BranchCompareSummary {
            base: "main".to_string(),
            head: "feat".to_string(),
            merge_base: "abcdef123456".to_string(),
            behind: 1,
            ahead: 2,
            files: vec![sample_file(CompareFileStatus::Modified, "a.rs", "a.rs")],
            total_additions: 3,
            total_deletions: 1,
        };
        assert_eq!(
            format_compare_totals(&summary, false),
            "1 file · +3 -1 · ahead 2 / behind 1"
        );
        assert_eq!(
            format_compare_totals(&summary, true),
            "1 个文件 · +3 -1 · 领先 2 / 落后 1"
        );
    }
}
