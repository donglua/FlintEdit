//! FlintEdit GPUI 桌面壳入口。
//!
//! 启动顺序（顺序错了会静默出问题，逐条注释原因）：
//!
//! 1. `application()` 打开平台后端。必须最先，后面所有东西都依赖它。
//! 2. `.with_assets(..)` 装图标资源。漏了这一步组件图标会渲染成空白方块。
//! 3. `ui_kit::init(cx)` 初始化组件图层 + 装 Darcula 主题。
//!    `theme::install` 内部先切 Dark 模式再覆写颜色——顺序反了颜色会被模式覆盖。
//! 4. `bind_keys()` 注册快捷键。必须在开窗前，否则第一批按键没绑定。
//! 5. 装原生菜单栏（仅 macOS）。
//! 6. 开窗并装配 `Workbench`。
//!
//! 退出路径：不弹确认框。窗口关闭与 `QuitApp` 都先同步刷盘
//!（草稿 → 会话快照 → 窗口几何），失败只记日志，绝不阻塞退出。

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use flint_app::platform::menus::{self, app_actions::*};
use flint_app::startup_trace::{self, stage};
use flint_app::state::RepoStore;
use flint_app::ui_kit::prelude::*;
use flint_app::ui_kit::{self, app_data_dir};
use flint_app::window_manager::{WindowEntry, WindowManager};
use flint_app::workbench::{Workbench, WorkbenchEvent};
use flint_core::session::{SessionStore, WindowBoundsSnapshot};
use flint_core::RepoWriteQueue;

/// 应用标识。
///
/// 三处必须逐字一致，否则 Wayland 下任务栏图标与窗口分组会失效：
/// 1. 这里的 `WindowOptions.app_id`；
/// 2. `packaging/linux/io.github.donglua.flintedit.desktop` 的**文件名**；
/// 3. 同一 `.desktop` 文件里的 `StartupWMClass`。
///
/// 取值同时是 macOS 的 Bundle ID（`CFBundleIdentifier`）：仓库里目前
/// 还没有 `packaging/macos/Info.plist`，将来加 macOS 打包时必须用同一值，
/// 不要另起一个。2026-12-11 用户决定：`io.github.donglua.flintedit`，
/// 替代 RFC-001 示例的 `com.donglua.flintedit`。
const APP_ID: &str = "io.github.donglua.flintedit";

/// 应用级共享运行时：多窗口注册表 + 共享写队列 + 会话存储。
struct AppRuntime {
    session_store: Arc<SessionStore>,
    write_queue: Arc<RepoWriteQueue>,
    wm: RefCell<WindowManager>,
    workbenches: RefCell<HashMap<String, Entity<Workbench>>>,
}

impl AppRuntime {
    fn flush_all(&self, cx: &App) {
        let mgr = self.wm.borrow();
        for wb in self.workbenches.borrow().values() {
            let failures = wb.read(cx).flush_session(&self.session_store, cx);
            for f in failures {
                eprintln!("[FlintEdit 退出刷盘] {f}");
            }
        }
        if let Err(err) = mgr.save_geometry() {
            eprintln!("[FlintEdit 窗口几何落盘失败] {err}");
        }
    }
}

fn main() {
    // 启动计时器必须是第一条语句：后面每个 `mark` 都是相对这里的偏移。
    // 未设 `FLINT_STARTUP_TRACE` 时全部 `mark` 都是空操作（见 startup_trace）。
    startup_trace::init();
    startup_trace::mark(stage::MAIN_ENTER);

    gpui_kit::application()
        .with_assets(AppAssets)
        .run(|cx| {
            startup_trace::mark(stage::APP_RUN_ENTER);

            ui_kit::init(cx);
            startup_trace::mark(stage::UI_KIT_INIT_DONE);

            bind_keys(cx);
            menus::install(cx);
            startup_trace::mark(stage::KEYS_AND_MENUS_DONE);

            // 会话存储与跨窗口共享的写队列：整进程各一份。
            // 写队列必须是全局单例——每个窗口各建一份的话，
            // 两个窗口写同一仓库时仍会撞 `.index.lock`。
            let session_store = Arc::new(SessionStore::new(app_data_dir()));
            let write_queue = Arc::new(RepoWriteQueue::new());
            let wm = WindowManager::new().with_store((*session_store).clone());

            let runtime = Rc::new(AppRuntime {
                session_store,
                write_queue,
                wm: RefCell::new(wm),
                workbenches: RefCell::new(HashMap::new()),
            });

            // macOS Dock / 系统 Quit 路径兜底：退出前同步刷盘全部窗口。
            let rt_quit = runtime.clone();
            cx.on_app_quit(move |cx| {
                rt_quit.flush_all(cx);
                async {}
            })
            .detach();

            // 命令行首个参数当作仓库路径；没有就从 cwd 推断。
            let repo_path = std::env::args()
                .nth(1)
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| ".".into()));

            open_repo_window(repo_path, runtime, cx);
        });
}

