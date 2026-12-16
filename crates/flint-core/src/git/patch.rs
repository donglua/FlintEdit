use crate::error::{GitError, Result};
use crate::git::diff::{DiffHunk, DiffLineKind, FileDiff};
use std::collections::{BTreeMap, HashSet};

/// 补丁合成方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatchDirection {
    /// 正向：把选中的改动推进 Index（`git apply --cached`）。
    Forward,
    /// 反向：配合 `--reverse` 从 Index 撤出改动（Unstage），
    /// 或直接回滚工作区改动（Discard）。
    Reverse,
}

/// 选中集合：`hunk_index -> 该 Hunk 内被选中行的 index_in_hunk`。
pub type LineSelection = BTreeMap<usize, HashSet<usize>>;

/// 选中整个 Hunk 的全部变更行（Context 行始终保留，无需选中）。
pub fn select_entire_hunk(hunk: &DiffHunk) -> LineSelection {
    let mut set = HashSet::new();
    for line in &hunk.lines {
        if line.kind != DiffLineKind::Context {
            set.insert(line.index_in_hunk);
        }
    }
    let mut map = BTreeMap::new();
    if !set.is_empty() {
        map.insert(hunk.index, set);
    }
    map
}

/// 选中整个文件的所有变更行。
pub fn select_entire_file(diff: &FileDiff) -> LineSelection {
    let mut map = LineSelection::new();
    for hunk in &diff.hunks {
        for line in &hunk.lines {
            if line.kind != DiffLineKind::Context {
                map.entry(hunk.index)
                    .or_default()
                    .insert(line.index_in_hunk);
            }
        }
    }
    map
}

/// 按文件真实行号反查 Hunk 内索引。
///
/// UI 上用户在左栏看到的行号是旧文件行号，右栏是新文件行号，两者都可能被勾选，
/// 因此两个集合都要传入。删除行匹配旧行号，新增行匹配新行号。
///
/// **删/增配对（审计 #10，数据正确性）**：一个变更块（连续的非上下文行）内，
/// 删除行与新增行按顺序一一对应（与 `align` 的 Modified 行配对规则一致）。
/// 选中配对中的任意一侧时，另一侧自动连带选中——只暂存删除行会把旧行删掉
/// 却不写入新行，提交出缺行代码；只暂存新增行则会新旧两行并存。超出配对数
/// 的纯删除/纯新增行没有对应行，仍可单独选中。暂存、取消暂存、行级回滚
/// 都经此函数，是配对语义的唯一收口，UI 勾选同步只是让所见与所为一致。
pub fn select_by_file_lines(
    diff: &FileDiff,
    selected_old_lines: &HashSet<usize>,
    selected_new_lines: &HashSet<usize>,
) -> LineSelection {
    let mut selection = LineSelection::new();
    for hunk in &diff.hunks {
        let mut i = 0;
        while i < hunk.lines.len() {
            if hunk.lines[i].kind == DiffLineKind::Context {
                i += 1;
                continue;
            }
            // 收集一个连续变更块，块内删除/新增各自按出现顺序配对。
            let mut deletes = Vec::new();
            let mut adds = Vec::new();
            while i < hunk.lines.len() && hunk.lines[i].kind != DiffLineKind::Context {
                let line = &hunk.lines[i];
                match line.kind {
                    DiffLineKind::Delete => deletes.push(line),
                    DiffLineKind::Add => adds.push(line),
                    DiffLineKind::Context => unreachable!(),
                }
                i += 1;
            }
            let pair_count = deletes.len().min(adds.len());
            // 无末尾换行边界：删除行带 no_newline 时，选中块内任意
            // 新增行都必须连带选中该删除行与其配对新增行。否则补丁
            // 把旧行降级为上下文并带 \ No newline 标记，apply 成功
            // 却把两行粘成一行（静默改坏）。反向（unstage/discard）
            // 同理，新增行带标记时连带其配对删除行。
            let block_hit = deletes.iter().any(|l| {
                l.old_lineno
                    .is_some_and(|n| selected_old_lines.contains(&n))
            }) || adds.iter().any(|l| {
                l.new_lineno
                    .is_some_and(|n| selected_new_lines.contains(&n))
            });
            // 边界强制为块级：块内任一选中即连带全部边界配对。
            // 方向保守（多暂存、可再取消，无数据丢失）；一块内
            // 多边界配对极罕见，过选是有意为之。
            let boundary_pairs: Vec<usize> = (0..pair_count)
                .filter(|&k| deletes[k].no_newline || adds[k].no_newline)
                .collect();
            for k in 0..deletes.len().max(adds.len()) {
                let del = deletes.get(k);
                let add = adds.get(k);
                let del_hit = del.is_some_and(|l| {
                    l.old_lineno
                        .is_some_and(|n| selected_old_lines.contains(&n))
                });
                let add_hit = add.is_some_and(|l| {
                    l.new_lineno
                        .is_some_and(|n| selected_new_lines.contains(&n))
                });
                // 配对行任一侧命中，两侧一起入选；纯删/纯增行只看自己。
                let paired = k < pair_count;
                let boundary_forced = block_hit && boundary_pairs.contains(&k);
                let del_hit = del_hit || boundary_forced;
                let add_hit = add_hit || boundary_forced;
                if del_hit || (paired && add_hit) {
                    if let Some(l) = del {
                        selection
                            .entry(hunk.index)
                            .or_default()
                            .insert(l.index_in_hunk);
                    }
                }
                if add_hit || (paired && del_hit) {
                    if let Some(l) = add {
                        selection
                            .entry(hunk.index)
                            .or_default()
                            .insert(l.index_in_hunk);
                    }
                }
            }
        }
    }
    selection
}

