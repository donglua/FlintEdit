//! 多步 Git 操作的集成测试：冲突 → 解决 → Continue / Abort 全链路。
//!
//! 这些用例全部跑在真实临时仓库上。两个必须断言的点：
//!
//! 1. **冲突返回 `Ok(success: false)` 而不是 `Err`**（决策 #21）。
//! 2. **`in_progress_op` 探测正确**，且 Abort 后回到 `None`。
//! 3. **宿主仓库零污染**：每个用例前后都不碰当前工作目录的仓库。

#[cfg(test)]
mod tests {
    use crate::git::operations::ResetMode;
    use crate::git::status::InProgressOp;
    use crate::test_support::TempRepo;

    // ------------------------------------------------------------- Merge

    #[test]
    fn clean_merge_succeeds_and_advances_head() {
        let r = TempRepo::new("merge_clean");
        r.commit_file("a.txt", "base\n", "base");
        r.git(&["checkout", "-b", "side"]);
        r.commit_file("b.txt", "side\n", "side adds b");
        r.git(&["checkout", "main"]);

        let repo = r.open();
        let out = repo.merge_branch("side").unwrap();
        assert!(out.success, "干净合并应成功: {}", out.stderr);
        assert_eq!(
            repo.status().unwrap().in_progress_op,
            None,
            "合并完成后不应残留进行中状态"
        );
        assert!(r.read("b.txt").is_some(), "侧支文件应出现在工作区");
    }

    #[test]
    fn conflicting_merge_returns_ok_false_and_marks_merge_in_progress() {
        let r = TempRepo::new("merge_conflict");
        r.start_conflicting_merge();

        let repo = r.open();
        let status = repo.status().unwrap();
        assert_eq!(
            status.in_progress_op,
            Some(InProgressOp::Merge),
            "冲突 merge 后应探测到 MERGE_HEAD"
        );
        assert_eq!(
            status.in_progress_source.as_deref(),
            Some("side"),
            "来源应从 MERGE_MSG 解析出被合入的分支名"
        );

        // 再跑一次 merge 也应是 Ok(success: false) 而非 Err
        let out = repo.merge_branch("side").unwrap();
        assert!(!out.success, "已在合并中，再次 merge 应失败但不抛错");
    }

    #[test]
    fn merge_conflict_resolve_then_continue_completes_merge() {
        let r = TempRepo::new("merge_continue");
        r.start_conflicting_merge();

        let repo = r.open();
        let status = repo.status().unwrap();
        assert_eq!(status.in_progress_op, Some(InProgressOp::Merge));
        assert!(status.conflicted_count() > 0, "应至少有一个冲突文件");

        // 解决**所有**冲突文件并 add。夹具只制造了一个冲突文件，但这里按
        // 实际冲突列表逐个覆盖，避免夹具日后扩展时测试静默失效。
        let conflicted: Vec<String> = status
            .entries
            .iter()
            .filter(|e| e.is_conflicted)
            .map(|e| e.path.clone())
            .collect();
        for path in &conflicted {
            r.write(path, "resolved\n");
            r.git(&["add", path]);
        }

        let out = repo
            .continue_operation(InProgressOp::Merge)
            .expect("continue merge 不应抛错");
        assert!(out.success, "解决冲突后 continue 应成功: {}", out.stderr);

        assert_eq!(
            repo.status().unwrap().in_progress_op,
            None,
            "continue 完成后不应残留进行中状态"
        );
        // 合并提交应有两个父提交
        let parents = r
            .try_git(&["rev-list", "--parents", "-n", "1", "HEAD"])
            .unwrap();
        assert_eq!(
            parents.split_whitespace().count(),
            3,
            "合并提交应有 2 个父提交（含自身共 3 个 token）: {parents}"
        );
    }

    #[test]
    fn merge_conflict_abort_restores_previous_state() {
        let r = TempRepo::new("merge_abort");
        // 记录 HEAD 必须在制造冲突**之前**：制造冲突的过程本身会追加提交。
        r.commit_file("keep.txt", "keep\n", "before");
        r.start_conflicting_merge_with_base("conflict.txt");
        let head_before = r
            .try_git(&["rev-parse", "ORIG_HEAD"])
            .expect("merge 应写入 ORIG_HEAD");
        let head_before = head_before.trim().to_string();

        let repo = r.open();
        assert_eq!(
            repo.status().unwrap().in_progress_op,
            Some(InProgressOp::Merge)
        );

        let out = repo
            .abort_operation(InProgressOp::Merge)
            .expect("abort merge 不应抛错");
        assert!(out.success, "abort 应成功: {}", out.stderr);

        let status = repo.status().unwrap();
        assert_eq!(status.in_progress_op, None, "abort 后不应残留进行中状态");
        assert_eq!(
            r.head_oid(),
            head_before,
            "abort 应回到合并前的 HEAD（即 ORIG_HEAD）"
        );
        assert!(
            status.entries.is_empty(),
            "abort 后工作区应干净: {:?}",
            status.entries
        );
    }