/// 打开一个仓库窗口。若该仓库已有窗口，直接激活已有窗口而不重复创建。
fn open_repo_window(repo_path: PathBuf, runtime: Rc<AppRuntime>, cx: &mut App) {
    let store = match RepoStore::open(&repo_path, runtime.write_queue.clone()) {
        Ok(store) => store,
        Err(err) => {
            // 打不开仓库不是致命错误：仍然开一个空窗口让用户去选别的目录。
            // 决策 #50：不要只 eprintln 然后开个空窗口。把路径带进空状态，
            // 让用户能一键初始化成 Git 仓库。
            eprintln!("无法打开仓库 {}：{err}", repo_path.display());
            open_empty_window_for(Some(repo_path), runtime, cx);
            return;
        }
    };

    let repo_root = store.root().map(|p| p.to_path_buf()).unwrap_or(repo_path);
    let key = WindowManager::key_for(&repo_root);

    // 重复打开同一仓库：直接激活已有窗口。
    if let Some(handle) = runtime
        .wm
        .borrow()
        .existing(&repo_root)
        .and_then(|e| e.handle)
    {
        if handle.update(cx, |_, window, _| window.activate_window()).is_ok() {
            return;
        }
        // 句柄已失效，清理后重开。
        runtime.wm.borrow_mut().unregister(&repo_root);
        runtime.workbenches.borrow_mut().remove(&key);
    }

    // 恢复上次会话：几何优先，其次 Tab。
    let saved = runtime.wm.borrow_mut().load_geometry();
    let geometry = saved
        .windows
        .iter()
        .find(|w| w.repo_path == key || w.repo_path == repo_root.to_string_lossy())
        .cloned();
    let restore = flint_app::window_manager::restore_session(
        &runtime.session_store,
        &repo_root,
        &repo_root.to_string_lossy(),
    );

    let bounds = geometry.map(|g| Bounds {
        origin: point(px(g.x), px(g.y)),
        size: size(px(g.width), px(g.height)),
    });

    let options = WindowOptions {
        window_bounds: bounds.map(WindowBounds::Windowed),
        titlebar: Some(TitlebarOptions {
            title: Some(SharedString::from("FlintEdit")),
            ..Default::default()
        }),
        // Wayland 合成器靠 `app_id` 关联应用图标与任务栏分组；缺失时任务栏
        // 只显示占位图标。必须与 `packaging/linux/io.github.donglua.flintedit.desktop`
        // 的文件名严格一致，否则匹配不上。macOS 忽略该字段。
        app_id: Some(APP_ID.to_string()),
        ..Default::default()
    };

    let rt_for_win = runtime.clone();
    let root_for_win = repo_root.clone();
    let key_for_win = key.clone();

    gpui_kit::open_window(options, cx, move |window, cx| {
        let session_store = rt_for_win.session_store.clone();
        let view = cx.new(|cx| {
            let mut wb = Workbench::new(window, cx);
            wb.attach_repo(store, session_store, window, cx);
            wb
        });

        if let Some(snapshot) = restore {
            view.update(cx, |wb, cx| {
                wb.restore_tabs(snapshot, window, cx);
            });
        }

        // 记录真实窗口句柄与当前几何。
        let actual_bounds = window.bounds();
        let snapshot_bounds = WindowBoundsSnapshot {
            repo_path: key_for_win.clone(),
            x: f32::from(actual_bounds.origin.x),
            y: f32::from(actual_bounds.origin.y),
            width: f32::from(actual_bounds.size.width),
            height: f32::from(actual_bounds.size.height),
        };
        {
            let mut mgr = rt_for_win.wm.borrow_mut();
            mgr.register(WindowEntry {
                repo_root: root_for_win.clone(),
                handle: Some(window.window_handle()),
                bounds: snapshot_bounds,
            });
            let _ = mgr.save_geometry();
        }
        rt_for_win
            .workbenches
            .borrow_mut()
            .insert(key_for_win.clone(), view.clone());

        // 拦截窗口关闭：无弹窗直接同步刷盘并更新几何。
        let rt_close = rt_for_win.clone();
        let root_close = root_for_win.clone();
        let key_close = key_for_win.clone();
        let view_close = view.clone();
        window.on_window_should_close(cx, move |window, cx| {
            let b = window.bounds();
            let wb_bounds = WindowBoundsSnapshot {
                repo_path: key_close.clone(),
                x: f32::from(b.origin.x),
                y: f32::from(b.origin.y),
                width: f32::from(b.size.width),
                height: f32::from(b.size.height),
            };
            let failures = view_close
                .read(cx)
                .flush_session(&rt_close.session_store, cx);
            for f in failures {
                eprintln!("[FlintEdit 关窗刷盘] {f}");
            }
            {
                let mut mgr = rt_close.wm.borrow_mut();
                mgr.update_bounds(&root_close, wb_bounds);
                let _ = mgr.save_geometry();
                mgr.unregister(&root_close);
            }
            rt_close.workbenches.borrow_mut().remove(&key_close);
            true
        });

        // 订阅工作台全局事件（打开新仓库 / 退出应用）。
        let rt_ev = rt_for_win.clone();
        window
            .subscribe(&view, cx, move |_, event: &WorkbenchEvent, _window, cx| {
                match event {
                    WorkbenchEvent::OpenRepo(path) => {
                        open_repo_window(path.clone(), rt_ev.clone(), cx);
                    }
                    WorkbenchEvent::InitRepo(path) => {
                        init_repo_then_open(path.clone(), rt_ev.clone(), cx);
                    }
                    WorkbenchEvent::QuitApp => {
                        rt_ev.flush_all(cx);
                        cx.quit();
                    }
                }
            })
            .detach();

        // `window_opened`：NSWindow 创建 + `Workbench::new` + `attach_repo`
        // + Tab 恢复全部完成的时刻。
        //
        // 口径说明（与 RFC 草案的措辞有意不同）：`gpui_kit::open_window`
        // 内部是 `cx.spawn` + `open_window_sync`，**构建闭包在后续 tick 上
        // 才执行**，因此把打点放在 `open_window` 返回之后会读到 0ms。
        // 这里的时刻才是「窗口与控制树真正建好」的时间点。
        startup_trace::mark_with(stage::WINDOW_OPENED, || {
            // 把「这一帧到底构造了多少东西」写进日志：冷启动优化的成效
            // 若只报一个总毫秒数，读者无法判断它是真删减还是机器抖动。
            let (lazy_panels, materialized, lazy_tabs) = view.read(cx).startup_counts(cx);
            format!(
                "lazy_panels={lazy_panels} materialized_tabs={materialized} lazy_tabs={lazy_tabs}"
            )
        });
        view
    })
    .detach_and_log_err(cx);
}

