//! FlintEdit GPUI 桌面壳。
//!
//! `recursion_limit` 提到 512 的原因：`gpui_kit::actions!` 宏为每个 action
//! 展开一整套 `Action`/`boxed_clone`/`PartialEq`/`Debug` 实现，19 个 action
//! 在测试构建下会超过默认的 128 递归上限（只在 `cfg(test)` 里爆，
//! release 构建正常）。这不是代码质量问题，而是宏展开的固有深度。
#![recursion_limit = "512"]
//!
//! 模块依赖方向是单向的，从上到下逐层依赖，禁止反向引用：
//!
//! ```text
//! main.rs（入口：启动平台、装菜单、开窗）
//!    │
//!    ├── workbench/   （Dock 装配、文件树、变更、Quick Open、状态栏、底栏）
//!    ├── views/       （可勾选 Side-by-Side Diff）
//!    │        │
//!    │        ▼
//!    ├── state.rs     （RepoStore / TabStore / GitLogStore / UndoRing / 后台调度）
//!    │        │
//!    ▼        ▼
//! ui_kit/  platform/   （防腐层与平台差异；不依赖 workbench/views）
//!    │        │
//!    └────────┴──────► flint-core（纯 Rust 内核，零 UI 依赖）
//! ```
//!
//! 为什么先有 `lib.rs` 再有 `main.rs`：`cargo test -p flint-app` 只能测
//! 库目标。把逻辑放进 `lib.rs` 后，`state.rs` 的模糊匹配、变更树聚合、
//! 撤销环形栈这些纯逻辑就能在没有 GPUI 窗口的情况下单测——否则每跑一次测试
//! 都要先起一个真实窗口。

pub mod ai;
pub mod i18n;
pub mod platform;
pub mod startup_trace;
pub mod state;
// `symbols_host` 是符号索引（`flint_core::symbols`）在 app 侧的持有者：
// 惰性建索引 + 后台线程解析 + watcher 增量更新。放在 `state` 与 `workbench`
// 之间，因为它只依赖内核，不依赖任何视图。
pub mod symbols_host;
pub mod ui_kit;
pub mod views;
pub mod window_manager;
pub mod workbench;

pub use platform::menus::app_actions;
pub use state::{GitLogStore, RepoStore, TabStore, UndoRing};
pub use window_manager::WindowManager;
