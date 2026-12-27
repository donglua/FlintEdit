use serde::{Deserialize, Serialize};
use std::path::Path;

/// 分支头信息，来自 `git status --porcelain=v2 --branch` 的 `#` 头行。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchInfo {
    /// 当前分支名；detached HEAD 时为 `(detached)`。
    pub head: String,
    /// HEAD 指向的提交 OID；仓库尚无提交时为 `None`。
    pub oid: Option<String>,
    /// 上游跟踪分支，例如 `origin/main`。
    pub upstream: Option<String>,
    /// 无上游配置时回退比对的同名远程跟踪分支，例如
    /// `origin/main`。仅用于 ahead/behind 展示，不代表已配置
    /// 跟踪关系：推送建跟踪等语义仍以 `upstream` 为准。
    #[serde(default)]
    pub remote_ref: Option<String>,
    pub ahead: usize,
    pub behind: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileStatusKind {
    Unmodified,
    Modified,
    Added,
    Deleted,
    Renamed,
    Copied,
    TypeChanged,
    Untracked,
    Conflicted,
}

impl FileStatusKind {
    /// 把 porcelain v2 的 `XY` 单字符映射为状态枚举。
    ///
    /// `.` 表示该侧无变更；`?` 与 `!` 不在 XY 两列出现，由记录类型前缀决定。
    fn from_xy(c: u8) -> Self {
        match c {
            b'.' => Self::Unmodified,
            b'M' => Self::Modified,
            b'A' => Self::Added,
            b'D' => Self::Deleted,
            b'R' => Self::Renamed,
            b'C' => Self::Copied,
            b'T' => Self::TypeChanged,
            // 未知字符按「有变更」处理，避免误判为干净而漏掉文件。
            _ => Self::Modified,
        }
    }
}

/// 单个文件在 Index（暂存区）与 Worktree（工作区）两个维度上的状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStatusEntry {
    pub path: String,
    /// 重命名/复制的原始路径。
    pub orig_path: Option<String>,
    pub staged: FileStatusKind,
    pub unstaged: FileStatusKind,
    pub is_conflicted: bool,
    /// Index 中只有 intent-to-add 占位（空 blob），尚无真实暂存内容。
    ///
    /// porcelain v2 以 `1 .A ... 000000 000000 <mW> 000... 000...` 呈现：
    /// 工作区侧是 Added，但 Index 模式与 OID 均为零。把它与真实暂存
    /// 区分开是数据安全要求——占位条目会让 `git stash` 全仓失败，
    /// 也不能算作可提交的暂存内容。
    #[serde(default)]
    pub intent_to_add: bool,
}

impl FileStatusEntry {
    /// Index 中是否只有 intent-to-add 占位、没有真实暂存内容。
    ///
    /// 全仓唯一的 intent-to-add 判定入口：分组、Commit 按钮、Discard、
    /// 打开 Diff 等调用点都必须经此谓词（或 [`Self::is_untracked_like`]），
    /// 不得再各自按 `staged` / `unstaged` 猜测。
    pub fn is_intent_to_add(&self) -> bool {
        self.intent_to_add
    }

    /// 语义上是否仍是未跟踪文件：纯未跟踪，或只有 intent-to-add 占位。
    ///
    /// Discard / 打开 Diff / 加入 .gitignore 等按「未跟踪」分流的路径
    /// 统一用此谓词；把占位文件当已跟踪文件做补丁回滚会清空其内容。
    pub fn is_untracked_like(&self) -> bool {
        self.intent_to_add || self.unstaged == FileStatusKind::Untracked
    }

    /// 该文件是否在暂存区有真实内容（可被 Unstage、可被 Commit）。
    ///
    /// intent-to-add 占位不算：`git diff --cached` 对它输出为空，
    /// 计入会让 Commit 按钮错亮、提交却不带该文件。
    pub fn has_staged_changes(&self) -> bool {
        !self.intent_to_add && self.staged != FileStatusKind::Unmodified
    }

