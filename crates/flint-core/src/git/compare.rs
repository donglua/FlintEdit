//! 只读分支对比（三点 `merge-base` 语义）。
//!
//! 语义说明：
//! - 使用 `git diff <base>...<head>`（三点对比），展示自 `base` 与 `head`
//!   的共同祖先（`merge-base`）以来 `head` 分支引入的变更，与 PR / MR
//!   的审查视图一致；不会把 `base` 后来自己新增的提交反向算成删除。
//! - 对比两点 `base..head` 的区别：两点对比直接比较两个尖端快照，
//!   当 `base` 也有新提交时会把 `base` 的改动显示为反向 diff。
//! - 无共同祖先（浅克隆或 orphan 分支）时显式返回错误，不静默降级到两点对比，
//!   避免上层 UI 展示与预期语义不符的差异。

use serde::{Deserialize, Serialize};

use crate::error::{GitError, Result};
use crate::git::diff::{parse_unified_diff, FileDiff};
use crate::git::repo::GitRepo;

/// 分支对比中单个文件的变更类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompareFileStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
}

/// 分支对比中单个文件的摘要与完整 unified diff（可直接复用现有 diff 查看器）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchCompareFile {
    pub status: CompareFileStatus,
    pub old_path: String,
    pub new_path: String,
    pub additions: usize,
    pub deletions: usize,
    pub is_binary: bool,
    pub diff: FileDiff,
}

/// 两个分支的三点对比结果摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchCompareSummary {
    pub base: String,
    pub head: String,
    pub merge_base: String,
    /// `base` 领先 `head` 的提交数。
    pub behind: usize,
    /// `head` 领先 `base` 的提交数。
    pub ahead: usize,
    pub files: Vec<BranchCompareFile>,
    pub total_additions: usize,
    pub total_deletions: usize,
}

impl BranchCompareSummary {
    /// 两个分支既无提交分叉也无文件差异。
    pub fn is_empty(&self) -> bool {
        self.ahead == 0 && self.behind == 0 && self.files.is_empty()
    }
}

/// 校验分支引用名，阻止选项注入（如 `-` 开头）与明显非法语法。
pub fn validate_ref_name(name: &str) -> Result<&str> {
    if name.is_empty()
        || name.starts_with('-')
        || name.contains("..")
        || name.contains("@{")
        || name.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(GitError::CommandFailed {
            code: None,
            stderr: format!("invalid branch ref: {name}"),
        });
    }
    Ok(name)
}

/// 解析 `git rev-list --left-right --count <base>...<head>` 的输出（`<behind>\t<ahead>`）。
pub fn parse_ahead_behind(raw: &str) -> Result<(usize, usize)> {
    let mut parts = raw.split_whitespace();
    let behind_str = parts.next().ok_or_else(|| GitError::CommandFailed {
        code: None,
        stderr: format!("unexpected rev-list count output: {}", raw.trim()),
    })?;
    let ahead_str = parts.next().ok_or_else(|| GitError::CommandFailed {
        code: None,
        stderr: format!("unexpected rev-list count output: {}", raw.trim()),
    })?;
    let behind = behind_str
        .parse::<usize>()
        .map_err(|_| GitError::CommandFailed {
            code: None,
            stderr: format!("invalid behind count: {behind_str}"),
        })?;
    let ahead = ahead_str
        .parse::<usize>()
        .map_err(|_| GitError::CommandFailed {
            code: None,
            stderr: format!("invalid ahead count: {ahead_str}"),
        })?;
    Ok((behind, ahead))
}

/// 根据 unified diff 头与路径推断文件变更状态。
pub fn classify_file_diff(diff: &FileDiff) -> CompareFileStatus {
    if diff
        .raw_headers
        .iter()
        .any(|h| h.starts_with("new file mode"))
        || diff.old_path == "/dev/null"
    {
        CompareFileStatus::Added
    } else if diff
        .raw_headers
        .iter()
        .any(|h| h.starts_with("deleted file mode"))
        || diff.new_path == "/dev/null"
    {
        CompareFileStatus::Deleted
    } else if diff
        .raw_headers
        .iter()
        .any(|h| h.starts_with("rename from ") || h.starts_with("rename to "))
        || (!diff.old_path.is_empty()
            && !diff.new_path.is_empty()
            && diff.old_path != diff.new_path)
    {
        CompareFileStatus::Renamed
    } else {
        CompareFileStatus::Modified
    }
}

