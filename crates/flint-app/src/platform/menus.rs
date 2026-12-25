//! macOS 原生菜单栏与标准窗口动作。
//!
//! 菜单项本身不做事，只把 [`AppAction`] 派发给当前焦点窗口的根视图。
//! 真正的处理逻辑集中在 `workbench/dock.rs` 的 `Workbench`，
//! 这样菜单、快捷键、按钮三处入口共享同一套实现，不会出现
//! 「菜单能用、快捷键失效」这类不一致。

use crate::i18n::tr;
use crate::ui_kit::prelude::*;

/// 应用级命令。
///
/// 用 `actions!` 宏而不是自己实现 `Action`：宏会生成 `namespace` 与
/// `boxed_clone` 等 GPUI 内部需要的样板，手写极易漏项。
pub mod app_actions {
    // `gpui_kit::actions!` 为每个 action 展开一整套 trait 实现。一次性声明
    // 19 个会让 rustc 在 `--test` 构建下栈溢出（SIGBUS，见 Stage A 实测）。
    // 拆成四个小批次后每个宏调用的展开体量降到安全范围，且分组本身
    // 就对应「文件 / Git 写操作 / Diff 交互 / 视图」四类语义。
    gpui_kit::actions!(
        flint,
        [
            /// 打开仓库（目录选择）。
            OpenRepo,
            /// 关闭当前 Tab。
            CloseTab,
            /// 保存当前文件。
            SaveFile,
            /// 打开 Quick Open（Cmd+P）。
            QuickOpen,
            /// 退出应用。
            ///
            /// 不用 gpui 内建的 `Quit`：截至官方 `gpui 0.3.0` 并没有这个
            /// action（`grep Quit` 在 gpui 源码里零命中）。自带一个 action
            /// 还能保证退出前走我们自己的同步刷盘。
            QuitApp,
        ]
    );

    gpui_kit::actions!(
        flint,
        [
            /// 刷新仓库状态。
            RefreshStatus,
            /// 提交。
            Commit,
            /// 切换 Amend 模式。
            ToggleAmend,
            /// Push。
            Push,
            /// Pull。
            Pull,
            /// Fetch。
            Fetch,
        ]
    );

    gpui_kit::actions!(
        flint,
        [
            /// 暂存当前 Diff 视图里勾选的行。
            StageSelectedLines,
            /// 取消暂存当前 Diff 视图里勾选的行。
            UnstageSelectedLines,
            /// 回滚当前 Diff 视图里勾选的行。
            DiscardSelectedLines,
            /// 撤销上一次回滚。
            UndoDiscard,
            /// 跳到下一个 Hunk（F7）。
            NextHunk,
            /// 跳到上一个 Hunk（Shift+F7）。
            PrevHunk,
        ]
    );

    gpui_kit::actions!(
        flint,
        [
            /// 在 Side-by-Side 与 Unified 之间切换。
            ToggleDiffMode,
            /// 切换底栏 Git 日志可见性。
            ToggleBottomBar,
        ]
    );

    // 进阶 Git 视图。单独一批的原因是 `actions!` 的展开体量会撞 rustc
    // 递归上限（见本文件末尾说明），每批 5 个是实测安全的上限。
    gpui_kit::actions!(
        flint,
        [
            /// 打开 Commit 拓扑图。
            OpenGitGraph,
            /// 打开三方合并冲突解决器。
            OpenMergeResolver,
            /// 打开/关闭行侧 Blame 注释。
            ToggleBlame,
            /// 查看当前文件的历史。
            OpenFileHistory,
            /// 创建 Stash。
            CreateStash,
        ]
    );

    gpui_kit::actions!(
        flint,
        [
            /// 切换 Stash 面板可见性。
            ToggleStashPanel,
            /// 切换终端内搜索栏（终端焦点内 Cmd/Ctrl+F）。
            ToggleTerminalSearch,
            /// 清空终端 scrollback 历史（macOS 终端焦点内 Cmd+K）。
            ClearTerminal,
            /// 终端内 Tab：搜索打开时下一匹配，否则向 PTY 写 `\t`。
            TerminalTab,
            /// 终端内 Shift+Tab：搜索打开时上一匹配，否则向 PTY 写 CSI Z（`\x1b[Z`）。
            TerminalTabPrev,
        ]
    );

