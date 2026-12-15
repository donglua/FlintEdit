//! 标签管理：列出 / 创建 / 删除。
//!
//! 标签是 ref 的一种，但和分支有几处必须分别处理的差异：
//!
//! - **轻量标签与附注标签语义不同。**轻量标签只是指向提交的指针；附注标签是
//!   独立对象，带作者、日期与消息，`git describe` 默认只认附注标签。界面要把
//!   这个差别显示出来，否则用户不知道自己建的是哪一种。
//! - **标签名受 ref 命名规则约束。**含空格、`..`、`~`、`^`、`:`、`?`、`*`、
//!   `[`、以 `/` 结尾或连续的 `//` 都会被 git 拒绝。与其让 git 在写操作中途
//!   报错，不如先用 `git check-ref-format` 校验 —— 它用的是 git 自己的规则，
//!   比在本地写一套正则更可靠（规则随 git 版本演进）。
//! - **删除远端标签与删除本地标签是两件事。**本模块只做本地；远端标签删除
//!   属于 P2 范围。

use serde::{Deserialize, Serialize};

use crate::error::{GitError, Result};
use crate::git::actions::CommandOutcome;
use crate::git::repo::GitRepo;

// 锁定约定：与 `actions.rs` / `stash.rs` / `operations.rs` / `push.rs` 一致，
// 本模块的方法**不自带排他锁**，由调用方（`state.rs` 的 `spawn_logged_write`）
// 统一用 `run_exclusive` 包裹。`run_exclusive` 不可重入，内核方法若自己加锁、
// 调用方又包一层，会对同一把 Mutex 二次加锁而死锁。

/// 一个标签。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagInfo {
    /// 标签短名，例如 `v1.0.0`。
    pub name: String,
    /// 指向的对象 OID。
    ///
    /// **附注标签这里是 tag 对象的 OID，不是提交的 OID。**要拿到提交 OID 需要
    /// 再解引用一次（`%(*objectname)`），本实现同时取了两者并在
    /// [`Self::target_oid`] 存提交、[`Self::object_oid`] 存标签对象。
    pub target_oid: String,
    /// 标签对象自身的 OID；轻量标签与 `target_oid` 相同。
    #[serde(default)]
    pub object_oid: String,
    /// 是否为附注标签（`git cat-file -t` 结果为 `tag`）。
    pub is_annotated: bool,
    /// 附注标签的消息；轻量标签为 `None`。
    pub message: Option<String>,
    /// 标签指向的提交时间戳（unix 秒）。
    pub timestamp: i64,
}

impl GitRepo {
    /// 列出所有标签，按创建者日期倒序。
    ///
    /// 用一次 `for-each-ref` 拿全部字段，而不是「先列名字再逐个 `cat-file`」：
    /// 后者在有几百个标签的仓库里会启动几百个 git 进程。
    ///
    /// `%(objecttype)` 区分轻量（`commit`）与附注（`tag`）标签；
    /// `%(*objectname)` 是附注标签解引用后的提交 OID，轻量标签该字段为空，
    /// 因此用 `objectname` 兜底。
    pub fn list_tags(&self) -> Result<Vec<TagInfo>> {
        let out = self.run_logged(&[
            "for-each-ref",
            // 字段：短名 / 对象类型 / 对象OID / 解引用后OID / 提交者时间 / 标题
            "--format=%(refname:short)%1f%(objecttype)%1f%(objectname)%1f%(*objectname)%1f%(creatordate:unix)%1f%(contents:subject)",
            "refs/tags",
        ])?;
        if !out.success {
            return Err(GitError::CommandFailed {
                code: out.exit_code,
                stderr: out.stderr,
            });
        }
        Ok(parse_tag_output(&out.stdout))
    }

    /// 校验标签名是否符合 git 的 ref 命名规则。
    ///
    /// 用 `git check-ref-format` 而不是本地正则：URL 里的百分号转义、连续点、
    /// `.lock` 结尾等边界规则由 git 自己定义，本地复刻必然漂移。
    ///
    /// 返回 `Ok(true)` 表示合法。非法时返回 `Ok(false)` 而不是 `Err`：调用方
    /// （弹窗）需要区分「名字不合法」与「git 调用失败」，前者是用户输入问题，
    /// 应当就地提示而不是弹错误日志。
    pub fn validate_tag_name(&self, name: &str) -> Result<bool> {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.starts_with('-') {
            return Ok(false);
        }
        // `--allow-onelevel`：允许 `v1.0.0` 这种单层名字（默认要求至少一个 `/`）。
        // 不传 `--branch`：那个开关会额外允许 `-` 开头的名字，对标签是不必要的放宽。
        let out = self.run_logged(&[
            "check-ref-format",
            "--allow-onelevel",
            &format!("refs/tags/{name}"),
        ])?;
        // check-ref-format 用退出码表达结果，不是错误。`success=false` 即不合法。
        Ok(out.success)
    }

