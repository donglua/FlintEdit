//! Side-by-Side Diff 的行对齐与行内字符级高亮。
//!
//! Unified Diff 把连续的新增与删除行各自成块，但并排视图需要「配对」：
//! 一次修改在 Unified 里是一组 `-` 紧跟一组 `+`，在并排视图里应当落在同一行
//! 左右两侧。本模块负责这层转换，并给出每行的行内变更区间。
//!
//! 配对规则：一个变更块（连续的非上下文行）内，按顺序把删除行与新增行一一对应；
//! 多出的一侧补 [Filler] 占位。这是 IDEA / VS Code 通用的做法，可避免
//! 「删 3 增 1」时左右行号错位。

use serde::{Deserialize, Serialize};

use crate::git::diff::{DiffLineKind, FileDiff};

/// 行内字节区间，用于字符级高亮。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineSpan {
    pub byte_start: usize,
    pub byte_end: usize,
}

impl InlineSpan {
    pub fn is_empty(&self) -> bool {
        self.byte_end <= self.byte_start
    }
}

/// 对齐行的类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AlignedRowKind {
    /// 两侧相同。
    Context,
    /// 左右成对修改。
    Modified,
    /// 左侧为空白占位，右侧为新增行。
    Added,
    /// 左侧为删除行，右侧为空白占位。
    Deleted,
    /// Hunk 分隔条。
    HunkHeader,
}

/// 单侧单元格。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlignedSideCell {
    /// 该行在原 Hunk 内的序号，可直接用于 `patch::LineSelection`。
    pub index_in_hunk: usize,
    /// 文件行号（1-based）。
    pub lineno: usize,
    /// 行内容（不含换行符）。
    pub content: String,
    /// 行内变更区间；无变更时为空。
    pub highlights: Vec<InlineSpan>,
    /// 该行之后是否缺少换行符。
    pub no_newline: bool,
}

/// 对齐后的一行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlignedDiffRow {
    pub hunk_index: usize,
    pub kind: AlignedRowKind,
    /// 左侧单元格；`Added` 行为 `None`。
    pub left: Option<AlignedSideCell>,
    /// 右侧单元格；`Deleted` 行为 `None`。
    pub right: Option<AlignedSideCell>,
    /// Hunk 头部的上下文提示，仅供 `HunkHeader` 行使用。
    pub header_context: String,
}

impl AlignedDiffRow {
    /// 该行是否可被勾选暂存/回滚（HunkHeader 与 Context 不可）。
    pub fn is_selectable(&self) -> bool {
        matches!(
            self.kind,
            AlignedRowKind::Modified | AlignedRowKind::Added | AlignedRowKind::Deleted
        )
    }

    /// 可勾选行的 `index_in_hunk`（优先取右侧，其次左侧）。
    pub fn selectable_index(&self) -> Option<usize> {
        if !self.is_selectable() {
            return None;
        }
        self.right
            .as_ref()
            .or(self.left.as_ref())
            .map(|c| c.index_in_hunk)
    }
}