    // P1 进阶 Git 操作。批次 B：分支 / 标签 / 推送。
    //
    // 仍然是每批 5 个的上限（见本模块末尾关于 SIGBUS 的说明）。
    gpui_kit::actions!(
        flint,
        [
            /// 打开分支弹窗（Cmd+B）。
            OpenBranchPopover,
            /// 打开标签弹窗。
            OpenTagDialog,
            /// 打开推送弹窗（Cmd+Shift+K；Cmd+Shift+P 已让给命令面板）。
            OpenPushDialog,
            /// 把某个分支合并进当前分支。
            MergeBranch,
            /// 把当前分支变基到某个分支。
            RebaseBranch,
        ]
    );

    // 批次 C：提交级操作。
    gpui_kit::actions!(
        flint,
        [
            /// 摘取某个提交。
            CherryPickCommit,
            /// 反向应用某个提交。
            RevertCommit,
            /// 重置到某个提交。
            ResetToCommit,
            /// 继续当前进行中的操作（Rebase / Cherry-pick / Revert / Merge）。
            ContinueOperation,
            /// 中止当前进行中的操作。
            AbortOperation,
        ]
    );

    // 批次 A：搜索与导航（决策 §8）。3 个，仍在每批 5 个的上限内。
    gpui_kit::actions!(
        flint,
        [
            /// 全局文本搜索面板（Cmd+Shift+F）。
            ///
            /// 这个键位是从 `Fetch` 手里接管的（决策 #6）：`Fetch` 已让位到
            /// `Cmd+Shift+Alt+F`。
            FindInFiles,
            /// 最近打开的文件（Cmd+E）。
            RecentFiles,
            /// 跳转到光标处符号的定义（F12 / Cmd+Click）。
            GotoDefinition,
            /// 在文件树中定位编辑器当前文件（Alt+F1 后按 1）。
            SelectOpenedFile,
            /// 跳到钉住的搜索结果的下一个匹配（F3）。
            NextFindMatch,
            /// 跳到钉住的搜索结果的上一个匹配（Shift+F3）。
            PrevFindMatch,
            /// 文件内查找（Cmd/Ctrl+F，派发编辑器组件 Search）。
            FindInFile,
            /// 文件内替换（Cmd/Ctrl+Alt+F，派发编辑器组件 Replace；
            /// Cmd/Ctrl+H 被隐藏应用占用、Cmd/Ctrl+Shift+F 是全局搜索）。
            ReplaceInFile,
        ]
    );

    // 批次 D：Hunk 快捷操作（决策 §8）。2 个。
    //
    // `ToggleStageHunk` / `RollbackHunk` **只做「定位当前 Hunk + 派发已有
    // Event」**，不新建 Event（决策 #12）：`EditableDiff` 已有
    // `DiffEvent::{StageHunk, UnstageHunk, DiscardHunk}`，重造一套只会
    // 让两条处理路径慢慢漂移。
    gpui_kit::actions!(
        flint,
        [
            /// 暂存/取消暂存光标所在 Hunk（Alt+Enter）。
            ToggleStageHunk,
            /// 回滚光标所在 Hunk（Shift+Alt+Backspace）。
            RollbackHunk,
        ]
    );

    // 批次 E：NavRail 切换（Phase 2，RFC-001 §4.3）。5 个，正好一批。
    //
    // 键位：Files ⌘1、Changes ⌘0、Stash ⌘2、Git Log ⌘9、
    // Settings ⌘,。处理逻辑在 `workbench/dock.rs` 的 `select_nav_item`，
    // 与鼠标点击走同一条路。
    gpui_kit::actions!(
        flint,
        [
            /// 切到文件面板（NavRail 顶部首位）。
            ShowFilesPanel,
            /// 切到变更面板（仅 Git 模式）。
            ShowChangesPanel,
            /// 切到 Stash 面板（仅 Git 模式）。
            ShowStashPanel,
            /// 打开 Git 日志（仅 Git 模式）。
            ShowGitLog,
            /// 打开设置（Phase 4 落面板前只给提示）。
            OpenSettings,
        ]
    );

    // 多窗口：单独一批（每批 5 个上限，见模块末尾说明）。
    // 处理在 `workbench/dock.rs` 发 `WorkbenchEvent::NewWindow`，
    // 由 `main.rs` 开新空窗口；键位 macOS Cmd+N / 其它平台 Ctrl+N。
    gpui_kit::actions!(
        flint,
        [
            /// 新建窗口（空窗口，可在其中打开仓库）。
            NewWindow,
        ]
    );