/// 按选中行号合成可直接交给 `git apply` 的 Unified Diff 文本。
///
/// 行变换规则严格对称，这是行级暂存与行级回滚能共用一套代码的原因：
///
/// | 原行 | 是否选中 | Forward | Reverse |
/// | --- | --- | --- | --- |
/// | Context | — | `' '` | `' '` |
/// | Add | 是 | `'+'` | `'+'` |
/// | Add | 否 | 丢弃 | 转为 `' '` |
/// | Delete | 是 | `'-'` | `'-'` |
/// | Delete | 否 | 转为 `' '` | 丢弃 |
///
/// 由此可得两个不变量：Forward 输出的 `old_count` 恒等于原 Hunk 的 `old_count`，
/// Reverse 输出的 `new_count` 恒等于原 Hunk 的 `new_count`。行号锚定因此只用一侧，
/// 另一侧靠 `cumulative_delta` 逐 Hunk 累积偏移。
pub fn build_partial_patch(
    diff: &FileDiff,
    selection: &LineSelection,
    direction: PatchDirection,
) -> Result<String> {
    let mut body_out = String::new();
    // 已输出 Hunk 造成的行数偏移，用于修正后续 Hunk 的对侧起始行号。
    let mut cumulative_delta: isize = 0;
    let mut emitted_hunks = 0usize;
    let mut total_new_count = 0usize;

    for hunk in &diff.hunks {
        let Some(selected) = selection.get(&hunk.index) else {
            continue;
        };
        if selected.is_empty() {
            continue;
        }

        let mut body = String::new();
        let mut old_count = 0usize;
        let mut new_count = 0usize;
        let mut has_effective_change = false;

        for line in &hunk.lines {
            let is_selected = selected.contains(&line.index_in_hunk);
            let prefix = match (direction, line.kind, is_selected) {
                (_, DiffLineKind::Context, _) => Some(' '),

                (PatchDirection::Forward, DiffLineKind::Add, true) => {
                    has_effective_change = true;
                    Some('+')
                }
                // 未选中的新增行不能进 Index：直接不输出。
                (PatchDirection::Forward, DiffLineKind::Add, false) => None,
                (PatchDirection::Forward, DiffLineKind::Delete, true) => {
                    has_effective_change = true;
                    Some('-')
                }
                // 未选中的删除行要继续留在 Index：降级为上下文行。
                (PatchDirection::Forward, DiffLineKind::Delete, false) => Some(' '),

                (PatchDirection::Reverse, DiffLineKind::Add, true) => {
                    has_effective_change = true;
                    Some('+')
                }
                // 未选中的新增行要保持存在于 Index：降级为上下文行。
                (PatchDirection::Reverse, DiffLineKind::Add, false) => Some(' '),
                (PatchDirection::Reverse, DiffLineKind::Delete, true) => {
                    has_effective_change = true;
                    Some('-')
                }
                (PatchDirection::Reverse, DiffLineKind::Delete, false) => None,
            };

            if let Some(prefix) = prefix {
                match prefix {
                    ' ' => {
                        old_count += 1;
                        new_count += 1;
                    }
                    '-' => old_count += 1,
                    '+' => new_count += 1,
                    _ => unreachable!(),
                }
                body.push(prefix);
                body.push_str(&line.content);
                body.push('\n');
                // \ No newline 标记只在行前缀保持原侧极性时输出：
                // Context 原行、选中的 Delete（-）、选中的 Add（+）。
                // 未选中行降级为上下文时标记会让 apply 把下一行
                // 粘到本行尾（静默改坏），必须丢弃；此时补丁至多
                // apply 失败，不会写坏 Index/工作区。
                let keep_marker = match line.kind {
                    DiffLineKind::Context => prefix == ' ',
                    DiffLineKind::Delete => prefix == '-',
                    DiffLineKind::Add => prefix == '+',
                };
                if line.no_newline && keep_marker {
                    body.push_str("\\ No newline at end of file\n");
                }
            }
        }

        // 只有上下文行的 Hunk 对补丁毫无意义，反而会让 git apply 报错。
        if !has_effective_change {
            continue;
        }

        // 行号语义：`@@ -l,s +l,s @@` 的左侧是**源文件**坐标，右侧是**结果文件**坐标。
        //
        // 正向补丁的源文件是原始旧文件，因此 `old_start` 直接沿用，不能偏移；
        // 反向补丁由 `git apply --reverse` 执行，git 会把 `+` 侧当作源，因此
        // `new_start` 直接沿用。另一侧才是「结果」坐标，需要减去未选中的行、
        // 加上已选中的行，靠 cumulative_delta 逐 Hunk 累积。
        let (old_start, new_start) = match direction {
            PatchDirection::Forward => {
                let new_anchor = shift_start(hunk.old_start, cumulative_delta);
                cumulative_delta += new_count as isize - old_count as isize;
                (
                    zero_range_start(hunk.old_start, old_count),
                    zero_range_start(new_anchor, new_count),
                )
            }
            PatchDirection::Reverse => {
                let old_anchor = shift_start(hunk.new_start, cumulative_delta);
                cumulative_delta += old_count as isize - new_count as isize;
                (
                    zero_range_start(old_anchor, old_count),
                    zero_range_start(hunk.new_start, new_count),
                )
            }
        };

        body_out.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            old_start, old_count, new_start, new_count
        ));
        body_out.push_str(&body);
        emitted_hunks += 1;
        total_new_count += new_count;
    }

    if emitted_hunks == 0 {
        return Err(GitError::EmptyPatch);
    }

    let mut patch = String::new();
    let mut has_minus_header = false;
    let mut has_plus_header = false;

    for header in &diff.raw_headers {
        if header.starts_with("diff --git ") {
            patch.push_str(header);
            patch.push('\n');
        } else if header.starts_with("--- ") {
            // `--- /dev/null` 表示「索引中原本没有这个文件」，但部分补丁的每一行
            // 都必须能对应到索引里已存在的条目：已跟踪文件，或由 `git add -N`
            // 建好占位的未跟踪文件。保留 /dev/null 会让 `git apply --cached`
            // 报 `dev/null: does not exist in index`，因此这里改写成右侧路径。
            if header.trim_end() == "--- /dev/null" {
                continue;
            }
            has_minus_header = true;
            patch.push_str(header);
            patch.push('\n');
        } else if header.starts_with("+++ ") {
            // 对已删除文件做部分暂存时，右侧仍有保留行（total_new_count > 0），
            // 不能保留 `+++ /dev/null`，需改写为目标路径，否则 git apply 报错。
            if header.trim_end() == "+++ /dev/null" && total_new_count > 0 {
                continue;
            }
            has_plus_header = true;
            patch.push_str(header);
            patch.push('\n');
        }
        // index / mode / similarity 头一律丢弃：部分补丁的 blob hash 与
        // 原始 diff 不再一致，带上反而会让 `git apply --index` 校验失败。
    }

    if !has_minus_header && !diff.old_path.is_empty() {
        patch.push_str(&format!("--- a/{}\n", diff.old_path));
    }
    if !has_plus_header && !diff.new_path.is_empty() {
        patch.push_str(&format!("+++ b/{}\n", diff.new_path));
    }

    patch.push_str(&body_out);
    Ok(patch)
}