/// 空窗口，并可带上「这个目录还不是 Git 仓库」的路径以显示初始化按钮。
///
/// 决策 #50：原行为是 `eprintln!` 后开一个完全空白的窗口，用户无从下手。
fn open_empty_window_for(
    pending_init_root: Option<PathBuf>,
    runtime: Rc<AppRuntime>,
    cx: &mut App,
) {
    // 空窗口同样要带 `app_id`：否则从「未打开仓库」状态启动时，
    // Wayland 下这个窗口就没有应用身份，任务栏图标与分组都会丢。
    let options = WindowOptions {
        app_id: Some(APP_ID.to_string()),
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, move |window, cx| {
        let view = cx.new(|cx| {
            let mut wb = Workbench::new(window, cx);
            wb.pending_init_root = pending_init_root.clone();
            wb
        });
        let rt_ev = runtime.clone();
        window
            .subscribe(&view, cx, move |_, event: &WorkbenchEvent, _window, cx| {
                match event {
                    WorkbenchEvent::OpenRepo(path) => {
                        open_repo_window(path.clone(), rt_ev.clone(), cx);
                    }
                    WorkbenchEvent::InitRepo(path) => {
                        init_repo_then_open(path.clone(), rt_ev.clone(), cx);
                    }
                    WorkbenchEvent::QuitApp => {
                        rt_ev.flush_all(cx);
                        cx.quit();
                    }
                }
            })
            .detach();
        startup_trace::mark(stage::WINDOW_OPENED);
        view
    })
    .detach_and_log_err(cx);
}

