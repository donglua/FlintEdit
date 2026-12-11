//! 零依赖启动阶段计时器（RFC-003 §3.1）。
//!
//! 存在理由：`scripts/bench_gpui.sh` 用 `osascript` 轮询「窗口是否存在」，
//! 那条路径每次都启动一个 AppleScript 解释器（实测 50–120 ms），只能当**保守
//! 上界**。要回答「625 ms 到底花在 Metal 初始化、主题安装还是 `Workbench::new`」，
//! 必须在应用内部打点。
//!
//! 三条设计约束：
//!
//! 1. **默认零开销**。`enabled` 只在 `FLINT_STARTUP_TRACE` 存在时为 true；
//!    关闭时 `mark()` 只做一次布尔判断，不格式化、不分配、不写 stderr。
//! 2. **不依赖任何 crate**。`Instant` 是 `std` 的，日志走 `eprintln!`。
//!    这样它不会进依赖树，也不会因为日志库版本变化影响测量口径。
//! 3. **可以被无窗口单测**。计时器本身是纯 std 结构，除了 `init` 读一次环境变量，
//!    其余逻辑都能在不启 GPUI 的情况下断言，见文件末尾的测试。
//!
//! ## 为什么有一个进程级单例
//!
//! 埋点跨四个模块（`main.rs` 负责 0–5，`Workbench::render` 负责首帧，
//! `state.rs::refresh_status` 负责业务数据就绪）。把 `StartupTrace` 从 `main`
//! 逐层传下去会污染每一层的签名，而它天生就是「整个进程一份」的东西。
//! 因此提供 [`trace()`] 单例，同时保留 [`StartupTrace::new`] 让单测用独立实例。
//!
//! 「已打过点」的闩锁用 `AtomicBool` 而不是 `Cell<bool>`：单例要放进
//! `OnceLock`，而 `static` 要求 `Sync`，`Cell` 不是。这是与 RFC 草案里
//! `Cell<bool>` 写法唯一的有意偏离，行为等价（仍然是「只打第一次」）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

/// 环境变量名。值为任意内容即启用；用 `var_os` 判断存在性，
/// 因此 `FLINT_STARTUP_TRACE=` 空值也算启用（便于 `env FLINT_STARTUP_TRACE= cmd`）。
pub const ENV_VAR: &str = "FLINT_STARTUP_TRACE";

/// 惰性化的总开关。
///
/// 默认走惰性路径（RFC-003 的目标行为）。设 `FLINT_EAGER_RESTORE=1` 可退回
/// RFC-003 之前的「一次性构造全部面板 / 全部 Tab」老路径。
///
/// 为什么保留这个开关而不是直接删掉老代码：A/B 压测需要一个**同一份代码、
/// 只差一个环境变量**的对照组。否则「冷启动从 X 降到 Y」里混进了代码版本
/// 差异，数字不可比。等 P0 门禁结论落定后可以删掉它。
pub const EAGER_ENV_VAR: &str = "FLINT_EAGER_RESTORE";

/// 七个标准观测点的阶段名。集中成常量是为了让「埋点名」与
/// `scripts/bench_gpui.sh` 的解析规则只有一处真相，不会在两边漂移。
pub mod stage {
    /// `main()` 首行，进程启动基准 `0 ms`。
    pub const MAIN_ENTER: &str = "main_enter";
    /// `application().run(|cx| ...)` 回调入口，含 Metal / NSApplication 冷启。
    pub const APP_RUN_ENTER: &str = "app_run_enter";
    /// `ui_kit::init(cx)` 返回后，含组件图层与 `theme::install`。
    pub const UI_KIT_INIT_DONE: &str = "ui_kit_init_done";
    /// `bind_keys(cx)` + `menus::install(cx)` 返回后。
    pub const KEYS_AND_MENUS_DONE: &str = "keys_and_menus_done";
    /// NSWindow 创建 + `Workbench::new` 构造完成（窗口尚未出图）。
    pub const WINDOW_OPENED: &str = "window_opened";
    /// `Workbench::render` 首次返回前——**真实首帧可交互指标（主门禁）**。
    pub const FIRST_RENDER_DONE: &str = "first_render_done";
    /// 首轮 `git status` 回填 `ChangesPanel`，业务数据首屏就绪。
    pub const INITIAL_STATUS_READY: &str = "initial_status_ready";