    // ------------------------------------------------------------- Rebase

    // ------------------------------------------- Checkout and Rebase/Merge

    /// 分叉夹具：main 与 topic 各有一个独立提交，当前在 main。
    fn diverged(tag: &str) -> TempRepo {
        let r = TempRepo::new(tag);
        r.commit_file("a.txt", "base\n", "base");
        r.git(&["checkout", "-b", "topic"]);
        r.commit_file("topic.txt", "topic\n", "topic work");
        r.git(&["checkout", "main"]);
        r.commit_file("main.txt", "main\n", "main work");
        r
    }

    #[test]
    fn checkout_and_rebase_moves_target_onto_current() {
        let r = diverged("checkout_rebase");
        let repo = r.open();
        let out = repo.checkout_and_rebase("topic").unwrap();
        assert!(out.success, "切换并变基应成功: {}", out.stderr);
        // 已切到 topic，且 main 的提交成为 topic 历史的一部分（线性）。
        assert_eq!(
            r.try_git(&["symbolic-ref", "--short", "HEAD"])
                .unwrap()
                .trim(),
            "topic"
        );
        assert!(r.read("main.txt").is_some(), "变基后应含 main 的文件");
        assert!(r.read("topic.txt").is_some(), "变基后应保留 topic 的文件");
        let parents = r
            .try_git(&["rev-list", "--parents", "-n", "1", "HEAD"])
            .unwrap();
        assert_eq!(
            parents.split_whitespace().count(),
            2,
            "变基不应产生合并提交"
        );
    }

    #[test]
    fn checkout_and_merge_merges_current_into_target() {
        let r = diverged("checkout_merge");
        let repo = r.open();
        let out = repo.checkout_and_merge("topic").unwrap();
        assert!(out.success, "切换并合并应成功: {}", out.stderr);
        assert_eq!(
            r.try_git(&["symbolic-ref", "--short", "HEAD"])
                .unwrap()
                .trim(),
            "topic"
        );
        assert!(r.read("main.txt").is_some() && r.read("topic.txt").is_some());
        let parents = r
            .try_git(&["rev-list", "--parents", "-n", "1", "HEAD"])
            .unwrap();
        assert_eq!(parents.split_whitespace().count(), 3, "应产生合并提交");
    }

    #[test]
    fn checkout_and_rebase_conflict_stays_on_target_in_rebase() {
        let r = TempRepo::new("checkout_rebase_conflict");
        r.commit_file("f.txt", "base\n", "base");
        r.git(&["checkout", "-b", "topic"]);
        r.commit_file("f.txt", "topic\n", "topic change");
        r.git(&["checkout", "main"]);
        r.commit_file("f.txt", "main\n", "main change");
        let repo = r.open();
        let out = repo.checkout_and_rebase("topic").unwrap();
        assert!(!out.success, "冲突应返回 Ok(success: false)");
        assert_eq!(
            repo.status().unwrap().in_progress_op,
            Some(InProgressOp::Rebase),
            "冲突后应停在 rebase 中间态供继续/中止"
        );
    }

    #[test]
    fn checkout_and_rebase_rejects_current_branch_and_detached_head() {
        let r = diverged("checkout_rebase_reject");
        let repo = r.open();
        assert!(
            repo.checkout_and_rebase("main").is_err(),
            "目标即当前分支应拒绝"
        );
        r.git(&["checkout", "--detach", "HEAD"]);
        assert!(
            repo.checkout_and_rebase("topic").is_err(),
            "detached HEAD 无基准分支应拒绝"
        );
        assert!(repo.checkout_and_merge("topic").is_err());
    }

    #[test]
    fn create_branch_from_and_rename_branch() {
        let r = diverged("create_from_rename");
        let repo = r.open();
        let out = repo
            .create_branch_from("feature/from-topic", "topic")
            .unwrap();
        assert!(out.success, "从 topic 新建应成功: {}", out.stderr);
        assert_eq!(
            r.try_git(&["symbolic-ref", "--short", "HEAD"])
                .unwrap()
                .trim(),
            "feature/from-topic"
        );
        assert!(r.read("topic.txt").is_some(), "新分支应以 topic 为起点");
        let out = repo
            .rename_branch("feature/from-topic", "feature/renamed")
            .unwrap();
        assert!(out.success, "重命名当前分支应成功: {}", out.stderr);
        assert_eq!(
            r.try_git(&["symbolic-ref", "--short", "HEAD"])
                .unwrap()
                .trim(),
            "feature/renamed"
        );
    }