    /// 创建标签。
    ///
    /// `message = Some(..)` 创建附注标签（`-a`），`None` 创建轻量标签。
    ///
    /// `target` 传 `None` 时指向 `HEAD`。
    ///
    /// 附注标签**必须**带 `-m`：不带消息时 git 会拉起编辑器等用户输入，
    /// 而 GUI 进程没有可用的终端。虽然 `inject_noninteractive_env` 已把
    /// `GIT_EDITOR` 置为 `true`（编辑器立即退出），但那会得到一个空消息的
    /// 附注标签，语义上等于「用户确认了空消息」—— 不如在这里明确拒绝。
    pub fn create_tag(
        &self,
        name: &str,
        target: Option<&str>,
        message: Option<&str>,
    ) -> Result<CommandOutcome> {
        if !self.validate_tag_name(name)? {
            return Err(GitError::CommandFailed {
                code: None,
                stderr: format!("标签名 `{name}` 不合法：不能包含空格、`..`、`~`、`^`、`:`、`?`、`*`、`[`，不能以 `/` 开头或结尾"),
            });
        }
        if let Some(t) = target {
            crate::git::repo::validate_non_flag(t, "标签目标提交")?;
        }
        if let Some(m) = message {
            if m.trim().is_empty() {
                return Err(GitError::CommandFailed {
                    code: None,
                    stderr: "附注标签的消息不能为空；如需无消息标签请不要填写消息".to_string(),
                });
            }
        }

        let mut args: Vec<&str> = vec!["tag"];
        match message {
            Some(m) => {
                args.push("-a");
                args.push(name);
                args.push("-m");
                args.push(m);
            }
            None => args.push(name),
        }
        if let Some(t) = target {
            args.push(t);
        }
        self.run_logged(&args)
    }

    /// 删除本地标签。
    ///
    /// 标签删除是不可恢复的（reflog 不覆盖 `refs/tags`），调用方必须二次确认。
    pub fn delete_tag(&self, name: &str) -> Result<CommandOutcome> {
        crate::git::repo::validate_non_flag(name, "标签名")?;
        self.run_logged(&["tag", "-d", name])
    }
}

