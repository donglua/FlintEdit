use thiserror::Error;

/// 统一的 Git 内核错误类型。
///
/// 设计约束：本 crate 不引入 UI、异步运行时或 HTTP 依赖，因此错误只覆盖
/// 「子进程失败」「输出无法解码」「选中行没有任何可合成变更」三类可预期情况。
#[derive(Debug, Error)]
pub enum GitError {
    #[error("failed to execute git command: {0}")]
    Io(#[from] std::io::Error),

    /// 保留 git 的原始 stderr 与退出码，供上层「Git 命令日志面板」原样回显。
    /// pre-commit hook、SSH 认证、merge 冲突等失败信息都在这里。
    #[error("git command failed (code {code:?}): {stderr}")]
    CommandFailed { code: Option<i32>, stderr: String },

    #[error("invalid utf-8 output from git: {0}")]
    InvalidUtf8(#[from] std::string::FromUtf8Error),

    #[error("no selectable changes found in requested lines")]
    EmptyPatch,

    /// 请求了当前实现不支持的能力。
    ///
    /// 必须显式报错而不是静默忽略——静默忽略会让用户以为请求已生效，
    /// 实际拿到的是降级结果，这种「看起来成功了但结果是错的」
    /// 比直接失败危险得多。
    #[error("unsupported request: {what}")]
    Unsupported { what: String },

    /// 搜索模式本身不合法（如正则语法错误）。与 `Unsupported` 分开：
    /// 这是用户输入问题，UI 应原样展示原因而不是当成功能缺失。
    #[error("invalid search pattern: {message}")]
    InvalidSearchPattern { message: String },

    /// 子进程在超时时间内没有退出，已被强制终止。
    ///
    /// 为什么必须是「错误」而不是 `CommandOutcome { success: false }`：
    /// 超时意味着命令状态未知（可能仍在写 index / 仍占着网络连接），
    /// 调用方必须能区分「命令执行完并失败」与「命令根本没执行完」。
    /// 写队列依赖这一点感知挂死：`push`/`fetch` 因鉴权卡住时，
    /// 只有 `Err` 才能让排他区正常退出释放锁，否则整条队列永久阻塞。
    ///
    /// `stderr` 保留超时前已捕获的部分输出：远端给出半截提示
    ///（例如 `Could not resolve host`）时，底部日志面板要能原样回显。
    #[error("git command timed out after {timeout_ms}ms: {command}")]
    Timeout {
        /// 触发超时的命令描述，例如 `git push`。
        command: String,
        /// 实际生效的超时毫秒数，便于用户判断是本地卡死还是远端太慢。
        timeout_ms: u64,
        /// 超时前已捕获的 stderr（可能为空）。
        stderr: String,
    },
}

pub type Result<T> = std::result::Result<T, GitError>;