    #[test]
    fn conflicting_rebase_marks_rebase_in_progress() {
        let r = TempRepo::new("rebase_conflict");
        r.start_conflicting_rebase();

        let repo = r.open();
        let status = repo.status().unwrap();
        assert_eq!(
            status.in_progress_op,
            Some(InProgressOp::Rebase),
            "冲突 rebase 后应探测到 rebase-merge/ 或 rebase-apply/"
        );
    }

    #[test]
    fn rebase_conflict_abort_restores_original_head() {
        let r = TempRepo::new("rebase_abort");
        r.commit_file("conflict.txt", "base\n", "base");
        r.git(&["checkout", "-b", "topic"]);
        r.commit_file("conflict.txt", "topic\n", "topic change");
        r.git(&["checkout", "main"]);
        r.commit_file("conflict.txt", "main\n", "main change");
        let head_before = r.head_oid();

        let repo = r.open();
        // 在 main 上 rebase 到 topic，必然冲突
        let _ = repo.rebase("topic");

        assert_eq!(
            repo.status().unwrap().in_progress_op,
            Some(InProgressOp::Rebase)
        );

        let out = repo
            .abort_operation(InProgressOp::Rebase)
            .expect("abort rebase 不应抛错");
        assert!(out.success, "abort 应成功: {}", out.stderr);

        assert_eq!(repo.status().unwrap().in_progress_op, None);
        assert_eq!(
            r.head_oid(),
            head_before,
            "abort rebase 后 HEAD 必须回到变基前"
        );
    }

    #[test]
    fn rebase_conflict_resolve_then_continue_completes() {
        let r = TempRepo::new("rebase_continue");
        r.commit_file("conflict.txt", "base\n", "base");
        r.git(&["checkout", "-b", "topic"]);
        r.commit_file("conflict.txt", "topic\n", "topic change");
        r.git(&["checkout", "main"]);
        r.commit_file("conflict.txt", "main\n", "main change");

        let repo = r.open();
        let _ = repo.rebase("topic");
        assert_eq!(
            repo.status().unwrap().in_progress_op,
            Some(InProgressOp::Rebase)
        );

        r.write("conflict.txt", "resolved\n");
        r.git(&["add", "conflict.txt"]);

        let out = repo
            .continue_operation(InProgressOp::Rebase)
            .expect("continue rebase 不应抛错");
        assert!(out.success, "解决冲突后 continue 应成功: {}", out.stderr);
        assert_eq!(
            repo.status().unwrap().in_progress_op,
            None,
            "continue 完成后 rebase 应结束"
        );
    }

    // -------------------------------------------------------- Cherry-pick

    #[test]
    fn cherry_pick_applies_target_commit() {
        let r = TempRepo::new("cherry_pick");
        r.commit_file("a.txt", "base\n", "base");
        r.git(&["checkout", "-b", "feature"]);
        r.commit_file("c.txt", "from feature\n", "adds c");
        let feature_oid = r.head_oid();
        r.git(&["checkout", "main"]);

        let repo = r.open();
        let out = repo.cherry_pick(&feature_oid).unwrap();
        assert!(out.success, "干净摘取应成功: {}", out.stderr);
        assert_eq!(r.head_summary(), "adds c", "摘取后 HEAD 应是该提交");
        assert_eq!(r.read("c.txt").as_deref(), Some("from feature\n"));
        assert_eq!(repo.status().unwrap().in_progress_op, None);
    }

    #[test]
    fn conflicting_cherry_pick_marks_in_progress_and_aborts() {
        let r = TempRepo::new("cherry_pick_conflict");
        r.commit_file("conflict.txt", "base\n", "base");
        r.git(&["checkout", "-b", "feature"]);
        r.commit_file("conflict.txt", "feature\n", "feature edit");
        let feature_oid = r.head_oid();
        r.git(&["checkout", "main"]);
        r.commit_file("conflict.txt", "main\n", "main edit");

        let repo = r.open();
        let out = repo.cherry_pick(&feature_oid).unwrap();
        assert!(!out.success, "冲突摘取应返回 success=false: {}", out.stderr);

        assert_eq!(
            repo.status().unwrap().in_progress_op,
            Some(InProgressOp::CherryPick),
            "应探测到 CHERRY_PICK_HEAD"
        );

        let abort = repo.abort_operation(InProgressOp::CherryPick).unwrap();
        assert!(abort.success, "abort 应成功: {}", abort.stderr);
        assert_eq!(repo.status().unwrap().in_progress_op, None);
    }

