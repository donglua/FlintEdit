// Donglu Huang (donglua)
//! FlintEdit GPUI 桌面壳入口。
//!
//! 启动顺序（顺序错了会静默出问题，逐条注释原因）：
//!
//! 1. `application()` 打开平台后端。必须最先，后面所有东西都依赖它。
//! 2. `.with_assets(..)` 装图标资源。漏了这一步组件图标会渲染成空白方块。
//! 3. `ui_kit::init(cx)` 初始化组件图层 + 装 Darcula 主题。
//!    `theme::install` 内部先切 Dark 模式再覆写颜色——顺序反了颜色会被模式覆盖。
//! 4. `bind_keys()` 注册快捷键。必须在开窗前，否则第一批按键没绑定。
//! 5. 开窗并装配 `Workbench`。
//! 6. 装原生菜单栏（仅 macOS）。菜单不参与首帧渲染，安装任务排在
//!    建窗任务之后，不占首帧路径；菜单等价键在安装完成前由
//!    `bind_keys` 的全局绑定兜底。
//!
//! 退出路径：不弹确认框。窗口关闭与 `QuitApp` 都先同步刷盘
//!（草稿 → 会话快照 → 窗口几何），失败只记日志，绝不阻塞退出。
//! 单独关窗把该仓库移出重启恢复列表；退出应用则先保存全部窗口，
//! 退出过程中的关窗不再改写恢复列表（见 `WindowManager::close_window`）。
//! 无参数启动按 `windows.json` 恢复上次的仓库窗口（几何、Tab、
//! 展开目录与左栏面板随会话恢复），列表为空或全部失效时开 cwd。

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{mpsc, Arc, Mutex};

use flint_app::platform::menus::{self, app_actions::*};
use flint_app::startup_trace::{self, stage};
use flint_app::state::RepoStore;
use flint_app::ui_kit::prelude::*;
use flint_app::ui_kit::{self, app_data_dir};
use flint_app::window_manager::{WindowEntry, WindowManager};
use flint_app::workbench::{AppSettings, Workbench, WorkbenchEvent, WorkspaceMode};
use flint_core::session::{SessionSnapshot, SessionStore, WindowBoundsSnapshot, WindowsSnapshot};
use flint_core::RepoWriteQueue;

/// 应用标识。
///
/// 三处必须逐字一致，否则 Wayland 下任务栏图标与窗口分组会失效：
/// 1. 这里的 `WindowOptions.app_id`；
/// 2. `packaging/linux/io.github.donglua.flintedit.desktop` 的**文件名**；
/// 3. 同一 `.desktop` 文件里的 `StartupWMClass`。
///
/// 取值同时是 macOS 的 Bundle ID（`CFBundleIdentifier`）：
/// `packaging/macos/Info.plist` 已用同一值，不要另起一个。
/// app_id 于 2026-12-11 定为 `io.github.donglua.flintedit`，
/// 替代 RFC-001 示例的 `com.donglua.flintedit`。
const APP_ID: &str = "io.github.donglua.flintedit";

/// 全部窗口共用的 `WindowOptions`：标题 + app_id + 平台标题栏形态。
///
/// macOS 走 Overlay Titlebar：系统标题栏透明，红绿灯融入应用自绘的
/// 40px 顶部栏（`workbench::dock`），标题栏与工具栏合一。红绿灯
/// 位置按顶部栏高度对齐：macOS Big Sur+ 按钮直径为 12px，纵向居中于
/// 40px 栏（y = (40 - 12) / 2 = 14），左侧留白 12px 与栏内边距一致；
/// 顶部栏左侧为红绿灯预留 78px（12 + 3*14 + 2*8 间距 + 8 间隔），
/// 全屏时红绿灯隐藏、预留收回。拖拽由顶部栏自绘区承担
/// （`app_owns_titlebar_drag`），双击走系统标题栏双击语义
/// （缩放/最小化跟随系统设置）。
///
/// Linux 保持原生标题栏与现有顶部栏形态。
/// 毛玻璃默认开（设置可关）：窗口背景 Blurred，chrome 区域
/// 半透明透出模糊，编辑区保持不透明；平台不支持模糊时
/// GPUI 回退不透明，不崩溃、不黑边。
fn window_options(title: Option<SharedString>) -> WindowOptions {
    #[cfg(target_os = "macos")]
    let titlebar = Some(TitlebarOptions {
        title,
        appears_transparent: true,
        traffic_light_position: Some(point(px(12.), px(14.))),
    });
    #[cfg(not(target_os = "macos"))]
    let titlebar = Some(TitlebarOptions {
        title,
        ..Default::default()
    });
    WindowOptions {
        titlebar,
        window_background: if flint_app::ui_kit::theme::glass_enabled() {
            WindowBackgroundAppearance::Blurred
        } else {
            WindowBackgroundAppearance::Opaque
        },
        // Wayland 合成器靠 `app_id` 关联应用图标与任务栏分组；缺失时任务栏
        // 只显示占位图标。必须与 `packaging/linux/io.github.donglua.flintedit.desktop`
        // 的文件名严格一致，否则匹配不上。macOS 忽略该字段。
        app_id: Some(APP_ID.to_string()),
        window_min_size: Some(size(
            px(flint_app::window_manager::MIN_WINDOW_WIDTH),
            px(flint_app::window_manager::MIN_WINDOW_HEIGHT),
        )),
        #[cfg(target_os = "macos")]
        app_owns_titlebar_drag: true,
        ..Default::default()
    }
}

/// 应用级共享运行时：多窗口注册表 + 共享写队列 + 会话存储。
struct AppRuntime {
    session_store: Arc<SessionStore>,
    write_queue: Arc<RepoWriteQueue>,
    wm: RefCell<WindowManager>,
    workbenches: RefCell<HashMap<String, Entity<Workbench>>>,
    /// 非 Git 仓库窗口（普通目录 / 单文件 / 空窗口），退出时同样需要刷盘。
    extra_workbenches: RefCell<Vec<WeakEntity<Workbench>>>,
    /// 防止 `QuitApp` 与 `on_app_quit` 重复刷盘。
    flushed_on_quit: std::cell::Cell<bool>,
}