    /// 该文件是否在工作区有内容（可被 Stage 或 Rollback）。
    pub fn has_unstaged_changes(&self) -> bool {
        self.unstaged != FileStatusKind::Unmodified
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoStatus {
    pub branch: BranchInfo,
    pub entries: Vec<FileStatusEntry>,
    /// 当前是否有进行中的多步操作（merge / rebase / cherry-pick / revert）。
    ///
    /// 由 [`GitRepo::status`] 在解析 porcelain 输出**之后**额外探测哨兵文件填入；
    /// [`parse_porcelain_v2_z`] 保持纯函数，不碰文件系统，因此这里默认 `None`。
    ///
    /// 为什么必须区分：rebase/cherry-pick/revert 停在冲突态时，工作区看起来
    /// 就是一堆「已修改」文件，仅凭 porcelain 无法告诉界面「现在不该按普通
    /// Commit 结案」。
    #[serde(default)]
    pub in_progress_op: Option<InProgressOp>,
    /// 进行中操作的来源描述（展示用），与 `in_progress_op` 配套：
    /// merge 为被合入的来源分支名（解析 `MERGE_MSG`)，rebase 为被
    /// 变基的分支名（`rebase-merge/head-name`)，cherry-pick / revert
    /// 为目标提交的短哈希。由 [`GitRepo::status`] 与 `in_progress_op`
    /// 一起填入；解析不到（例如 PR 合并的 `MERGE_MSG` 没有引号
    /// 包裹的分支名）时为 `None`，界面回退到只显示操作名。
    #[serde(default)]
    pub in_progress_source: Option<String>,
}

/// 进行中的多步 Git 操作。
///
/// 用哨兵文件判定而不是解析 `git status` 的文本提示：提示语会随 git 版本与
/// 本地化变化（`You are currently rebasing` 在中文 locale 下完全不同），
/// 而哨兵文件名是 git 的稳定契约。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InProgressOp {
    /// `<git_dir>/rebase-merge/` 或 `<git_dir>/rebase-apply/` 存在。
    Rebase,
    /// `<git_dir>/MERGE_HEAD` 存在。
    Merge,
    /// `<git_dir>/CHERRY_PICK_HEAD` 存在。
    CherryPick,
    /// `<git_dir>/REVERT_HEAD` 存在。
    Revert,
}

impl InProgressOp {
    /// 人类可读的操作名，供 UI 横幅直接展示。
    pub fn label(self) -> &'static str {
        match self {
            Self::Rebase => "Rebase",
            Self::Merge => "Merge",
            Self::CherryPick => "Cherry-pick",
            Self::Revert => "Revert",
        }
    }
}

