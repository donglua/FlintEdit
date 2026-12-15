//! Commit 历史解析与 DAG 泳道拓扑。
//!
//! 泳道分配采用 Active Lanes 算法：维护一条「活跃泳道」数组，每个泳道记录
//! 它正在等待的 commit oid。遍历提交时：
//!
//! 1. 若当前 commit 在活跃泳道中，它占据该泳道；否则取第一个空位。
//! 2. 该 commit 的第一个父提交继承它所在的泳道。
//! 3. 其余父提交（合并进来的分支）占用新的泳道。
//! 4. 没有泳道再等待该 commit 时，释放泳道。
//!
//! 这样保证同一分支的连续提交处在同一条竖线上，合并点产生分叉连线，
//! 与 `git log --graph` 的视觉结构一致。颜色按 `lane % PALETTE_LEN` 分配，
//! 因此同一泳道的连线颜色稳定。

use serde::{Deserialize, Serialize};

use crate::error::{GitError, Result};
use crate::git::repo::GitRepo;

/// 泳道颜色调色板长度。UI 侧按 `color_id` 取色。
pub const PALETTE_LEN: u8 = 8;

/// 一条连线：从 `from_lane` 连到 `to_lane`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphEdge {
    pub from_lane: usize,
    pub to_lane: usize,
    pub color_id: u8,
}

/// 拓扑图中的一行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphRow {
    pub oid: String,
    pub short_oid: String,
    pub parents: Vec<String>,
    /// 该提交所在的泳道。
    pub lane: usize,
    pub color_id: u8,
    /// 进入本行的连线（来自上方更早的提交）。
    pub incoming_edges: Vec<GraphEdge>,
    /// 离开本行的连线（连向更晚的提交）。
    pub outgoing_edges: Vec<GraphEdge>,
    /// HEAD / 本地分支 / 远端分支 / tag。
    pub refs: Vec<String>,
    pub summary: String,
    pub author: String,
    /// Unix 时间戳（秒）。
    pub timestamp: i64,
}

/// 单个提交的完整详情（标题 + 正文、作者、日期）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitDetail {
    pub oid: String,
    pub author: String,
    /// 作者日期，`YYYY-MM-DD HH:MM`（作者时区）。
    pub date: String,
    /// 完整提交信息（标题 + 正文）。
    pub message: String,
}

/// 一页历史。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryPage {
    pub rows: Vec<GraphRow>,
    /// 本页最大泳道数，用于布局宽度。
    pub lane_count: usize,
    /// 是否还有更多（本页满页时可能还有）。
    pub has_more: bool,
}

/// 解析后的原始提交记录（尚未分配泳道）。
///
/// 带上 serde derive 是因为 [`crate::git::push::PushPreview`] 直接内嵌
/// `Vec<RawCommit>`：Push 弹窗需要把预览结果跨层传递，序列化能力必须跟着走。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawCommit {
    pub oid: String,
    pub parents: Vec<String>,
    pub refs: Vec<String>,
    pub summary: String,
    pub author: String,
    pub timestamp: i64,
}

/// `git log` 的字段分隔符。
///
/// 用 `\x1f`（Unit Separator）而不是 `|` 或 `\t`：提交标题与作者名里
/// 完全可能出现这些字符，但几乎不可能出现控制字符。
const FIELD_SEP: char = '\x1f';
/// 记录分隔符。
const RECORD_SEP: char = '\x1e';

/// 解析 `git log --pretty=format:...` 的输出。
///
/// 期望格式：`%H<SEP>%P<SEP>%D<SEP>%s<SEP>%an<SEP>%at`
pub fn parse_log_output(raw: &str) -> Vec<RawCommit> {
    raw.split(RECORD_SEP)
        .map(|line| line.trim_start_matches(['\n', '\r']))
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(FIELD_SEP).collect();
            if fields.len() < 6 {
                return None;
            }
            let parents: Vec<String> = fields[1].split_whitespace().map(str::to_string).collect();
            let refs: Vec<String> = fields[2]
                .split(',')
                .map(str::trim)
                .filter(|r| !r.is_empty())
                // 去掉 `HEAD -> ` 前缀，只保留可读的引用名。
                // 注意不能用 `trim_start_matches`：它按字符集合逐个剥离，
                // 会把 `HEAD -> main` 里的 `H`/`E`/`A`/`D` 等字符也吃掉。
                .map(|r| r.strip_prefix("HEAD -> ").unwrap_or(r).to_string())
                .collect();

            Some(RawCommit {
                oid: fields[0].to_string(),
                parents,
                refs,
                summary: fields[3].to_string(),
                author: fields[4].to_string(),
                timestamp: fields[5].parse().unwrap_or(0),
            })
        })
        .collect()
}