/// 把 `FileDiff` 换成扁平的对齐行序列。
///
/// 每个 Hunk 会先产生一条 `HunkHeader`，便于 UI 在 Hunk 顶部挂
/// Stage / Unstage / Rollback 操作条。
pub fn align_file_diff(diff: &FileDiff) -> Vec<AlignedDiffRow> {
    let mut rows = Vec::new();

    for hunk in &diff.hunks {
        rows.push(AlignedDiffRow {
            hunk_index: hunk.index,
            kind: AlignedRowKind::HunkHeader,
            left: None,
            right: None,
            header_context: hunk.header_context.clone(),
        });

        // 把 Hunk 切成「上下文行」与「变更块」交替。
        let mut i = 0;
        while i < hunk.lines.len() {
            let line = &hunk.lines[i];
            if line.kind == DiffLineKind::Context {
                rows.push(AlignedDiffRow {
                    hunk_index: hunk.index,
                    kind: AlignedRowKind::Context,
                    left: Some(cell(
                        line.index_in_hunk,
                        line.old_lineno,
                        &line.content,
                        line.no_newline,
                    )),
                    right: Some(cell(
                        line.index_in_hunk,
                        line.new_lineno,
                        &line.content,
                        line.no_newline,
                    )),
                    header_context: String::new(),
                });
                i += 1;
                continue;
            }

            // 收集一个连续变更块：删除行在前、新增行在后（git 的固定顺序）。
            let block_start = i;
            let mut deletes = Vec::new();
            let mut adds = Vec::new();
            while i < hunk.lines.len() && hunk.lines[i].kind != DiffLineKind::Context {
                let l = &hunk.lines[i];
                match l.kind {
                    DiffLineKind::Delete => deletes.push(l),
                    DiffLineKind::Add => adds.push(l),
                    DiffLineKind::Context => unreachable!(),
                }
                i += 1;
            }
            debug_assert!(i > block_start);

            let pair_count = deletes.len().max(adds.len());
            for k in 0..pair_count {
                let del = deletes.get(k);
                let add = adds.get(k);

                let (left, right, kind) = match (del, add) {
                    (Some(d), Some(a)) => {
                        let spans = inline_spans(&d.content, &a.content);
                        (
                            Some(AlignedSideCell {
                                index_in_hunk: d.index_in_hunk,
                                lineno: d.old_lineno.unwrap_or(0),
                                content: d.content.clone(),
                                highlights: spans.0,
                                no_newline: d.no_newline,
                            }),
                            Some(AlignedSideCell {
                                index_in_hunk: a.index_in_hunk,
                                lineno: a.new_lineno.unwrap_or(0),
                                content: a.content.clone(),
                                highlights: spans.1,
                                no_newline: a.no_newline,
                            }),
                            AlignedRowKind::Modified,
                        )
                    }
                    (Some(d), None) => (
                        Some(AlignedSideCell {
                            index_in_hunk: d.index_in_hunk,
                            lineno: d.old_lineno.unwrap_or(0),
                            content: d.content.clone(),
                            highlights: Vec::new(),
                            no_newline: d.no_newline,
                        }),
                        None,
                        AlignedRowKind::Deleted,
                    ),
                    (None, Some(a)) => (
                        None,
                        Some(AlignedSideCell {
                            index_in_hunk: a.index_in_hunk,
                            lineno: a.new_lineno.unwrap_or(0),
                            content: a.content.clone(),
                            highlights: Vec::new(),
                            no_newline: a.no_newline,
                        }),
                        AlignedRowKind::Added,
                    ),
                    (None, None) => unreachable!(),
                };

                rows.push(AlignedDiffRow {
                    hunk_index: hunk.index,
                    kind,
                    left,
                    right,
                    header_context: String::new(),
                });
            }
        }
    }

    rows
}

fn cell(
    index_in_hunk: usize,
    lineno: Option<usize>,
    content: &str,
    no_newline: bool,
) -> AlignedSideCell {
    AlignedSideCell {
        index_in_hunk,
        lineno: lineno.unwrap_or(0),
        content: content.to_string(),
        highlights: Vec::new(),
        no_newline,
    }
}