impl RepoStatus {
    pub fn is_clean(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn conflicted_count(&self) -> usize {
        self.entries.iter().filter(|e| e.is_conflicted).count()
    }

    /// 全部冲突文件路径（状态顺序）。Pull 等操作停在冲突态时，
    /// 界面据此列出待解决文件，而不是让用户自己去变更面板找。
    pub fn conflicted_paths(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter(|e| e.is_conflicted)
            .map(|e| e.path.clone())
            .collect()
    }
}

/// 按优先级探测 `git_dir` 下的哨兵文件，判定进行中的多步操作。
///
/// **优先级顺序有实际意义**：一次 rebase 会顺带产生 `CHERRY_PICK_HEAD`
/// （rebase 内部用 cherry-pick 机制逐个重放提交），若先判 cherry-pick 就会
/// 把 rebase 误报成 cherry-pick，界面随之给出错误的 Continue 命令。因此
/// rebase 的判定必须放在最前面。
///
/// Merge 先于 cherry-pick/revert：`git merge` 冲突后再手工打补丁时可能残留
/// 其它 HEAD 引用，`MERGE_HEAD` 才是这次操作的语义归属。
///
/// 只做 `Path::exists`（`stat` 一次），不读文件内容：存在性就足以判定，
/// 读内容既慢又会因内容格式随 git 版本变化而脆弱。
pub fn detect_in_progress_op(git_dir: &Path) -> Option<InProgressOp> {
    // rebase 的两个后端：`rebase-merge` 用于交互式与带提交信息重写的情形，
    // `rebase-apply` 用于 `git am` 与传统（非交互）rebase。两者都可能是目录。
    if git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists() {
        return Some(InProgressOp::Rebase);
    }
    if git_dir.join("MERGE_HEAD").exists() {
        return Some(InProgressOp::Merge);
    }
    if git_dir.join("CHERRY_PICK_HEAD").exists() {
        return Some(InProgressOp::CherryPick);
    }
    if git_dir.join("REVERT_HEAD").exists() {
        return Some(InProgressOp::Revert);
    }
    None
}

/// 进行中操作的来源描述，供界面拼「正在合并 ohos」这类提示文案。
///
/// 与 [`detect_in_progress_op`] 分开：那边只判存在性（快、稳），这边
/// 要读哨兵文件内容。内容格式比文件名更易随场景变化，因此每一步
/// 都允许失败并回退 `None`——来源只是展示增强，读不到不影响操作
/// 本身的判定。
pub fn in_progress_source(git_dir: &Path, op: InProgressOp) -> Option<String> {
    match op {
        InProgressOp::Merge => {
            let msg = std::fs::read_to_string(git_dir.join("MERGE_MSG")).ok()?;
            parse_merge_msg_source(msg.lines().next()?)
        }
        InProgressOp::Rebase => {
            // 两个后端都可能写 head-name（`refs/heads/<branch>`）。
            for dir in ["rebase-merge", "rebase-apply"] {
                if let Ok(raw) = std::fs::read_to_string(git_dir.join(dir).join("head-name")) {
                    let name = raw.trim();
                    if !name.is_empty() {
                        return Some(
                            name.strip_prefix("refs/heads/").unwrap_or(name).to_string(),
                        );
                    }
                }
            }
            None
        }
        InProgressOp::CherryPick => short_head_ref(&git_dir.join("CHERRY_PICK_HEAD")),
        InProgressOp::Revert => short_head_ref(&git_dir.join("REVERT_HEAD")),
    }
}

/// 从 `MERGE_MSG` 首行提取被合入的来源名。
///
/// git 生成的首行形态（均取第一个单引号包裹的 token）：
/// - `Merge branch 'ohos'` / `Merge branch 'ohos' into main`
/// - `Merge remote-tracking branch 'origin/ohos' into main`
/// - `Merge branch 'feat' of https://github.com/x/y into feat`
/// - `Merge commit '<full-hash>'`（取短哈希）
///
/// `Merge pull request #1 from user/branch` 没有引号 token，返回
/// `None`，界面回退为只显示操作名。
fn parse_merge_msg_source(first_line: &str) -> Option<String> {
    let start = first_line.find('\'')? + 1;
    let end = first_line[start..].find('\'')? + start;
    let token = &first_line[start..end];
    if token.is_empty() {
        return None;
    }
    // `Merge commit '<40 位哈希>'`：整串哈希没有展示价值，截短。
    if token.len() == 40 && token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(token[..7].to_string());
    }
    Some(token.to_string())
}

/// 读 `CHERRY_PICK_HEAD` / `REVERT_HEAD` 的提交哈希并截短展示。
fn short_head_ref(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let hash = raw.trim();
    if hash.is_empty() {
        return None;
    }
    Some(hash.chars().take(7).collect())
}