impl AppRuntime {
    fn flush_all(&self, cx: &mut App) {
        if self.flushed_on_quit.replace(true) {
            return;
        }
        // 先标记退出：此后关窗 handler 不再把窗口移出恢复列表。
        // `flush_all` 只在退出路径调用（`QuitApp` / `on_app_quit`），
        // 在这里标记能覆盖全部退出入口，不依赖各入口记得先标记。
        self.wm.borrow_mut().mark_quitting();
        // 退出前从仍存活的非全屏窗口采样最新几何：此前只在
        // `on_window_should_close` 更新 bounds，Cmd+Q / Dock 退出时
        // 不会逐窗触发该回调，导致拖拽/缩放后的窗口尺寸与位置丢失。
        let live_handles: Vec<(PathBuf, AnyWindowHandle)> = self
            .wm
            .borrow()
            .entries()
            .filter_map(|e| e.handle.map(|h| (e.repo_root.clone(), h)))
            .collect();
        for (repo_root, handle) in live_handles {
            if let Ok(Some(b)) = handle.update(cx, |_, window, _| {
                (!window.is_fullscreen()).then(|| window.bounds())
            }) {
                let key = WindowManager::key_for(&repo_root);
                self.wm.borrow_mut().update_bounds(
                    &repo_root,
                    WindowBoundsSnapshot {
                        repo_path: key,
                        x: f32::from(b.origin.x),
                        y: f32::from(b.origin.y),
                        width: f32::from(b.size.width),
                        height: f32::from(b.size.height),
                    },
                );
            }
        }
        for wb in self.workbenches.borrow().values() {
            // 先拆 QuickLook 附件再刷盘：退出开始后窗口随时被拆，
            // 附件必须赶在窗口还活着时 drop（见 TabHost 同名方法）。
            wb.update(cx, |wb, cx| wb.teardown_quicklook_views(cx));
            let failures = wb.read(cx).flush_session(&self.session_store, cx);
            for f in failures {
                eprintln!("[FlintEdit 退出刷盘] {f}");
            }
        }
        self.extra_workbenches.borrow_mut().retain(|weak| {
            let Some(wb) = weak.upgrade() else {
                return false;
            };
            wb.update(cx, |wb, cx| wb.teardown_quicklook_views(cx));
            let failures = wb.read(cx).flush_session(&self.session_store, cx);
            for f in failures {
                eprintln!("[FlintEdit 退出刷盘] {f}");
            }
            true
        });
        if let Err(err) = self.wm.borrow_mut().save_geometry() {
            eprintln!("[FlintEdit 窗口几何落盘失败] {err}");
        }
    }
}

/// 安装 panic 落盘钩子：`panic = "abort"` 下进程直接退出，
/// 系统崩溃报告没有 Rust 侧信息。钩子把消息、位置、线程与
/// backtrace 追加到 `app_data_dir()/panic.log` 再走默认钩子，
/// 下次崩溃能定位到具体 panic 点。钩子自身绝不 panic。
fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "Box<dyn Any>".to_string()
        };
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown>".to_string());
        let thread = std::thread::current();
        let thread_name = thread.name().unwrap_or("<unnamed>").to_string();
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let entry = format!(
            "[{secs}] thread={thread_name} location={location} payload={payload}\n{}\n",
            std::backtrace::Backtrace::force_capture()
        );
        let dir = app_data_dir();
        if std::fs::create_dir_all(&dir).is_ok() {
            use std::io::Write;
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join("panic.log"))
            {
                let _ = file.write_all(entry.as_bytes());
                let _ = file.flush();
            }
        }
        previous(info);
    }));
}