/// 为提交序列分配泳道并生成连线。
pub fn assign_lanes(commits: &[RawCommit]) -> HistoryPage {
    // 活跃泳道：每格记录该泳道正在等待的 oid。
    let mut lanes: Vec<Option<String>> = Vec::new();
    let mut rows: Vec<GraphRow> = Vec::with_capacity(commits.len());
    let mut max_lanes = 0usize;

    for commit in commits {
        // 1. 找到所有正在等待本提交的泳道（可能有多条分支合流到此）。
        let matching: Vec<usize> = lanes
            .iter()
            .enumerate()
            .filter_map(|(idx, slot)| {
                slot.as_deref()
                    .filter(|oid| *oid == commit.oid)
                    .map(|_| idx)
            })
            .collect();

        let lane = match matching.first().copied() {
            Some(idx) => idx,
            None => {
                // 新泳道（例如分支的起点）。
                match lanes.iter().position(|s| s.is_none()) {
                    Some(idx) => idx,
                    None => {
                        lanes.push(None);
                        lanes.len() - 1
                    }
                }
            }
        };

        // 2. 记录进入本行的连线：
        //    - 当前泳道若本来就在等本提交，补充一条 `lane -> lane` 的进入边；
        //    - 同在等本提交的其余泳道汇入 `lane` 并释放；
        //    - 其余仍在等别的提交的泳道直穿本行。
        let mut incoming = Vec::new();
        for (idx, slot) in lanes.iter_mut().enumerate() {
            if slot.is_none() {
                continue;
            }
            if idx == lane {
                if matching.contains(&lane) {
                    incoming.push(GraphEdge {
                        from_lane: lane,
                        to_lane: lane,
                        color_id: (lane as u8) % PALETTE_LEN,
                    });
                }
                continue;
            }
            if matching.contains(&idx) {
                incoming.push(GraphEdge {
                    from_lane: idx,
                    to_lane: lane,
                    color_id: (idx as u8) % PALETTE_LEN,
                });
                *slot = None;
            } else {
                incoming.push(GraphEdge {
                    from_lane: idx,
                    to_lane: idx,
                    color_id: (idx as u8) % PALETTE_LEN,
                });
            }
        }

        // 3. 本泳道交给第一个父提交；其余父提交优先复用已在等待的泳道，
        //    没有则分配空位。
        lanes[lane] = commit.parents.first().cloned();

        let mut outgoing = Vec::new();
        for (i, parent) in commit.parents.iter().enumerate() {
            if i == 0 {
                outgoing.push(GraphEdge {
                    from_lane: lane,
                    to_lane: lane,
                    color_id: (lane as u8) % PALETTE_LEN,
                });
                continue;
            }
            let target = match lanes
                .iter()
                .position(|s| s.as_deref() == Some(parent.as_str()))
            {
                Some(existing) => existing,
                None => match lanes.iter().position(|s| s.is_none()) {
                    Some(idx) => {
                        lanes[idx] = Some(parent.clone());
                        idx
                    }
                    None => {
                        lanes.push(Some(parent.clone()));
                        lanes.len() - 1
                    }
                },
            };
            outgoing.push(GraphEdge {
                from_lane: lane,
                to_lane: target,
                color_id: (target as u8) % PALETTE_LEN,
            });
        }

        // 5. 释放不再被等待的泳道（收缩末尾空位，避免泳道数无限增长）。
        while lanes.last().is_some_and(|s| s.is_none()) {
            lanes.pop();
        }

        max_lanes = max_lanes.max(lane + 1).max(lanes.len());

        rows.push(GraphRow {
            oid: commit.oid.clone(),
            short_oid: commit.oid.chars().take(7).collect(),
            parents: commit.parents.clone(),
            lane,
            color_id: (lane as u8) % PALETTE_LEN,
            incoming_edges: incoming,
            outgoing_edges: outgoing,
            refs: commit.refs.clone(),
            summary: commit.summary.clone(),
            author: commit.author.clone(),
            timestamp: commit.timestamp,
        });
    }

    HistoryPage {
        rows,
        lane_count: max_lanes,
        has_more: false,
    }
}

