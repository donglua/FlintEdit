//! FlintEdit 业务内核：零 UI 依赖的 Git 与文本处理层。
//!
//! 设计边界：
//! - 不依赖 GPUI、Tauri 或任何 GUI 框架，可单独 `cargo test`。
//! - 通过封装系统 `git` 可执行文件实现 Git 操作，天然继承用户本机的
//!   SSH Agent、GPG 签名、Credential Helper、Git LFS 与各类 hook。
//! - 只做数据与算法，不做调度。所有 Git 调用默认阻塞，上层必须放到后台线程池。

pub mod ai;
pub mod ai_review;
pub mod archive;
pub mod binary;
pub mod error;
pub mod git;
pub mod image;
pub mod markdown;
pub mod os_junk;
pub mod search;
pub mod session;
#[cfg(feature = "symbols")]
pub mod symbols;
pub mod text;
pub mod watcher;
pub mod write_queue;

#[cfg(test)]
pub(crate) mod test_support;

pub use error::{GitError, Result};
pub use git::{
    align_file_diff,
    assign_lanes,
    build_merge_regions,
    build_partial_patch,
    // P1 起的内核增量：进阶 Git 操作与远端同步。
    detect_in_progress_op,
    inline_spans,
    literal_pathspec,
    parse_blame_porcelain,
    parse_log_output,
    parse_porcelain_v2_z,
    parse_stash_list,
    parse_unified_diff,
    resolve_git_program,
    select_by_file_lines,
    select_entire_file,
    select_entire_hunk,
    AlignedDiffRow,
    AlignedRowKind,
    AlignedSideCell,
    BlameLine,
    BranchEntry,
    BranchInfo,
    CommandOutcome,
    ConflictResolution,
    DiffHunk,
    DiffLine,
    DiffLineKind,
    FileDiff,
    FileStatusEntry,
    FileStatusKind,
    GitRepo,
    GraphEdge,
    GraphRow,
    HistoryPage,
    InProgressOp,
    InlineSpan,
    LineSelection,
    MergeFile,
    MergeRegion,
    MergeRegionKind,
    PatchDirection,
    PullStrategy,
    PushOptions,
    PushPreview,
    RawCommit,
    RemoteInfo,
    RepoStatus,
    ResetMode,
    RollbackOutcome,
    RollbackScope,
    RollbackTarget,
    StagedDiff,
    StashEntry,
    TagInfo,
};
pub use image::{is_image_path, probe_image, ImageFormat, ImageInfo};
pub use markdown::{is_markdown_path, parse_markdown, MdAlign, MdBlock, MdListItem, MdSpan};
pub use os_junk::{is_os_junk_name, is_os_junk_path};
pub use search::{
    apply_replacements, expand_replacement, CancelToken, ReplaceItem, ReplaceOutcome, SearchEngine,
    SearchMatch, SearchQuery, SearchResponse, DEFAULT_MAX_MATCHES,
};
pub use session::{SessionSnapshot, SessionStore, TabSnapshot, MAX_RECENT_FILES};
#[cfg(feature = "symbols")]
pub use symbols::{Lang, SymbolIndex, SymbolIndexStatus, SymbolLocation};
pub use text::encoding::{detect_encoding, DecodedText, EncodingChoice, LineEnding};
pub use watcher::{RepoWatcher, WatchEventBatch};
pub use write_queue::RepoWriteQueue;