fn main() {
    install_panic_hook();
    // 启动计时器必须是第一条语句：后面每个 `mark` 都是相对这里的偏移。
    // 未设 `FLINT_STARTUP_TRACE` 时全部 `mark` 都是空操作（见 startup_trace）。
    startup_trace::init();
    startup_trace::mark(stage::MAIN_ENTER);

    // 会话存储与跨窗口共享的写队列：整进程各一份。
    // 写队列必须是全局单例——每个窗口各建一份的话，
    // 两个窗口写同一仓库时仍会撞 `.index.lock`。
    let session_store = Arc::new(SessionStore::new(app_data_dir()));
    let write_queue = Arc::new(RepoWriteQueue::new());

    // 启动预取：仓库打开（git 子进程）、窗口几何与会话快照读取
    // 全部是与 GPUI 平台初始化无关的同步 I/O，放到后台线程与
    // `application().run` 的平台初始化（NSApplication / Metal /
    // 字体系统）并行，主线程在开窗前 join。预取只做读取与打开，
    // 不改变任何打开语义：失败路径与同步打开完全一致。
    let args: Vec<String> = std::env::args().skip(1).collect();
    let prefetch = spawn_startup_prefetch(args, session_store.clone(), write_queue.clone());
    let mut prefetch = Some(prefetch);

    // 系统打开事件通道（macOS 拖目录/文件到 Dock 图标、Finder「打开方式」）：
    // 平台回调没有 App 上下文，只能先写入无界 channel；run 闭包里排空首批，
    // 之后由后台阻塞 recv() 事件驱动唤醒。必须在 run 之前注册，冷启动时
    // 系统可能在首帧之前就投递打开事件，晚注册会丢。
    let (open_tx, open_rx) = mpsc::channel::<PathBuf>();
    let runtime_slot: Rc<RefCell<Option<Rc<AppRuntime>>>> = Rc::new(RefCell::new(None));
    let runtime_for_reopen = runtime_slot.clone();
    let app = gpui_kit::application().with_assets(AppAssets);
    app.on_open_urls(move |urls| {
        for url in &urls {
            if let Some(path) = path_from_open_url(url) {
                let _ = open_tx.send(path);
            }
        }
    });
    // macOS：关闭最后一个窗口后点击 Dock 图标重新打开空工作台窗口。
    app.on_reopen(move |cx| {
        if !cx.windows().is_empty() {
            return;
        }
        if let Some(rt) = runtime_for_reopen.borrow().clone() {
            open_empty_window_for(None, rt, cx);
        }
    });
    startup_trace::mark(stage::APP_CONSTRUCTED);
    app.run(move |cx| {
        startup_trace::mark(stage::APP_RUN_ENTER);

        ui_kit::init(cx);
        startup_trace::mark(stage::UI_KIT_INIT_DONE);

        // 界面语言在开窗与装菜单前装入全局（缺失默认 English）：
        // 首帧面板文案与原生菜单都按持久化语言渲染。
        let startup_settings = AppSettings::load();
        flint_app::i18n::set_current(startup_settings.language);
        flint_app::ui_kit::theme::set_glass(startup_settings.glass);

        bind_keys(cx);
        startup_trace::mark(stage::KEYS_DONE);

        let wm = WindowManager::new().with_store((*session_store).clone());
        let runtime = Rc::new(AppRuntime {
            session_store: session_store.clone(),
            write_queue: write_queue.clone(),
            wm: RefCell::new(wm),
            workbenches: RefCell::new(HashMap::new()),
            extra_workbenches: RefCell::new(Vec::new()),
            flushed_on_quit: std::cell::Cell::new(false),
        });
        *runtime_slot.borrow_mut() = Some(runtime.clone());

        // macOS Dock / 系统 Quit 路径兜底：退出前同步刷盘全部窗口。
        let rt_quit = runtime.clone();
        cx.on_app_quit(move |cx| {
            rt_quit.flush_all(cx);
            async {}
        })
        .detach();

        // macOS 无窗口态兜底：关闭最后一个窗口后应用仍驻留菜单栏与 Dock，
        // 仅挂在 Workbench 上的 action 无法送达；在 App 级登记应用级动作，
        // 保证 0 窗口时 Cmd+Q / Cmd+N / Cmd+O / Cmd+H / 隐藏其他 / 显示全部仍可用。
        // 有焦点窗口时 Workbench 优先消费，不重复触发。
        let rt_quit_action = runtime.clone();
        cx.on_action(move |_: &QuitApp, cx| {
            rt_quit_action.flush_all(cx);
            cx.quit();
        });
        let rt_new_window = runtime.clone();
        cx.on_action(move |_: &NewWindow, cx| {
            open_empty_window_for(None, rt_new_window.clone(), cx);
        });
        let rt_open_repo = runtime.clone();
        cx.on_action(move |_: &OpenRepo, cx| {
            let rx = cx.prompt_for_paths(PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: Some(SharedString::from(flint_app::i18n::tr(
                    "Choose a Git repository directory",
                    "选择 Git 仓库目录",
                ))),
            });
            let rt = rt_open_repo.clone();
            cx.spawn(async move |cx| {
                if let Ok(Ok(Some(paths))) = rx.await {
                    if let Some(dir) = paths.into_iter().next() {
                        cx.update(|cx| {
                            open_repo_window(dir, rt, cx, false, None);
                        });
                    }
                }
            })
            .detach();
        });
        cx.on_action(|_: &HideApp, cx| {
            cx.hide();
        });
        cx.on_action(|_: &HideOtherApps, cx| {
            cx.hide_other_apps();
        });
        cx.on_action(|_: &ShowAllApps, cx| {
            cx.unhide_other_apps();
        });

        // join 预取线程。平台初始化通常比 git 子进程 + 文件读取慢，
        // 这里一般直接拿到结果；`prefetch_done → prefetch_joined`
        // 的差值即预取未被遮住的等待，bench 日志可直接读出。
        let prefetched = prefetch
            .take()
            .and_then(|handle| handle.join().ok())
            .unwrap_or_default();
        startup_trace::mark_once(stage::PREFETCH_JOINED);
        runtime
            .wm
            .borrow_mut()
            .seed_geometry_cache(prefetched.saved);

        // 冷启动经系统打开事件进入（拖到 Dock 图标启动）时，
        // 打开目标以事件队列为准，不再叠加会话恢复窗口。
        let mut queued = Vec::new();
        while let Ok(path) = open_rx.try_recv() {
            queued.push(path);
        }
        if !queued.is_empty() {
            for path in queued {
                open_system_path(path, runtime.clone(), cx);
            }
        } else if !prefetched.single_files.is_empty() || !prefetched.windows.is_empty() {
            for path in prefetched.single_files {
                open_single_file_window(path, runtime.clone(), cx);
            }
            for window in prefetched.windows {
                let path = window.path.clone();
                let open_untitled = window.open_untitled;
                open_repo_window(path, runtime.clone(), cx, open_untitled, Some(window));
            }
        } else {
            open_empty_window_for(None, runtime.clone(), cx);
        }
        startup_trace::mark_once(stage::WINDOW_OPEN_REQUESTED);

        // 原生菜单延迟安装：`open_window` 内部是 spawn + 同步建窗，
        // 本任务排在建窗任务之后执行，菜单注册（macOS 实测与
        // bind_keys 合计约 15 ms）不再占首帧路径。安装完成前
        // 快捷键由全局绑定处理，行为不变。
        cx.spawn(async move |cx| {
            cx.update(|cx| {
                menus::install(cx);
                startup_trace::mark_once(stage::MENUS_DONE);
            });
        })
        .detach();

        // 运行期系统打开事件（应用已运行时拖到 Dock 图标）：
        // 与 dock.rs 文件监听同一套 mpsc + background_executor 模式，
        // 无事件时彻底挂起零唤醒，有事件时立即批量排空并打开。
        let rt_open = runtime.clone();
        let open_rx = Arc::new(Mutex::new(open_rx));
        cx.spawn(async move |cx| loop {
            let rx = open_rx.clone();
            let paths = cx
                .background_executor()
                .spawn(async move {
                    let rx = rx.lock().unwrap_or_else(|e| e.into_inner());
                    let first = rx.recv().ok()?;
                    let mut batch = vec![first];
                    while let Ok(path) = rx.try_recv() {
                        batch.push(path);
                    }
                    Some(batch)
                })
                .await;
            let Some(paths) = paths else {
                break;
            };
            let rt = rt_open.clone();
            cx.update(|cx| {
                for path in paths {
                    open_system_path(path, rt.clone(), cx);
                }
            });
        })
        .detach();
    });
}

/// 启动预取结果：首批窗口的打开状态与恢复快照。
#[derive(Default)]
struct StartupPrefetch {
    /// `windows.json` 快照（播种几何缓存，免主线程再读盘）。
    saved: WindowsSnapshot,
    /// 单文件启动路径（`flint <file>...`，桌面文件 %F 可传多个）。
    single_files: Vec<PathBuf>,
    /// 待打开的仓库/目录窗口，顺序与同步打开一致。
    windows: Vec<PrefetchedWindow>,
}

/// 一个窗口的预取结果。
struct PrefetchedWindow {
    path: PathBuf,
    open_untitled: bool,
    /// 仓库打开结果；错误只保留展示文本，失败分支与同步打开一致。
    store: Result<RepoStore, String>,
    /// 会话恢复快照（仓库打开成功时预读）。
    restore: Option<SessionSnapshot>,
}

/// 在后台线程执行启动预取。命令行分流（RFC-001 §2.2）与同步
/// 打开保持同一判定：
///
/// - `flint <file>`：单文件秒开（不依赖 Git 仓库）；
/// - `flint <dir>`：按目录打开（是仓库则走 Git 工作台，否则走
///   纯编辑模式 + 初始化横幅）；
/// - `flint`（无参数）：先按 `windows.json` 恢复上次退出时
///   打开的仓库窗口；列表为空或全部失效时打开空窗口，不默认打开当前目录（图形界面启动时 cwd 可能是根目录）。
fn spawn_startup_prefetch(
    args: Vec<String>,
    session_store: Arc<SessionStore>,
    write_queue: Arc<RepoWriteQueue>,
) -> std::thread::JoinHandle<StartupPrefetch> {
    std::thread::spawn(move || {
        let saved = session_store.load_windows();
        let mut result = StartupPrefetch {
            saved,
            single_files: Vec::new(),
            windows: Vec::new(),
        };

        let targets: Vec<(PathBuf, bool)> = if !args.is_empty() {
            // 多个参数逐个分流：文件开单文件窗口，目录开项目窗口。
            // 桌面文件 %F 与命令行多选都走这里。
            let mut dirs = Vec::new();
            for arg in &args {
                let path = PathBuf::from(arg);
                if path.is_file() {
                    result.single_files.push(path);
                } else {
                    dirs.push((path, false));
                }
            }
            dirs
        } else {
            let restore = flint_app::window_manager::restorable_repo_paths(&result.saved, |path| {
                path.is_dir()
            });
            if restore.is_empty() {
                Vec::new()
            } else {
                restore.into_iter().map(|path| (path, false)).collect()
            }
        };

        for (path, open_untitled) in targets {
            let store = RepoStore::open(&path, write_queue.clone()).map_err(|err| err.to_string());
            let restore = store.as_ref().ok().and_then(|store| {
                let root = store.root()?;
                flint_app::window_manager::restore_session(
                    &session_store,
                    root,
                    &root.to_string_lossy(),
                )
            });
            result.windows.push(PrefetchedWindow {
                path,
                open_untitled,
                store,
                restore,
            });
        }

        startup_trace::mark_once(stage::PREFETCH_DONE);
        result
    })
}