    /// 全部阶段名，按发生顺序。测试与脚本解析共用。
    pub const ALL: [&str; 7] = [
        MAIN_ENTER,
        APP_RUN_ENTER,
        UI_KIT_INIT_DONE,
        KEYS_AND_MENUS_DONE,
        WINDOW_OPENED,
        FIRST_RENDER_DONE,
        INITIAL_STATUS_READY,
    ];
}

/// 启动阶段计时器。
pub struct StartupTrace {
    enabled: bool,
    t0: Instant,
    first_render_logged: AtomicBool,
    initial_status_logged: AtomicBool,
}

impl StartupTrace {
    /// 显式构造。`enabled = false` 是生产默认路径的等价物，`true` 用于测试。
    ///
    /// 单测不能改环境变量（进程级，且并行测试会互相干扰），因此必须能
    /// 绕过环境变量直接指定开关。
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            t0: Instant::now(),
            first_render_logged: AtomicBool::new(false),
            initial_status_logged: AtomicBool::new(false),
        }
    }

    /// 按环境变量构造。仅供 [`trace()`] 冷启动时用一次。
    fn from_env() -> Self {
        let enabled = std::env::var_os(ENV_VAR).is_some();
        // `t0` 取此刻：`from_env` 由 `main` 首行的 `init()` 调用，
        // 已经含了一小段运行时引导（动态链接、dyld 重定位）在计时之外，
        // 这是 `Instant` 能拿到的最早时刻，测量口径里如实说明。
        Self::new(enabled)
    }

    /// 是否启用。调用方据此决定是否要构造昂贵的日志参数。
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// 打一个阶段点。相对 `t0` 的毫秒数。
    ///
    /// 关闭时立即返回，不做任何格式化——这是「默认编译与运行期零额外 I/O」
    /// 那条 Non-Goal 的落点。
    pub fn mark(&self, stage: &'static str) {
        if !self.enabled {
            return;
        }
        self.print(stage, self.t0.elapsed().as_millis());
    }

    /// 打点并附加一段说明（例如惰性化之后 `constructed_panels=6`）。
    ///
    /// 说明由调用方按需构造：`describe` 只在启用时才被调用，
    /// 因此关闭时连闭包都不会执行。
    pub fn mark_with(&self, stage: &'static str, describe: impl FnOnce() -> String) {
        if !self.enabled {
            return;
        }
        let suffix = describe();
        let ms = self.t0.elapsed().as_millis();
        if suffix.is_empty() {
            self.print(stage, ms);
        } else {
            eprintln!("[startup] {stage:<24} {ms:>4} ms  {suffix}");
        }
    }

    /// 只在首次调用时打 `first_render_done`。
    ///
    /// `Render::render` 每帧都会被调用，若不加这个闩锁，日志会在窗口存活期间
    /// 无限增长，且第一帧之后的数字对门禁毫无意义。
    pub fn mark_first_render_once(&self) {
        if self.enabled && !self.first_render_logged.swap(true, Ordering::Relaxed) {
            self.print(stage::FIRST_RENDER_DONE, self.t0.elapsed().as_millis());
        }
    }

    /// 只在首轮 `git status` 回填时打 `initial_status_ready`。
    ///
    /// 与首帧同理：后续每次写后刷新都会走到同一个回调，重复打点只会淹没日志。
    pub fn mark_initial_status_once(&self) {
        if self.enabled && !self.initial_status_logged.swap(true, Ordering::Relaxed) {
            self.print(stage::INITIAL_STATUS_READY, self.t0.elapsed().as_millis());
        }
    }

    /// 已过毫秒数（供调用方在自己的日志里复用同一基准）。
    pub fn elapsed_ms(&self) -> u128 {
        self.t0.elapsed().as_millis()
    }

    /// 统一的输出格式。脚本按 `[startup] <stage> <ms> ms` 解析，
    /// 因此 `stage` 左对齐到固定宽度、数字右对齐；解析用正则不依赖空白数量。
    fn print(&self, stage: &'static str, ms: u128) {
        eprintln!("[startup] {stage:<24} {ms:>4} ms");
    }
}

impl Default for StartupTrace {
    fn default() -> Self {
        Self::new(false)
    }
}