/// 解析 `git status --porcelain=v2 --branch -z --untracked-files=all` 的原始字节。
///
/// 选用 `-z` 而非换行分隔，是因为路径可能包含空格、引号、换行与中文；
/// 只有 NUL 分隔能保证路径原样还原。配合 `-c core.quotepath=false`，
/// git 不再把非 ASCII 路径转成 `\346\226\207` 形式。
///
/// 记录格式（`-z` 下所有记录均以 NUL 结尾）：
/// - `1 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <path>`
/// - `2 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <X><score> <path>` + NUL + `<origPath>`
/// - `u <XY> <sub> <m1> <m2> <m3> <mW> <h1> <h2> <h3> <path>`
/// - `? <path>` / `! <path>`
/// - `# <key> <value>`（分支头）
pub fn parse_porcelain_v2_z(raw: &[u8]) -> RepoStatus {
    let mut status = RepoStatus::default();
    let mut records = raw.split(|&b| b == 0);

    while let Some(record) = records.next() {
        if record.is_empty() {
            continue;
        }
        // 路径本身可能是任意字节，但记录前缀是 ASCII。用 lossy 只为解析前缀与
        // 合理的路径展示；真实字节已由 NUL 边界完整保留。
        let line = String::from_utf8_lossy(record);

        if let Some(rest) = line.strip_prefix("# ") {
            parse_branch_header(rest, &mut status.branch);
        } else if let Some(rest) = line.strip_prefix("1 ") {
            // 8 个字段，最后一个是路径（路径内允许空格，故用 splitn 限次）。
            if let Some(parts) = split_n(rest, ' ', 8) {
                let (x, y) = xy_pair(parts[0]);
                // intent-to-add：Index 模式（parts[3]）为 000000 且工作区
                // 侧为 Added。真实暂存的新文件 Index 模式非零，不会误判；
                // 部分暂存后占位被真实内容替换，同样自动退出此状态。
                let intent_to_add = parts[3] == "000000" && y == b'A';
                status.entries.push(FileStatusEntry {
                    path: parts[7].to_string(),
                    orig_path: None,
                    staged: FileStatusKind::from_xy(x),
                    unstaged: FileStatusKind::from_xy(y),
                    is_conflicted: false,
                    intent_to_add,
                });
            }
        } else if let Some(rest) = line.strip_prefix("2 ") {
            // 9 个字段，末尾是路径；原始路径是紧随其后的独立 NUL 记录。
            let orig_path = records
                .next()
                .map(|b| String::from_utf8_lossy(b).into_owned());
            if let Some(parts) = split_n(rest, ' ', 9) {
                let (x, y) = xy_pair(parts[0]);
                status.entries.push(FileStatusEntry {
                    path: parts[8].to_string(),
                    orig_path,
                    staged: FileStatusKind::from_xy(x),
                    unstaged: FileStatusKind::from_xy(y),
                    is_conflicted: false,
                    intent_to_add: false,
                });
            }
        } else if let Some(rest) = line.strip_prefix("u ") {
            // 冲突记录：合并三方向都不一致，标记为 Conflicted。
            if let Some(parts) = split_n(rest, ' ', 10) {
                status.entries.push(FileStatusEntry {
                    path: parts[9].to_string(),
                    orig_path: None,
                    staged: FileStatusKind::Conflicted,
                    unstaged: FileStatusKind::Conflicted,
                    is_conflicted: true,
                    intent_to_add: false,
                });
            }
        } else if let Some(path) = line.strip_prefix("? ") {
            status.entries.push(FileStatusEntry {
                path: path.to_string(),
                orig_path: None,
                staged: FileStatusKind::Unmodified,
                unstaged: FileStatusKind::Untracked,
                is_conflicted: false,
                intent_to_add: false,
            });
        }
        // `!` 仅在 --ignored 时出现，这里不收集。
    }

    status
}

/// `splitn` 的切片版本：分割出恰好 `n` 段，段数不足返回 `None`。
fn split_n(s: &str, sep: char, n: usize) -> Option<Vec<&str>> {
    let parts: Vec<&str> = s.splitn(n, sep).collect();
    (parts.len() == n).then_some(parts)
}

/// 取 `XY` 两列状态字符，缺失位按无变更处理。
fn xy_pair(xy: &str) -> (u8, u8) {
    let bytes = xy.as_bytes();
    (
        bytes.first().copied().unwrap_or(b'.'),
        bytes.get(1).copied().unwrap_or(b'.'),
    )
}