/// 打开一个仓库窗口。若该仓库已有窗口，直接激活已有窗口而不重复创建。
///
/// `open_untitled`：仓库打不开、且路径是个真实目录时，是否顺带开一个
/// 空草稿 Tab。无参数启动（cwd 不是仓库）时为 true；其它入口为 false。
///
/// `prefetched`：启动预取线程已打开的仓库与恢复快照（仅首批窗口）；
/// 运行期入口传 `None`，在此同步打开。
fn open_repo_window(
    repo_path: PathBuf,
    runtime: Rc<AppRuntime>,
    cx: &mut App,
    open_untitled: bool,
    prefetched: Option<PrefetchedWindow>,
) {
    // 外层 Option 区分「未预取」与「预取确认无恢复快照」：
    // 后者不能再同步读一遍盘得出同样的 None。
    let (prefetched_store, prefetched_restore) = match prefetched {
        Some(window) => (Some(window.store), Some(window.restore)),
        None => (None, None),
    };
    let store_result = match prefetched_store {
        Some(result) => result,
        None => {
            RepoStore::open(&repo_path, runtime.write_queue.clone()).map_err(|err| err.to_string())
        }
    };
    let store = match store_result {
        Ok(store) => store,
        Err(err) => {
            // 打不开仓库不是致命错误。Phase 2 之前这里一律开空窗口 +
            // 全屏初始化遮罩；现在分两种：
            //
            // - 是真实目录：按普通目录打开（纯编辑模式 + 顶部初始化横幅），
            //   编辑不被挡住；
            // - 不是目录（如路径不存在）：仍开空窗口让用户去选别的目录。
            eprintln!("无法打开仓库 {}：{err}", repo_path.display());
            if repo_path.is_dir() {
                open_plain_directory_window(repo_path, runtime, cx, open_untitled);
            } else {
                open_empty_window_for(Some(repo_path), runtime, cx);
            }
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
        if handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
        {
            return;
        }
        // 句柄已失效，清理后重开。
        runtime.wm.borrow_mut().unregister(&repo_root);
        runtime.workbenches.borrow_mut().remove(&key);
    }

    if runtime.wm.borrow().existing(&repo_root).is_none()
        && runtime.wm.borrow().len() >= flint_app::window_manager::MAX_WINDOWS
    {
        eprintln!(
            "[FlintEdit] 已达窗口上限（{}），无法打开新窗口：{}",
            flint_app::window_manager::MAX_WINDOWS,
            repo_root.display()
        );
        return;
    }

    // 恢复上次会话：几何优先，其次 Tab。
    let saved = runtime.wm.borrow_mut().load_geometry();
    let geometry = saved
        .windows
        .iter()
        .find(|w| w.repo_path == key || w.repo_path == repo_root.to_string_lossy())
        .cloned();
    let restore = match prefetched_restore {
        Some(snapshot) => snapshot,
        None => flint_app::window_manager::restore_session(
            &runtime.session_store,
            &repo_root,
            &repo_root.to_string_lossy(),
        ),
    };

    let bounds = geometry
        .as_ref()
        .and_then(flint_app::window_manager::sanitize_bounds)
        .map(|(x, y, width, height)| Bounds {
            origin: point(px(x), px(y)),
            size: size(px(width), px(height)),
        });

    let options = WindowOptions {
        window_bounds: bounds.map(WindowBounds::Windowed),
        ..window_options(Some(SharedString::from("FlintEdit")))
    };

    let rt_for_win = runtime.clone();
    let root_for_win = repo_root.clone();
    let key_for_win = key.clone();

    gpui_kit::open_window(options, cx, move |window, cx| {
        startup_trace::mark_once(stage::WINDOW_CLOSURE_ENTER);
        // 渐进式加载：首帧只呈现最小壳（`Workbench::new` 的占位
        // store + 面板骨架，布局尺寸与最终一致，不白屏不跳动），
        // 仓库接入与 Tab 恢复排到建窗任务之后异步填充。建窗闭包
        // 返回后平台同步绘制首帧，本任务在此之后才执行。
        let view = cx.new(|cx| {
            let wb = Workbench::new(window, cx);
            startup_trace::mark_once(stage::WORKBENCH_NEW_DONE);
            wb
        });
        {
            let session_store = rt_for_win.session_store.clone();
            let handle = window.window_handle();
            let view_fill = view.clone();
            cx.spawn(async move |cx| {
                let _ = handle.update(cx, |_, window, cx| {
                    view_fill.update(cx, |wb, cx| {
                        wb.attach_repo(store, session_store, window, cx);
                    });
                    startup_trace::mark_once(stage::ATTACH_REPO_DONE);
                    if let Some(snapshot) = restore {
                        view_fill.update(cx, |wb, cx| {
                            wb.restore_tabs(snapshot, window, cx);
                        });
                        startup_trace::mark_once(stage::RESTORE_TABS_DONE);
                    }
                    startup_trace::mark_once(stage::CONTENT_READY);
                });
            })
            .detach();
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
        let registered = {
            let mut mgr = rt_for_win.wm.borrow_mut();
            let ok = mgr.register(WindowEntry {
                repo_root: root_for_win.clone(),
                handle: Some(window.window_handle()),
                bounds: snapshot_bounds,
            });
            if ok {
                let _ = mgr.save_geometry();
            }
            ok
        };
        if registered {
            rt_for_win
                .workbenches
                .borrow_mut()
                .insert(key_for_win.clone(), view.clone());
        }

        // 拦截窗口关闭：无弹窗直接同步刷盘并更新几何。
        let rt_close = rt_for_win.clone();
        let root_close = root_for_win.clone();
        let key_close = key_for_win.clone();
        let view_close = view.clone();
        window.on_window_should_close(cx, move |window, cx| {
            // 全屏下关闭窗口不覆盖普通窗口几何，避免下次以全屏尺寸的
            // 非全屏窗打开；保留上次已知的普通窗口 bounds。
            let wb_bounds = if window.is_fullscreen() {
                rt_close
                    .wm
                    .borrow()
                    .existing(&root_close)
                    .map(|e| e.bounds.clone())
                    .unwrap_or_else(|| {
                        let b = window.bounds();
                        WindowBoundsSnapshot {
                            repo_path: key_close.clone(),
                            x: f32::from(b.origin.x),
                            y: f32::from(b.origin.y),
                            width: f32::from(b.size.width),
                            height: f32::from(b.size.height),
                        }
                    })
            } else {
                let b = window.bounds();
                WindowBoundsSnapshot {
                    repo_path: key_close.clone(),
                    x: f32::from(b.origin.x),
                    y: f32::from(b.origin.y),
                    width: f32::from(b.size.width),
                    height: f32::from(b.size.height),
                }
            };
            // 先同步拆掉本窗 QuickLook 附件再放行关闭：回调返回 true 后
            // NSWindow 随即释放，附件拖到那之后 drop 会踩已释放指针
            // （见 TabHost::teardown_quicklook_views）。
            view_close.update(cx, |wb, cx| wb.teardown_quicklook_views(cx));
            let failures = view_close
                .read(cx)
                .flush_session(&rt_close.session_store, cx);
            for f in failures {
                eprintln!("[FlintEdit 关窗刷盘] {f}");
            }
            {
                // 单独关窗：移出恢复列表后落盘；退出过程中的关窗：
                // 只更新几何、恢复列表保持完整。判定在
                // `WindowManager::close_window`，不在这里分叉。
                let mut mgr = rt_close.wm.borrow_mut();
                let _ = mgr.close_window(&root_close, wb_bounds);
            }
            rt_close.workbenches.borrow_mut().remove(&key_close);
            true
        });

        // 订阅工作台全局事件（打开新仓库 / 退出应用）。
        let rt_ev = rt_for_win.clone();
        window
            .subscribe(
                &view,
                cx,
                move |_, event: &WorkbenchEvent, _window, cx| match event {
                    WorkbenchEvent::OpenRepo(path) => {
                        open_repo_window(path.clone(), rt_ev.clone(), cx, false, None);
                    }
                    WorkbenchEvent::InitRepo(path) => {
                        init_repo_then_open(path.clone(), None, rt_ev.clone(), cx);
                    }
                    WorkbenchEvent::NewWindow => {
                        open_empty_window_for(None, rt_ev.clone(), cx);
                    }
                    WorkbenchEvent::QuitApp => {
                        rt_ev.flush_all(cx);
                        cx.quit();
                    }
                },
            )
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
    // 空窗口同样走共用选项：`app_id` 缺失时 Wayland 下窗口没有
    // 应用身份，macOS 下红绿灯也需与顶部栏对齐。
    let options = window_options(Some(SharedString::from("FlintEdit")));
    gpui_kit::open_window(options, cx, move |window, cx| {
        let view = cx.new(|cx| {
            let mut wb = Workbench::new(window, cx);
            wb.pending_init_root = pending_init_root.clone();
            wb
        });
        finish_plain_window(view.clone(), runtime.clone(), window, cx);
        startup_trace::mark(stage::WINDOW_OPENED);
        view
    })
    .detach_and_log_err(cx);
}

/// 给非仓库窗口（单文件 / 草稿 / 普通目录 / 空窗口）挂上统一的收尾：
/// 运行时登记（供 `QuitApp` 统一刷盘）、工作台事件订阅与关窗刷盘。
fn finish_plain_window(
    view: Entity<Workbench>,
    runtime: Rc<AppRuntime>,
    window: &mut Window,
    cx: &mut App,
) {
    runtime
        .extra_workbenches
        .borrow_mut()
        .push(view.downgrade());
    let rt_ev = runtime.clone();
    window
        .subscribe(
            &view,
            cx,
            move |_, event: &WorkbenchEvent, window, cx| match event {
                WorkbenchEvent::OpenRepo(path) => {
                    open_repo_window(path.clone(), rt_ev.clone(), cx, false, None);
                }
                WorkbenchEvent::InitRepo(path) => {
                    init_repo_then_open(
                        path.clone(),
                        Some(window.window_handle()),
                        rt_ev.clone(),
                        cx,
                    );
                }
                WorkbenchEvent::NewWindow => {
                    open_empty_window_for(None, rt_ev.clone(), cx);
                }
                WorkbenchEvent::QuitApp => {
                    rt_ev.flush_all(cx);
                    cx.quit();
                }
            },
        )
        .detach();
    let rt_close = runtime.clone();
    let view_close = view.clone();
    let id_close = view.entity_id();
    window.on_window_should_close(cx, move |_, cx| {
        // 同仓库窗：放行关闭前先拆本窗 QuickLook 附件。
        view_close.update(cx, |wb, cx| wb.teardown_quicklook_views(cx));
        let failures = view_close
            .read(cx)
            .flush_session(&rt_close.session_store, cx);
        for f in failures {
            eprintln!("[FlintEdit 关窗刷盘] {f}");
        }
        rt_close
            .extra_workbenches
            .borrow_mut()
            .retain(|w| w.entity_id() != id_close);
        true
    });
}

/// 打开一个非 Git 目录窗口（纯编辑模式，不阻塞）。
///
/// 决策 #50 的后续：旧行为是全屏遮罩 + 只能「初始化或换目录」，编辑被
/// 完全挡住；Phase 2 改为普通工作区 + 顶部一条可关闭的横幅（初始化按钮
/// 还在横幅里），文件树与编辑器立即可用。`untitled` 为 true 时顺带开
/// 一个空草稿 Tab（无参数启动、cwd 不是仓库时）。
fn open_plain_directory_window(
    dir: PathBuf,
    runtime: Rc<AppRuntime>,
    cx: &mut App,
    untitled: bool,
) {
    let options = window_options(Some(SharedString::from("FlintEdit")));
    let dir_for_win = dir.clone();
    gpui_kit::open_window(options, cx, move |window, cx| {
        let session_store = runtime.session_store.clone();
        let view = cx.new(|cx| {
            let mut wb = Workbench::new(window, cx);
            wb.workspace_mode = WorkspaceMode::Directory;
            wb.pending_init_root = Some(dir_for_win.clone());
            wb.attach_plain_directory(dir_for_win.clone(), session_store, window, cx);
            if untitled {
                wb.workspace_mode = WorkspaceMode::Scratchpad;
                wb.open_untitled(window, cx);
            }
            wb
        });
        finish_plain_window(view.clone(), runtime.clone(), window, cx);
        startup_trace::mark(stage::WINDOW_OPENED);
        view
    })
    .detach_and_log_err(cx);
}

/// 打开单个文件窗口（`flint <file>`，不依赖 Git 仓库）。
///
/// 父目录作为纯编辑工作区接入（文件树可用），文件本身在 Tab 里打开；
/// 标题显示文件名而不是目录名。
fn open_single_file_window(path: PathBuf, runtime: Rc<AppRuntime>, cx: &mut App) {
    let Some(mut parent) = path.parent().map(|p| p.to_path_buf()) else {
        eprintln!("无法打开文件 {}：没有父目录", path.display());
        return;
    };
    // 相对路径的文件（如 `flint README.md`）：`parent()` 是空路径，
    // 此时父目录就是 cwd，不能拿空串当工作区根。
    if parent.as_os_str().is_empty() {
        parent = std::env::current_dir().unwrap_or_else(|_| ".".into());
    }
    let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        eprintln!("无法打开文件 {}：没有文件名", path.display());
        return;
    };
    let options = window_options(Some(SharedString::from(format!("FlintEdit — {name}"))));
    let parent_for_win = parent.clone();
    let name_for_win = name.clone();
    gpui_kit::open_window(options, cx, move |window, cx| {
        let session_store = runtime.session_store.clone();
        let view = cx.new(|cx| {
            let mut wb = Workbench::new(window, cx);
            wb.workspace_mode = WorkspaceMode::SingleFile;
            wb.attach_plain_directory(parent_for_win.clone(), session_store, window, cx);
            wb.open_single_file(name_for_win.clone(), parent_for_win.clone(), window, cx);
            window.set_window_title(&format!("FlintEdit — {name_for_win}"));
            wb
        });
        finish_plain_window(view.clone(), runtime.clone(), window, cx);
        startup_trace::mark(stage::WINDOW_OPENED);
        view
    })
    .detach_and_log_err(cx);
}

/// 在非 Git 目录上初始化仓库，成功后打开它。
///
/// `git init` 是同步子进程（毫秒级），但仍放到后台执行：在 Finder 启动、
/// 磁盘正忙或目录在网络盘上时它可能明显变慢，而这条路径发生在 UI 线程。
fn init_repo_then_open(
    dir: PathBuf,
    origin: Option<AnyWindowHandle>,
    runtime: Rc<AppRuntime>,
    cx: &mut App,
) {
    let dir_for_err = dir.clone();
    cx.spawn(async move |cx| {
        let init_dir = dir.clone();
        let res = cx
            .background_executor()
            .spawn(async move { flint_core::GitRepo::init_repo(&init_dir) })
            .await;
        match res {
            Ok(_) => {
                // 初始化成功：关掉当前空/非仓库窗口，按正常仓库打开。
                cx.update(|cx| {
                    open_repo_window(dir, runtime, cx, false, None);
                    if let Some(handle) = origin {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    }
                });
            }
            Err(e) => {
                eprintln!("初始化仓库失败 {}：{e}", dir_for_err.display());
            }
        }
    })
    .detach();
}

/// 系统打开事件的目标分流：目录按项目打开，文件按单文件打开。
fn open_system_path(path: PathBuf, runtime: Rc<AppRuntime>, cx: &mut App) {
    if path.is_file() {
        open_single_file_window(path, runtime, cx);
    } else {
        open_repo_window(path, runtime, cx, false, None);
    }
}

/// 把系统打开事件的 URL 转成本地路径。
///
/// 只接受 `file://`（含 `file://localhost/`），其余 scheme 忽略；
/// 路径做百分号解码，非法编码按字面保留，不丢弃整个事件。
fn path_from_open_url(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let path = if let Some(stripped) = rest.strip_prefix("localhost") {
        stripped
    } else if rest.starts_with('/') {
        rest
    } else {
        // file://host/path 中 host 非 localhost 的不打开。
        return None;
    };
    if path.is_empty() {
        return None;
    }
    Some(PathBuf::from(percent_decode(path)))
}

/// 百分号解码为 UTF-8 字符串；非法序列原样保留。
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let pair = if bytes[i] == b'%' && i + 2 < bytes.len() {
            match (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                (Some(hi), Some(lo)) => Some(hi * 16 + lo),
                _ => None,
            }
        } else {
            None
        };
        if let Some(byte) = pair {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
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
    cx.bind_keys(build_key_bindings());
}

/// 全局键位表。文本编辑动作（撤销/重做/剪切/复制/粘贴/全选/查找）
/// 由输入组件在 `Input` 上下文内绑定，此处不得占用相同键位：
/// macOS 菜单快捷键等价键按本表生成，全局占用 Cmd+Z 会使菜单在
/// 按键到达编辑器之前拦截，文本撤销失效。
fn build_key_bindings() -> Vec<KeyBinding> {
    // 主修饰键写法。macOS 的 GPUI 把 Cmd 映射为 `platform` 修饰位。
    const M: &str = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    const MS: &str = if cfg!(target_os = "macos") {
        "cmd-shift"
    } else {
        "ctrl-shift"
    };
    // Fetch 让位给 Find in Files 后的新前缀（决策 #6 / §9）。
    //
    // 与 M / MS 一样按平台展开而不是写死 `cmd-`：非 macOS 上主修饰键是
    // ctrl，写死会让那条绑定在别的平台上永远不触发。
    const FETCH_MOD: &str = if cfg!(target_os = "macos") {
        "cmd-shift-alt"
    } else {
        "ctrl-shift-alt"
    };
    const ALT_MOD: &str = if cfg!(target_os = "macos") {
        "cmd-alt"
    } else {
        "ctrl-alt"
    };

    // `KeyBinding::new` 要 `&'static str`，而拼接必然产生临时 String。
    // 用 `Box::leak` 把拼接结果升为 `'static`：绑定只在启动时建一次，
    // 泄漏的是十几个几十字节的字符串，进程生命周期内常驻，代价可忽略。
    fn k(prefix: &str, key: &str) -> &'static str {
        Box::leak(format!("{prefix}-{key}").into_boxed_str())
    }

    // macOS 额外 push Cmd+` 绑定，非 macOS 上 mut 未用。
    #[allow(unused_mut)]
    let mut bindings = vec![
        // 打开 / 文件
        KeyBinding::new(k(M, "n"), NewWindow, None),
        KeyBinding::new(k(M, "p"), QuickOpen, None),
        // JetBrains Navigate -> File 习惯键位
        KeyBinding::new(k(MS, "o"), QuickOpen, None),
        KeyBinding::new(k(M, "o"), OpenRepo, None),
        KeyBinding::new(k(M, "s"), SaveFile, None),
        KeyBinding::new(k(M, "w"), CloseTab, None),
        KeyBinding::new(k(MS, "w"), CloseWindow, None),
        // Git
        KeyBinding::new(k(M, "r"), RefreshStatus, None),
        // 同一动作多条绑定时，首条决定 macOS 菜单显示的等价键
        // （GPUI 平台层取首条），故与命令面板标注一致的主键位
        // 排在别名之前：Commit 显示 Cmd/Ctrl+K、Pull 显示
        // Cmd/Ctrl+T，别名照常生效。
        KeyBinding::new(k(M, "k"), Commit, None),
        KeyBinding::new(k(M, "enter"), Commit, None),
        KeyBinding::new(k(ALT_MOD, "k"), CommitAndPush, None),
        KeyBinding::new(k(ALT_MOD, "m"), ToggleAmend, None),
        // 命令面板占 `Cmd/Ctrl+Shift+P`（主流编辑器惯例）。推送弹窗
        // 原先的同名键位让出，保留 JetBrains 规范的 Push
        // (`Cmd/Ctrl+Shift+K`)；Update 为 `Cmd/Ctrl+T`。
        KeyBinding::new(k(MS, "p"), OpenCommandPalette, None),
        KeyBinding::new(k(MS, "k"), OpenPushDialog, None),
        KeyBinding::new(k(M, "t"), Pull, None),
        KeyBinding::new(k(MS, "l"), Pull, None),
        // `Cmd+Shift+F` 留给 Step 3 的 Find in Files；Fetch 让到
        // `Cmd+Shift+Alt+F`。
        //
        // 平台前缀不能直接写死 `cmd-shift-alt`：非 macOS 上主修饰键是 ctrl，
        // 因此按平台拼一份。
        KeyBinding::new(k(FETCH_MOD, "f"), Fetch, None),
        KeyBinding::new(k(FETCH_MOD, "s"), CreateStash, None),
        KeyBinding::new(k(MS, "m"), OpenMergeResolver, None),
        KeyBinding::new(k(ALT_MOD, "enter"), ContinueOperation, None),
        // 撤销回滚避开文本撤销的 Cmd/Ctrl+Z 与重做的 Cmd+Shift+Z /
        // Ctrl+Y，使用 Cmd/Ctrl+Alt+Z。
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-alt-z"
            } else {
                "ctrl-alt-z"
            },
            UndoDiscard,
            None,
        ),
        // 视图
        KeyBinding::new(k(MS, "d"), ToggleDiffMode, None),
        // 多光标：选中当前词 / 添加下一个相同词选区。编辑器组件未占用
        // Cmd/Ctrl+D；Alt+Click 加光标、Alt+Shift 列选与 Esc 收起均由
        // 组件层处理，此处只补应用层入口。
        KeyBinding::new(k(M, "d"), SelectNextOccurrence, None),
        KeyBinding::new(k(MS, "v"), ToggleMarkdownPreview, None),
        KeyBinding::new(k(M, "j"), ToggleBottomBar, None),
        KeyBinding::new(k(MS, "f12"), ToggleToolWindows, None),
        KeyBinding::new(k(M, "="), ZoomInFont, None),
        KeyBinding::new(k(M, "-"), ZoomOutFont, None),
        // Tab 循环切换（JetBrains Cmd+Shift+]/[ 及 Ctrl+Tab / Ctrl+Shift+Tab）
        KeyBinding::new(k(MS, "]"), NextTab, None),
        KeyBinding::new(k(MS, "["), PrevTab, None),
        KeyBinding::new("ctrl-tab", NextTab, None),
        KeyBinding::new("ctrl-shift-tab", PrevTab, None),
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
        // 窗口与应用（macOS HIG 惯例；非 macOS 用 Ctrl 对应键）。
        KeyBinding::new(k(M, "m"), MinimizeWindow, None),
        // 内置终端占 Ctrl+`（双平台一致）；循环切换窗口只在 macOS
        // 用 Cmd+`，Linux 上原 Ctrl+` 让给终端。
        KeyBinding::new("ctrl-`", ToggleTerminal, None),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "ctrl-cmd-f"
            } else {
                "f11"
            },
            ToggleFullscreen,
            None,
        ),
        KeyBinding::new(k(M, "h"), HideApp, None),
        KeyBinding::new(
            if cfg!(target_os = "macos") {
                "cmd-alt-h"
            } else {
                "ctrl-alt-h"
            },
            HideOtherApps,
            None,
        ),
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
        KeyBinding::new("f3", NextFindMatch, None),
        KeyBinding::new(k(M, "f"), FindInFile, None),
        // 终端焦点内 Cmd/Ctrl+F 改开终端搜索栏（上下文绑定优先于
        // 全局 FindInFile；终端外仍是文件内查找）。
        KeyBinding::new(k(M, "f"), ToggleTerminalSearch, Some("Terminal")),
        // 终端焦点内 Tab / Shift+Tab：覆盖 gpui-base Root 的焦点遍历绑定，
        // 把补全与反向选择交回终端 PTY（搜索打开时用于跳匹配）。
        KeyBinding::new("tab", TerminalTab, Some("Terminal")),
        KeyBinding::new("shift-tab", TerminalTabPrev, Some("Terminal")),
        KeyBinding::new(k(ALT_MOD, "f"), ReplaceInFile, None),
        KeyBinding::new("shift-f3", PrevFindMatch, None),
        KeyBinding::new(k(M, "e"), RecentFiles, None),
        // F12 无修饰键，两平台一致。
        KeyBinding::new("f12", GotoDefinition, None),
        // Select Opened File：JetBrains 两段式 Alt+F1 后按 1
        // （GPUI 多段 keystroke 以空格分隔）。
        KeyBinding::new("alt-f1 1", SelectOpenedFile, None),
        // ---- Hunk 快捷（决策 §9）----
        //
        // `alt-enter` 与 `shift-alt-backspace` 都不含平台主修饰键，
        // 两个平台写法相同。
        KeyBinding::new("alt-enter", ToggleStageHunk, None),
        KeyBinding::new("shift-alt-backspace", RollbackHunk, None),
    ];
    // 循环切换窗口：macOS Cmd+`（与终端 Ctrl+` 不冲突）；
    // Linux 无此绑定，Ctrl+` 归终端。
    #[cfg(target_os = "macos")]
    {
        bindings.push(KeyBinding::new("cmd-`", CycleWindows, None));
        // 终端焦点内 Cmd+K 清空 scrollback，覆盖全局 Commit；终端外不变。
        bindings.push(KeyBinding::new("cmd-k", ClearTerminal, Some("Terminal")));
    }
    bindings
}