    // ------------------------------------------------------------- Revert

    #[test]
    fn revert_regular_commit_reverses_its_change() {
        let r = TempRepo::new("revert_plain");
        r.commit_file("a.txt", "one\n", "first");
        r.commit_file("a.txt", "two\n", "second");
        let second = r.head_oid();

        let repo = r.open();
        let out = repo.revert_commit(&second, false).unwrap();
        assert!(out.success, "revert 应成功: {}", out.stderr);
        assert_eq!(
            r.read("a.txt").as_deref(),
            Some("one\n"),
            "revert 后内容应回到第一次提交的状态"
        );
    }

    /// 合并提交的 revert 语义。
    ///
    /// **实测纠正了一个常见误解**：git 并非「对任何合并提交逆转不带 `-m` 都报错」。
    /// 当合并的两个父提交中只有一边带来了实际改动时（典型的 fast-forward 式
    /// 合并），git 能自行确定相对于哪个父提交反向应用，因此不带 `-m` 也能成功。
    /// `-m` 在**两个父提交都有非平凡差异**时才是必需的。
    ///
    /// 所以这里不去断言「不带 -m 必失败」（那会是错的），而是断言：
    /// 带 `-m 1` 一定成功，且确实撤销了合并带进来的内容。
    #[test]
    fn revert_merge_commit_with_minus_m_reverses_merged_content() {
        let r = TempRepo::new("revert_merge");
        r.commit_file("a.txt", "base\n", "base");
        r.git(&["checkout", "-b", "side"]);
        r.commit_file("b.txt", "side\n", "side adds b");
        r.git(&["checkout", "main"]);
        r.git(&["merge", "--no-edit", "side"]);
        let merge_oid = r.head_oid();

        let repo = r.open();
        let with_m = repo.revert_commit(&merge_oid, true).unwrap();
        assert!(with_m.success, "带 -m 1 应成功: {}", with_m.stderr);
        assert!(r.read("b.txt").is_none(), "revert 合并后侧支文件应被移除");
    }

    /// 两个父提交都有实质改动时，不带 `-m` 必须失败。
    ///
    /// 这一条才真正验证了「`-m` 是必需的」：构造一个主干与侧支**各自**都有
    /// 独立提交的合并，git 无法自动决定基准父提交。
    #[test]
    fn revert_octopus_style_merge_without_minus_m_fails() {
        let r = TempRepo::new("revert_merge_both");
        r.commit_file("a.txt", "base\n", "base");
        // 侧支加一个文件
        r.git(&["checkout", "-b", "side"]);
        r.commit_file("b.txt", "side\n", "side adds b");
        // 主干也加一个文件，形成两父均有实质差异
        r.git(&["checkout", "main"]);
        r.commit_file("c.txt", "main\n", "main adds c");
        // 在主干再前进一次，确保 merge 是非快进且两父都有独有提交
        r.commit_file("d.txt", "main2\n", "main adds d");
        r.git(&["merge", "--no-edit", "side"]);
        let merge_oid = r.head_oid();

        let repo = r.open();
        let plain = repo.revert_commit(&merge_oid, false).unwrap();
        assert!(
            !plain.success,
            "两父均有实质差异时，不带 -m 的 revert 应失败（实际 stderr: {}）",
            plain.stderr
        );

        let with_m = repo.revert_commit(&merge_oid, true).unwrap();
        assert!(with_m.success, "带 -m 1 应成功: {}", with_m.stderr);
    }

    // -------------------------------------------------------------- Reset

    #[test]
    fn reset_soft_keeps_changes_staged() {
        let r = TempRepo::new("reset_soft");
        r.commit_file("a.txt", "one\n", "first");
        let first = r.head_oid();
        r.commit_file("a.txt", "two\n", "second");

        let repo = r.open();
        let out = repo.reset_to_commit(&first, ResetMode::Soft).unwrap();
        assert!(out.success, "reset --soft 应成功: {}", out.stderr);

        let status = repo.status().unwrap();
        assert_eq!(r.read("a.txt").as_deref(), Some("two\n"), "soft 保留工作区");
        assert!(
            status.entries.iter().any(|e| e.has_staged_changes()),
            "soft 后改动应在暂存区: {:?}",
            status.entries
        );
    }