/// 长度为 0 的区段按约定写成「起始行 − 1」，避免 git 把插入点算错一行。
fn zero_range_start(start: usize, count: usize) -> usize {
    if count == 0 {
        start.saturating_sub(1)
    } else {
        start
    }
}

/// 把 1-based 起始行按偏移量平移，并夹到合法下界。
fn shift_start(start: usize, delta: isize) -> usize {
    let shifted = start as isize + delta;
    shifted.max(1) as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::diff::parse_unified_diff;

    fn sample_diff() -> FileDiff {
        let raw = "\
diff --git a/demo.rs b/demo.rs
--- a/demo.rs
+++ b/demo.rs
@@ -1,3 +1,3 @@
 ctx1
-old2
+new2
 ctx3
";
        parse_unified_diff(raw).remove(0)
    }

    fn select_only_add() -> LineSelection {
        let mut map = LineSelection::new();
        let mut set = HashSet::new();
        set.insert(2); // index 2 = "+new2"
        map.insert(0, set);
        map
    }

    fn select_only_delete() -> LineSelection {
        let mut map = LineSelection::new();
        let mut set = HashSet::new();
        set.insert(1); // index 1 = "-old2"
        map.insert(0, set);
        map
    }

    #[test]
    fn forward_with_both_lines_selected_keeps_pair() {
        let diff = sample_diff();
        let sel = select_entire_file(&diff);
        let patch = build_partial_patch(&diff, &sel, PatchDirection::Forward).unwrap();
        assert!(patch.contains("@@ -1,3 +1,3 @@"));
        assert!(patch.contains("-old2\n"));
        assert!(patch.contains("+new2\n"));
    }

    #[test]
    fn forward_with_only_add_demotes_delete_to_context() {
        let diff = sample_diff();
        let sel = select_only_add();
        let patch = build_partial_patch(&diff, &sel, PatchDirection::Forward).unwrap();
        // 未选中的删除行降级为上下文，old_count 仍为 3，new_count 变为 4。
        assert!(patch.contains("@@ -1,3 +1,4 @@"), "patch was:\n{patch}");
        assert!(!patch.contains("-old2"));
        assert!(patch.contains(" old2\n"));
        assert!(patch.contains("+new2\n"));
    }

    #[test]
    fn forward_with_only_delete_drops_add_line() {
        let diff = sample_diff();
        let sel = select_only_delete();
        let patch = build_partial_patch(&diff, &sel, PatchDirection::Forward).unwrap();
        assert!(patch.contains("@@ -1,3 +1,2 @@"), "patch was:\n{patch}");
        assert!(patch.contains("-old2\n"));
        assert!(!patch.contains("+new2"));
    }

    #[test]
    fn reverse_with_only_add_drops_the_delete_line() {
        let diff = sample_diff();
        let sel = select_only_add();
        let patch = build_partial_patch(&diff, &sel, PatchDirection::Reverse).unwrap();
        // 反向应用只需「从 Index 抹掉 new2」：保留 +new2 作为匹配锚点，
        // 未选中的删除行（old2）不能出现，否则会把删除动作也一并撤销。
        assert!(patch.contains("+new2\n"), "patch was:\n{patch}");
        assert!(!patch.contains("old2"), "patch was:\n{patch}");
        assert!(patch.contains(" ctx1\n"));
        assert!(patch.contains(" ctx3\n"));
    }

    #[test]
    fn empty_selection_is_an_error() {
        let diff = sample_diff();
        let sel = LineSelection::new();
        assert!(matches!(
            build_partial_patch(&diff, &sel, PatchDirection::Forward),
            Err(GitError::EmptyPatch)
        ));
    }

    #[test]
    fn selection_of_context_only_is_an_error() {
        let diff = sample_diff();
        let mut map = LineSelection::new();
        map.insert(0, HashSet::from([0usize, 3])); // 只有两个上下文行
        assert!(matches!(
            build_partial_patch(&diff, &map, PatchDirection::Forward),
            Err(GitError::EmptyPatch)
        ));
    }

    #[test]
    fn discards_index_and_mode_headers() {
        let raw = "\
diff --git a/x.rs b/x.rs
old mode 100644
new mode 100755
index aaaaaaa..bbbbbbb 100644
--- a/x.rs
+++ b/x.rs
@@ -1 +1 @@
-a
+b
";
        let diff = parse_unified_diff(raw).remove(0);
        let patch = build_partial_patch(&diff, &select_entire_file(&diff), PatchDirection::Forward)
            .unwrap();
        assert!(!patch.contains("index aaaaaaa"));
        assert!(!patch.contains("old mode"));
        assert!(patch.contains("--- a/x.rs"));
        assert!(patch.contains("+++ b/x.rs"));
    }

    #[test]
    fn skips_unselected_hunks() {
        // 只选中第一个 Hunk 时，第二个 Hunk 不应出现在补丁里。
        let raw = "\
diff --git a/m.rs b/m.rs
--- a/m.rs
+++ b/m.rs
@@ -1,1 +1,2 @@
 keep
+added
@@ -10,1 +11,1 @@
-a
+b
";
        let diff = parse_unified_diff(raw).remove(0);
        let mut map = LineSelection::new();
        map.insert(0, HashSet::from([1usize])); // 只选 "+added"
        let patch = build_partial_patch(&diff, &map, PatchDirection::Forward).unwrap();
        assert!(patch.contains("@@ -1,1 +1,2 @@"), "patch was:\n{patch}");
        assert!(!patch.contains("-a\n"), "patch was:\n{patch}");
        assert!(!patch.contains("+b\n"), "patch was:\n{patch}");
    }

    #[test]
    fn cumulative_delta_offsets_second_hunk() {
        // 第一个 Hunk 净 +1 行后，第二个 Hunk 的 new_start 必须整体后移一位。
        let raw = "\
diff --git a/m.rs b/m.rs
--- a/m.rs
+++ b/m.rs
@@ -1,1 +1,2 @@
 keep
+added
@@ -10,1 +11,1 @@
-a
+b
";
        let diff = parse_unified_diff(raw).remove(0);
        let mut map = LineSelection::new();
        map.insert(0, HashSet::from([1usize])); // Hunk0 只选 "+added"
        map.insert(1, HashSet::from([0usize, 1usize])); // Hunk1 有 "-a"(0) 与 "+b"(1) 两行
        let patch = build_partial_patch(&diff, &map, PatchDirection::Forward).unwrap();
        assert!(patch.contains("@@ -1,1 +1,2 @@"), "patch was:\n{patch}");
        // 原 new_start 是 11（已包含原 Hunk0 的 +1）；本补丁 Hunk0 同样净增 1 行，
        // 因此维持 11 而不是再叠加一次。
        assert!(patch.contains("@@ -10,1 +11,1 @@"), "patch was:\n{patch}");
        assert!(patch.contains("-a\n"));
        assert!(patch.contains("+b\n"));
    }

    #[test]
    fn cumulative_delta_compensates_when_earlier_hunk_gains_more_lines() {
        // Hunk0 只暂存新增行 → 净 +1；原 diff 里 Hunk1 的 new_start 也是 +1。
        // 若 Hunk0 额外多出一行新增（净 +2），Hunk1 的 new_start 必须后移到 12。
        let raw = "\
diff --git a/m.rs b/m.rs
--- a/m.rs
+++ b/m.rs
@@ -1,1 +1,1 @@
 keep
@@ -10,1 +10,1 @@
-a
+b
";
        let diff = parse_unified_diff(raw).remove(0);
        let mut map = LineSelection::new();
        map.insert(1, HashSet::from([0usize, 1usize]));
        // 手工把 Hunk0 改造成净增 2 行的场景：插入两行新增，并同步计数。
        let mut diff = diff;
        diff.hunks[0].new_count = 3;
        diff.hunks[0].lines = vec![
            crate::git::diff::DiffLine {
                index_in_hunk: 0,
                kind: DiffLineKind::Context,
                old_lineno: Some(1),
                new_lineno: Some(1),
                content: "keep".into(),
                no_newline: false,
            },
            crate::git::diff::DiffLine {
                index_in_hunk: 1,
                kind: DiffLineKind::Add,
                old_lineno: None,
                new_lineno: Some(2),
                content: "x".into(),
                no_newline: false,
            },
            crate::git::diff::DiffLine {
                index_in_hunk: 2,
                kind: DiffLineKind::Add,
                old_lineno: None,
                new_lineno: Some(3),
                content: "y".into(),
                no_newline: false,
            },
        ];
        map.insert(0, HashSet::from([1usize, 2usize]));

        let patch = build_partial_patch(&diff, &map, PatchDirection::Forward).unwrap();
        assert!(patch.contains("@@ -1,1 +1,3 @@"), "patch was:\n{patch}");
        assert!(patch.contains("@@ -10,1 +12,1 @@"), "patch was:\n{patch}");
    }

    #[test]
    fn select_by_file_lines_maps_old_and_new_sides() {
        let diff = sample_diff();
        let sel = select_by_file_lines(
            &diff,
            &HashSet::from([2usize]), // 旧文件第 2 行 = "-old2"
            &HashSet::new(),
        );
        assert!(sel.get(&0).unwrap().contains(&1));

        let sel2 = select_by_file_lines(
            &diff,
            &HashSet::new(),
            &HashSet::from([2usize]), // 新文件第 2 行 = "+new2"
        );
        assert!(sel2.get(&0).unwrap().contains(&2));
    }

    /// 审计 #10：只勾删除行必须连带对应新增行，否则暂存进 Index 的
    /// 是「删旧行、不写新行」，提交出缺行代码。反之只勾新增行也要
    /// 连带删除行，避免新旧并存。
    #[test]
    fn select_by_file_lines_pairs_delete_and_add() {
        let diff = sample_diff();
        let only_delete = select_by_file_lines(&diff, &HashSet::from([2usize]), &HashSet::new());
        assert_eq!(
            only_delete.get(&0).unwrap(),
            &HashSet::from([1usize, 2]),
            "只勾删除行应连带新增行（index 1 与 2）"
        );
        let only_add = select_by_file_lines(&diff, &HashSet::new(), &HashSet::from([2usize]));
        assert_eq!(
            only_add.get(&0).unwrap(),
            &HashSet::from([1usize, 2]),
            "只勾新增行应连带删除行（index 1 与 2）"
        );
        // 配对后合成的正向补丁是完整的替换，不缺行。
        let patch = build_partial_patch(&diff, &only_delete, PatchDirection::Forward).unwrap();
        assert!(patch.contains("-old2\n"), "patch was:\n{patch}");
        assert!(patch.contains("+new2\n"), "patch was:\n{patch}");
    }

    /// 删 2 增 1：第一对配对，第二条删除是纯删除，可单独选中；
    /// 勾新增行只连带第一条删除，不把纯删除也拉进来。
    #[test]
    fn select_by_file_lines_excess_delete_stays_independent() {
        let raw = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,3 +1,2 @@
-gone1
-gone2
+added
 ctx
";
        let diff = parse_unified_diff(raw).remove(0);
        // 只勾纯删除行 gone2（旧行号 2，index 1）：不连带任何新增。
        let sel = select_by_file_lines(&diff, &HashSet::from([2usize]), &HashSet::new());
        assert_eq!(sel.get(&0).unwrap(), &HashSet::from([1usize]));
        // 只勾新增行 added（新行号 1，index 2）：连带 gone1（index 0），
        // 不连带 gone2。
        let sel = select_by_file_lines(&diff, &HashSet::new(), &HashSet::from([1usize]));
        assert_eq!(sel.get(&0).unwrap(), &HashSet::from([0usize, 2]));
        // 只勾 gone1（旧行号 1）：连带 added。
        let sel = select_by_file_lines(&diff, &HashSet::from([1usize]), &HashSet::new());
        assert_eq!(sel.get(&0).unwrap(), &HashSet::from([0usize, 2]));
    }

    /// 删 1 增 2：第二条新增是纯新增，可单独选中；
    /// 勾删除行只连带第一条新增。
    #[test]
    fn select_by_file_lines_excess_add_stays_independent() {
        let raw = "\
diff --git a/a.rs b/a.rs
--- a/a.rs
+++ b/a.rs
@@ -1,2 +1,3 @@
-old1
+new1
+extra
 ctx
";
        let diff = parse_unified_diff(raw).remove(0);
        // 只勾纯新增 extra（新行号 2，index 2）：不连带删除。
        let sel = select_by_file_lines(&diff, &HashSet::new(), &HashSet::from([2usize]));
        assert_eq!(sel.get(&0).unwrap(), &HashSet::from([2usize]));
        // 只勾删除 old1（旧行号 1，index 0）：连带 new1（index 1），
        // 不连带 extra。
        let sel = select_by_file_lines(&diff, &HashSet::from([1usize]), &HashSet::new());
        assert_eq!(sel.get(&0).unwrap(), &HashSet::from([0usize, 1]));
    }

    #[test]
    fn partial_delete_rewrites_plus_dev_null() {
        let raw = "\
diff --git a/gone.txt b/gone.txt
deleted file mode 100644
--- a/gone.txt
+++ /dev/null
@@ -1,2 +0,0 @@
-line1
-line2
";
        let diff = parse_unified_diff(raw).remove(0);
        let mut sel = LineSelection::new();
        sel.insert(0, HashSet::from([0usize])); // 只暂存删除第一行
        let patch = build_partial_patch(&diff, &sel, PatchDirection::Forward).unwrap();
        assert!(!patch.contains("+++ /dev/null"), "patch was:\n{patch}");
        assert!(patch.contains("+++ b/gone.txt"), "patch was:\n{patch}");
        assert!(patch.contains("@@ -1,2 +1,1 @@"), "patch was:\n{patch}");
    }

    /// 无末尾换行边界：旧文件 `x`（无换行）→ `x\ny\n`，只勾 +y 时
    /// 必须连带 -x/+x，否则补丁把 x 降级为上下文并带标记，
    /// apply 后 Index 变成 `xy\n`（静默改坏）。
    #[test]
    fn no_newline_boundary_forces_pair_selection() {
        let raw = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1,2 @@\n-x\n\\ No newline at end of file\n+x\n+y\n";
        let diff = parse_unified_diff(raw).remove(0);
        // 只勾 +y（新行号 2）：连带 -x（index 0）与 +x（index 1）。
        let sel = select_by_file_lines(&diff, &HashSet::new(), &HashSet::from([2usize]));
        assert_eq!(sel.get(&0).unwrap(), &HashSet::from([0usize, 1, 2]));
        let patch = build_partial_patch(&diff, &sel, PatchDirection::Forward).unwrap();
        assert!(
            patch.contains("-x\n\\ No newline at end of file\n+x\n+y\n"),
            "{patch}"
        );
        // Reverse（unstage/discard）同口径。
        let patch = build_partial_patch(&diff, &sel, PatchDirection::Reverse).unwrap();
        assert!(
            patch.contains("-x\n\\ No newline at end of file\n+x\n+y\n"),
            "{patch}"
        );
    }

    /// 直接构造选中集绕过配对时，降级为上下文的行不得输出标记。
    #[test]
    fn degraded_line_drops_no_newline_marker() {
        let raw = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1 +1,2 @@\n-x\n\\ No newline at end of file\n+x\n+y\n";
        let diff = parse_unified_diff(raw).remove(0);
        let mut sel = LineSelection::new();
        sel.insert(0, HashSet::from([2usize])); // 只选 +y
        let patch = build_partial_patch(&diff, &sel, PatchDirection::Forward).unwrap();
        assert!(!patch.contains("No newline"), "{patch}");
        // Reverse：未选中 Add 降级为上下文，同样丢标记。
        let raw2 = "diff --git a/f b/f\n--- a/f\n+++ b/f\n@@ -1,2 +1 @@\n-x\n-y\n\\ No newline at end of file\n+x\n";
        let diff2 = parse_unified_diff(raw2).remove(0);
        let mut sel2 = LineSelection::new();
        sel2.insert(0, HashSet::from([0usize])); // 只选 -x，+y 降级
        let patch2 = build_partial_patch(&diff2, &sel2, PatchDirection::Reverse).unwrap();
        assert!(!patch2.contains("No newline"), "{patch2}");
    }
}
