//! 按仓库串行化的写操作队列。
//!
//! 为什么需要它：用户快速连续勾选多行时，每行都会触发一次
//! `stage_lines` → `git apply --cached`。两个 git 进程同时写 `.git/index`
//! 会有一个失败并报：
//!
//! ```text
//! fatal: Unable to create '/path/.git/index.lock': File exists.
//! ```
//!
//! 只读命令（`status`、`diff`、`log`、`blame`）不碰 index，可以并发；
//! 写命令必须串行。本模块只提供「排队执行」这一层抽象，不依赖任何异步运行时：
//! 每个仓库一个互斥锁，工作线程取锁后执行闭包。

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::error::Result;

/// 单仓库的写队列。
///
/// 内部是一个 `Mutex<()>`：拿到锁就独占该仓库的写权限。
/// 用 `Mutex` 而不是信号量，是因为 git 对同一仓库的写本身就是互斥的，
/// 允许两个写并发没有意义。
#[derive(Debug, Default)]
pub struct RepoWriteQueue {
    locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl RepoWriteQueue {
    pub fn new() -> Self {
        Self::default()
    }

    /// 取得指定仓库的写锁，执行 `f`。
    ///
    /// 同一仓库的并发调用会在此阻塞排队，不同仓库互不影响。
    /// 闭包执行期间持有锁；返回后锁自动释放。
    pub fn with_write<T>(&self, repo_path: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let lock = self.lock_for(repo_path);
        // 锁中毒（上一个持锁线程 panic）时恢复内部状态继续用：
        // 写队列本身没有需要保护的不变量，继续比 panic 更合适。
        let guard: MutexGuard<'_, ()> = match lock.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let result = f();
        drop(guard);
        result
    }

    fn lock_for(&self, repo_path: &str) -> Arc<Mutex<()>> {
        let mut map = match self.locks.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        map.entry(repo_path.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[test]
    fn same_repo_writes_are_serialized() {
        let queue = Arc::new(RepoWriteQueue::new());
        let concurrent = Arc::new(AtomicUsize::new(0));
        let max_seen = Arc::new(AtomicUsize::new(0));

        let handles: Vec<_> = (0..8)
            .map(|_| {
                let q = queue.clone();
                let c = concurrent.clone();
                let m = max_seen.clone();
                std::thread::spawn(move || {
                    q.with_write("/repo/same", || {
                        let now = c.fetch_add(1, Ordering::SeqCst) + 1;
                        m.fetch_max(now, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(5));
                        c.fetch_sub(1, Ordering::SeqCst);
                        Ok(())
                    })
                    .unwrap();
                })
            })
            .collect();

        for h in handles {
            h.join().unwrap();
        }

        assert_eq!(
            max_seen.load(Ordering::SeqCst),
            1,
            "同一仓库的写入不应并发"
        );
    }

    #[test]
    fn different_repos_can_run_concurrently() {
        let queue = Arc::new(RepoWriteQueue::new());
        let barrier = Arc::new(std::sync::Barrier::new(2));

        let handles: Vec<_> = ["/repo/a", "/repo/b"]
            .iter()
            .map(|path| {
                let q = queue.clone();
                let b = barrier.clone();
                let path = path.to_string();
                std::thread::spawn(move || {
                    q.with_write(&path, || {
                        // 若被串行化，这里会死等对方，测试超时失败。
                        b.wait();
                        Ok(())
                    })
                    .unwrap();
                })
            })
            .collect();

        for h in handles {
            h.join().unwrap();
        }
    }

    #[test]
    fn errors_propagate_and_release_lock() {
        let queue = RepoWriteQueue::new();
        let res: Result<()> = queue.with_write("/repo/x", || {
            Err(crate::error::GitError::EmptyPatch)
        });
        assert!(res.is_err());

        // 出错后锁必须已释放，能立刻再次获取。
        let ok = queue.with_write("/repo/x", || Ok(42)).unwrap();
        assert_eq!(ok, 42);
    }
}