    #[test]
    fn reset_mixed_keeps_changes_unstaged() {
        let r = TempRepo::new("reset_mixed");
        r.commit_file("a.txt", "one\n", "first");
        let first = r.head_oid();
        r.commit_file("a.txt", "two\n", "second");

        let repo = r.open();
        repo.reset_to_commit(&first, ResetMode::Mixed).unwrap();

        let status = repo.status().unwrap();
        assert_eq!(
            r.read("a.txt").as_deref(),
            Some("two\n"),
            "mixed 保留工作区"
        );
        assert!(
            status.entries.iter().all(|e| !e.has_staged_changes()),
            "mixed 后不应有暂存改动: {:?}",
            status.entries
        );
    }

    #[test]
    fn reset_hard_discards_worktree_changes() {
        let r = TempRepo::new("reset_hard");
        r.commit_file("a.txt", "one\n", "first");
        let first = r.head_oid();
        r.commit_file("a.txt", "two\n", "second");

        let repo = r.open();
        repo.reset_to_commit(&first, ResetMode::Hard).unwrap();

        assert_eq!(
            r.read("a.txt").as_deref(),
            Some("one\n"),
            "hard 应丢弃工作区"
        );
        assert!(repo.status().unwrap().is_clean());
    }

    #[test]
    fn reset_mode_destructiveness_is_encoded_in_type() {
        assert!(ResetMode::Hard.is_destructive());
        assert!(!ResetMode::Soft.is_destructive());
        assert!(!ResetMode::Mixed.is_destructive());
        assert_eq!(ResetMode::Soft.as_arg(), "--soft");
        assert_eq!(ResetMode::Mixed.as_arg(), "--mixed");
        assert_eq!(ResetMode::Hard.as_arg(), "--hard");
    }

    // ------------------------------------------------- init / gitignore

    /// `GitRepo::git_dir()` 的惰性探测必须与 git 自己报告的一致。
    ///
    /// 这条测试是 `InProgressOp` 探测正确性的前提：如果 `git_dir()` 指错了
    /// 地方，所有哨兵文件探测都会静默失效（表现为「明明在 rebase 中，界面
    /// 显示干净」）。同时验证缓存：连续两次调用应返回同一路径且不重复探测。
    #[test]
    fn git_dir_matches_rev_parse_and_is_cached() {
        let r = TempRepo::new("git_dir");
        r.commit_file("a.txt", "hi\n", "first");
        let repo = r.open();

        let expected = r.git_dir();
        assert_eq!(
            repo.git_dir(),
            expected.as_path(),
            "git_dir() 必须与 git rev-parse --absolute-git-dir 一致"
        );
        // 缓存：二次调用结果相同（若缓存失效会重新探测，结果虽然相同，
        // 但这里至少锁定了「不会返回空或错误路径」这一契约）。
        assert_eq!(repo.git_dir(), expected.as_path());
        assert!(
            repo.git_dir().is_absolute(),
            "git_dir 必须是绝对路径，否则哨兵文件探测会相对错基准"
        );
    }

    /// `in_progress_op` 在干净仓库上必须是 `None`。
    #[test]
    fn clean_repo_has_no_in_progress_op() {
        let r = TempRepo::new("clean_op");
        r.commit_file("a.txt", "hi\n", "first");
        let repo = r.open();
        assert_eq!(
            repo.status().unwrap().in_progress_op,
            None,
            "干净仓库不应报告进行中操作"
        );
    }