/// 进程级单例。
static GLOBAL: OnceLock<StartupTrace> = OnceLock::new();

/// 初始化单例并返回它。**必须在 `main` 首行调用**。
///
/// 幂等：重复调用返回同一个实例，不会重置 `t0`。
pub fn init() -> &'static StartupTrace {
    GLOBAL.get_or_init(StartupTrace::from_env)
}

/// 取单例；未显式 `init()` 时懒初始化（等价于「没有 `main_enter` 基准」）。
pub fn trace() -> &'static StartupTrace {
    GLOBAL.get_or_init(StartupTrace::from_env)
}

/// 打一个阶段点（单例的语法糖）。
pub fn mark(stage: &'static str) {
    trace().mark(stage);
}

/// 打点并附加说明（单例的语法糖）。
pub fn mark_with(stage: &'static str, describe: impl FnOnce() -> String) {
    trace().mark_with(stage, describe);
}

/// 是否应走老的非惰性路径（`FLINT_EAGER_RESTORE=1`）。
pub fn eager_restore_from_env() -> bool {
    std::env::var_os(EAGER_ENV_VAR).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_trace_does_nothing_and_flags_nothing() {
        let trace = StartupTrace::new(false);
        assert!(!trace.enabled());
        trace.mark(stage::MAIN_ENTER);
        trace.mark_first_render_once();
        trace.mark_initial_status_once();
        // 关闭时闩锁不应被置位——否则把它当「首帧是否已发生」用会出错。
        assert!(!trace.first_render_logged.load(Ordering::Relaxed));
        assert!(!trace.initial_status_logged.load(Ordering::Relaxed));
    }

    #[test]
    fn first_render_marks_only_once() {
        let trace = StartupTrace::new(true);
        trace.mark_first_render_once();
        assert!(trace.first_render_logged.load(Ordering::Relaxed));
        // 第二次调用必须被闩锁挡住（否则每帧都会打一条）。
        trace.mark_first_render_once();
        assert!(trace.first_render_logged.load(Ordering::Relaxed));
    }

    #[test]
    fn initial_status_marks_only_once() {
        let trace = StartupTrace::new(true);
        trace.mark_initial_status_once();
        assert!(trace.initial_status_logged.load(Ordering::Relaxed));
        trace.mark_initial_status_once();
        // 首帧与状态就绪是两个独立闩锁，互不影响。
        assert!(!trace.first_render_logged.load(Ordering::Relaxed));
    }

    #[test]
    fn elapsed_is_monotonic_across_marks() {
        // 只验证「计时器在走」：两次读数的差必须非负。
        // 不能断言具体毫秒数——那会让测试在慢机器上偶发失败。
        let trace = StartupTrace::new(true);
        let a = trace.elapsed_ms();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let b = trace.elapsed_ms();
        assert!(b >= a, "已过时间必须单调不减");
    }

    #[test]
    fn stage_names_are_unique_and_ordered() {
        // 脚本按名字解析，重名会让两个阶段互相覆盖。
        let mut seen = std::collections::HashSet::new();
        for name in stage::ALL {
            assert!(seen.insert(name), "阶段名重复: {name}");
        }
        assert_eq!(stage::ALL.len(), 7, "RFC-003 §3.1 定义了 7 个观测点");
        assert_eq!(stage::ALL[0], stage::MAIN_ENTER);
        assert_eq!(stage::ALL[5], stage::FIRST_RENDER_DONE);
        assert_eq!(stage::ALL[6], stage::INITIAL_STATUS_READY);
    }

    /// 埋点名必须能让 `awk` / `grep` / `sed` 直接按列切分：
    /// 不含空格、不含冒号、全小写。脚本不引 jq 也能解析。
    #[test]
    fn stage_names_are_shell_parseable() {
        for name in stage::ALL {
            assert!(
                name.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
                "阶段名只能用 [a-z_]: {name}"
            );
        }
    }

    /// 单例必须幂等：重复 `init()` 不能重置 `t0`，
    /// 否则后一个调用点会让先前的阶段点全部「变新」。
    #[test]
    fn global_init_is_idempotent() {
        let a = init();
        let b = init();
        assert!(std::ptr::eq(a, b), "init 必须返回同一个实例");
        assert!(std::ptr::eq(a, trace()), "trace() 与 init() 必须是同一实例");
    }
}