    // Markdown 预览：单独一批（每批 5 个上限）。
    gpui_kit::actions!(
        flint,
        [
            /// 循环切换 Markdown Source/Split/Preview（Cmd/Ctrl+Shift+V）。
            ToggleMarkdownPreview,
        ]
    );

    // 窗口与应用级标准动作（macOS HIG）：每批 5 个上限。
    gpui_kit::actions!(
        flint,
        [
            /// 最小化窗口（Cmd+M）。
            MinimizeWindow,
            /// 缩放窗口（Window 菜单 Zoom）。
            ZoomWindow,
            /// 切换全屏（Ctrl+Cmd+F）。
            ToggleFullscreen,
            /// 循环切换窗口（Cmd+`）。
            CycleWindows,
            /// 隐藏应用（Cmd+H）。
            HideApp,
        ]
    );

    gpui_kit::actions!(
        flint,
        [
            /// 隐藏其他应用（Cmd+Alt+H）。
            HideOtherApps,
            /// 显示全部应用。
            ShowAllApps,
            /// 关于 FlintEdit。
            ShowAbout,
            /// 提交并推送（Cmd+Alt+K）。
            CommitAndPush,
            /// 隐藏 / 恢复工具栏面板（Cmd+Shift+F12）。
            ToggleToolWindows,
        ]
    );

    // 命令面板：单独一批（每批 5 个上限）。键位 Cmd/Ctrl+Shift+P，
    // 处理在 `workbench/dock.rs` 的 `toggle_command_palette`。
    gpui_kit::actions!(
        flint,
        [
            /// 打开/关闭命令面板（Cmd/Ctrl+Shift+P）。
            OpenCommandPalette,
            /// 选中当前词 / 添加下一个相同词选区（Cmd/Ctrl+D，多光标）。
            SelectNextOccurrence,
            /// 打开/关闭内置终端（Ctrl+`）。
            ToggleTerminal,
        ]
    );

    gpui_kit::actions!(
        flint,
        [
            /// 切换到下一个 Tab。
            NextTab,
            /// 切换到上一个 Tab。
            PrevTab,
            /// 放大编辑器字号（Cmd+=）。
            ZoomInFont,
            /// 缩小编辑器字号（Cmd+-）。
            ZoomOutFont,
        ]
    );

    gpui_kit::actions!(
        flint,
        [
            /// 关闭当前窗口（Cmd+Shift+W）。
            CloseWindow,
            /// 前置全部窗口（Window -> Bring All to Front）。
            BringAllToFront,
        ]
    );
}

pub use app_actions::*;