    #[test]
    fn init_repo_creates_usable_repository() {
        let dir = std::env::temp_dir().join(format!(
            "flint_init_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let repo = crate::git::repo::GitRepo::init_repo(&dir).expect("init 应成功");
        assert_eq!(
            repo.status().unwrap().branch.head,
            "main",
            "初始分支应固定为 main，不受用户全局配置影响"
        );

        // 能建提交
        std::fs::write(dir.join("a.txt"), "hi\n").unwrap();
        repo.stage_file("a.txt").unwrap();
        // 需要身份才能提交；init 不配身份（那是用户全局配置的事），这里只验证
        // status 能正常读，不强行提交。

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_to_gitignore_appends_and_dedups() {
        let r = TempRepo::new("gitignore");
        r.commit_file("a.txt", "hi\n", "first");
        let repo = r.open();

        assert!(repo.add_to_gitignore("*.log").unwrap(), "首次应写入");
        assert!(
            !repo.add_to_gitignore("*.log").unwrap(),
            "重复规则不应再次写入"
        );
        assert!(
            !repo.add_to_gitignore("  *.log  ").unwrap(),
            "去重应忽略首尾空白"
        );

        let content = r.read(".gitignore").unwrap();
        assert_eq!(content.matches("*.log").count(), 1, "只应有一条规则");
    }

    #[test]
    fn add_to_gitignore_preserves_crlf() {
        let r = TempRepo::new("gitignore_crlf");
        r.write(".gitignore", "existing\r\n");
        r.commit_file("a.txt", "hi\n", "first");
        let repo = r.open();

        repo.add_to_gitignore("*.tmp").unwrap();
        let content = r.read(".gitignore").unwrap();
        assert!(
            content.contains("existing\r\n"),
            "原 CRLF 行必须保持不变: {content:?}"
        );
        assert!(
            content.contains("*.tmp\r\n"),
            "新行必须沿用 CRLF: {content:?}"
        );
        assert!(
            !content.contains("\r\n\n") && !content.contains("\n\r"),
            "不应出现混用的换行: {content:?}"
        );
    }

    #[test]
    fn add_to_gitignore_handles_missing_trailing_newline() {
        let r = TempRepo::new("gitignore_nonl");
        // 文件末尾故意不带换行
        r.write(".gitignore", "existing");
        r.commit_file("a.txt", "hi\n", "first");
        let repo = r.open();

        repo.add_to_gitignore("*.tmp").unwrap();
        let content = r.read(".gitignore").unwrap();
        assert!(
            content.contains("existing\n*.tmp"),
            "应补上换行而不是粘在同一行: {content:?}"
        );
    }

    #[test]
    fn add_to_gitignore_rejects_empty_pattern() {
        let r = TempRepo::new("gitignore_empty");
        r.commit_file("a.txt", "hi\n", "first");
        let repo = r.open();
        assert!(repo.add_to_gitignore("   ").is_err());
    }

    #[test]
    fn add_to_gitignore_does_not_overwrite_non_utf8_file() {
        let r = TempRepo::new("gitignore_invalid_utf8");
        r.commit_file("a.txt", "hi\n", "first");
        let repo = r.open();
        let raw_bytes = b"*.log\n\xff\xfe\xfd\n".to_vec();
        std::fs::write(repo.root().join(".gitignore"), &raw_bytes).unwrap();

        assert!(
            repo.add_to_gitignore("*.tmp").is_err(),
            "无法读取/解码现有 .gitignore 时应报错而不是静默覆盖"
        );
        assert_eq!(
            std::fs::read(repo.root().join(".gitignore")).unwrap(),
            raw_bytes,
            "原有 .gitignore 字节内容必须完整保留"
        );
    }

    // ------------------------------------------------- 锁定约定回归

    /// 所有新增写命令都不许自带排他锁。
    ///
    /// **这条测试只有在挂上写队列时才有意义。**没有队列时
    /// `run_exclusive` 径直执行闭包（`None => f()`），重入问题完全不会暴露 ——
    /// 上面的用例全部是这种形态，所以它们无法证明「方法没自带锁」。
    ///
    /// 现实中的调用路径是 `state.rs` 的 `spawn_logged_write`，它统一在外面包
    /// 一层 `run_exclusive`；内核方法若也自己加锁，就是同一线程对同一把
    /// `Mutex` 二次加锁 —— `std::sync::Mutex` 不可重入，直接死锁，表现为点一次
    /// 操作后整条写队列永久卡住。
    ///
    /// 这里用挂队列的仓库，在 `run_exclusive` 内部逐个调用新命令。任何一次
    /// 重入都会让本测试挂死（而不是给出一个漂亮的失败信息），因此测试本身
    /// 放在独立线程里并设超时，超时即判定为「发生了重入」。
    #[test]
    fn write_commands_do_not_take_the_lock_themselves() {
        use std::sync::mpsc;
        use std::time::Duration;

        let r = TempRepo::new("lock_convention");
        r.commit_file("a.txt", "base\n", "base");
        r.git(&["checkout", "-b", "side"]);
        r.commit_file("b.txt", "side\n", "side");
        r.git(&["checkout", "main"]);

        // 关键：挂上写队列，让 `run_exclusive` 真正加锁。
        let queue = std::sync::Arc::new(crate::write_queue::RepoWriteQueue::new());
        let repo = r.open().with_write_queue(queue);
        let tag_name = format!("v-convention-{}", std::process::id());

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            // 外层持锁，模拟 `spawn_logged_write` 的真实形态。
            let res = repo.run_exclusive(|| {
                // 任何一个方法若自己再取一次锁，就会卡死在这里。
                repo.create_tag(&tag_name, None, None)?;
                repo.delete_tag(&tag_name)?;
                repo.merge_branch("side")?;
                repo.reset_to_commit("HEAD", crate::git::operations::ResetMode::Soft)?;
                repo.add_to_gitignore("*.convention-tmp")?;
                // `push_preview` 是只读的，但同样被调用方包在排他区里，一并验证。
                let _ = repo.push_preview(None)?;
                Ok(())
            });
            let _ = tx.send(res.is_ok());
        });

        match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(ok) => assert!(ok, "排他区内调用新写命令应当全部成功"),
            Err(_) => panic!(
                "检测到写队列重入死锁：某个新命令在 `run_exclusive` 内部又取了同一把锁。\
                 内核方法必须不自带排他锁，由调用方统一包裹。"
            ),
        }
    }

