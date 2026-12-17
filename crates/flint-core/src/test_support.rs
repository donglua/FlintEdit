//! 测试专用夹具：真实临时仓库。
//!
//! 为什么不在各模块里各写一份：`actions.rs` / `tag.rs` / `push.rs` /
//! `merge.rs` 的测试都要「建一个真仓库、配好身份、写文件、跑 git」。
//! 复制四份的结果是四套略有差异的初始化（有的忘配 `commit.gpgsign`，
//! 于是在装了签名硬件的机器上随机失败），排查成本远高于共享。
//!
//! 为什么起真实 `git` 而不是 mock：本 crate 的整个设计就是「封装 git CLI」，
//! mock 掉 CLI 等于把被测对象换成自己写的假实现，测不出任何真实行为。
//! 代价是这些测试需要机器上有 `git` —— CI 的两个 Rust job 都跑在
//! `macos-latest` 上，git 必然存在。
//!
//! 只在 `#[cfg(test)]` 下编译，不进产物。

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::git::repo::GitRepo;

/// 进程内唯一的目录序号，避免并发测试互相踩踏。
static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// 一个初始化好的临时 Git 仓库，drop 时自动删除。
pub struct TempRepo {
    dir: PathBuf,
}

impl TempRepo {
    /// 建一个空仓库（`git init -b main`），并配好提交所需的身份。
    ///
    /// `tag` 只影响目录名，便于失败时从错误信息里认出是哪个用例。
    pub fn new(tag: &str) -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("flint_test_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp repo dir");
        let repo = Self { dir };
        repo.git(&["init", "-b", "main"]);
        repo.git(&["config", "user.email", "test@flint.invalid"]);
        repo.git(&["config", "user.name", "FlintEdit Test"]);
        // 装了 GPG 签名的机器会默认 `commit.gpgsign=true`，测试随即因无密钥失败。
        repo.git(&["config", "commit.gpgsign", "false"]);
        repo
    }

    /// 跑一条 git 命令，失败即 panic（夹具自身不出错是用例的前提）。
    pub fn git(&self, args: &[&str]) {
        self.try_git(args)
            .unwrap_or_else(|e| panic!("git {args:?} failed: {e}"));
    }

    /// 跑一条 git 命令并返回结果，不 panic。
    ///
    /// 用于预期失败的用例（例如制造冲突）。
    pub fn try_git(&self, args: &[&str]) -> Result<String, String> {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.dir)
            .args(args)
            .output()
            .map_err(|e| format!("spawn git: {e}"))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
        } else {
            Err(String::from_utf8_lossy(&out.stderr).trim_end().to_string())
        }
    }

    /// 写一个文件（自动建父目录）。
    pub fn write(&self, rel: &str, content: &str) {
        let p = self.dir.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).expect("create parent dir");
        }
        std::fs::write(p, content).expect("write file");
    }

    /// 读一个文件；不存在返回 `None`。
    pub fn read(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.dir.join(rel)).ok()
    }

    /// 删除工作区文件（制造未暂存删除等场景）。
    pub fn remove(&self, rel: &str) {
        std::fs::remove_file(self.dir.join(rel)).expect("remove file");
    }

    /// 以默认 git 打开成 [`GitRepo`]。
    pub fn open(&self) -> GitRepo {
        GitRepo::open(&self.dir).expect("open repo")
    }

    /// 一次「写文件 + add + commit」的常见组合。
    pub fn commit_file(&self, rel: &str, content: &str, message: &str) {
        self.write(rel, content);
        self.git(&["add", "-A"]);
        self.git(&["commit", "-m", message]);
    }

    /// 当前 HEAD 的完整 OID。
    pub fn head_oid(&self) -> String {
        self.try_git(&["rev-parse", "HEAD"])
            .expect("rev-parse HEAD")
            .trim()
            .to_string()
    }

    /// 当前 HEAD 的提交标题。
    pub fn head_summary(&self) -> String {
        self.try_git(&["log", "-1", "--pretty=%s"])
            .expect("log -1")
            .trim()
            .to_string()
    }

    /// `<git_dir>` 路径（经 `rev-parse`，兼容 worktree）。
    pub fn git_dir(&self) -> PathBuf {
        PathBuf::from(
            self.try_git(&["rev-parse", "--absolute-git-dir"])
                .expect("rev-parse --absolute-git-dir")
                .trim(),
        )
    }

    /// 制造一个停在冲突态的 merge，供「冲突 → 解决 → Continue/Abort」用。
    ///
    /// 做法：主干与侧支各改同一行到不同内容，再 merge 侧支。
    /// merge 会以非 0 退出并停在 `MERGE_HEAD` 状态，正是要测的场景。
    pub fn start_conflicting_merge(&self) {
        // 先留下一个无关的已提交文件，让 abort 后的「工作区应干净」断言
        // 真正有意义（否则空仓库本来就是干净的，assert 没有鉴别力）。
        self.commit_file("keep.txt", "keep\n", "before");
        self.start_conflicting_merge_with_base("keep.txt");
    }

    /// 与 [`Self::start_conflicting_merge`] 相同，但允许指定被冲突的文件名。
    ///
    /// 调用方若已自行提交过 `keep.txt`，用这个版本可以避免重复提交。
    pub fn start_conflicting_merge_with_base(&self, conflict_path: &str) {
        self.commit_file(conflict_path, "base\n", "base");
        self.git(&["checkout", "-b", "side"]);
        self.commit_file(conflict_path, "side\n", "side change");
        self.git(&["checkout", "main"]);
        self.commit_file(conflict_path, "main\n", "main change");
        let res = self.try_git(&["merge", "side"]);
        assert!(res.is_err(), "merge 本应因冲突失败，却成功了：{res:?}");
    }

    /// 制造一个停在冲突态的 rebase。
    pub fn start_conflicting_rebase(&self) {
        self.commit_file("conflict.txt", "base\n", "base");
        self.git(&["checkout", "-b", "topic"]);
        self.commit_file("conflict.txt", "topic\n", "topic change");
        self.git(&["checkout", "main"]);
        self.commit_file("conflict.txt", "main\n", "main change");
        let res = self.try_git(&["rebase", "topic"]);
        assert!(res.is_err(), "rebase 本应因冲突失败，却成功了：{res:?}");
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