/// 构建应用菜单栏。
///
/// 只在 macOS 上装原生菜单栏：Windows / Linux 的原生菜单需要 GTK / Win32
/// 句柄，而 `gpui-kit` 在这两个平台上没有统一抽象。那两个平台先靠快捷键，
/// 菜单栏留待后续跨平台发版阶段。
pub fn install(cx: &mut App) {
    if !cfg!(target_os = "macos") {
        return;
    }

    // `gpui.rs` 里 `pub use platform::*;`，所以 Menu/MenuItem 在 gpui 根命名空间可用。

    // App 菜单按 macOS HIG 顺序：关于 / 设置 / 服务 / 隐藏组 / 退出。
    // 打开仓库、关闭 Tab 属文件操作，不放 App 菜单。
    let app_menu = Menu::new("FlintEdit").items([
        MenuItem::action(tr("About FlintEdit", "关于 FlintEdit"), ShowAbout),
        MenuItem::separator(),
        MenuItem::action(tr("Settings…", "设置…"), OpenSettings),
        MenuItem::separator(),
        MenuItem::os_submenu(tr("Services", "服务"), SystemMenuType::Services),
        MenuItem::separator(),
        MenuItem::action(tr("Hide FlintEdit", "隐藏 FlintEdit"), HideApp),
        MenuItem::action(tr("Hide Others", "隐藏其他应用"), HideOtherApps),
        MenuItem::action(tr("Show All", "显示全部"), ShowAllApps),
        MenuItem::separator(),
        MenuItem::action(tr("Quit FlintEdit", "退出 FlintEdit"), QuitApp),
    ]);

    let file_menu = Menu::new(tr("File", "文件")).items([
        MenuItem::action(tr("New Window", "新建窗口"), NewWindow),
        MenuItem::action(tr("Open Repository…", "打开仓库…"), OpenRepo),
        MenuItem::action(tr("Save", "保存"), SaveFile),
        MenuItem::separator(),
        MenuItem::action(tr("Close Tab", "关闭 Tab"), CloseTab),
        MenuItem::action(tr("Close Window", "关闭窗口"), CloseWindow),
    ]);

    // 编辑菜单使用输入组件的标准编辑动作：菜单快捷键等价键由键位表
    // 生成，Cmd+Z 等必须指向文本撤销/剪贴板动作，派发给当前焦点元素；
    // Git 回滚撤销不在此菜单占用 Cmd+Z，见 Git 菜单。
    let edit_menu = Menu::new(tr("Edit", "编辑")).items([
        MenuItem::action(tr("Undo", "撤销"), Undo),
        MenuItem::action(tr("Redo", "重做"), Redo),
        MenuItem::separator(),
        MenuItem::action(tr("Cut", "剪切"), Cut),
        MenuItem::action(tr("Copy", "复制"), Copy),
        MenuItem::action(tr("Paste", "粘贴"), Paste),
        MenuItem::action(tr("Select All", "全选"), SelectAll),
        MenuItem::separator(),
        MenuItem::action(tr("Find…", "查找…"), FindInFile),
        MenuItem::action(tr("Replace…", "替换…"), ReplaceInFile),
        MenuItem::separator(),
        MenuItem::action(tr("Quick Open…", "快速打开…"), QuickOpen),
        MenuItem::action(tr("Command Palette…", "命令面板…"), OpenCommandPalette),
        MenuItem::action(tr("Find in Files…", "在文件中查找…"), FindInFiles),
        MenuItem::action(tr("Find Next Match", "下一个匹配"), NextFindMatch),
        MenuItem::action(tr("Find Previous Match", "上一个匹配"), PrevFindMatch),
        MenuItem::action(tr("Recent Files…", "最近打开的文件…"), RecentFiles),
        MenuItem::separator(),
        MenuItem::action(tr("Go to Definition", "跳转到定义"), GotoDefinition),
        MenuItem::action(tr("Select Opened File", "定位当前文件"), SelectOpenedFile),
        MenuItem::action(
            tr("Select Next Occurrence", "选中下一个相同词"),
            SelectNextOccurrence,
        ),
    ]);

    let git_menu = Menu::new("Git").items([
        MenuItem::action(tr("Refresh Status", "刷新状态"), RefreshStatus),
        MenuItem::separator(),
        MenuItem::action(tr("Stage Selected Lines", "暂存选中行"), StageSelectedLines),
        MenuItem::action(
            tr("Unstage Selected Lines", "取消暂存选中行"),
            UnstageSelectedLines,
        ),
        MenuItem::action(
            tr("Discard Selected Lines", "回滚选中行"),
            DiscardSelectedLines,
        ),
        MenuItem::action(tr("Undo Discard", "撤销回滚"), UndoDiscard),
        MenuItem::separator(),
        MenuItem::action(tr("Commit", "提交"), Commit),
        MenuItem::action(tr("Commit and Push", "提交并推送"), CommitAndPush),
        MenuItem::action(tr("Toggle Amend", "切换 Amend"), ToggleAmend),
        MenuItem::separator(),
        MenuItem::action("Fetch", Fetch),
        MenuItem::action("Pull", Pull),
        MenuItem::action("Push", Push),
        MenuItem::separator(),
        MenuItem::action(tr("Create Stash…", "创建 Stash…"), CreateStash),
        MenuItem::action(tr("Resolve Conflicts…", "解决冲突…"), OpenMergeResolver),
        MenuItem::action(tr("Continue Operation", "继续当前操作"), ContinueOperation),
        MenuItem::action(tr("Abort Operation", "中止当前操作"), AbortOperation),
        MenuItem::separator(),
        MenuItem::action(tr("Branches…", "分支…"), OpenBranchPopover),
        // 标签弹窗**只走菜单**，不绑键（决策 §9）。
        MenuItem::action(tr("Tags…", "标签…"), OpenTagDialog),
        MenuItem::action(tr("Push…", "推送…"), OpenPushDialog),
    ]);

    let view_menu = Menu::new(tr("View", "视图")).items([
        MenuItem::action(tr("Next Hunk", "下一个 Hunk"), NextHunk),
        MenuItem::action(tr("Previous Hunk", "上一个 Hunk"), PrevHunk),
        MenuItem::action(
            tr("Stage/Unstage Hunk", "暂存/取消暂存 Hunk"),
            ToggleStageHunk,
        ),
        MenuItem::action(tr("Discard Hunk", "回滚 Hunk"), RollbackHunk),
        MenuItem::separator(),
        MenuItem::action(
            tr("Toggle Side-by-Side/Unified", "切换并排/统一视图"),
            ToggleDiffMode,
        ),
        MenuItem::action(
            tr("Toggle Markdown Preview", "Markdown 预览切换"),
            ToggleMarkdownPreview,
        ),
        MenuItem::action(
            tr("Show/Hide Git Log", "显示/隐藏 Git 日志"),
            ToggleBottomBar,
        ),
        MenuItem::action(tr("Terminal", "终端"), ToggleTerminal),
        MenuItem::action(
            tr("Hide/Restore All Tool Windows", "隐藏/恢复全部工具栏"),
            ToggleToolWindows,
        ),
        MenuItem::separator(),
        MenuItem::action(
            tr("Increase Editor Font Size", "放大编辑器字号"),
            ZoomInFont,
        ),
        MenuItem::action(
            tr("Decrease Editor Font Size", "缩小编辑器字号"),
            ZoomOutFont,
        ),
        MenuItem::separator(),
        MenuItem::action(tr("Commit Graph", "提交拓扑图"), OpenGitGraph),
        MenuItem::action(tr("File History", "文件历史"), OpenFileHistory),
        MenuItem::action(tr("Annotate (Blame)", "Blame 标注"), ToggleBlame),
        MenuItem::action(
            tr("Toggle Stash Panel", "切换 Stash 面板"),
            ToggleStashPanel,
        ),
        MenuItem::separator(),
        // NavRail 面板组与轨上顺序一致：Files / Changes / Stash / Git Log。
        MenuItem::action(tr("Files Panel", "文件面板"), ShowFilesPanel),
        MenuItem::action(tr("Changes Panel", "变更面板"), ShowChangesPanel),
        MenuItem::action(tr("Stash Panel", "Stash 面板"), ShowStashPanel),
        MenuItem::action(tr("Git Log", "Git 日志"), ShowGitLog),
    ]);

    // 窗口菜单标题保持字面量 "Window"、不随界面语言切换：GPUI
    // macOS 平台层以标题字面量识别窗口菜单并注册为 AppKit 的
    // windowsMenu，本地化标题会使系统自动填充的窗口列表与
    // 「全部置于顶层」失效。菜单项文案照常本地化。
    // 新建窗口只在文件菜单出现，不在此重复（重复项会带同一
    // 快捷键等价键）；关于只在应用菜单出现，不另设帮助菜单
    // 重复登记。
    let window_menu = Menu::new("Window").items([
        MenuItem::action(tr("Minimize", "最小化"), MinimizeWindow),
        MenuItem::action(tr("Zoom", "缩放"), ZoomWindow),
        MenuItem::separator(),
        MenuItem::action(tr("Toggle Full Screen", "切换全屏"), ToggleFullscreen),
        MenuItem::separator(),
        MenuItem::action(tr("Cycle Windows", "循环切换窗口"), CycleWindows),
        MenuItem::separator(),
        MenuItem::action(tr("Next Tab", "下一个 Tab"), NextTab),
        MenuItem::action(tr("Previous Tab", "上一个 Tab"), PrevTab),
        MenuItem::separator(),
        MenuItem::action(tr("Bring All to Front", "前置全部窗口"), BringAllToFront),
    ]);

    cx.set_menus([
        app_menu,
        file_menu,
        edit_menu,
        git_menu,
        view_menu,
        window_menu,
    ]);
}

// 本模块不写单测，原因很具体：`gpui_kit::actions!` 为每个 action 展开的
// trait 实现体量很大，任何 `#[test]` 函数只要触碰到这些生成的类型，rustc
// 在 `--test` 构建下就会撞到递归上限（实测 `recursion_limit = 512` 仍不够，
// 单纯加大 `RUST_MIN_STACK` 只是把 SIGBUS 变成同一个报错）。
//
// 而这里能测的东西本来也只有「宏生成的 name 字符串」——那是第三方宏的
// 契约，不是我们的逻辑。真实行为的验证放在 `EditableDiff` /
// `ChangesPanel` / `state` 的单测里：那些才是我们自己写的判定逻辑。