    #[test]
    fn rejects_flag_like_operation_arguments() {
        let r = TempRepo::new("op_flag_inject");
        r.commit_file("a.txt", "base\n", "base");
        let repo = r.open();

        assert!(repo.merge_branch("--exec=id").is_err());
        assert!(repo.rebase("--exec=id").is_err());
        assert!(repo.cherry_pick("--strategy=ours").is_err());
        assert!(repo.revert_commit("--no-commit", false).is_err());
        assert!(repo.reset_to_commit("--hard", ResetMode::Soft).is_err());
    }

    // ------------------------------------------------------------- Rollback

    use crate::git::repo::{RollbackScope, RollbackTarget};

    #[test]
    fn rollback_staged_restores_head_and_drops_unstaged_too() {
        let r = TempRepo::new("rollback_staged");
        r.commit_file("a.txt", "v1\n", "base");
        r.write("a.txt", "v2\n");
        r.git(&["add", "a.txt"]);
        r.write("a.txt", "v3\n");

        let repo = r.open();
        let out = repo
            .rollback_paths(&[RollbackTarget::staged("a.txt")])
            .unwrap();
        assert_eq!(out.restored_paths, vec!["a.txt"]);
        assert!(out.deleted_paths.is_empty());
        assert_eq!(r.read("a.txt").as_deref(), Some("v1\n"));
        assert!(repo.status().unwrap().is_clean());
    }

    #[test]
    fn rollback_unstaged_keeps_staged_content() {
        let r = TempRepo::new("rollback_unstaged");
        r.commit_file("a.txt", "v1\n", "base");
        r.write("a.txt", "v2\n");
        r.git(&["add", "a.txt"]);
        r.write("a.txt", "v3\n");

        let repo = r.open();
        let out = repo
            .rollback_paths(&[RollbackTarget::unstaged("a.txt")])
            .unwrap();
        assert_eq!(out.restored_paths, vec!["a.txt"]);
        assert_eq!(r.read("a.txt").as_deref(), Some("v2\n"));
        let status = repo.status().unwrap();
        assert_eq!(status.entries.len(), 1);
        assert!(status.entries[0].has_staged_changes());
        assert!(!status.entries[0].has_unstaged_changes());
    }

    #[test]
    fn rollback_staged_added_and_deleted() {
        let r = TempRepo::new("rollback_staged_add_del");
        r.commit_file("gone.txt", "keep\n", "base");
        r.git(&["rm", "-q", "gone.txt"]);
        r.write("new.txt", "new\n");
        r.git(&["add", "new.txt"]);
        r.write("new.txt", "newer\n");

        let repo = r.open();
        let out = repo
            .rollback_paths(&[
                RollbackTarget::staged("gone.txt"),
                RollbackTarget::staged("new.txt"),
            ])
            .unwrap();
        assert_eq!(out.restored_paths, vec!["gone.txt"]);
        assert_eq!(out.deleted_paths, vec!["new.txt"]);
        assert_eq!(r.read("gone.txt").as_deref(), Some("keep\n"));
        assert_eq!(r.read("new.txt"), None);
        assert!(repo.status().unwrap().is_clean());
    }

    #[test]
    fn rollback_staged_rename_restores_original_path() {
        let r = TempRepo::new("rollback_staged_rename");
        r.commit_file("old.txt", "hello\n", "base");
        r.git(&["mv", "old.txt", "new.txt"]);
        r.write("new.txt", "hello\nchanged\n");

        let repo = r.open();
        let out = repo
            .rollback_paths(&[RollbackTarget::staged("new.txt")])
            .unwrap();
        assert_eq!(out.deleted_paths, vec!["new.txt"]);
        assert_eq!(out.restored_paths, vec!["old.txt"]);
        assert_eq!(r.read("old.txt").as_deref(), Some("hello\n"));
        assert_eq!(r.read("new.txt"), None);
        assert!(repo.status().unwrap().is_clean());
    }