/// 将 `parse_unified_diff` 结果汇总为带文件状态与增删统计的对比摘要。
pub fn summarize_compare_diffs(
    base: impl Into<String>,
    head: impl Into<String>,
    merge_base: impl Into<String>,
    behind: usize,
    ahead: usize,
    diffs: Vec<FileDiff>,
) -> BranchCompareSummary {
    let mut total_additions = 0usize;
    let mut total_deletions = 0usize;
    let files = diffs
        .into_iter()
        .map(|diff| {
            let status = classify_file_diff(&diff);
            let (additions, deletions) = diff.stats();
            total_additions += additions;
            total_deletions += deletions;
            BranchCompareFile {
                status,
                old_path: diff.old_path.clone(),
                new_path: diff.new_path.clone(),
                additions,
                deletions,
                is_binary: diff.is_binary,
                diff,
            }
        })
        .collect();

    BranchCompareSummary {
        base: base.into(),
        head: head.into(),
        merge_base: merge_base.into(),
        behind,
        ahead,
        files,
        total_additions,
        total_deletions,
    }
}

impl GitRepo {
    fn resolve_compare_merge_base(&self, base: &str, head: &str) -> Result<(String, String)> {
        let merge_base_out = self.run_logged(&["merge-base", base, head])?;
        if !merge_base_out.success {
            let stderr = if merge_base_out.stderr.trim().is_empty() {
                format!("no merge base found between '{base}' and '{head}'")
            } else {
                merge_base_out.stderr.trim().to_string()
            };
            return Err(GitError::CommandFailed {
                code: merge_base_out.exit_code,
                stderr,
            });
        }
        let merge_base = merge_base_out.stdout.trim().to_string();
        if merge_base.is_empty() {
            return Err(GitError::CommandFailed {
                code: Some(1),
                stderr: format!("no merge base found between '{base}' and '{head}'"),
            });
        }
        Ok((merge_base, format!("{base}...{head}")))
    }

    /// 只读三点分支对比原始 unified diff（`merge-base` 语义），
    /// 供 AI 审查等需要完整原文 diff 的场景直接复用。
    pub fn compare_branches_raw(&self, base: &str, head: &str) -> Result<String> {
        let base = validate_ref_name(base)?;
        let head = validate_ref_name(head)?;
        let (_merge_base, range) = self.resolve_compare_merge_base(base, head)?;
        let diff_out = self.run_logged(&["diff", "--find-renames", "--no-color", &range])?;
        if !diff_out.success {
            return Err(GitError::CommandFailed {
                code: diff_out.exit_code,
                stderr: diff_out.stderr.trim().to_string(),
            });
        }
        Ok(diff_out.stdout)
    }