impl GitRepo {
    /// 拉取一页提交历史并分配泳道。
    ///
    /// `skip` 用于分页；`limit` 为 0 时取默认 500。
    pub fn history_page(&self, skip: usize, limit: usize) -> Result<HistoryPage> {
        self.history_page_for(None, skip, limit)
    }

    /// 拉取指定分支（`rev` 为分支名/远程跟踪名）的历史；
    /// `None` 表示全部引用（`--all`）。
    ///
    /// `rev` 以 `-` 开头时拒绝：它会被 git 当成选项，分支名不允许
    /// 以 `-` 开头，出现即是调用方传错了东西。
    pub fn history_page_for(
        &self,
        rev: Option<&str>,
        skip: usize,
        limit: usize,
    ) -> Result<HistoryPage> {
        if let Some(rev) = rev {
            if rev.is_empty() || rev.starts_with('-') {
                return Err(GitError::CommandFailed {
                    code: None,
                    stderr: format!("非法分支名: {rev}"),
                });
            }
        }
        let limit = if limit == 0 { 500 } else { limit };
        let format = format!(
            "--pretty=format:%H{sep}%P{sep}%D{sep}%s{sep}%an{sep}%at{rec}",
            sep = FIELD_SEP,
            rec = RECORD_SEP
        );
        let skip_arg = format!("--skip={skip}");
        // 多取 1 条用来精确判断是否还有下一页，避免恰好满页时误判。
        let limit_arg = format!("--max-count={}", limit + 1);

        let rev_arg = rev.unwrap_or("--all");
        let out = self.run_logged(&[
            "log",
            rev_arg,
            "--topo-order",
            &skip_arg,
            &limit_arg,
            &format,
        ])?;

        // 空仓库时 git log 会失败（没有 commit），这属于正常状态而非错误。
        if !out.success {
            if out.stderr.contains("does not have any commits")
                || out.stderr.contains("ambiguous argument 'HEAD'")
                || out.stderr.contains("unknown revision")
            {
                return Ok(HistoryPage::default());
            }
            return Err(GitError::CommandFailed {
                code: out.exit_code,
                stderr: out.stderr,
            });
        }

        let mut commits = parse_log_output(&out.stdout);
        let has_more = commits.len() > limit;
        commits.truncate(limit);
        let mut page = assign_lanes(&commits);
        page.has_more = has_more;
        Ok(page)
    }

    /// 取单个提交的完整变更（多文件 Diff）。
    ///
    /// `--format=` 置空是为了只留 Diff 正文：默认的 `commit <oid>` 头与
    /// 缩进的提交消息会被 `parse_unified_diff` 当成文件头垃圾吞进上一个
    /// 文件的 `raw_headers`，虽然不影响 Hunk，但会污染预览。
    ///
    /// 根提交与空树比对。合并提交用 `-m --first-parent` 给出相对
    /// 第一父提交的普通 diff：默认 combined diff（`--cc`/`@@@`）
    /// 解析器不认，且对无冲突合并输出为空，Graph 会误报无变更。
    pub fn commit_diffs(&self, oid: &str) -> Result<Vec<crate::git::diff::FileDiff>> {
        crate::git::repo::validate_non_flag(oid, "提交")?;
        let out = self.run_logged(&[
            "show",
            "-m",
            "--first-parent",
            "--no-color",
            "--no-ext-diff",
            "--format=",
            "--unified=3",
            oid,
            "--",
        ])?;
        if !out.success {
            return Err(GitError::CommandFailed {
                code: out.exit_code,
                stderr: out.stderr,
            });
        }
        Ok(crate::git::diff::parse_unified_diff(&out.stdout))
    }