    #[test]
    fn rollback_unstaged_deleted_and_untracked_and_intent() {
        let r = TempRepo::new("rollback_unstaged_mix");
        r.commit_file("a.txt", "v1\n", "base");
        r.remove("a.txt");
        r.write("u.txt", "untracked\n");
        r.write("i.txt", "intent\n");
        r.git(&["add", "-N", "i.txt"]);

        let repo = r.open();
        let out = repo
            .rollback_paths(&[
                RollbackTarget::unstaged("a.txt"),
                RollbackTarget::unstaged("u.txt"),
                RollbackTarget::unstaged("i.txt"),
            ])
            .unwrap();
        assert_eq!(out.restored_paths, vec!["a.txt"]);
        assert_eq!(out.deleted_paths, vec!["u.txt", "i.txt"]);
        assert_eq!(r.read("a.txt").as_deref(), Some("v1\n"));
        assert_eq!(r.read("u.txt"), None);
        assert_eq!(r.read("i.txt"), None);
        assert!(repo.status().unwrap().is_clean());
    }

    #[test]
    fn rollback_directory_batch_mixed_unstaged() {
        let r = TempRepo::new("rollback_dir_batch");
        r.commit_file("src/a.txt", "a1\n", "base");
        r.commit_file("src/b.txt", "b1\n", "base b");
        r.commit_file("other.txt", "o1\n", "base other");
        r.write("src/a.txt", "a2\n");
        r.write("src/c.txt", "untracked\n");
        r.write("other.txt", "o2\n");

        let repo = r.open();
        let out = repo
            .rollback_paths(&[
                RollbackTarget::unstaged("src/a.txt"),
                RollbackTarget::unstaged("src/b.txt"),
                RollbackTarget::unstaged("src/c.txt"),
            ])
            .unwrap();
        // b.txt 无改动：跳过而不是让整批 pathspec 失败。
        assert_eq!(out.skipped_paths, vec!["src/b.txt"]);
        assert_eq!(out.rolled_back_count(), 2);
        assert_eq!(r.read("src/a.txt").as_deref(), Some("a1\n"));
        assert_eq!(r.read("src/c.txt"), None);
        // 目录外文件不受批量影响。
        assert_eq!(r.read("other.txt").as_deref(), Some("o2\n"));
    }

    #[test]
    fn rollback_staged_added_without_head() {
        let r = TempRepo::new("rollback_no_head");
        r.write("new.txt", "new\n");
        r.git(&["add", "new.txt"]);
        r.write("gone.txt", "gone\n");
        r.git(&["add", "gone.txt"]);
        r.remove("gone.txt");

        let repo = r.open();
        let out = repo
            .rollback_paths(&[
                RollbackTarget::staged("new.txt"),
                RollbackTarget::staged("gone.txt"),
            ])
            .unwrap();
        assert_eq!(out.deleted_paths, vec!["new.txt", "gone.txt"]);
        assert_eq!(r.read("new.txt"), None);
        assert!(repo.status().unwrap().is_clean());
    }

    #[test]
    fn rollback_conflicted_is_rejected_before_any_change() {
        let r = TempRepo::new("rollback_conflict");
        r.start_conflicting_merge();
        r.write("other.txt", "untracked\n");

        let repo = r.open();
        let err = repo
            .rollback_paths(&[
                RollbackTarget::unstaged("other.txt"),
                RollbackTarget::unstaged("keep.txt"),
            ])
            .unwrap_err();
        assert!(err.to_string().contains("merge resolver"), "{err}");
        // 整批拒绝：排在冲突文件之前的未跟踪文件也没有被删。
        assert_eq!(r.read("other.txt").as_deref(), Some("untracked\n"));
        assert!(repo.status().unwrap().conflicted_count() > 0);
    }

    #[test]
    fn rollback_glob_filename_is_literal() {
        let r = TempRepo::new("rollback_glob");
        r.commit_file("a*.txt", "glob1\n", "base");
        r.commit_file("ab.txt", "ab1\n", "base ab");
        r.write("a*.txt", "glob2\n");
        r.write("ab.txt", "ab2\n");
        r.git(&["add", "-A"]);

        let repo = r.open();
        repo.rollback_paths(&[RollbackTarget {
            path: "a*.txt".to_string(),
            scope: RollbackScope::Staged,
        }])
        .unwrap();
        assert_eq!(r.read("a*.txt").as_deref(), Some("glob1\n"));
        // 字面 pathspec：ab.txt 的暂存改动不得被 glob 误伤。
        assert_eq!(r.read("ab.txt").as_deref(), Some("ab2\n"));
        assert_eq!(repo.status().unwrap().entries.len(), 1);
    }
}