    /// 只读三点分支对比（`merge-base` 语义）：返回 `head` 相对与 `base`
    /// 共同祖先的提交差异计数与文件级 unified diff。
    pub fn compare_branches(&self, base: &str, head: &str) -> Result<BranchCompareSummary> {
        let base = validate_ref_name(base)?;
        let head = validate_ref_name(head)?;
        let (merge_base, range) = self.resolve_compare_merge_base(base, head)?;

        let count_out = self.run_logged(&["rev-list", "--left-right", "--count", &range])?;
        if !count_out.success {
            return Err(GitError::CommandFailed {
                code: count_out.exit_code,
                stderr: count_out.stderr.trim().to_string(),
            });
        }
        let (behind, ahead) = parse_ahead_behind(&count_out.stdout)?;

        let diff_out = self.run_logged(&["diff", "--find-renames", "--no-color", &range])?;
        if !diff_out.success {
            return Err(GitError::CommandFailed {
                code: diff_out.exit_code,
                stderr: diff_out.stderr.trim().to_string(),
            });
        }
        let diffs = parse_unified_diff(&diff_out.stdout);
        Ok(summarize_compare_diffs(
            base, head, merge_base, behind, ahead, diffs,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::diff::{DiffHunk, DiffLine, DiffLineKind};

    fn sample_diff(
        old_path: &str,
        new_path: &str,
        headers: &[&str],
        adds: usize,
        dels: usize,
        is_binary: bool,
    ) -> FileDiff {
        let mut lines = Vec::new();
        for i in 0..adds {
            lines.push(DiffLine {
                index_in_hunk: i,
                kind: DiffLineKind::Add,
                old_lineno: None,
                new_lineno: Some(i + 1),
                content: "a".to_string(),
                no_newline: false,
            });
        }
        for i in 0..dels {
            lines.push(DiffLine {
                index_in_hunk: adds + i,
                kind: DiffLineKind::Delete,
                old_lineno: Some(i + 1),
                new_lineno: None,
                content: "d".to_string(),
                no_newline: false,
            });
        }
        FileDiff {
            old_path: old_path.to_string(),
            new_path: new_path.to_string(),
            raw_headers: headers.iter().map(|s| (*s).to_string()).collect(),
            is_binary,
            hunks: if lines.is_empty() {
                Vec::new()
            } else {
                vec![DiffHunk {
                    index: 0,
                    old_start: 1,
                    old_count: dels,
                    new_start: 1,
                    new_count: adds,
                    header_context: String::new(),
                    lines,
                }]
            },
        }
    }

    #[test]
    fn validate_ref_name_accepts_normal_and_remote_refs() {
        assert_eq!(validate_ref_name("main").unwrap(), "main");
        assert_eq!(
            validate_ref_name("feature/compare-ui").unwrap(),
            "feature/compare-ui"
        );
        assert_eq!(validate_ref_name("origin/main").unwrap(), "origin/main");
        assert_eq!(validate_ref_name("release-1.0").unwrap(), "release-1.0");
    }

    #[test]
    fn validate_ref_name_rejects_unsafe_or_empty_refs() {
        for bad in ["", "--exec=sh", "-n", "a..b", "head@{1}", "a b", "a\nb"] {
            assert!(validate_ref_name(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn parse_ahead_behind_handles_tab_and_rejects_invalid() {
        assert_eq!(parse_ahead_behind("2\t5\n").unwrap(), (2, 5));
        assert_eq!(parse_ahead_behind("0 0").unwrap(), (0, 0));
        assert!(parse_ahead_behind("").is_err());
        assert!(parse_ahead_behind("3").is_err());
        assert!(parse_ahead_behind("x\t1").is_err());
    }

    #[test]
    fn classify_file_diff_covers_all_statuses() {
        let added = sample_diff("a.rs", "a.rs", &["new file mode 100644"], 3, 0, false);
        assert_eq!(classify_file_diff(&added), CompareFileStatus::Added);

        let deleted = sample_diff("b.rs", "b.rs", &["deleted file mode 100644"], 0, 2, false);
        assert_eq!(classify_file_diff(&deleted), CompareFileStatus::Deleted);

        let renamed = sample_diff("old.rs", "new.rs", &["rename from old.rs"], 1, 1, false);
        assert_eq!(classify_file_diff(&renamed), CompareFileStatus::Renamed);

        let modified = sample_diff("c.rs", "c.rs", &[], 2, 1, false);
        assert_eq!(classify_file_diff(&modified), CompareFileStatus::Modified);
    }

    #[test]
    fn summarize_compare_diffs_computes_totals_and_empty_state() {
        let empty = summarize_compare_diffs("main", "main", "abc123", 0, 0, Vec::new());
        assert!(empty.is_empty());
        assert_eq!(empty.total_additions, 0);
        assert_eq!(empty.total_deletions, 0);

        let summary = summarize_compare_diffs(
            "main",
            "feat",
            "abc123",
            1,
            2,
            vec![
                sample_diff("a.rs", "a.rs", &["new file mode 100644"], 4, 0, false),
                sample_diff("img.png", "img.png", &[], 0, 0, true),
            ],
        );
        assert!(!summary.is_empty());
        assert_eq!(summary.total_additions, 4);
        assert_eq!(summary.total_deletions, 0);
        assert!(summary.files[1].is_binary);
    }
}