/// 解析 `for-each-ref --format=...%1f...` 的输出。
///
/// `%1f` 是 git 对 `\x1f`（Unit Separator）的转义写法，等价于直接写 `\x1f`。
/// 用控制字符分隔是因为标签消息里可能有任意可打印字符。
///
/// 公开出来是为了让上层（含测试）能对固定样本做解析断言，不必每次都起
/// 一个真实 git 进程。
pub fn parse_tag_output(raw: &str) -> Vec<TagInfo> {
    let mut tags = Vec::new();
    for line in raw.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\x1f').collect();
        if fields.len() < 6 {
            continue;
        }
        let object_type = fields[1];
        let object_oid = fields[2].to_string();
        let deref_oid = fields[3];
        // 附注标签解引用后才有提交 OID；轻量标签直接就是提交 OID。
        let target_oid = if deref_oid.is_empty() {
            object_oid.clone()
        } else {
            deref_oid.to_string()
        };
        let message = fields[5];
        tags.push(TagInfo {
            name: fields[0].to_string(),
            target_oid,
            object_oid,
            is_annotated: object_type == "tag",
            message: (!message.is_empty()).then(|| message.to_string()),
            timestamp: fields[4].parse().unwrap_or(0),
        });
    }
    // 最新在前：标签列表通常关心刚打的版本。
    tags.sort_by_key(|t| std::cmp::Reverse(t.timestamp));
    tags
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempRepo;

    #[test]
    fn parses_lightweight_and_annotated_tags() {
        let raw = "v1.0.0\x1fcommit\x1faaaa\x1f\x1f1700000000\x1f\n\
                   v2.0.0\x1ftag\x1ftttt\x1fbbbb\x1f1800000000\x1frelease 2.0";
        let tags = parse_tag_output(raw);
        assert_eq!(tags.len(), 2);
        // 倒序：v2.0.0 更新
        assert_eq!(tags[0].name, "v2.0.0");
        assert!(tags[0].is_annotated);
        assert_eq!(tags[0].target_oid, "bbbb");
        assert_eq!(tags[0].object_oid, "tttt");
        assert_eq!(tags[0].message.as_deref(), Some("release 2.0"));
        assert_eq!(tags[0].timestamp, 1800000000);

        assert_eq!(tags[1].name, "v1.0.0");
        assert!(!tags[1].is_annotated);
        // 轻量标签没有解引用 OID，目标就是自身
        assert_eq!(tags[1].target_oid, "aaaa");
        assert_eq!(tags[1].object_oid, "aaaa");
        assert_eq!(tags[1].message, None);
    }

    #[test]
    fn creates_and_lists_lightweight_tag() {
        let r = TempRepo::new("tag_light");
        r.commit_file("a.txt", "hi\n", "first");
        let repo = r.open();

        let out = repo.create_tag("v1.0.0", None, None).unwrap();
        assert!(out.success, "stderr: {}", out.stderr);

        let tags = repo.list_tags().unwrap();
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].name, "v1.0.0");
        assert!(!tags[0].is_annotated, "未传 message 应为轻量标签");
        assert_eq!(tags[0].target_oid, r.head_oid());
    }

    #[test]
    fn creates_annotated_tag_with_message() {
        let r = TempRepo::new("tag_annot");
        r.commit_file("a.txt", "hi\n", "first");
        let repo = r.open();

        let out = repo.create_tag("v2.0.0", None, Some("release 2")).unwrap();
        assert!(out.success, "stderr: {}", out.stderr);

        let tags = repo.list_tags().unwrap();
        assert_eq!(tags.len(), 1);
        assert!(tags[0].is_annotated, "传了 message 应为附注标签");
        assert_eq!(tags[0].message.as_deref(), Some("release 2"));
        // 附注标签的 target 应解引用到提交
        assert_eq!(tags[0].target_oid, r.head_oid());
    }

    #[test]
    fn rejects_invalid_tag_names() {
        let r = TempRepo::new("tag_invalid");
        r.commit_file("a.txt", "hi\n", "first");
        let repo = r.open();

        for bad in [
            "-d",
            "--file=/etc/passwd",
            "has space",
            "a..b",
            "a~b",
            "a^b",
            "a:b",
            "a?b",
            "a*b",
            "a[b",
        ] {
            let valid = repo.validate_tag_name(bad).unwrap();
            assert!(!valid, "`{bad}` 应被判为非法标签名");
            let res = repo.create_tag(bad, None, None);
            assert!(res.is_err(), "`{bad}` 应被 create_tag 拒绝");
        }
        assert!(repo.create_tag("v1", Some("-d"), None).is_err());
        assert!(repo.delete_tag("-d").is_err());

        // 合法名
        for good in ["v1.0.0", "release/2026-12", "hotfix_1"] {
            assert!(
                repo.validate_tag_name(good).unwrap(),
                "`{good}` 应被判为合法标签名"
            );
        }
    }

    #[test]
    fn rejects_empty_annotated_message() {
        let r = TempRepo::new("tag_emptymsg");
        r.commit_file("a.txt", "hi\n", "first");
        let repo = r.open();
        let res = repo.create_tag("v1", None, Some("   "));
        assert!(res.is_err(), "空消息的附注标签应被拒绝");
    }

    #[test]
    fn deletes_tag() {
        let r = TempRepo::new("tag_delete");
        r.commit_file("a.txt", "hi\n", "first");
        let repo = r.open();
        repo.create_tag("v1", None, None).unwrap();
        assert_eq!(repo.list_tags().unwrap().len(), 1);

        let out = repo.delete_tag("v1").unwrap();
        assert!(out.success, "stderr: {}", out.stderr);
        assert!(repo.list_tags().unwrap().is_empty());
    }

    #[test]
    fn tag_can_target_a_specific_commit() {
        let r = TempRepo::new("tag_target");
        r.commit_file("a.txt", "one\n", "first");
        let first_oid = r.head_oid();
        r.commit_file("a.txt", "two\n", "second");
        let repo = r.open();

        repo.create_tag("v1", Some(&first_oid), None).unwrap();
        let tags = repo.list_tags().unwrap();
        assert_eq!(tags[0].target_oid, first_oid, "应指向指定的历史提交");
    }
}