    /// 取单个提交的完整详情：作者、日期与完整信息（含正文）。
    pub fn commit_detail(&self, oid: &str) -> Result<CommitDetail> {
        if oid.is_empty() || oid.starts_with('-') {
            return Err(GitError::CommandFailed {
                code: None,
                stderr: format!("非法提交: {oid}"),
            });
        }
        // %x1f 分隔字段；正文 %B 放最后，可含任意换行。
        let out = self.run_logged(&[
            "show",
            "-s",
            "--date=format:%Y-%m-%d %H:%M",
            "--format=%H%x1f%an%x1f%ad%x1f%B",
            oid,
        ])?;
        if !out.success {
            return Err(GitError::CommandFailed {
                code: out.exit_code,
                stderr: out.stderr,
            });
        }
        let mut parts = out.stdout.splitn(4, '\u{1f}');
        Ok(CommitDetail {
            oid: parts.next().unwrap_or_default().trim().to_string(),
            author: parts.next().unwrap_or_default().to_string(),
            date: parts.next().unwrap_or_default().to_string(),
            message: parts.next().unwrap_or_default().trim_end().to_string(),
        })
    }

    /// 单个文件的历史（含重命名追踪）。
    ///
    /// `--follow` 让重命名前后的提交都归属到同一文件；代价是它只能作用于
    /// **单个路径**，因此这里不接受 pathspec 列表。
    /// `--follow` 与 `--skip` 共存时 git 的分页语义仍然成立（先跟随后跳过），
    /// 实测与普通 `log` 的 skip 一致。
    pub fn file_history(&self, rel_path: &str, skip: usize, limit: usize) -> Result<HistoryPage> {
        let limit = if limit == 0 { 200 } else { limit };
        let format = format!(
            "--pretty=format:%H{sep}%P{sep}%D{sep}%s{sep}%an{sep}%at{rec}",
            sep = FIELD_SEP,
            rec = RECORD_SEP
        );
        let skip_arg = format!("--skip={skip}");
        // 多取 1 条精确判断是否还有下一页，与 `history_page` 同一策略。
        let limit_arg = format!("--max-count={}", limit + 1);

        let spec = crate::git::repo::literal_pathspec(rel_path);
        let out = self.run_logged(&[
            "log",
            "--follow",
            "--topo-order",
            &skip_arg,
            &limit_arg,
            &format,
            "--",
            &spec,
        ])?;

        // 空仓库 / 文件从未提交过：git 报「路径不存在」，这是正常空结果。
        if !out.success {
            if out.stderr.contains("does not have any commits")
                || out.stderr.contains("ambiguous argument 'HEAD'")
                || out.stderr.contains("unknown revision")
                || out.stderr.contains("no such path")
            {
                return Ok(HistoryPage::default());
            }
            return Err(GitError::CommandFailed {
                code: out.exit_code,
                stderr: out.stderr,
            });
        }

        let mut commits = parse_log_output(&out.stdout);
        let has_more = commits.len() > limit;
        commits.truncate(limit);
        let mut page = assign_lanes(&commits);
        page.has_more = has_more;
        Ok(page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn commit(oid: &str, parents: &[&str], refs: &[&str], summary: &str) -> RawCommit {
        RawCommit {
            oid: oid.to_string(),
            parents: parents.iter().map(|s| s.to_string()).collect(),
            refs: refs.iter().map(|s| s.to_string()).collect(),
            summary: summary.to_string(),
            author: "Tester".to_string(),
            timestamp: 1_700_000_000,
        }
    }

    #[test]
    fn linear_history_stays_in_one_lane() {
        let commits = vec![
            // 这里直接构造 RawCommit，已处于解析后的形态，不带 `HEAD -> ` 前缀。
            // 前缀剥离由 `parses_log_output_with_control_separators` 覆盖。
            commit("aaa", &["bbb"], &["main"], "third"),
            commit("bbb", &["ccc"], &[], "second"),
            commit("ccc", &[], &[], "first"),
        ];
        let page = assign_lanes(&commits);

        assert_eq!(page.rows.len(), 3);
        assert_eq!(page.lane_count, 1);
        for row in &page.rows {
            assert_eq!(row.lane, 0, "线性历史应全程在第 0 泳道");
        }
        assert_eq!(page.rows[0].refs, vec!["main"]);
        assert_eq!(page.rows[0].short_oid, "aaa");
    }

    #[test]
    fn merge_creates_second_lane() {
        // m 合并了 a 与 b，a 与 b 各自基于 base。
        let commits = vec![
            commit("m", &["a", "b"], &["HEAD -> main"], "merge"),
            commit("a", &["base"], &[], "on main"),
            commit("b", &["base"], &["feature"], "on feature"),
            commit("base", &[], &[], "root"),
        ];
        let page = assign_lanes(&commits);

        // 合并提交占用泳道 0，并产生 2 条出边。
        assert_eq!(page.rows[0].lane, 0);
        assert_eq!(page.rows[0].outgoing_edges.len(), 2, "合并点应有两条出边");
        assert!(page.lane_count >= 2, "应至少出现两条泳道");

        // 存在一条跨泳道的边。
        let has_cross = page
            .rows
            .iter()
            .flat_map(|r| r.outgoing_edges.iter())
            .any(|e| e.from_lane != e.to_lane);
        assert!(has_cross, "合并应产生跨泳道连线");
    }

    #[test]
    fn color_is_stable_per_lane() {
        let commits = vec![
            commit("m", &["a", "b"], &[], "merge"),
            commit("a", &["base"], &[], "a"),
            commit("b", &["base"], &[], "b"),
            commit("base", &[], &[], "root"),
        ];
        let page = assign_lanes(&commits);
        for row in &page.rows {
            assert_eq!(row.color_id, (row.lane as u8) % PALETTE_LEN);
        }
    }

    #[test]
    fn root_commit_has_no_outgoing_edges() {
        let commits = vec![commit("root", &[], &[], "root")];
        let page = assign_lanes(&commits);
        assert!(page.rows[0].outgoing_edges.is_empty());
        assert!(page.rows[0].parents.is_empty());
    }

    #[test]
    fn empty_history_is_handled() {
        let page = assign_lanes(&[]);
        assert!(page.rows.is_empty());
        assert_eq!(page.lane_count, 0);
        assert!(!page.has_more);
    }

    #[test]
    fn parses_log_output_with_control_separators() {
        let raw = format!(
            "abc123{sep}p1 p2{sep}HEAD -> main, tag: v1{sep}提交标题{sep}张三{sep}1700000000{rec}\
             def456{sep}{sep}{sep}第二条{sep}李四{sep}1699999999{rec}",
            sep = FIELD_SEP,
            rec = RECORD_SEP
        );
        let commits = parse_log_output(&raw);
        assert_eq!(commits.len(), 2);

        assert_eq!(commits[0].oid, "abc123");
        assert_eq!(commits[0].parents, vec!["p1", "p2"]);
        assert_eq!(commits[0].refs, vec!["main", "tag: v1"]);
        assert_eq!(commits[0].summary, "提交标题");
        assert_eq!(commits[0].author, "张三");
        assert_eq!(commits[0].timestamp, 1_700_000_000);

        assert!(commits[1].parents.is_empty());
        assert!(commits[1].refs.is_empty());
    }

    #[test]
    fn summary_containing_pipe_is_not_split() {
        // 用 `|` 作分隔符会把这类标题切坏，这里验证控制字符分隔的正确性。
        let raw = format!(
            "abc{sep}{sep}{sep}fix: a | b | c{sep}A{sep}1{rec}",
            sep = FIELD_SEP,
            rec = RECORD_SEP
        );
        let commits = parse_log_output(&raw);
        assert_eq!(commits[0].summary, "fix: a | b | c");
    }

    #[test]
    fn malformed_lines_are_skipped() {
        let raw = format!("too{sep}few{rec}", sep = FIELD_SEP, rec = RECORD_SEP);
        assert!(parse_log_output(&raw).is_empty());
    }

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    struct TempRepo {
        dir: PathBuf,
    }

    impl TempRepo {
        fn new(tag: &str) -> Self {
            let n = COUNTER.fetch_add(1, Ordering::SeqCst);
            let dir = std::env::temp_dir()
                .join(format!("flint_history_{tag}_{}_{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let repo = Self { dir };
            repo.git(&["init", "-b", "main"]);
            repo.git(&["config", "user.email", "t@flint.invalid"]);
            repo.git(&["config", "user.name", "T"]);
            repo.git(&["config", "commit.gpgsign", "false"]);
            repo
        }

        fn git(&self, args: &[&str]) {
            let out = Command::new("git")
                .arg("-C")
                .arg(&self.dir)
                .args(args)
                .output()
                .expect("spawn git");
            assert!(
                out.status.success(),
                "git {:?}: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        }

        fn write_commit(&self, file: &str, content: &str, msg: &str) {
            fs::write(self.dir.join(file), content).unwrap();
            self.git(&["add", "-A"]);
            self.git(&["commit", "-m", msg]);
        }
    }

    impl Drop for TempRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn history_page_reads_real_repository() {
        let r = TempRepo::new("real");
        r.write_commit("a.txt", "1\n", "first 提交");
        r.write_commit("a.txt", "2\n", "second 提交");

        let repo = GitRepo::open(&r.dir).unwrap();
        let page = repo.history_page(0, 100).unwrap();

        assert_eq!(page.rows.len(), 2);
        assert_eq!(page.rows[0].summary, "second 提交");
        assert_eq!(page.rows[1].summary, "first 提交");
        assert_eq!(page.lane_count, 1);
        assert!(page.rows[0].refs.iter().any(|r| r == "main"));
    }

    #[test]
    fn history_page_for_branch_excludes_other_branches() {
        let r = TempRepo::new("branchhist");
        r.write_commit("a.txt", "1\n", "base");
        r.git(&["switch", "-c", "feature"]);
        r.write_commit("b.txt", "x\n", "feature only");
        r.git(&["switch", "main"]);
        r.write_commit("a.txt", "2\n", "main only");

        let repo = GitRepo::open(&r.dir).unwrap();
        let all = repo.history_page(0, 100).unwrap();
        assert_eq!(all.rows.len(), 3);
        let main = repo.history_page_for(Some("main"), 0, 100).unwrap();
        let summaries: Vec<&str> = main.rows.iter().map(|r| r.summary.as_str()).collect();
        assert_eq!(summaries, vec!["main only", "base"]);
        assert!(repo.history_page_for(Some("-x"), 0, 10).is_err());
    }

    #[test]
    fn commit_detail_returns_full_message_author_and_date() {
        let r = TempRepo::new("detail");
        fs::write(r.dir.join("a.txt"), "1\n").unwrap();
        r.git(&["add", "-A"]);
        r.git(&[
            "commit",
            "-m",
            "feat: title",
            "-m",
            "body line one\nbody line two",
        ]);

        let repo = GitRepo::open(&r.dir).unwrap();
        let oid = repo.history_page(0, 1).unwrap().rows[0].oid.clone();
        let detail = repo.commit_detail(&oid).unwrap();
        assert_eq!(detail.oid, oid);
        assert!(!detail.author.is_empty());
        assert_eq!(
            detail.date.len(),
            16,
            "日期应为 YYYY-MM-DD HH:MM: {}",
            detail.date
        );
        assert!(detail.message.contains("feat: title"));
        assert!(detail.message.contains("body line two"));
        assert!(repo.commit_detail("-x").is_err());
    }

    #[test]
    fn empty_repository_returns_empty_page() {
        let r = TempRepo::new("empty");
        let repo = GitRepo::open(&r.dir).unwrap();
        // 无提交时不应报错，应返回空页。
        let page = repo.history_page(0, 100).unwrap();
        assert!(page.rows.is_empty());
    }

    #[test]
    fn pagination_skips_correctly() {
        let r = TempRepo::new("paging");
        for i in 0..5 {
            r.write_commit("a.txt", &format!("{i}\n"), &format!("commit {i}"));
        }
        let repo = GitRepo::open(&r.dir).unwrap();

        let first = repo.history_page(0, 2).unwrap();
        assert_eq!(first.rows.len(), 2);
        assert_eq!(first.rows[0].summary, "commit 4");

        let second = repo.history_page(2, 2).unwrap();
        assert_eq!(second.rows.len(), 2);
        assert_eq!(second.rows[0].summary, "commit 2");

        // 两页之间不应重复。
        assert_ne!(first.rows[0].oid, second.rows[0].oid);
        assert!(first.has_more);
        assert!(second.has_more);

        let third = repo.history_page(4, 2).unwrap();
        assert_eq!(third.rows.len(), 1);
        assert!(!third.has_more);

        let exact = repo.history_page(0, 5).unwrap();
        assert_eq!(exact.rows.len(), 5);
        assert!(
            !exact.has_more,
            "恰好满页且无后续提交时 has_more 应为 false"
        );
    }

    #[test]
    fn converging_branches_release_duplicate_lanes() {
        let commits = vec![
            commit("m", &["a", "b"], &["main"], "merge"),
            commit("a", &["base"], &[], "a"),
            commit("b", &["base"], &[], "b"),
            commit("base", &["root"], &[], "base"),
            commit("root", &[], &[], "root"),
        ];
        let page = assign_lanes(&commits);

        // `base` 应落在泳道 0，且有来自泳道 1 的合流边。
        let base_row = &page.rows[3];
        assert_eq!(base_row.oid, "base");
        assert_eq!(base_row.lane, 0);
        assert!(
            base_row
                .incoming_edges
                .iter()
                .any(|e| e.from_lane == 1 && e.to_lane == 0),
            "合流提交应把泳道 1 并入泳道 0: {:?}",
            base_row.incoming_edges
        );

        // `root` 之后只保留泳道 0 的延续，不应再残留泳道 1 的幽灵穿过线。
        let root_row = &page.rows[4];
        assert_eq!(root_row.lane, 0);
        assert_eq!(
            root_row.incoming_edges,
            vec![GraphEdge {
                from_lane: 0,
                to_lane: 0,
                color_id: 0,
            }],
            "合流后不应再有泳道 1 的残留穿过线: {:?}",
            root_row.incoming_edges
        );
    }

    /// 单个提交的 Diff 必须只包含该提交自己的改动，且不含提交消息头。
    #[test]
    fn commit_diffs_returns_only_that_commits_changes() {
        let r = TempRepo::new("commit_diff");
        r.write_commit("a.txt", "one\n", "first");
        r.write_commit("a.txt", "one\ntwo\n", "second");
        r.write_commit("b.txt", "brand new\n", "third");

        let repo = GitRepo::open(&r.dir).unwrap();
        let head = &repo.history_page(0, 1).unwrap().rows[0].oid;

        let diffs = repo.commit_diffs(head).unwrap();
        assert_eq!(diffs.len(), 1, "第三次提交只碰了 b.txt");
        assert_eq!(diffs[0].new_path, "b.txt");
        assert_eq!(diffs[0].stats(), (1, 0), "应是一行新增");

        // 第二个提交只改 a.txt。
        let second = &repo.history_page(1, 1).unwrap().rows[0].oid;
        let diffs2 = repo.commit_diffs(second).unwrap();
        assert_eq!(diffs2.len(), 1);
        assert_eq!(diffs2[0].new_path, "a.txt");
    }

    /// 合并提交的 Diff 相对第一父提交，不能为空。
    #[test]
    fn merge_commit_diffs_show_first_parent_changes() {
        let r = TempRepo::new("merge_diff");
        r.write_commit("f.txt", "a\n", "base");
        r.git(&["checkout", "-b", "feat"]);
        r.write_commit("g.txt", "feat\n", "feat");
        r.git(&["checkout", "main"]);
        r.write_commit("h.txt", "main\n", "main2");
        r.git(&["merge", "--no-edit", "feat"]);
        let repo = GitRepo::open(&r.dir).unwrap();
        let head = repo.history_page(0, 1).unwrap().rows[0].oid.clone();
        let diffs = repo.commit_diffs(&head).unwrap();
        let paths: Vec<&str> = diffs.iter().map(|d| d.new_path.as_str()).collect();
        assert!(
            paths.contains(&"g.txt"),
            "合并提交 diff 应含 feat 文件: {paths:?}"
        );
    }

    /// 根提交（无 parent）也要能出 Diff。
    #[test]
    fn commit_diffs_handles_root_commit() {
        let r = TempRepo::new("root_diff");
        r.write_commit("root.txt", "hello\n", "root only");
        let repo = GitRepo::open(&r.dir).unwrap();
        let root_oid = &repo.history_page(0, 10).unwrap().rows[0].oid;
        let diffs = repo.commit_diffs(root_oid).unwrap();
        assert_eq!(diffs.len(), 1);
        assert_eq!(diffs[0].new_path, "root.txt");
    }

    /// 不存在的 oid 必须失败而不是静默返回空 Diff。
    #[test]
    fn commit_diffs_unknown_oid_errors() {
        let r = TempRepo::new("bad_oid");
        r.write_commit("a.txt", "1\n", "init");
        let repo = GitRepo::open(&r.dir).unwrap();
        assert!(repo
            .commit_diffs("0000000000000000000000000000000000000000")
            .is_err());
        assert!(repo.commit_diffs("--output=/tmp/should_fail").is_err());
    }

    /// 文件历史只应包含碰过该文件的提交，按时间倒序。
    #[test]
    fn file_history_filters_to_touching_commits() {
        let r = TempRepo::new("file_hist");
        r.write_commit("a.txt", "one\n", "touch a");
        r.write_commit("b.txt", "one\n", "touch b");
        r.write_commit("a.txt", "two\n", "touch a again");

        let repo = GitRepo::open(&r.dir).unwrap();
        let page = repo.file_history("a.txt", 0, 50).unwrap();
        assert_eq!(page.rows.len(), 2, "只有两次提交碰过 a.txt");
        assert_eq!(page.rows[0].summary, "touch a again", "应是最新的在前");
        assert_eq!(page.rows[1].summary, "touch a");
        assert!(!page.has_more);
    }

    /// 文件历史的分页语义。
    #[test]
    fn file_history_paginates() {
        let r = TempRepo::new("file_hist_page");
        for i in 0..4 {
            r.write_commit("a.txt", &format!("{i}\n"), &format!("c{i}"));
        }
        let repo = GitRepo::open(&r.dir).unwrap();

        let first = repo.file_history("a.txt", 0, 2).unwrap();
        assert_eq!(first.rows.len(), 2);
        assert_eq!(first.rows[0].summary, "c3");
        assert!(first.has_more);

        let second = repo.file_history("a.txt", 2, 2).unwrap();
        assert_eq!(second.rows.len(), 2);
        assert_eq!(second.rows[0].summary, "c1");
        assert!(!second.has_more);
    }

    /// 从未提交过的路径应返回空页而不是报错（未跟踪文件要能打开历史面板）。
    #[test]
    fn file_history_for_unknown_path_is_empty() {
        let r = TempRepo::new("file_hist_missing");
        r.write_commit("a.txt", "1\n", "init");
        let repo = GitRepo::open(&r.dir).unwrap();
        let page = repo.file_history("never-existed.txt", 0, 10).unwrap();
        assert!(page.rows.is_empty());
    }

    /// `--follow` 必须把重命名前后的提交都算进同一文件的历史。
    #[test]
    fn file_history_follows_renames() {
        let r = TempRepo::new("file_hist_rename");
        r.write_commit("old_name.txt", "content\n", "before rename");
        r.git(&["mv", "old_name.txt", "new_name.txt"]);
        r.git(&["commit", "-m", "rename file"]);
        r.write_commit("new_name.txt", "content\nmore\n", "after rename");

        let repo = GitRepo::open(&r.dir).unwrap();
        let page = repo.file_history("new_name.txt", 0, 50).unwrap();
        let summaries: Vec<&str> = page.rows.iter().map(|r| r.summary.as_str()).collect();
        assert!(
            summaries.contains(&"before rename"),
            "重命名前的提交应被 --follow 追踪到: {summaries:?}"
        );
        assert!(summaries.contains(&"after rename"));
    }
}