/// 在非 Git 目录上初始化仓库，成功后打开它。
///
/// `git init` 是同步子进程（毫秒级），但仍放到后台执行：在 Finder 启动、
/// 磁盘正忙或目录在网络盘上时它可能明显变慢，而这条路径发生在 UI 线程。
fn init_repo_then_open(dir: PathBuf, runtime: Rc<AppRuntime>, cx: &mut App) {
    let dir_for_err = dir.clone();
    cx.spawn(async move |cx| {
        let init_dir = dir.clone();
        let res = cx
            .background_executor()
            .spawn(async move { flint_core::GitRepo::init_repo(&init_dir) })
            .await;
        match res {
            Ok(_) => {
                // 初始化成功：关掉当前空窗口，按正常仓库打开。
                // 用 `open_repo_window` 而不是就地复用当前 `Workbench`：
                // `RepoStore` 需要从头构建（写队列、watcher、会话都要重来），
                // 复用空 store 会漏掉那些初始化步骤。
                cx.update(|cx| open_repo_window(dir, runtime, cx));
            }
            Err(e) => {
                eprintln!("初始化仓库失败 {}：{e}", dir_for_err.display());
            }
        }
    })
    .detach();
}

/// 注册全部快捷键。
///
/// **不能写 `secondary-`**：`KeyBinding::new` 内部走 `Keystroke::parse`，
/// 那条路径没有 OS 上下文，遇到 `secondary` 直接返回 `InvalidKeystrokeError`
/// 并在 `unwrap` 处 panic（实测启动即崩）。只有 `KeyBinding::load` /
/// `Keystroke::parse_with_os` 才能解析 `secondary`。
///
/// 因此这里按平台展开成具体修饰键：macOS 用 `cmd-`，其它平台用 `ctrl-`。
/// 两份表内容一致，只有前缀不同。
fn bind_keys(cx: &mut App) {
    use gpui_kit::KeyBinding;

    // 主修饰键写法。macOS 的 GPUI 把 Cmd 映射为 `platform` 修饰位。
    const M: &str = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
    const MS: &str = if cfg!(target_os = "macos") { "cmd-shift" } else { "ctrl-shift" };
    // Fetch 让位给 Find in Files 后的新前缀（决策 #6 / §9）。
    //
    // 与 M / MS 一样按平台展开而不是写死 `cmd-`：非 macOS 上主修饰键是
    // ctrl，写死会让那条绑定在别的平台上永远不触发。
    const FETCH_MOD: &str = if cfg!(target_os = "macos") {
        "cmd-shift-alt"
    } else {
        "ctrl-shift-alt"
    };

    // `KeyBinding::new` 要 `&'static str`，而拼接必然产生临时 String。
    // 用 `Box::leak` 把拼接结果升为 `'static`：绑定只在启动时建一次，
    // 泄漏的是十几个几十字节的字符串，进程生命周期内常驻，代价可忽略。
    fn k(prefix: &str, key: &str) -> &'static str {
        Box::leak(format!("{prefix}-{key}").into_boxed_str())
    }

    cx.bind_keys([
        // 打开 / 文件
        KeyBinding::new(k(M, "p"), QuickOpen, None),
        KeyBinding::new(k(M, "o"), OpenRepo, None),
        KeyBinding::new(k(M, "s"), SaveFile, None),
        KeyBinding::new(k(M, "w"), CloseTab, None),
        // Git
        KeyBinding::new(k(M, "r"), RefreshStatus, None),
        KeyBinding::new(k(M, "enter"), Commit, None),
        // ---- P1（RFC-004）键位调整，见 decisions 文档 §9 ----
        //
        // `Cmd+Shift+P` 由「直接推送」改为「打开推送弹窗」：用户需要先看到
        // ahead/behind 与待推提交再决定推不推。弹窗里按回车即完成同样的推送。
        KeyBinding::new(k(MS, "p"), OpenPushDialog, None),
        KeyBinding::new(k(MS, "l"), Pull, None),
        // `Cmd+Shift+F` 留给 Step 3 的 Find in Files；Fetch 让到
        // `Cmd+Shift+Alt+F`。
        //
        // 平台前缀不能直接写死 `cmd-shift-alt`：非 macOS 上主修饰键是 ctrl，
        // 因此按平台拼一份。
        KeyBinding::new(k(FETCH_MOD, "f"), Fetch, None),
        KeyBinding::new(k(M, "z"), UndoDiscard, None),
        // 视图
        KeyBinding::new(k(MS, "d"), ToggleDiffMode, None),
        KeyBinding::new(k(M, "j"), ToggleBottomBar, None),
        // ---- NavRail（Phase 2，RFC-001 §4.3）----
        //
        // Files ⌘1、Changes ⌘0、Stash ⌘2 在顶部，Git Log ⌘9 与 Settings ⌘,
        // 在底部。非 Git 模式下 Changes / Stash / Git Log 的处理入口会先
        // 判模式再决定是否切面板（见 `select_nav_item`），键位本身不摘。
        KeyBinding::new(k(M, "1"), ShowFilesPanel, None),
        KeyBinding::new(k(M, "0"), ShowChangesPanel, None),
        KeyBinding::new(k(M, "2"), ShowStashPanel, None),
        KeyBinding::new(k(M, "9"), ShowGitLog, None),
        KeyBinding::new(k(M, ","), OpenSettings, None),
        KeyBinding::new(k(MS, "g"), OpenGitGraph, None),
        KeyBinding::new(k(MS, "h"), OpenFileHistory, None),
        // 分支弹窗抢 `Cmd+B`，ToggleBlame 让到 `Cmd+Shift+B`（原本就是后者，
        // 因此这里只需新增 `Cmd+B`）。
        KeyBinding::new(k(M, "b"), OpenBranchPopover, None),
        KeyBinding::new(k(MS, "b"), ToggleBlame, None),
        KeyBinding::new(k(MS, "s"), ToggleStashPanel, None),
        // 退出
        KeyBinding::new(k(M, "q"), QuitApp, None),
        // Diff 导航：F7 / Shift+F7 无修饰键，两平台一致。
        KeyBinding::new("f7", NextHunk, None),
        KeyBinding::new("shift-f7", PrevHunk, None),
        // ---- 搜索与导航（决策 §9）----
        //
        // `Cmd+Shift+F` 从 `Fetch` 手里接管（决策 #6）；`Fetch` 已让位到
        // `FETCH_MOD`（`Cmd+Shift+Alt+F`），因此这里不再冲突。
        KeyBinding::new(k(MS, "f"), FindInFiles, None),
        KeyBinding::new(k(M, "e"), RecentFiles, None),
        // F12 无修饰键，两平台一致。
        KeyBinding::new("f12", GotoDefinition, None),
        // ---- Hunk 快捷（决策 §9）----
        //
        // `alt-enter` 与 `shift-alt-backspace` 都不含平台主修饰键，
        // 两个平台写法相同。
        KeyBinding::new("alt-enter", ToggleStageHunk, None),
        KeyBinding::new("shift-alt-backspace", RollbackHunk, None),
    ]);
}

// 退出刷盘逻辑已接入 `AppRuntime::flush_all`、`window.on_window_should_close`
// 与 `cx.on_app_quit`。