fn parse_branch_header(rest: &str, branch: &mut BranchInfo) {
    if let Some(oid) = rest.strip_prefix("branch.oid ") {
        // 空仓库为 `(initial)`，不能当成合法 OID。
        branch.oid = (oid != "(initial)").then(|| oid.to_string());
    } else if let Some(head) = rest.strip_prefix("branch.head ") {
        branch.head = head.to_string();
    } else if let Some(upstream) = rest.strip_prefix("branch.upstream ") {
        branch.upstream = Some(upstream.to_string());
    } else if let Some(ab) = rest.strip_prefix("branch.ab ") {
        let mut it = ab.split_whitespace();
        if let Some(ahead) = it.next().and_then(|s| s.strip_prefix('+')) {
            branch.ahead = ahead.parse().unwrap_or(0);
        }
        if let Some(behind) = it.next().and_then(|s| s.strip_prefix('-')) {
            branch.behind = behind.parse().unwrap_or(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_branch_headers() {
        let raw = b"# branch.oid 1234abcd\n# branch.head main\n# branch.upstream origin/main\n# branch.ab +2 -3\0";
        // 头行在 -z 下同样以 NUL 结尾；这里构造等价字节。
        let raw_z = b"# branch.oid 1234abcd\0# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -3\0";
        let _ = raw;

        let st = parse_porcelain_v2_z(raw_z);
        assert_eq!(st.branch.head, "main");
        assert_eq!(st.branch.oid.as_deref(), Some("1234abcd"));
        assert_eq!(st.branch.upstream.as_deref(), Some("origin/main"));
        assert_eq!((st.branch.ahead, st.branch.behind), (2, 3));
    }

    #[test]
    fn unborn_head_has_no_oid() {
        let st = parse_porcelain_v2_z(b"# branch.oid (initial)\0# branch.head main\0");
        assert_eq!(st.branch.oid, None);
        assert_eq!(st.branch.head, "main");
    }

    #[test]
    fn parses_ordinary_modification() {
        // `1 .M N... 100644 100644 100644 <hH> <hI> path`
        let raw = b"1 .M N... 100644 100644 100644 aaaa bbbb src/main.rs\0";
        let st = parse_porcelain_v2_z(raw);
        assert_eq!(st.entries.len(), 1);
        let e = &st.entries[0];
        assert_eq!(e.path, "src/main.rs");
        assert_eq!(e.staged, FileStatusKind::Unmodified);
        assert_eq!(e.unstaged, FileStatusKind::Modified);
        assert!(!e.is_conflicted);
        assert!(e.has_unstaged_changes());
        assert!(!e.has_staged_changes());
    }

    #[test]
    fn parses_path_with_space_and_chinese() {
        let raw = "1 .M N... 100644 100644 100644 aaaa bbbb 文档/新 文件 名.md\0".as_bytes();
        let st = parse_porcelain_v2_z(raw);
        assert_eq!(st.entries[0].path, "文档/新 文件 名.md");
    }

    #[test]
    fn parses_rename_with_orig_path() {
        // 2 记录：路径与原始路径是两条 NUL 记录。
        let raw = b"2 R. N... 100644 100644 100644 aaaa bbbb R100 new/name.rs\0old/name.rs\0";
        let st = parse_porcelain_v2_z(raw);
        assert_eq!(st.entries.len(), 1);
        let e = &st.entries[0];
        assert_eq!(e.path, "new/name.rs");
        assert_eq!(e.orig_path.as_deref(), Some("old/name.rs"));
        assert_eq!(e.staged, FileStatusKind::Renamed);
        assert_eq!(e.unstaged, FileStatusKind::Unmodified);
    }

    #[test]
    fn parses_conflict_and_untracked() {
        let raw = b"u UU N... 100644 100644 100644 100644 h1 h2 h3 conflict.rs\0? notes.txt\0";
        let st = parse_porcelain_v2_z(raw);
        assert_eq!(st.entries.len(), 2);
        assert!(st.entries[0].is_conflicted);
        assert_eq!(st.entries[0].path, "conflict.rs");
        assert_eq!(st.entries[1].unstaged, FileStatusKind::Untracked);
        assert_eq!(st.conflicted_count(), 1);
        assert_eq!(st.conflicted_paths(), vec!["conflict.rs".to_string()]);
    }

    #[test]
    fn parses_intent_to_add_as_untracked_like_without_staged_content() {
        // `git add -N` 后的真实 porcelain v2 输出（SHA-1 仓库）。
        let raw = b"1 .A N... 000000 000000 100644 0000000000000000000000000000000000000000 0000000000000000000000000000000000000000 new.txt\0";
        let st = parse_porcelain_v2_z(raw);
        let e = &st.entries[0];
        assert!(e.is_intent_to_add());
        assert!(e.is_untracked_like());
        assert!(!e.has_staged_changes(), "占位不是可提交的暂存内容");
        assert!(e.has_unstaged_changes());
    }

    #[test]
    fn real_staged_new_file_is_not_intent_to_add() {
        let raw = b"1 A. N... 000000 100644 100644 0000000000000000000000000000000000000000 abcdef new.txt\0";
        let st = parse_porcelain_v2_z(raw);
        let e = &st.entries[0];
        assert!(!e.is_intent_to_add());
        assert!(!e.is_untracked_like());
        assert!(e.has_staged_changes());
    }

    #[test]
    fn merge_msg_source_extracts_quoted_branch() {
        assert_eq!(
            parse_merge_msg_source("Merge branch 'ohos'"),
            Some("ohos".to_string())
        );
        assert_eq!(
            parse_merge_msg_source("Merge branch 'ohos' into main"),
            Some("ohos".to_string())
        );
        assert_eq!(
            parse_merge_msg_source("Merge remote-tracking branch 'origin/ohos' into main"),
            Some("origin/ohos".to_string())
        );
        assert_eq!(
            parse_merge_msg_source(
                "Merge branch 'feat' of https://github.com/x/y into feat"
            ),
            Some("feat".to_string())
        );
    }

    #[test]
    fn merge_msg_source_shortens_commit_hash_and_rejects_unquoted() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(
            parse_merge_msg_source(&format!("Merge commit '{hash}'")),
            Some("0123456".to_string())
        );
        // PR 合并没有引号 token：不猜，回退 None。
        assert_eq!(
            parse_merge_msg_source("Merge pull request #12 from user/feat"),
            None
        );
        assert_eq!(parse_merge_msg_source("Merge branch ''"), None);
    }

    /// 在临时目录里摆哨兵文件，验证 `in_progress_source` 的读取分支。
    fn fake_git_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "flint-status-src-{}-{}",
            std::process::id(),
            tag
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn in_progress_source_reads_sentinel_files() {
        // Merge：读 MERGE_MSG 首行。
        let dir = fake_git_dir("merge");
        std::fs::write(dir.join("MERGE_MSG"), "Merge branch 'ohos' into main\n\n# Conflicts:\n")
            .unwrap();
        assert_eq!(
            in_progress_source(&dir, InProgressOp::Merge),
            Some("ohos".to_string())
        );

        // Rebase：head-name 去掉 refs/heads/ 前缀。
        let dir = fake_git_dir("rebase");
        std::fs::create_dir_all(dir.join("rebase-merge")).unwrap();
        std::fs::write(dir.join("rebase-merge/head-name"), "refs/heads/feat/x\n").unwrap();
        assert_eq!(
            in_progress_source(&dir, InProgressOp::Rebase),
            Some("feat/x".to_string())
        );

        // Cherry-pick / Revert：HEAD 文件截短 7 位。
        let dir = fake_git_dir("pick");
        std::fs::write(
            dir.join("CHERRY_PICK_HEAD"),
            "0123456789abcdef0123456789abcdef01234567\n",
        )
        .unwrap();
        assert_eq!(
            in_progress_source(&dir, InProgressOp::CherryPick),
            Some("0123456".to_string())
        );

        // 文件缺失时回退 None，不 panic。
        let dir = fake_git_dir("empty");
        assert_eq!(in_progress_source(&dir, InProgressOp::Merge), None);
        assert_eq!(in_progress_source(&dir, InProgressOp::Revert), None);
    }
}