/// 计算两行的行内差异区间，返回 (左侧区间, 右侧区间)。
///
/// 只做单行内的字符级比较：先把两侧切成字符，用公共前后缀剥离，
/// 中间不同的部分即为高亮区间。相比完整 LCS，这对「行内小改」效果相同
/// 但成本是 O(n)，足够支撑滚动时的实时渲染。
pub fn inline_spans(left: &str, right: &str) -> (Vec<InlineSpan>, Vec<InlineSpan>) {
    if left == right {
        return (Vec::new(), Vec::new());
    }

    let lchars: Vec<char> = left.chars().collect();
    let rchars: Vec<char> = right.chars().collect();

    // 公共前缀长度（字符数）。
    let mut prefix = 0;
    while prefix < lchars.len() && prefix < rchars.len() && lchars[prefix] == rchars[prefix] {
        prefix += 1;
    }

    // 公共后缀长度，不能与前缀重叠。
    let mut suffix = 0;
    while suffix < lchars.len() - prefix
        && suffix < rchars.len() - prefix
        && lchars[lchars.len() - 1 - suffix] == rchars[rchars.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let l_start_char = prefix;
    let l_end_char = lchars.len() - suffix;
    let r_start_char = prefix;
    let r_end_char = rchars.len() - suffix;

    // 字符下标的字节位置。
    let to_byte = |chars: &[char], char_idx: usize| -> usize {
        chars.iter().take(char_idx).map(|c| c.len_utf8()).sum()
    };

    let left_span = InlineSpan {
        byte_start: to_byte(&lchars, l_start_char),
        byte_end: to_byte(&lchars, l_end_char),
    };
    let right_span = InlineSpan {
        byte_start: to_byte(&rchars, r_start_char),
        byte_end: to_byte(&rchars, r_end_char),
    };

    let mut l = Vec::new();
    if !left_span.is_empty() {
        l.push(left_span);
    }
    let mut r = Vec::new();
    if !right_span.is_empty() {
        r.push(right_span);
    }
    (l, r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::diff::parse_unified_diff;

    fn rows_from(raw: &str) -> Vec<AlignedDiffRow> {
        let diff = parse_unified_diff(raw).remove(0);
        align_file_diff(&diff)
    }

    #[test]
    fn pairs_delete_and_add_into_modified_row() {
        let rows = rows_from(
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,3 +1,3 @@ fn x\n ctx\n-old\n+new\n tail\n",
        );

        // HunkHeader + Context + Modified + Context
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].kind, AlignedRowKind::HunkHeader);
        assert_eq!(rows[0].header_context, "fn x");
        assert_eq!(rows[1].kind, AlignedRowKind::Context);

        let modified = &rows[2];
        assert_eq!(modified.kind, AlignedRowKind::Modified);
        assert_eq!(modified.left.as_ref().unwrap().content, "old");
        assert_eq!(modified.right.as_ref().unwrap().content, "new");
        assert_eq!(modified.left.as_ref().unwrap().lineno, 2);
        assert_eq!(modified.right.as_ref().unwrap().lineno, 2);
    }

    #[test]
    fn extra_deletes_become_deleted_rows_with_filler() {
        // 删 2 增 1：多出的删除行右侧为空。
        let rows = rows_from(
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,3 +1,2 @@\n-gone1\n-gone2\n+added\n ctx\n",
        );
        let kinds: Vec<_> = rows.iter().map(|r| r.kind).collect();
        assert_eq!(
            kinds,
            vec![
                AlignedRowKind::HunkHeader,
                AlignedRowKind::Modified,
                AlignedRowKind::Deleted,
                AlignedRowKind::Context,
            ]
        );
        assert!(rows[2].right.is_none(), "多出的删除行右侧应为空");
        assert_eq!(rows[2].left.as_ref().unwrap().content, "gone2");
    }

    #[test]
    fn extra_adds_become_added_rows_with_filler() {
        let rows = rows_from(
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,1 +1,3 @@\n-gone\n+new1\n+new2\n ctx\n",
        );
        let kinds: Vec<_> = rows.iter().map(|r| r.kind).collect();
        assert_eq!(
            kinds,
            vec![
                AlignedRowKind::HunkHeader,
                AlignedRowKind::Modified,
                AlignedRowKind::Added,
                AlignedRowKind::Context,
            ]
        );
        assert!(rows[2].left.is_none(), "多出的新增行左侧应为空");
        assert_eq!(rows[2].right.as_ref().unwrap().content, "new2");
    }

    #[test]
    fn pure_insertion_has_no_left_cells() {
        let rows = rows_from(
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,1 +1,2 @@\n ctx\n+inserted\n",
        );
        assert_eq!(rows[1].kind, AlignedRowKind::Context);
        assert_eq!(rows[2].kind, AlignedRowKind::Added);
        assert!(rows[2].left.is_none());
    }

    #[test]
    fn selectable_index_maps_back_to_hunk_line() {
        let rows = rows_from(
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,1 +1,1 @@\n-x\n+y\n",
        );
        let modified = rows
            .iter()
            .find(|r| r.kind == AlignedRowKind::Modified)
            .unwrap();
        // 应能直接喂给 patch::LineSelection。
        assert!(modified.selectable_index().is_some());
        assert!(rows[0].selectable_index().is_none(), "HunkHeader 不可选");
    }

    #[test]
    fn inline_spans_detect_middle_change() {
        let (l, r) = inline_spans("let a = 1;", "let a = 22;");
        assert_eq!(l.len(), 1);
        assert_eq!(r.len(), 1);
        assert_eq!(&"let a = 1;"[l[0].byte_start..l[0].byte_end], "1");
        assert_eq!(&"let a = 22;"[r[0].byte_start..r[0].byte_end], "22");
    }

    #[test]
    fn inline_spans_handle_identical_lines() {
        let (l, r) = inline_spans("same", "same");
        assert!(l.is_empty());
        assert!(r.is_empty());
    }

    #[test]
    fn inline_spans_handle_fully_different_lines() {
        let (l, r) = inline_spans("abc", "xyz");
        assert_eq!(&"abc"[l[0].byte_start..l[0].byte_end], "abc");
        assert_eq!(&"xyz"[r[0].byte_start..r[0].byte_end], "xyz");
    }

    #[test]
    fn inline_spans_are_utf8_safe() {
        // 中文是多字节，字节区间必须落在字符边界上。
        // 「前缀中文后缀」vs「前缀日文后缀」的公共后缀含「文后缀」，
        // 因此只有「中」与「日」不同。
        let (l, r) = inline_spans("前缀中文后缀", "前缀日文后缀");
        let left = &"前缀中文后缀"[l[0].byte_start..l[0].byte_end];
        let right = &"前缀日文后缀"[r[0].byte_start..r[0].byte_end];
        assert_eq!(left, "中");
        assert_eq!(right, "日");

        // 再验一例：差异化在尾部，确认字节偏移随字符宽度正确推进。
        // `alpha` 与 `beta` 共享尾部字符 `a`，故高亮区间为 `alph` 与 `bet`。
        let (l2, r2) = inline_spans("变量名 alpha", "变量名 beta");
        let l2s = &"变量名 alpha"[l2[0].byte_start..l2[0].byte_end];
        let r2s = &"变量名 beta"[r2[0].byte_start..r2[0].byte_end];
        assert_eq!(l2s, "alph");
        assert_eq!(r2s, "bet");
    }

    #[test]
    fn inline_spans_pure_insertion_inside_line() {
        let (l, r) = inline_spans("ab", "axb");
        assert!(l.is_empty(), "纯插入时左侧无高亮");
        assert_eq!(&"axb"[r[0].byte_start..r[0].byte_end], "x");
    }

    #[test]
    fn multiple_hunks_each_get_header() {
        let rows = rows_from(
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,1 +1,1 @@\n-a\n+b\n@@ -10,1 +10,1 @@\n-c\n+d\n",
        );
        let headers: Vec<_> = rows
            .iter()
            .filter(|r| r.kind == AlignedRowKind::HunkHeader)
            .map(|r| r.hunk_index)
            .collect();
        assert_eq!(headers, vec![0, 1]);
    }

    #[test]
    fn crlf_content_is_preserved_in_cells() {
        let rows = rows_from(
            "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1,1 +1,1 @@\n-a\r\n+b\r\n",
        );
        let modified = rows
            .iter()
            .find(|r| r.kind == AlignedRowKind::Modified)
            .unwrap();
        // `\r` 保留，供写回时无损还原。
        assert!(modified.left.as_ref().unwrap().content.ends_with('\r'));
    }
}