#[cfg(test)]
mod key_binding_tests {
    use super::build_key_bindings;
    use std::collections::HashSet;

    fn key_text(binding: &flint_app::ui_kit::prelude::KeyBinding) -> String {
        binding
            .keystrokes()
            .iter()
            .map(|stroke| {
                let modifiers = stroke.modifiers();
                let mut parts: Vec<&str> = Vec::new();
                if modifiers.platform {
                    parts.push("cmd");
                }
                if modifiers.control {
                    parts.push("ctrl");
                }
                if modifiers.alt {
                    parts.push("alt");
                }
                if modifiers.shift {
                    parts.push("shift");
                }
                parts.push(stroke.key());
                parts.join("-")
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn global_bindings_do_not_shadow_text_editing_keys() {
        let bindings = build_key_bindings();
        let keys: HashSet<String> = bindings.iter().map(key_text).collect();
        // 文本编辑键位由输入组件在 Input 上下文绑定，全局表不得占用。
        // 例外 Cmd/Ctrl+F：全局 FindInFile 只把动作转发回组件
        // Search，语义不变，且让菜单/命令面板能登记同一入口。
        for reserved in [
            "cmd-z",
            "ctrl-z",
            "cmd-shift-z",
            "ctrl-y",
            "cmd-x",
            "ctrl-x",
            "cmd-c",
            "ctrl-c",
            "cmd-v",
            "ctrl-v",
            "cmd-a",
            "ctrl-a",
        ] {
            assert!(
                !keys.contains(reserved),
                "global binding shadows {reserved}"
            );
        }
    }

    #[test]
    fn global_bindings_have_no_duplicate_keys() {
        let bindings = build_key_bindings();
        let mut seen = HashSet::new();
        for binding in &bindings {
            // 同键不同上下文不算重复（如终端内 Cmd/Ctrl+F 覆盖
            // 全局 FindInFile）；上下文以 predicate 调试串区分。
            let key = format!("{}|{:?}", key_text(binding), binding.predicate());
            assert!(seen.insert(key.clone()), "duplicate global binding {key}");
        }
    }

    #[test]
    fn common_shortcuts_are_bound() {
        let bindings = build_key_bindings();
        let by_action: Vec<(String, &str)> = bindings
            .iter()
            .map(|binding| (key_text(binding), binding.action().name()))
            .collect();
        let primary = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        for (key, action) in [
            ("n", "flint::NewWindow"),
            ("p", "flint::QuickOpen"),
            ("shift-o", "flint::QuickOpen"),
            ("s", "flint::SaveFile"),
            ("w", "flint::CloseTab"),
            ("k", "flint::Commit"),
            ("alt-k", "flint::CommitAndPush"),
            ("t", "flint::Pull"),
            ("shift-k", "flint::OpenPushDialog"),
            ("shift-p", "flint::OpenCommandPalette"),
            ("d", "flint::SelectNextOccurrence"),
            ("shift-m", "flint::OpenMergeResolver"),
            ("alt-m", "flint::ToggleAmend"),
            ("shift-f12", "flint::ToggleToolWindows"),
            ("=", "flint::ZoomInFont"),
            ("-", "flint::ZoomOutFont"),
            ("shift-]", "flint::NextTab"),
            ("shift-[", "flint::PrevTab"),
            (",", "flint::OpenSettings"),
        ] {
            let expected = format!("{primary}-{key}");
            assert!(
                by_action
                    .iter()
                    .any(|(k, a)| *k == expected && *a == action),
                "missing {expected} -> {action}"
            );
        }
        let expected = format!("{primary}-shift-f");
        assert!(
            by_action
                .iter()
                .any(|(k, a)| *k == expected && *a == "flint::FindInFiles"),
            "missing {expected} -> flint::FindInFiles"
        );
        let expected = format!("{primary}-shift-v");
        assert!(
            by_action
                .iter()
                .any(|(k, a)| *k == expected && *a == "flint::ToggleMarkdownPreview"),
            "missing {expected} -> flint::ToggleMarkdownPreview"
        );
    }

    #[test]
    fn terminal_tab_bindings_are_scoped_to_terminal_context() {
        let bindings = build_key_bindings();
        for (expected_key, expected_action) in [
            ("tab", "flint::TerminalTab"),
            ("shift-tab", "flint::TerminalTabPrev"),
        ] {
            let matched = bindings
                .iter()
                .find(|b| key_text(b) == expected_key && b.action().name() == expected_action);
            let binding =
                matched.unwrap_or_else(|| panic!("missing {expected_key} -> {expected_action}"));
            let pred = format!("{:?}", binding.predicate());
            assert!(
                pred.contains("Terminal"),
                "{expected_key} -> {expected_action} must be scoped to Terminal context, got {pred}"
            );
        }
    }
    /// 命令面板快捷键标注与全局键位表不得漂移：每条标注必须对应
    /// 一条真实绑定，且该动作的首条绑定（macOS 菜单等价键取首条）
    /// 与标注一致，菜单、命令面板、快捷键三处显示同一键位。
    #[test]
    fn command_palette_shortcuts_match_key_bindings() {
        use flint_app::workbench::command_palette::{Shortcut, COMMANDS};

        let bindings = build_key_bindings();
        let primary = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        for spec in COMMANDS {
            let Some(shortcut) = spec.shortcut else {
                continue;
            };
            let expected = match shortcut {
                Shortcut::Primary { shift, alt, key } => {
                    let mut parts = vec![primary];
                    if alt {
                        parts.push("alt");
                    }
                    if shift {
                        parts.push("shift");
                    }
                    let key = key.to_lowercase();
                    parts.push(&key);
                    parts.join("-")
                }
                Shortcut::Literal(text) => match text {
                    "F7" => "f7".to_string(),
                    "Shift+F7" => "shift-f7".to_string(),
                    "F11" => "f11".to_string(),
                    "F12" => "f12".to_string(),
                    "⌥F1, 1" => "alt-f1 1".to_string(),
                    "Alt+Enter" => "alt-enter".to_string(),
                    "Shift+Alt+Backspace" => "alt-shift-backspace".to_string(),
                    "Ctrl+`" => "ctrl-`".to_string(),
                    // macOS 全屏为 Ctrl+Cmd+F，键位文本按 cmd-ctrl 顺序拼。
                    "\u{2303}\u{2318}F" => "cmd-ctrl-f".to_string(),
                    other => panic!("unmapped literal shortcut {other} for {:?}", spec.id),
                },
            };
            let action = format!("flint::{:?}", spec.id);
            let first = bindings
                .iter()
                .find(|binding| binding.action().name() == action)
                .map(key_text);
            assert_eq!(
                first.as_deref(),
                Some(expected.as_str()),
                "palette shortcut for {action} must be its first key binding"
            );
        }
    }

    #[test]
    fn open_url_parsing_accepts_file_urls_only() {
        use super::path_from_open_url;
        use std::path::PathBuf;
        assert_eq!(
            path_from_open_url("file:///Users/a/project"),
            Some(PathBuf::from("/Users/a/project"))
        );
        assert_eq!(
            path_from_open_url("file://localhost/Users/a/project"),
            Some(PathBuf::from("/Users/a/project"))
        );
        // 空格与中文的百分号编码必须解码，否则含空格目录打不开。
        assert_eq!(
            path_from_open_url("file:///Users/a/my%20proj/%E4%B8%AD%E6%96%87"),
            Some(PathBuf::from("/Users/a/my proj/中文"))
        );
        assert_eq!(path_from_open_url("https://example.com/x"), None);
        assert_eq!(path_from_open_url("file://otherhost/x"), None);
        assert_eq!(path_from_open_url("file://"), None);
    }
}

// 退出刷盘逻辑已接入 `AppRuntime::flush_all`、`window.on_window_should_close`
// 与 `cx.on_app_quit`。
